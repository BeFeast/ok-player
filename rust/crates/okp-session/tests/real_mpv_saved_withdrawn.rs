//! Offscreen session proof for #1309: the server withdraws a saved edition
//! after Play, while a local track is playing. The only origin is a loopback
//! fixture.
mod common;
use common::{engine_lock, headless_config, wait_for, write_tone, write_two_audio_fixture};
use okp_core::jellyfin::{Jellyfin, direct_play_title, is_unavailable_playlist_stream};
use okp_session::{
    Session,
    protocol::{
        Command, DispatchResult, EndReason, ErrorKind, Event, MediaSource, PlaylistAction,
        PlaylistState, Query, QueryResult, Status,
    },
};
use okp_test_fixtures::unique_temp_dir;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::Duration,
};
const ITEM: &str = "00000000000000000000000000000003";

/// One reply per request, in order: `(request line, lowercase headers)`.
type Step = Box<dyn FnOnce(&str, &str) -> (u16, String, Vec<u8>) + Send>;

fn serve(steps: Vec<Step>) -> (String, JoinHandle<()>) {
    let socket = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    socket.set_nonblocking(true).unwrap();
    let url = format!("http://{}", socket.local_addr().unwrap());
    let worker = std::thread::spawn(move || {
        for (index, step) in steps.into_iter().enumerate() {
            let mut pair = None;
            assert!(
                wait_for(|| {
                    pair = socket.accept().ok();
                    pair.is_some()
                }),
                "missing request {index}"
            );
            let (mut client, _) = pair.unwrap();
            client.set_nonblocking(false).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut input = BufReader::new(&client);
            let mut request = String::new();
            input.read_line(&mut request).unwrap();
            let mut size = 0;
            let mut headers = String::new();
            for line in input.by_ref().lines() {
                let line = line.unwrap().to_lowercase();
                if line.is_empty() {
                    break;
                }
                if let Some(n) = line.strip_prefix("content-length:") {
                    size = n.trim().parse().unwrap();
                }
                headers.push_str(&line);
                headers.push('\n');
            }
            input.read_exact(&mut vec![0; size]).unwrap();
            if index > 0 {
                assert!(headers.contains("token=\"demo-token\""));
            }
            let (status, extra, body) = step(&request, &headers);
            write!(
                client,
                "HTTP/1.1 {status} Test\r\nConnection: close\r\nContent-Length: {}\r\n{extra}\r\n",
                body.len()
            )
            .unwrap();
            client.write_all(&body).unwrap();
        }
    });
    (url, worker)
}

fn source(edition: &str) -> Value {
    json!({"Id":edition,"Protocol":"File","SupportsDirectPlay":true,"Container":"wav",
        "MediaStreams":[{"Type":"Audio","Codec":"pcm_s16le","Index":0}]})
}

fn ok(body: Value) -> (u16, String, Vec<u8>) {
    (200, String::new(), body.to_string().into_bytes())
}

fn login() -> Step {
    Box::new(|_, _| {
        ok(
            json!({"User":{"Id":"00000000000000000000000000000004","Name":"Viewer"},
            "ServerId":"00000000000000000000000000000005","AccessToken":"demo-token"}),
        )
    })
}

/// The item with only the edition that was saved.
fn lookup() -> Step {
    Box::new(|request, _| {
        assert!(request.starts_with("GET /Items?") && request.contains(ITEM));
        ok(json!({"Items":[{
            "Id": ITEM, "Type": "Audio", "Name": "Saved track",
            "MediaSources": [source("original-cut")]
        }]}))
    })
}

/// What the account may open: every library, so no title is asked for by itself.
fn account() -> Step {
    Box::new(|request, _| {
        assert!(request.starts_with("GET /Users/Me "), "{request}");
        ok(json!({"Id":"00000000000000000000000000000004","Policy":{"EnableAllFolders":true}}))
    })
}

/// PlaybackInfo naming one edition.
fn info(edition: &'static str) -> Step {
    Box::new(move |request, _| {
        assert!(request.contains(&format!("/Items/{ITEM}/PlaybackInfo")));
        ok(json!({"MediaSources":[source(edition)]}))
    })
}

fn playlist(session: &Session) -> PlaylistState {
    let QueryResult::Playlist { playlist } = session.query(&Query::Playlist {}) else {
        panic!("missing playlist")
    };
    playlist
}

fn load_failures(session: &Session) -> Vec<String> {
    session
        .drain_events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Error {
                kind: ErrorKind::LoadFailed,
                message,
                ..
            } => Some(message),
            _ => None,
        })
        .collect()
}

/// Sign in, then prepare one Ready pin while its saved edition still exists.
fn prepare(url: &str, root: &std::path::Path) -> (Jellyfin, Value) {
    let mut library = Jellyfin::default();
    let mut request = |payload: Value| library.request(payload.to_string().as_bytes());
    assert_eq!(
        request(json!({"action":"login","server":url,"username":"Viewer","password":"demo"}))["user"],
        "Viewer"
    );
    let profile = request(
        json!({"action":"visibility","show_adult":true,"private_libraries":[],
        "viewing":{"directory":root},"private_session":false}),
    )["playlistProfile"]
        .clone();
    let prepared = request(
        json!({"action":"prepareplaylist","sources":[{"kind":"jellyfin","profile":profile,
        "item":ITEM,"edition":"original-cut"}]}),
    );
    let ticket = prepared["playlistStreams"][0]
        .as_str()
        .expect("expected a ticket");
    assert!(!is_unavailable_playlist_stream(ticket));
    (library, prepared)
}

fn open_saved(
    session: &Session,
    library: &mut Jellyfin,
    prepared: &Value,
    sources: &[MediaSource],
) {
    let result = session.dispatch(&Command::Playlist {
        action: PlaylistAction::OpenSaved {
            sources: sources.to_vec(),
            index: 0,
            youtube_titles: vec![],
        },
    });
    assert!(
        matches!(result, DispatchResult::Accepted { .. }),
        "{result:?}"
    );
    let activate = json!({"action":"activateplaylist","batch":prepared["playlistBatch"]});
    assert_eq!(library.request(activate.to_string().as_bytes()), json!({}));
    assert!(
        wait_for(|| {
            let s = session.snapshot();
            s.source.as_ref() == Some(&sources[0])
                && s.duration.is_some_and(|d| (d - 2.0).abs() < 0.1)
                && s.status == Status::Paused
        }),
        "first WAV did not load: {:?}",
        session.snapshot()
    );
    assert!(matches!(
        session.dispatch(&Command::SetPaused { paused: false }),
        DispatchResult::Accepted { .. }
    ));
}

#[test]
fn saved_edition_withdrawn_after_play_is_skipped_and_retried() {
    let _lock = engine_lock();
    let root = unique_temp_dir("okp-session-1309-withdrawn");
    let first_path = root.path().join("first.wav");
    let last_path = root.path().join("second.wav");
    let retry_path = root.path().join("retry.wav");
    // The first row reaches EOF on its own. The other two stay available for observation.
    write_tone(&first_path, 2);
    write_tone(&last_path, 60);
    write_tone(&retry_path, 60);
    let first = MediaSource::local(&first_path);
    let last = MediaSource::local(&last_path);
    let bytes = std::fs::read(retry_path).unwrap();
    let retried = Arc::new(AtomicBool::new(false));
    let explicit = Arc::clone(&retried);
    let recheck = Arc::clone(&retried);
    let stream = |range_end: Option<usize>| -> Step {
        let bytes = bytes.clone();
        Box::new(move |request, headers| {
            assert!(request.starts_with(&format!("GET /Audio/{ITEM}/stream?")));
            assert!(request.contains("mediaSourceId=original-cut"));
            let end = range_end.unwrap_or(bytes.len() - 1);
            assert!(headers.contains(&format!("range: bytes=0-{end}\n")));
            (
                206,
                format!(
                    "Content-Range: bytes 0-{end}/{}\r\nContent-Type: audio/wav\r\n",
                    bytes.len()
                ),
                bytes[..=end].to_vec(),
            )
        })
    };
    let (url, worker) = serve(vec![
        login(),
        lookup(),
        account(),
        // Automatic advance reaches the row after only its edition was replaced.
        Box::new(move |request, headers| {
            assert!(
                !explicit.load(Ordering::Acquire),
                "the withdrawn row was reopened before Retry"
            );
            info("remastered")(request, headers)
        }),
        // Retry rechecks membership and the exact original edition.
        Box::new(move |request, headers| {
            assert!(recheck.load(Ordering::Acquire), "recheck without Retry");
            lookup()(request, headers)
        }),
        info("original-cut"),
        stream(Some(0)),
        stream(None),
    ]);
    let (mut library, prepared) = prepare(&url, root.path());
    let ticket = prepared["playlistStreams"][0].as_str().unwrap().to_owned();
    let session = Session::new(&headless_config(root.path())).expect("libmpv starts");
    let sources = vec![first.clone(), MediaSource::url(&ticket), last.clone()];
    open_saved(&session, &mut library, &prepared, &sources);
    assert!(
        wait_for(|| {
            let s = session.snapshot();
            s.source.as_ref() == Some(&last)
                && s.status == Status::Playing
                && s.time_pos.is_some_and(|t| t > 0.02)
        }),
        "second WAV never played: {:?}",
        session.snapshot()
    );
    assert_eq!(load_failures(&session), Vec::<String>::new());
    assert!(is_unavailable_playlist_stream(&ticket));
    let advanced = playlist(&session);
    assert_eq!(advanced.current_index, Some(2));
    assert_eq!(advanced.items[1].title, "Saved track"); // only this file of it is gone (#1793)
    assert_eq!(
        advanced
            .items
            .iter()
            .map(|item| item.source.clone())
            .collect::<Vec<_>>(),
        sources
    );
    println!("PASS 1 / withdrawn edition skipped 0 -> 2, row kept as unavailable, no load error");
    retried.store(true, Ordering::Release);
    let result = session.dispatch(&Command::Playlist {
        action: PlaylistAction::Jump { index: 1 },
    });
    assert!(
        matches!(result, DispatchResult::Accepted { .. }),
        "{result:?}"
    );
    assert!(
        wait_for(|| {
            let s = session.snapshot();
            s.source.as_ref() == Some(&sources[1])
                && s.status == Status::Playing
                && s.time_pos.is_some_and(|t| t > 0.02)
        }),
        "retry did not play: {:?}",
        session.snapshot()
    );
    worker.join().unwrap();
    assert!(!is_unavailable_playlist_stream(&ticket));
    assert_eq!(direct_play_title(&ticket).as_deref(), Some("Saved track"));
    assert_eq!(playlist(&session).items[1].title, "Saved track");
    println!("PASS 2 / Retry rechecked access and played only the original edition");
}

#[test]
fn saved_queue_ends_cleanly_when_nothing_after_the_local_track_can_play() {
    let _lock = engine_lock();
    let root = unique_temp_dir("okp-session-1309-end");
    write_two_audio_fixture(root.path());
    let first = MediaSource::local(&root.path().join("first.wav"));
    let (url, worker) = serve(vec![login(), lookup(), account(), info("remastered")]);
    let (mut library, prepared) = prepare(&url, root.path());
    let ticket = prepared["playlistStreams"][0].as_str().unwrap().to_owned();
    let session = Session::new(&headless_config(root.path())).expect("libmpv starts");
    let sources = vec![first.clone(), MediaSource::url(&ticket)];
    open_saved(&session, &mut library, &prepared, &sources);
    assert!(
        wait_for(|| {
            let s = session.snapshot();
            s.status == Status::Ended && s.source.as_ref() == Some(&sources[1])
        }),
        "queue did not end: {:?}",
        session.snapshot()
    );
    worker.join().unwrap();
    let end = session.snapshot();
    assert_eq!(end.end_reason, Some(EndReason::Eof), "{end:?}");
    assert_eq!(load_failures(&session), Vec::<String>::new());
    assert!(is_unavailable_playlist_stream(&ticket));
    let state = playlist(&session);
    assert_eq!(state.items[1].title, "Saved track"); // only this file of it is gone (#1793)
    assert_eq!(
        state
            .items
            .iter()
            .map(|item| item.source.clone())
            .collect::<Vec<_>>(),
        sources
    );
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(session.snapshot().status, Status::Ended);
    println!("PASS / nothing playable after the local track: ended at EOF without a load error");
}
