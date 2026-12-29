//! Offscreen session proof for #1309. The only origin is a loopback fixture.
mod common;
use common::{engine_lock, headless_config, wait_for, write_tone};
use okp_core::jellyfin::{Jellyfin, direct_play_title, is_unavailable_playlist_stream};
use okp_session::{
    Session,
    protocol::{
        Command, DispatchResult, MediaSource, PlaylistAction, PlaylistState, Query, QueryResult,
        SeekMode, SeekPrecision, Status,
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
    time::Duration,
};
const ITEM: &str = "00000000000000000000000000000003";
const TONE_SECONDS: u32 = 60;

fn playlist(session: &Session) -> PlaylistState {
    let QueryResult::Playlist { playlist } = session.query(&Query::Playlist {}) else {
        panic!("missing playlist")
    };
    playlist
}

#[test]
fn saved_wav_missing_jellyfin_wav_and_retry() {
    let _lock = engine_lock();
    let root = unique_temp_dir("okp-session-1309");
    let first_path = root.path().join("first.wav");
    let last_path = root.path().join("second.wav");
    write_tone(&first_path, TONE_SECONDS);
    write_tone(&last_path, TONE_SECONDS);
    let first = MediaSource::local(&first_path);
    let last = MediaSource::local(&last_path);
    let bytes = std::fs::read(first_path).unwrap();
    let socket = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    socket.set_nonblocking(true).unwrap();
    let url = format!("http://{}", socket.local_addr().unwrap());
    let restored = Arc::new(AtomicBool::new(false));
    let available = Arc::clone(&restored);
    let worker = std::thread::spawn(move || {
        let source = json!({"Id":"original-cut","Protocol":"File","SupportsDirectPlay":true,"Container":"wav",
            "MediaStreams":[{"Type":"Audio","Codec":"pcm_s16le","Index":0}]});
        for step in 0..6 {
            let mut pair = None;
            assert!(
                wait_for(|| {
                    pair = socket.accept().ok();
                    pair.is_some()
                }),
                "missing request {step}"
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
            if step > 0 {
                assert!(headers.contains("token=\"demo-token\""));
            }
            let (status, extra, body) = match step {
                0 => (
                    200,
                    String::new(),
                    json!({"User":{"Id":"00000000000000000000000000000004","Name":"Viewer"},
                    "ServerId":"00000000000000000000000000000005","AccessToken":"demo-token"})
                    .to_string()
                    .into_bytes(),
                ),
                1 => {
                    assert!(request.starts_with("GET /Items?") && request.contains(ITEM));
                    (
                        200,
                        String::new(),
                        json!({"Items":[]}).to_string().into_bytes(),
                    )
                }
                2 => {
                    assert!(
                        available.load(Ordering::Acquire),
                        "automatic advance attempted to open the missing row"
                    );
                    assert!(request.starts_with("GET /Items?") && request.contains(ITEM));
                    let item = json!({
                        "Id": ITEM, "Type": "Audio", "Name": "Returned track",
                        "MediaSources": [source]
                    });
                    (
                        200,
                        String::new(),
                        json!({"Items": [item]}).to_string().into_bytes(),
                    )
                }
                3 => {
                    assert!(request.contains(&format!("/Items/{ITEM}/PlaybackInfo")));
                    (
                        200,
                        String::new(),
                        json!({"MediaSources":[source]}).to_string().into_bytes(),
                    )
                }
                _ => {
                    assert!(request.starts_with(&format!("GET /Audio/{ITEM}/stream?")));
                    assert!(request.contains("mediaSourceId=original-cut"));
                    let end = if step == 4 { 0 } else { bytes.len() - 1 };
                    assert!(headers.contains(&format!("range: bytes=0-{end}\n")));
                    (
                        206,
                        format!(
                            "Content-Range: bytes 0-{end}/{}\r\nContent-Type: audio/wav\r\n",
                            bytes.len()
                        ),
                        bytes[..=end].to_vec(),
                    )
                }
            };
            write!(
                client,
                "HTTP/1.1 {status} Test\r\nConnection: close\r\nContent-Length: {}\r\n{extra}\r\n",
                body.len()
            )
            .unwrap();
            client.write_all(&body).unwrap();
        }
    });
    let mut library = Jellyfin::default();
    let mut request = |payload: Value| library.request(payload.to_string().as_bytes());
    assert_eq!(
        request(json!({"action":"login","server":url,"username":"Viewer","password":"demo"}))["user"],
        "Viewer"
    );
    let profile = request(
        json!({"action":"visibility","show_adult":true,"private_libraries":[],
        "viewing":{"directory":root.path()},"private_session":false}),
    )["playlistProfile"]
        .clone();
    let prepared = request(
        json!({"action":"prepareplaylist","sources":[{"kind":"jellyfin","profile":profile,
        "item":ITEM,"edition":"original-cut"}]}),
    );
    let ticket = prepared["playlistStreams"][0]
        .as_str()
        .expect("expected a placeholder");
    assert!(is_unavailable_playlist_stream(ticket));
    let session = Session::new(&headless_config(root.path())).expect("libmpv starts");
    let sources = vec![first.clone(), MediaSource::url(ticket), last.clone()];
    let result = session.dispatch(&Command::Playlist {
        action: PlaylistAction::OpenSaved {
            sources: sources.clone(),
            index: 0,
            youtube_titles: vec![],
        },
    });
    assert!(
        matches!(result, DispatchResult::Accepted { .. }),
        "{result:?}"
    );
    assert_eq!(
        request(json!({"action":"activateplaylist","batch":prepared["playlistBatch"]})),
        json!({})
    );
    assert!(
        wait_for(|| {
            let s = session.snapshot();
            s.source.as_ref() == Some(&first)
                && s.duration
                    .is_some_and(|d| (d - f64::from(TONE_SECONDS)).abs() < 0.1)
                && s.status == Status::Paused
        }),
        "first WAV did not load: {:?}",
        session.snapshot()
    );
    let initial = playlist(&session);
    assert_eq!(initial.items[1].title, "Jellyfin item unavailable");
    assert_eq!(initial.current_index, Some(0));
    assert!(matches!(
        session.dispatch(&Command::SetPaused { paused: false }),
        DispatchResult::Accepted { .. }
    ));
    assert!(
        wait_for(|| {
            let s = session.snapshot();
            s.source.as_ref() == Some(&first)
                && s.status == Status::Playing
                && s.time_pos.is_some_and(|t| t > 0.02)
        }),
        "first WAV never advanced: {:?}",
        session.snapshot()
    );
    println!("PASS 1 / first.wav decoded, clock advancing, unavailable Jellyfin row retained");
    // Prove automatic advance at EOF without playing the entire fixture.
    assert!(matches!(
        session.dispatch(&Command::Seek {
            seconds: f64::from(TONE_SECONDS) - 1.0,
            mode: SeekMode::Absolute,
            precision: SeekPrecision::Exact,
        }),
        DispatchResult::Accepted { .. }
    ));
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
    let advanced = playlist(&session);
    assert_eq!(advanced.current_index, Some(2));
    assert_eq!(
        advanced
            .items
            .iter()
            .map(|item| item.source.clone())
            .collect::<Vec<_>>(),
        sources
    );
    assert!(is_unavailable_playlist_stream(ticket));
    println!("PASS 2 / natural EOF advanced 0 -> 2, second.wav playing, original queue intact");
    restored.store(true, Ordering::Release);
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
                && s.duration
                    .is_some_and(|d| (d - f64::from(TONE_SECONDS)).abs() < 0.1)
                && s.time_pos.is_some_and(|t| t > 0.02)
        }),
        "retry did not play: {:?}",
        session.snapshot()
    );
    worker.join().unwrap();
    assert!(!is_unavailable_playlist_stream(ticket));
    assert_eq!(direct_play_title(ticket).as_deref(), Some("Returned track"));
    let resumed = playlist(&session);
    assert_eq!(resumed.current_index, Some(1));
    assert_eq!(resumed.items[1].title, "Returned track");
    assert_eq!(session.snapshot().title.as_deref(), Some("Returned track"));
    println!(
        "PASS 3 / explicit retry at index 1 rechecked access, exact edition, probe and audio range, restored title and advancing clock"
    );
}
