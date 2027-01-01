//! #1760: a film of the library opens again from its row.
use super::*;
use crate::jellyfin::direct::{again::remembers, options::revision};
use crate::player::{EngineTrack, TrackKind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const CUT: &str = "61d0a6ed629f4ef78fbe19b4c451952b";
const FILM: usize = 3 * 1024 * 1024;

fn sources() -> Value {
    json!([{"Id":CUT,"Protocol":"File","SupportsDirectPlay":true,"Container":"mkv","Size":FILM,
        "RunTimeTicks":72_000_000_000_u64,"MediaStreams":[
        {"Type":"Audio","Index":1,"Codec":"aac","Language":"eng"},
        {"Type":"Audio","Index":2,"Codec":"aac","Language":"rus"},
        {"Type":"Subtitle","Index":3,"Codec":"subrip","Language":"eng"},
        {"Type":"Subtitle","Index":4,"Codec":"srt","Language":"rus","IsExternal":true},
        {"Type":"Audio","Index":5,"Codec":"aac","Language":"heb","Path":"/f/a.m4a","IsExternal":true}
    ]}])
}

/// A server that answers by the address for as long as the test runs.
struct Host {
    url: String,
    log: Arc<Mutex<Vec<String>>>,
    away: Arc<AtomicBool>,
    fail_playback_info_once: Arc<AtomicBool>,
    hidden: Arc<AtomicBool>,
    /// It answers nothing but 403, as outside the hours of an account.
    closed: Arc<AtomicBool>,
    /// It thinks about how a film can be played.
    slow: Arc<AtomicBool>,
}

impl Host {
    fn start() -> Self {
        Self::with_video_disconnect(None)
    }

    fn with_video_disconnect(disconnected: Option<std::sync::mpsc::Sender<()>>) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let host = Self {
            url,
            log: Arc::default(),
            away: Arc::default(),
            fail_playback_info_once: Arc::default(),
            hidden: Arc::default(),
            closed: Arc::default(),
            slow: Arc::default(),
        };
        let (log, away) = (host.log.clone(), host.away.clone());
        let fail_playback_info_once = host.fail_playback_info_once.clone();
        let hidden = host.hidden.clone();
        let closed = host.closed.clone();
        let slow = host.slow.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                if away.load(Ordering::SeqCst) {
                    continue;
                }
                let (log, hidden, slow) = (log.clone(), hidden.clone(), slow.clone());
                let closed = closed.load(Ordering::SeqCst);
                let fail_playback_info_once = fail_playback_info_once.clone();
                let disconnected = disconnected.clone();
                // An open film that nobody reads on holds its answer up, and only its own.
                thread::spawn(move || {
                    let request = read_request(&stream);
                    let path = request.line.split_whitespace().nth(1).unwrap().to_owned();
                    log.lock().unwrap().push(path.clone());
                    while path.contains("/PlaybackInfo") && slow.load(Ordering::SeqCst) {
                        thread::sleep(Duration::from_millis(1));
                    }
                    let rows = json!([{"Id":ID,"Name":"A Night at Sea","Type":"Movie",
                        "MediaSources":sources()}]);
                    let mut headers = String::new();
                    let mut status = 200;
                    let body = if path == "/Users/AuthenticateByName" {
                        json!({"User":{"Name":"Ada","Id":Uuid::from_u128(33)},
                            "ServerId":Uuid::from_u128(22),"AccessToken":"private-token"})
                        .to_string()
                        .into_bytes()
                    } else if path.contains("/PlaybackInfo") {
                        if fail_playback_info_once.swap(false, Ordering::SeqCst) {
                            status = 503;
                            Vec::new()
                        } else {
                            json!({"MediaSources":sources()}).to_string().into_bytes()
                        }
                    } else if path.contains("/Subtitles/") {
                        b"1\n00:00:01,000 --> 00:00:02,000\nHarbour\n".to_vec()
                    } else if path.starts_with("/Videos/") {
                        let range = request.range.strip_prefix("bytes=").unwrap();
                        let (from, to) = range.split_once('-').unwrap();
                        let (from, to): (usize, usize) =
                            (from.parse().unwrap(), to.parse().unwrap());
                        headers =
                            format!("Content-Range: bytes {from}-{to}/{FILM}\r\nETag: \"one\"\r\n");
                        status = 206;
                        vec![7; to + 1 - from]
                    } else if path.starts_with("/Items?") && path.contains("ids=") {
                        let gone = hidden.load(Ordering::SeqCst);
                        let rows = if gone { json!([]) } else { rows };
                        json!({"Items":rows}).to_string().into_bytes()
                    } else {
                        json!({"Items":rows,"TotalRecordCount":1})
                            .to_string()
                            .into_bytes()
                    };
                    let body = if closed {
                        status = 403;
                        Vec::new()
                    } else {
                        body
                    };
                    // The reader may be gone by now.
                    let written = write!(
                        stream,
                        "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n",
                        body.len()
                    )
                    .and_then(|()| stream.write_all(&body));
                    if let Some(disconnected) = disconnected
                        && status == 206
                        && written.is_ok()
                    {
                        stream
                            .set_read_timeout(Some(Duration::from_secs(5)))
                            .unwrap();
                        if stream.read(&mut [0]).ok() == Some(0) {
                            let _ = disconnected.send(());
                        }
                    }
                });
            }
        });
        host
    }

    fn client(&self, dir: &tempfile::TempDir, private: bool) -> Jellyfin {
        let mut client = Jellyfin::default();
        login(&mut client, &self.url);
        policy(&mut client, dir, private);
        client
    }

    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut self.log.lock().unwrap())
    }
}

fn policy(client: &mut Jellyfin, dir: &tempfile::TempDir, private: bool) {
    let ask = json!({"action":"visibility","show_adult":true,"private_libraries":[],
        "viewing":{"directory":dir.path()},"private_session":private});
    let reply = request(client, ask);
    assert!(reply["error"].is_null(), "private {private}: {reply}");
}

fn play(client: &mut Jellyfin, selection: Option<Value>) -> String {
    request(client, json!({"action":"resume"}));
    let mut ask = json!({"action":"play","id":ID,"version":CUT,"lookup":true});
    if let Some(mut selection) = selection {
        selection["revision"] = revision(&sources()[0], false).into();
        ask["selection"] = selection;
    }
    let reply = request(client, ask);
    let stream = reply["stream"].as_str();
    stream.unwrap_or_else(|| panic!("{reply}")).to_owned()
}

#[test]
fn preparing_a_film_releases_the_opening_response_before_the_decoder_claims_it() {
    let (disconnected, closed) = std::sync::mpsc::channel();
    let host = Host::with_video_disconnect(Some(disconnected));
    let dir = tempfile::tempdir().unwrap();
    let mut client = host.client(&dir, false);
    let location = play(&mut client, None);
    assert!(awaits_opening(&location));
    closed
        .recv_timeout(Duration::from_secs(3))
        .expect("an unclaimed handoff must not hold the opening HTTP response");
    assert!(awaits_opening(&location));
}

#[test]
fn direct_play_reuses_the_opening_range_for_decoder_reads() {
    let host = Host::start();
    let dir = tempfile::tempdir().unwrap();
    let mut client = host.client(&dir, false);
    let location = play(&mut client, None);
    let opening = host.asked();
    assert_eq!(
        opening
            .iter()
            .filter(|path| path.starts_with("/Videos/"))
            .count(),
        1
    );
    let mut stream = DirectStream::open(&location).unwrap();
    assert_eq!(stream.read_chunk(32).unwrap(), [7; 32]);
    assert!(stream.seek_to(128 * 1024));
    assert_eq!(stream.read_chunk(32).unwrap(), [7; 32]);
    assert!(
        host.asked().is_empty(),
        "the decoder should consume the opening HTTP response"
    );
}

fn track(kind: TrackKind, id: i64, selected: bool, file: Option<&str>) -> EngineTrack {
    EngineTrack {
        id,
        kind,
        selected,
        external: file.is_some(),
        external_filename: file.map(str::to_owned),
        default: false,
        forced: false,
        hearing_impaired: false,
        visual_impaired: false,
        title: None,
        lang: None,
        codec: None,
        audio_channels: None,
    }
}

/// The tracks of the film with these on, and a file beside each kind.
fn tracks(audio: i64, subtitle: i64, files: [Option<&str>; 2]) -> Vec<EngineTrack> {
    use TrackKind::{Audio, Subtitle};
    let mut tracks = vec![
        track(Audio, 1, audio == 1, None),
        track(Audio, 2, audio == 2, None),
        track(Subtitle, 1, subtitle == 1, None),
    ];
    let [sound, text] = files;
    tracks.extend(sound.map(|file| track(Audio, 3, audio == 3, Some(file))));
    tracks.extend(text.map(|file| track(Subtitle, 2, subtitle == 2, Some(file))));
    tracks
}

fn option(options: &[(&'static str, String)], name: &str) -> Option<String> {
    let mut options = options.iter().filter(|(key, _)| *key == name);
    let found = options.next().map(|(_, value)| value.clone());
    assert!(options.next().is_none(), "{name} twice");
    found
}

/// There is one player in a process, with one place of its film, one private session and so many
/// films to remember.
pub(in crate::jellyfin) fn only_player() -> std::sync::MutexGuard<'static, ()> {
    static PLAYER: Mutex<()> = Mutex::new(());
    PLAYER.lock().unwrap_or_else(|held| held.into_inner())
}

fn reads(stream: &mut DirectStream) -> bool {
    stream.seek_to(0) && stream.read_chunk(10).is_ok()
}

#[test]
fn a_film_opens_again_with_new_access_and_is_no_saved_row() {
    let _player = only_player();
    let (host, dir) = (Host::start(), tempfile::tempdir().unwrap());
    let mut client = host.client(&dir, false);
    let stream = play(&mut client, None);
    assert!(!opens_again(&stream), "it has not been open yet");
    assert_eq!(
        load_options(&stream, None),
        [],
        "the first opening is as before"
    );
    host.asked();
    let mut first = DirectStream::open(&stream).unwrap();
    assert!(host.asked().is_empty(), "nothing more is asked for it");
    assert!(reads(&mut first));
    drop(first);
    let pin = resume_pin(&stream);
    host.asked();
    assert!(opens_again(&stream));
    assert!(reads(&mut DirectStream::open(&stream).unwrap()));
    let asked = host.asked();
    assert!(asked[0].contains(&format!("ids={ID}")), "{asked:?}");
    assert!(asked[1].contains("PlaybackInfo"), "{asked:?}");
    // Nobody who asks about saved rows hears of it.
    assert!(!is_saved_playlist_stream(&stream) && !is_unavailable_playlist_stream(&stream));
    assert_eq!(direct_play_title(&stream), None);
    assert_eq!(resume_pin(&stream), pin);
    assert!(outlives_policy(&stream) && !awaits_opening(&stream));
    assert!(saved_open_failure(&stream).is_none());
    let title = option(&load_options(&stream, None), "force-media-title");
    assert_eq!(title.as_deref(), Some("A Night at Sea"));
}

#[test]
fn an_address_that_was_never_opened_does_not_open_later() {
    let _player = only_player();
    let (host, dir) = (Host::start(), tempfile::tempdir().unwrap());
    let mut client = host.client(&dir, false);
    let first = play(&mut client, None);
    play(&mut client, None); // takes the first one back
    assert!(!opens_again(&first));
    assert!(DirectStream::open(&first).is_none());
}

#[test]
fn it_opens_no_more_once_the_sign_in_the_policy_or_the_private_session_is_over() {
    let _player = only_player();
    let (host, dir) = (Host::start(), tempfile::tempdir().unwrap());
    type End = fn(&mut Jellyfin, &tempfile::TempDir, &str);
    let ends: [(bool, &str, End); 6] = [
        (false, "sign-out", |client, _, _| client.logout()),
        (false, "a policy", |client, dir, _| {
            policy(client, dir, false)
        }),
        (false, "a private session begins", |client, dir, _| {
            policy(client, dir, true);
        }),
        (true, "it ends with a policy", |client, dir, _| {
            policy(client, dir, false);
        }),
        (true, "it ends, and the policy waits", |client, dir, _| {
            let ask = json!({"action":"keepviewing","viewing":{"directory":dir.path()}});
            let reply = request(client, ask);
            assert!(reply["error"].is_null(), "{reply}");
        }),
        // The shell says it at once.
        (true, "it ends", |_, _, stream| film_in_public(stream)),
    ];
    for (private, what, end) in ends {
        let mut client = host.client(&dir, private);
        let stream = play(&mut client, None);
        drop(DirectStream::open(&stream).unwrap());
        drop(DirectStream::open(&stream).expect(what));
        host.asked();
        end(&mut client, &dir, &stream);
        host.asked();
        assert!(!opens_again(&stream), "{what}");
        assert!(!remembers(&stream), "{what}: nothing of it is kept");
        assert!(DirectStream::open(&stream).is_none(), "{what}");
        assert!(host.asked().is_empty(), "{what}: nothing is asked");
    }
    // A film that is no private one does not end so.
    let mut client = host.client(&dir, false);
    let stream = play(&mut client, None);
    drop(DirectStream::open(&stream).unwrap());
    film_in_public(&stream);
    assert!(opens_again(&stream));
}

#[test]
fn a_film_that_was_taken_away_says_so_and_a_server_that_is_away_can_be_asked_again() {
    let _player = only_player();
    let (host, dir) = (Host::start(), tempfile::tempdir().unwrap());
    let mut client = host.client(&dir, false);
    let stream = play(&mut client, None);
    drop(DirectStream::open(&stream).unwrap());
    host.away.store(true, Ordering::SeqCst);
    assert!(DirectStream::open(&stream).is_none());
    assert!(saved_open_failure(&stream).is_none(), "no refusal");
    assert!(opens_again(&stream));
    host.away.store(false, Ordering::SeqCst);
    host.hidden.store(true, Ordering::SeqCst);
    assert!(DirectStream::open(&stream).is_none());
    let why = saved_open_failure(&stream).unwrap().message;
    assert_eq!(why, "This title is not in your Jellyfin library now.");
    host.hidden.store(false, Ordering::SeqCst);
    assert!(DirectStream::open(&stream).is_some());
    assert!(saved_open_failure(&stream).is_none());
}

#[test]
fn the_old_stream_takes_nothing_from_the_new_one() {
    let _player = only_player();
    let (host, dir) = (Host::start(), tempfile::tempdir().unwrap());
    let mut client = host.client(&dir, false);
    let stream = play(&mut client, None);
    let mut old = DirectStream::open(&stream).unwrap();
    assert!(reads(&mut old));
    let sound = audio_choices(&stream)[0].uri.clone();
    host.asked();
    let since = Instant::now();
    let Some(mut new) = DirectStream::open(&stream) else {
        let asked = host.asked();
        panic!("not open after {:?}, asked: {asked:?}", since.elapsed());
    };
    // A read of the old one that fails late.
    host.away.store(true, Ordering::SeqCst);
    assert!(old.seek_to(2 * 1024 * 1024) && old.read_chunk(10).is_err());
    assert!(!broke_off(&stream), "it says nothing of the new one");
    host.away.store(false, Ordering::SeqCst);
    drop(old);
    assert_eq!(audio_choices(&stream)[0].uri, sound, "the menu knows it");
    assert!(super::super::trickplay::knows(&stream));
    assert!(super::super::focus::knows(&stream));
    assert!(super::super::subtitles::subtitle_source(&stream).is_some());
    assert!(ClipSource::current(&stream).is_some());
    assert!(reads(&mut new));
    host.away.store(true, Ordering::SeqCst);
    assert!(new.seek_to(2 * 1024 * 1024) && new.read_chunk(10).is_err());
    assert!(broke_off(&stream), "the new one is heard");
    drop(new);
    assert!(audio_choices(&stream).is_empty());
    assert!(!super::super::trickplay::knows(&stream) && !super::super::focus::knows(&stream));
    // An opening that fails leaves the break as it is, and one that goes well ends it.
    assert!(DirectStream::open(&stream).is_none());
    assert!(broke_off(&stream));
    host.away.store(false, Ordering::SeqCst);
    let _new = DirectStream::open(&stream).unwrap();
    assert!(!broke_off(&stream));
}

#[test]
fn only_so_many_are_remembered() {
    let _player = only_player();
    let (host, dir) = (Host::start(), tempfile::tempdir().unwrap());
    let mut client = host.client(&dir, false);
    let first = play(&mut client, None);
    drop(DirectStream::open(&first).unwrap());
    let mut last = first.clone();
    for _ in 0..64 {
        last = play(&mut client, None);
        drop(DirectStream::open(&last).unwrap());
    }
    assert!(!opens_again(&first) && opens_again(&last));
}

#[test]
fn it_goes_on_where_it_broke_off_and_else_begins_anew() {
    let _player = only_player();
    let (host, dir) = (Host::start(), tempfile::tempdir().unwrap());
    let mut client = host.client(&dir, false);
    let stream = play(&mut client, None);
    let start = |stream: &str| option(&load_options(stream, None), "start");
    assert_eq!(start(&stream), None);
    drop(DirectStream::open(&stream).unwrap());
    let breaks = || stream_read(&stream, Instant::now(), 5, None);
    played(&stream, 40.0, &[], None);
    breaks();
    assert_eq!(start(&stream).as_deref(), Some("40.000"));
    // The engine still shows the opening before this one.
    played(&stream, 90.0, &[], None);
    assert_eq!(start(&stream).as_deref(), Some("40.000"));
    // Its first picture never came.
    assert_eq!(option(&load_options(&stream, Some(75.5)), "start"), None);
    assert_eq!(start(&stream).as_deref(), Some("75.500"));
    // The engine that takes a picture of another film for its card.
    let another = "okpjellyfin://another/Jellyfin.mkv";
    played(another, 9.0, &[], None);
    assert_eq!(start(&stream).as_deref(), Some("75.500"));
    let _ = load_options(another, None);
    assert_eq!(start(&stream), None, "another film was open since");
    drop(DirectStream::open(&stream).unwrap());
    played(&stream, 7199.0, &[], None);
    assert_eq!(start(&stream), None, "it had come to its end");
    drop(DirectStream::open(&stream).unwrap());
    breaks();
    assert_eq!(start(&stream), None, "and broke before its first picture");
    // Repeat One, and the server is away.
    drop(DirectStream::open(&stream).unwrap());
    played(&stream, 7199.0, &[], None);
    starts_over(&stream);
    breaks();
    assert_eq!(start(&stream), None, "it was on its way to the beginning");
}

#[test]
fn what_was_chosen_on_the_page_holds_until_the_viewer_changes_it() {
    let _player = only_player();
    let (host, dir) = (Host::start(), tempfile::tempdir().unwrap());
    let mut client = host.client(&dir, false);
    let selection = json!({"audio":5,"subtitle":4});
    let stream = play(&mut client, Some(selection));
    assert!(names_subtitles(&stream), "on the page");
    let first = load_options(&stream, None);
    let text = option(&first, "sub-file").unwrap();
    let sound = option(&first, "audio-file").unwrap();
    drop(DirectStream::open(&stream).unwrap());
    let listing = || subtitles(&stream, None).unwrap();
    let again = |audio: i64, subtitle: i64| {
        let files = [Some(sound.as_str()), Some(text.as_str())];
        played(&stream, 3.0, &tracks(audio, subtitle, files), None);
        let named = names_subtitles(&stream);
        let options = load_options(&stream, None);
        assert_eq!(named, option(&options, "sid").is_some());
        options
    };
    let of_page = again(3, 2);
    for name in ["audio-file", "aid", "sid"] {
        assert_eq!(option(&of_page, name), option(&first, name), "{name}");
    }
    let file = option(&of_page, "sub-file").unwrap();
    assert_ne!(file, text, "every opening has its own");
    let open = DirectStream::open(&stream).unwrap();
    assert_eq!(listing()["chosen"]["file"]["index"], 4);
    assert_eq!(listing()["chosen"]["file"]["path"], file);
    assert_eq!(listing()["tracks"], json!([]));
    drop(open);
    // The viewer has changed both.
    let changed = again(2, 1);
    assert_eq!(option(&changed, "aid").as_deref(), Some("2"));
    assert_eq!(option(&changed, "sid").as_deref(), Some("1"));
    assert_eq!(option(&changed, "audio-file"), None);
    assert_eq!(option(&changed, "sub-file"), None);
    let open = DirectStream::open(&stream).unwrap();
    assert_eq!(
        listing()["chosen"],
        Value::Null,
        "the page has no say any more"
    );
    assert_eq!(
        listing()["tracks"][0]["index"],
        4,
        "and its file is one of the others"
    );
    drop(open);
    // Another film was open since, and what the viewer chose is not forgotten.
    let _ = load_options("okpjellyfin://another/Jellyfin.mkv", None);
    let back = load_options(&stream, None);
    assert_eq!(option(&back, "sid").as_deref(), Some("1"));
    assert_eq!(option(&back, "aid").as_deref(), Some("2"));
    assert_eq!(option(&back, "sub-file"), None);
    let open = DirectStream::open(&stream).unwrap();
    assert_eq!(listing()["chosen"], Value::Null);
    // Turned off by hand, and the page had chosen some.
    let off = again(2, 0);
    assert_eq!(option(&off, "sid").as_deref(), Some("no"));
    assert_eq!(option(&off, "sub-file"), None);
    drop(open);
    // Subtitles off on the page.
    let stream = play(&mut client, Some(json!({"subtitle":-1})));
    assert!(names_subtitles(&stream), "Off is a choice too");
    let _ = load_options(&stream, None);
    drop(DirectStream::open(&stream).unwrap());
    played(&stream, 3.0, &tracks(1, 0, [None, None]), None);
    assert_eq!(
        option(&load_options(&stream, None), "sid").as_deref(),
        Some("no")
    );
}

#[test]
fn a_second_opening_is_a_viewing_of_its_own() {
    let _player = only_player();
    let (host, dir) = (Host::start(), tempfile::tempdir().unwrap());
    let mut client = host.client(&dir, false);
    let stream = play(&mut client, None);
    assert!(!names_subtitles(&stream), "nothing was chosen on its page");
    let mut observe = |position: f64, stopped: bool, finished: bool| {
        let ask = json!({"action":"observe","stream":stream,"position":position,
            "duration":7200.0,"playing":!stopped,"stopped":stopped,"finished":finished});
        request(&mut client, ask)
    };
    let mark = || {
        let files = std::fs::read_dir(dir.path()).unwrap();
        let files = files.map(|file| std::fs::read(file.unwrap().path()).unwrap());
        let documents = files.filter_map(|file| serde_json::from_slice::<Value>(&file).ok());
        let mut marks = documents.map(|it| it["marks"][0].clone());
        let mark = marks.find(|it| it.is_object()).unwrap();
        mark["finished"] == true
    };
    drop(DirectStream::open(&stream).unwrap());
    observe(7000.0, false, false);
    observe(7200.0, true, true);
    assert!(mark());
    assert_eq!(
        observe(1.0, false, false)["unknown"],
        true,
        "it is not open again"
    );
    drop(DirectStream::open(&stream).unwrap());
    let reply = observe(5.0, false, false);
    assert!(
        reply["error"].is_null() && reply["unknown"].is_null(),
        "{reply}"
    );
    observe(6.0, true, false);
    assert!(mark(), "a look at its beginning does not undo it");
    // Nor does one that is cut short: it is the same viewing, and keeps nothing yet.
    drop(DirectStream::open(&stream).unwrap());
    observe(900.0, false, false);
    observe(1000.0, true, false);
    assert!(mark(), "three minutes have to be watched first");
    let told = |path: &String| path.contains("/Sessions/Playing");
    assert!(!host.asked().iter().any(told), "nobody agreed to that");
}

#[test]
fn the_subtitle_file_of_the_page_goes_with_its_stream() {
    let _player = only_player();
    let (host, dir) = (Host::start(), tempfile::tempdir().unwrap());
    for private in [false, true] {
        let mut client = host.client(&dir, private);
        let stream = play(&mut client, Some(json!({"subtitle":4})));
        let mut before: Option<DirectStream> = None;
        let mut files = Vec::new();
        for _ in 0..3 {
            let file = option(&load_options(&stream, None), "sub-file").unwrap();
            let open = DirectStream::open(&stream).unwrap();
            let text = std::fs::read_to_string(&file).unwrap();
            assert!(text.contains("Harbour"), "{text}");
            // The one before it closes later, and takes only its own.
            drop(before.replace(open));
            assert!(std::path::Path::new(&file).exists());
            files.push(file);
        }
        let gone = |files: &[String]| files.iter().all(|it| !std::path::Path::new(it).exists());
        assert!(gone(&files[..2]) && !gone(&files));
        drop(before);
        assert!(gone(&files), "the film is closed");
        // It is asked for, and the server does not answer.
        files.push(option(&load_options(&stream, None), "sub-file").unwrap());
        host.away.store(true, Ordering::SeqCst);
        assert!(DirectStream::open(&stream).is_none());
        host.away.store(false, Ordering::SeqCst);
        assert!(gone(&files));
        assert!(remembers(&stream));
        drop(client);
        assert!(!remembers(&stream), "the player quits");
        assert!(gone(&files));
    }
}

/// The policy knows of no private session, as on Linux: the window says it with each film.
#[test]
fn a_film_of_a_private_session_ends_with_it_under_a_public_policy() {
    let _player = only_player();
    let (host, dir) = (Host::start(), tempfile::tempdir().unwrap());
    let mut client = host.client(&dir, false);
    let opens = |stream: &str| DirectStream::open(stream).is_some();
    let public = play(&mut client, None);
    assert!(opens(&public));
    request(&mut client, json!({"action":"resume"}));
    let pin = revision(&sources()[0], false);
    let mut ask = json!({"action":"enqueue","id":ID,"version":CUT,"selection":{"revision":pin}});
    let queued = request(&mut client, ask.clone());
    assert!(queued["error"].is_null(), "{queued}");
    ask = json!({"action":"playqueued","id":ID,"private":true});
    let queued = request(&mut client, ask)["stream"].clone();
    let queued = queued.as_str().unwrap().to_owned();
    assert!(opens(&queued));
    let ask = json!({"action":"play","id":ID,"version":CUT,"lookup":true,"private":true});
    let played = request(&mut client, ask)["stream"].clone();
    let played = played.as_str().unwrap().to_owned();
    assert!(opens(&played));
    // The session began while the server answered.
    let late = play(&mut client, None);
    chosen_in_private(&late);
    assert!(opens(&late));
    for stream in [&public, &queued, &played, &late] {
        assert!(opens(stream), "as long as the session is on");
    }
    // It ends while one is only on its way.
    let waits = play(&mut client, None);
    chosen_in_private(&waits);
    host.asked();
    film_in_public(&public);
    for stream in [&queued, &played, &late] {
        assert!(!opens_again(stream) && !remembers(stream) && !opens(stream));
    }
    assert!(host.asked().is_empty(), "nothing is asked");
    assert!(opens(&public), "it was only on the screen");
    assert!(opens(&waits), "it opens once");
    assert!(!opens_again(&waits) && !opens(&waits));
}

/// #1792: Up Next goes back to it.
#[test]
fn a_film_that_was_left_has_its_place() {
    let _player = only_player();
    let (host, dir) = (Host::start(), tempfile::tempdir().unwrap());
    let mut client = host.client(&dir, false);
    let observe = |client: &mut Jellyfin, stream: &str, position: f64, end: [bool; 2]| {
        let [stopped, finished] = end;
        let ask = json!({"action":"observe","stream":stream,"position":position,
            "duration":7200.0,"playing":!stopped,"stopped":stopped,"finished":finished});
        let reply = request(client, ask);
        assert!(reply["error"].is_null(), "{reply}");
    };
    let leave = |client: &mut Jellyfin| {
        let stream = play(client, None);
        drop(DirectStream::open(&stream).unwrap());
        observe(client, &stream, 2399.0, [false, false]);
        observe(client, &stream, 2400.0, [true, false]);
        stream
    };
    assert_eq!(place_left("okpjellyfin://nobody/Jellyfin.mkv"), None);
    let stream = leave(&mut client);
    assert_eq!(place_left(&stream), Some(2400.0));
    // It opens again there, and is left later on.
    drop(DirectStream::open(&stream).unwrap());
    observe(&mut client, &stream, 2400.0, [false, false]);
    observe(&mut client, &stream, 3000.0, [true, false]);
    assert_eq!(place_left(&stream), Some(3000.0));
    // A private session has seen it since.
    film_in_private(&stream, 3000.0, true);
    assert_eq!(place_left(&stream), None);
    film_begins(&stream);
    assert_eq!(place_left(&stream), Some(3000.0));
    // It was seen to its end.
    drop(DirectStream::open(&stream).unwrap());
    observe(&mut client, &stream, 7100.0, [false, false]);
    observe(&mut client, &stream, 7200.0, [true, true]);
    assert_eq!(place_left(&stream), None);

    let stream = leave(&mut client);
    assert_eq!(place_left(&stream), Some(2400.0));
    assert!(places_cleared(Some(dir.path().to_owned()), &[], true));
    assert_eq!(place_left(&stream), None, "the history was cleared");

    let stream = leave(&mut client);
    assert_eq!(place_left(&stream), Some(2400.0));
    client.logout();
    assert_eq!(place_left(&stream), None);
}

/// #1793: a row says which film it is, unless the viewer may not see that any more.
#[test]
fn a_row_that_failed_to_open_keeps_its_title_until_the_title_is_hidden() {
    let _player = only_player();
    let (host, dir) = (Host::start(), tempfile::tempdir().unwrap());
    let mut client = host.client(&dir, false);
    let ask = json!({"action":"visibility","show_adult":true,"private_libraries":[],
        "viewing":{"directory":dir.path()},"private_session":false});
    let profile = request(&mut client, ask)["playlistProfile"].clone();
    let row = json!({"kind":"jellyfin","profile":profile,"item":ID,"edition":CUT});
    let reply = request(
        &mut client,
        json!({"action":"prepareplaylist","sources":[row]}),
    );
    let stream = reply["playlistStreams"][0].as_str().expect("a row");
    let title = Some("A Night at Sea".to_owned());
    assert_eq!(direct_play_title(stream), title);
    assert_eq!(unavailable_title(stream), None, "it can play");
    let fails = |switch: &AtomicBool| {
        switch.store(true, Ordering::SeqCst);
        assert!(DirectStream::open(stream).is_none());
        switch.store(false, Ordering::SeqCst);
        assert!(is_unavailable_playlist_stream(stream));
        assert_eq!(direct_play_title(stream), None);
    };
    fails(&host.away);
    assert_eq!(unavailable_title(stream), title);
    fails(&host.away);
    assert_eq!(unavailable_title(stream), title, "a Retry that failed too");
    assert_eq!(unavailable_reason(stream), "Jellyfin server unavailable");
    fails(&host.hidden);
    assert_eq!(unavailable_title(stream), None);
    assert_eq!(unavailable_reason(stream), "Jellyfin item unavailable");
    fails(&host.away);
    assert_eq!(unavailable_title(stream), None, "it stays hidden");
    assert_eq!(unavailable_reason(stream), "Jellyfin server unavailable");
    assert!(DirectStream::open(stream).is_some());
    assert_eq!(direct_play_title(stream), title);
    assert_eq!(unavailable_title(stream), None);
    assert!(server_unavailable(stream).is_none());
    client.logout();
    assert_eq!(unavailable_title(stream), None);
}

/// #1801: the player was started again, and nothing in Up Next was open yet.
#[test]
fn a_row_that_was_not_opened_yet_has_the_place_of_another_day() {
    let _player = only_player();
    let (host, dir) = (Host::start(), tempfile::tempdir().unwrap());
    let mut client = host.client(&dir, false);
    let stream = play(&mut client, None);
    for (position, stopped) in [(2399.0, false), (2400.0, true)] {
        let ask = json!({"action":"observe","stream":stream,"position":position,"duration":7200.0,
            "playing":!stopped,"stopped":stopped,"finished":false});
        assert!(request(&mut client, ask)["error"].is_null());
    }
    drop(client);
    assert_eq!(place_kept(&stream), None, "who had it is gone");

    let mut client = host.client(&dir, false);
    let ask = json!({"action":"visibility","show_adult":true,"private_libraries":[],
        "viewing":{"directory":dir.path()},"private_session":false});
    let profile = request(&mut client, ask)["playlistProfile"].clone();
    let mut row = |edition: &str| {
        let row = json!({"kind":"jellyfin","profile":profile,"item":ID,"edition":edition});
        let ask = json!({"action":"prepareplaylist","sources":[row]});
        let reply = request(&mut client, ask);
        let stream = reply["playlistStreams"][0].as_str();
        stream.unwrap_or_else(|| panic!("{reply}")).to_owned()
    };
    assert_eq!(place_kept(&row("another")), None, "it cannot play");
    let stream = row(CUT);
    assert_eq!(place_left(&stream), None, "it was not open here");
    assert_eq!(place_kept(&stream), Some(2400.0));
    film_in_private(&stream, 9.0, true);
    assert_eq!(place_kept(&stream), None, "a private session has seen it");
    film_begins(&stream);
    // The server is away when the viewer goes there, and Retry names no place.
    let start = |start: Option<f64>| option(&load_options(&stream, start), "start");
    assert_eq!(start(Some(2400.0)), None, "the shell says it itself");
    host.away.store(true, Ordering::SeqCst);
    assert!(DirectStream::open(&stream).is_none());
    assert_eq!(place_kept(&stream), Some(2400.0), "by way of another row");
    assert_eq!(start(None).as_deref(), Some("2400.000"));
    assert!(DirectStream::open(&stream).is_none());
    assert_eq!(
        start(None).as_deref(),
        Some("2400.000"),
        "nor the second time"
    );
    assert!(places_cleared(Some(dir.path().to_owned()), &[], true));
    assert_eq!(start(None), None, "the history was cleared");
    host.away.store(false, Ordering::SeqCst);
    let stream = row(CUT);
    assert_eq!(place_kept(&stream), None);
}

/// #1822: the server was away, and the row said so under its title. Then the viewer hides the library,
/// or a private session begins. Nothing of either stays, neither on the old row nor on a new one. A
/// private session has no rows of its own: no saved queue is prepared in it.
#[test]
fn a_row_of_a_server_that_was_away_tells_nothing_once_the_film_is_hidden() {
    let _player = only_player();
    let shown = |stream: &str| {
        (
            unavailable_title(stream),
            unavailable_reason(stream),
            server_unavailable(stream).is_some(),
        )
    };
    let general = (None, "Jellyfin item unavailable", false);
    let ask = |dir: &tempfile::TempDir, libraries: &[&str], private: bool| {
        json!({"action":"visibility","show_adult":true,"private_libraries":libraries,
            "viewing":{"directory":dir.path()},"private_session":private})
    };
    let library = Uuid::from_u128(801).to_string();
    for (private, libraries) in [(false, vec![library.as_str()]), (true, vec![])] {
        let case = format!("private {private}, hidden {libraries:?}");
        let (host, dir) = (Host::start(), tempfile::tempdir().unwrap());
        let mut client = host.client(&dir, false);
        let row = |client: &mut Jellyfin, profile: &Value| {
            let row = json!({"kind":"jellyfin","profile":profile,"item":ID,"edition":CUT});
            let ask = json!({"action":"prepareplaylist","sources":[row]});
            let reply = request(client, ask);
            let stream = reply["playlistStreams"][0].as_str();
            stream
                .unwrap_or_else(|| panic!("{case}: {reply}"))
                .to_owned()
        };
        let profile = request(&mut client, ask(&dir, &[], false))["playlistProfile"].clone();
        let old = row(&mut client, &profile);
        host.away.store(true, Ordering::SeqCst);
        assert!(DirectStream::open(&old).is_none());
        let title = Some("A Night at Sea".to_owned());
        assert_eq!(
            shown(&old),
            (title, "Jellyfin server unavailable", true),
            "{case}"
        );
        host.away.store(false, Ordering::SeqCst);

        // From here on the server lists the film no more, as for a closed library.
        host.hidden.store(true, Ordering::SeqCst);
        let reply = request(&mut client, ask(&dir, &libraries, private));
        assert!(reply["error"].is_null(), "{case}: {reply}");
        assert_eq!(shown(&old), general, "{case}: the old row");
        assert_eq!(direct_play_title(&old), None, "{case}");
        assert!(DirectStream::open(&old).is_none(), "{case}");
        assert_eq!(shown(&old), general, "{case}: asked again");

        if private {
            assert!(reply["playlistProfile"].is_null(), "{case}");
            let row = json!({"kind":"jellyfin","profile":profile,"item":ID,"edition":CUT});
            let ask = json!({"action":"prepareplaylist","sources":[row]});
            assert!(!request(&mut client, ask)["error"].is_null(), "{case}");
            client.logout();
            continue;
        }
        let new = row(&mut client, &reply["playlistProfile"]);
        assert!(is_unavailable_playlist_stream(&new), "{case}");
        assert_eq!(shown(&new), general, "{case}: the new row");
        assert!(DirectStream::open(&new).is_none(), "{case}");
        assert_eq!(shown(&new), general, "{case}: a Retry");
        // Away again: that may be said, and no title comes back with it.
        host.away.store(true, Ordering::SeqCst);
        assert!(DirectStream::open(&new).is_none(), "{case}");
        assert_eq!(
            shown(&new),
            (None, "Jellyfin server unavailable", true),
            "{case}"
        );
        client.logout();
        assert_eq!(shown(&new), general, "{case}: signed out");
    }
}

/// A row that Play Next puts into the queue of the session.
fn queue_row(client: &mut Jellyfin, selection: Option<Value>) -> String {
    // A private session has no shelf of what was begun, but it can search.
    request(client, json!({"action":"lookup","query":"Night"}));
    let mut ask = json!({"action":"queuerow","id":ID,"version":CUT});
    if let Some(mut selection) = selection {
        selection["revision"] = revision(&sources()[0], false).into();
        ask["selection"] = selection;
    }
    let reply = request(client, ask);
    let stream = reply["queueStream"].as_str();
    stream.unwrap_or_else(|| panic!("{reply}")).to_owned()
}

/// #1827: a film of Play Next is a row like the others, and none of them takes another one back.
#[test]
fn a_film_of_play_next_waits_beside_the_rows_of_the_queue() {
    let _player = only_player();
    let (host, dir) = (Host::start(), tempfile::tempdir().unwrap());
    let mut client = host.client(&dir, false);
    let opens = |stream: &str| DirectStream::open(stream).is_some();
    let first = queue_row(&mut client, None);
    let second = queue_row(&mut client, None);
    assert_ne!(first, second);
    assert_eq!(direct_play_title(&first).as_deref(), Some("A Night at Sea"));
    // What a saved queue writes down: the profile, the film and the edition.
    let (profile, item, edition) = resume_pin(&first).unwrap();
    assert_eq!((item, &*edition), (Uuid::parse_str(ID).unwrap(), CUT));

    // The viewer opens another queue, and then one more.
    let row = json!({"kind":"jellyfin","profile":profile,"item":ID,"edition":CUT});
    let mut replace = || {
        let ask = json!({"action":"prepareplaylist","sources":[row]});
        let reply = request(&mut client, ask);
        let batch = json!({"action":"activateplaylist","batch":reply["playlistBatch"]});
        assert!(request(&mut client, batch)["error"].is_null());
        reply["playlistStreams"][0].as_str().unwrap().to_owned()
    };
    let queue = replace();
    assert!(opens(&queue) && opens(&first) && opens(&second));
    let next = replace();
    assert!(resume_pin(&queue).is_none(), "the queue before is gone");
    assert!(opens(&next) && opens(&first) && opens(&second));
    // A song or a disc is no film, and what is not on the page is not queued.
    let unknown = json!({"action":"queuerow","id":Uuid::from_u128(5).simple().to_string()});
    assert!(!request(&mut client, unknown)["error"].is_null());

    drop(client);
    assert!(!opens(&first) && resume_pin(&first).is_none(), "signed out");
}

/// The tracks of the page go with the row, before it is opened and each time that it is.
#[test]
fn a_film_of_play_next_has_the_tracks_that_were_chosen_on_its_page() {
    let _player = only_player();
    let (host, dir) = (Host::start(), tempfile::tempdir().unwrap());
    let mut client = host.client(&dir, false);
    let plain = queue_row(&mut client, None);
    let chosen = queue_row(&mut client, Some(json!({"audio":2,"subtitle":-1})));
    let has = |stream: &str, name: &str| {
        let options = load_options(stream, None);
        let mut found = options.into_iter().filter(|(option, _)| *option == name);
        found.next().map(|(_, value)| value)
    };
    for time in ["the first time", "once more"] {
        assert_eq!(has(&chosen, "aid").as_deref(), Some("2"), "{time}");
        assert_eq!(has(&chosen, "sid").as_deref(), Some("no"), "{time}");
        assert_eq!((has(&plain, "aid"), has(&plain, "sid")), (None, None));
        assert!(DirectStream::open(&chosen).is_some(), "{time}");
    }
    // Nothing of that is written down.
    let written = format!("{:?}", resume_pin(&chosen).unwrap());
    assert_eq!(written, format!("{:?}", resume_pin(&plain).unwrap()));
}

/// A private session has no profile to keep a queue for. Its rows end with it, and those of before do
/// not go into it.
#[test]
fn a_film_of_play_next_in_a_private_session_is_written_nowhere() {
    let _player = only_player();
    let (host, dir) = (Host::start(), tempfile::tempdir().unwrap());
    let mut client = host.client(&dir, false);
    let opens = |stream: &str| DirectStream::open(stream).is_some();
    let public = queue_row(&mut client, None);
    policy(&mut client, &dir, true);
    assert!(!opens(&public) && direct_play_title(&public).is_none());
    let private = queue_row(&mut client, None);
    assert!(opens(&private));
    assert!(resume_pin(&private).is_none(), "nothing to write down");
    policy(&mut client, &dir, false);
    assert!(!opens(&private) && direct_play_title(&private).is_none());
    assert!(resume_pin(&private).is_none());
}

/// The viewer changes what the library shows. A film that is still there keeps its row, and one that
/// is hidden now says nothing about what it was.
#[test]
fn a_film_of_play_next_goes_through_a_new_policy_only_when_it_is_allowed() {
    let _player = only_player();
    let (host, dir) = (Host::start(), tempfile::tempdir().unwrap());
    let mut client = host.client(&dir, false);
    let row = queue_row(&mut client, None);
    policy(&mut client, &dir, false);
    assert_eq!(direct_play_title(&row).as_deref(), Some("A Night at Sea"));
    assert!(resume_pin(&row).is_some());
    assert!(DirectStream::open(&row).is_some());

    host.hidden.store(true, Ordering::SeqCst);
    policy(&mut client, &dir, false);
    assert!(is_unavailable_playlist_stream(&row), "its row stays");
    assert_eq!(direct_play_title(&row), None);
    assert_eq!(unavailable_title(&row), None);
    assert_eq!(unavailable_reason(&row), "Jellyfin item unavailable");
    assert!(DirectStream::open(&row).is_none());
    assert!(
        resume_pin(&row).is_some(),
        "the next start looks at it again"
    );
    // It is allowed again, and nobody has to press Retry.
    host.hidden.store(false, Ordering::SeqCst);
    policy(&mut client, &dir, false);
    assert!(!is_unavailable_playlist_stream(&row));
    assert_eq!(direct_play_title(&row).as_deref(), Some("A Night at Sea"));
    assert!(DirectStream::open(&row).is_some());
}

/// The sound and the subtitle can be files beside the film. The engine is told their names before the
/// row opens, and these have to be the ones that open with it.
#[test]
fn a_film_of_play_next_opens_with_the_files_that_were_chosen_on_its_page() {
    let _player = only_player();
    let (host, dir) = (Host::start(), tempfile::tempdir().unwrap());
    let mut client = host.client(&dir, false);
    let row = queue_row(&mut client, Some(json!({"audio":5,"subtitle":4})));
    for time in ["the first time", "once more"] {
        let options = load_options(&row, None);
        let sound = option(&options, "audio-file").unwrap();
        let text = option(&options, "sub-file").unwrap();
        assert!(audio_choices(&row).is_empty(), "only with its film");
        let open = DirectStream::open(&row).unwrap();
        // The engine asks for it by this name.
        assert_eq!(audio_choices(&row)[0].uri, sound, "{time}");
        let chosen = &subtitles(&row, None).unwrap()["chosen"]["file"];
        assert_eq!(chosen["path"], text, "{time}");
        assert!(std::fs::exists(&text).unwrap(), "{time}");
        drop(open);
    }
    let text = option(&load_options(&row, None), "sub-file").unwrap();
    release_added_row(&row);
    assert!(DirectStream::open(&row).is_none() && resume_pin(&row).is_none());
    assert!(!std::fs::exists(&text).unwrap(), "it goes with the row");
}

/// The film is being opened while a new policy hides it. The answer from before changes nothing.
#[test]
fn an_open_that_began_before_a_new_policy_does_not_bring_the_film_back() {
    let _player = only_player();
    let (host, dir) = (Host::start(), tempfile::tempdir().unwrap());
    let mut client = host.client(&dir, false);
    let row = queue_row(&mut client, None);
    host.slow.store(true, Ordering::SeqCst);
    host.asked();
    let opening = {
        let row = row.clone();
        thread::spawn(move || DirectStream::open(&row).is_some())
    };
    while !host
        .log
        .lock()
        .unwrap()
        .iter()
        .any(|it| it.contains("/PlaybackInfo"))
    {
        thread::sleep(Duration::from_millis(1));
    }
    host.hidden.store(true, Ordering::SeqCst);
    policy(&mut client, &dir, false);
    assert!(is_unavailable_playlist_stream(&row));
    host.slow.store(false, Ordering::SeqCst);
    assert!(!opening.join().unwrap());
    assert!(is_unavailable_playlist_stream(&row));
    assert_eq!(
        (direct_play_title(&row), unavailable_title(&row)),
        (None, None)
    );
}

/// The rows of the last start get their addresses while another queue is open.
#[test]
fn rows_of_the_last_start_do_not_end_the_queue_that_is_open() {
    let _player = only_player();
    let (host, dir) = (Host::start(), tempfile::tempdir().unwrap());
    let mut client = host.client(&dir, false);
    let (profile, item, edition) = resume_pin(&queue_row(&mut client, None)).unwrap();
    let film = crate::queue_resume::JellyfinRef {
        profile,
        item,
        edition,
    };
    let mut rows = || {
        client
            .authorize_resume_pins(std::slice::from_ref(&film))
            .unwrap()
    };
    let [open, back] = [rows(), rows()];
    assert!(resume_pin(&open[0]).is_some() && resume_pin(&back[0]).is_some());
    // One of them is Play Next again, and a new policy finds it.
    assert!(add_row(&back[0]));
    policy(&mut client, &dir, false);
    assert!(resume_pin(&open[0]).is_none());
    assert!(DirectStream::open(&back[0]).is_some());
}

/// The server lets the account in only at some hours, and a new policy comes outside of them. The film
/// says nothing meanwhile. When the account is let in again its row is as it was (#1667, #1827).
#[test]
fn a_film_of_play_next_waits_while_the_account_is_not_let_in() {
    let _player = only_player();
    let (host, dir) = (Host::start(), tempfile::tempdir().unwrap());
    let mut client = host.client(&dir, false);
    let row = queue_row(&mut client, None);
    host.closed.store(true, Ordering::SeqCst);
    let ask = json!({"action":"visibility","show_adult":true,"private_libraries":[],
        "viewing":{"directory":dir.path()},"private_session":false});
    let reply = request(&mut client, ask);
    assert!(!reply["error"].is_null(), "{reply}");
    assert!(direct_play_title(&row).is_none() && DirectStream::open(&row).is_none());
    // It says who it is only to the next start, which asks again.
    assert!(resume_pin(&row).is_some() && added_row_lives(&row));
    host.closed.store(false, Ordering::SeqCst);
    policy(&mut client, &dir, false);
    assert_eq!(direct_play_title(&row).as_deref(), Some("A Night at Sea"));
    assert!(resume_pin(&row).is_some() && DirectStream::open(&row).is_some());
}

#[test]
fn private_jellyfin_video_returns_only_after_displacement() {
    use crate::playlist::{Playlist, PlaylistItem};
    use crate::queue_handoff::{FrontQueue, ShellQueueResume};
    let _player = only_player();
    let (host, dir) = (Host::start(), tempfile::tempdir().unwrap());
    let mut client = host.client(&dir, false);
    let stream = queue_row(&mut client, None);
    let row = PlaylistItem::Url(stream.clone());
    let list = Playlist::from_items(vec![row.clone()], Some(&row), false);
    for action in ["toggle", "close", "replace", "clear", "crash"] {
        let mut side = ShellQueueResume::default();
        side.launch(Some(dir.path()), true, false, true);
        let front = FrontQueue {
            playlist: Some(&list),
            source: Some(&row),
            position: Some(37.0),
            lane: crate::media_lanes::MediaLane::Video,
            private_session: false,
            resume_enabled: true,
        };
        assert!(side.hold_local(&front));
        side.set_private(true);
        let path = dir.path().join("queue-resume-jellyfin.json");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !path.exists() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let disk = std::fs::read_to_string(&path).unwrap();
        assert!(!disk.contains("://") && !disk.contains("token"));
        match action {
            "toggle" => (),
            "close" => side.leaves(),
            "clear" => {
                side.replaces();
                side.discard_held();
            }
            _ => side.replaces(),
        }
        assert!(!side.hold_local(&FrontQueue {
            position: Some(99.0),
            ..front
        }));
        let queue = if action == "crash" {
            drop(side);
            crate::queue_resume::waiting(dir.path(), crate::queue_resume::Slot::Jellyfin)
                .unwrap()
                .unwrap()
                .read()
                .unwrap()
        } else {
            side.set_private(false);
            let queue = side.take_public_jellyfin();
            assert!(!path.exists());
            queue
        };
        if matches!(action, "toggle" | "clear") {
            assert!(queue.is_none());
            continue;
        }
        let queue = queue.unwrap();
        assert_eq!(queue.position, 37.0);
        assert!(queue.current_is_jellyfin());
        let fresh = client
            .authorize_resume_pins(&queue.jellyfin_refs())
            .unwrap();
        assert_ne!(fresh[0], stream);
    }
}

#[test]
fn private_1899_play_does_not_use_the_public_policy_for_lookup_or_reporting() {
    let _player = only_player();
    let host = Host::start();
    let dir = tempfile::tempdir().unwrap();
    let mut client = host.client(&dir, false);
    assert_eq!(
        request(&mut client, json!({"action":"consent","enabled":true}))["sync"],
        true
    );
    host.asked();
    let reply = request(
        &mut client,
        json!({"action":"play","id":ID,"lookup":true,"private":true}),
    );
    let stream = reply["stream"]
        .as_str()
        .unwrap_or_else(|| panic!("{reply}"));
    let asked = host.asked();
    assert!(
        asked
            .iter()
            .any(|path| path.contains("enableUserData=false")),
        "{asked:?}"
    );
    assert!(
        !asked
            .iter()
            .any(|path| path.contains("/UserData") || path.contains("enableUserData=true"))
    );
    assert_eq!(reply["canResume"], false);
    assert!(resume_pin(stream).is_none());
    assert!(DirectStream::open(stream).is_some());
    // A private choice does not change the policy for a subsequent public one.
    assert!(resume_pin(&play(&mut client, None)).is_some());
}
/// An Up Next row got a new address but the server was away when its page
/// selection was transferred. Retry after recovery needs both load options.
#[test]
fn up_next_retry_restores_page_tracks_after_jellyfin_recovers() {
    let _player = only_player();
    let (host, dir) = (Host::start(), tempfile::tempdir().unwrap());
    let mut client = host.client(&dir, false);
    let original = queue_row(&mut client, Some(json!({"audio":5,"subtitle":4})));
    let tracks = row_tracks(&original).unwrap();
    for failed_open in [false, true] {
        let row = queue_row(&mut client, None);
        host.fail_playback_info_once.store(true, Ordering::SeqCst);
        assert!(!choose_row_tracks(&row, &tracks));
        assert_eq!(names_tracks(&row), (false, false));
        assert!(cached_load_options(&row, None).is_empty());

        if failed_open {
            host.away.store(true, Ordering::SeqCst);
            assert!(DirectStream::open(&row).is_none());
            assert!(server_unavailable(&row).is_some());
            host.away.store(false, Ordering::SeqCst);
        }

        let options = load_options(&row, None);
        assert_eq!(names_tracks(&row), (true, true));
        assert_eq!(option(&options, "aid").as_deref(), Some("3"));
        assert_eq!(option(&options, "sid").as_deref(), Some("2"));
        let sound = option(&options, "audio-file").expect("selected audio file");
        let text = option(&options, "sub-file").expect("selected subtitle file");
        let _stream = DirectStream::open(&row).expect("Jellyfin is back");
        assert_eq!(audio_choices(&row)[0].uri, sound);
        assert_eq!(
            subtitles(&row, None).unwrap()["chosen"]["file"]["path"],
            text
        );
        assert!(std::fs::exists(text).unwrap());
    }
}
