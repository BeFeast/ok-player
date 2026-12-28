//! Offscreen relaunch proof for #1476: quit on a Jellyfin row, launch again
//! with a sign-in that arrives after the queue was asked for, and play on with
//! a real libmpv. The only server is a loopback fixture.
mod common;
use common::{WAIT_LIMIT, engine_lock, headless_config, wait_for, write_tone};
use okp_core::jellyfin::{Jellyfin, is_direct_play};
use okp_session::{
    JellyfinAuthorizer, Session,
    protocol::{
        Command, DispatchResult, MediaSource, PlaylistAction, PlaylistState, Query, QueryResult,
        SeekMode, SeekPrecision, SessionSnapshot, Status,
    },
};
use okp_test_fixtures::unique_temp_dir;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
const ITEM: &str = "00000000000000000000000000000003";

fn answer(client: &TcpStream, media: &[u8], kind: &str) -> Option<()> {
    let route = if kind == "Audio" { "Audio" } else { "Videos" };
    let mut input = BufReader::new(client);
    let mut request = String::new();
    input.read_line(&mut request).ok()?;
    let (mut size, mut range) = (0, None);
    for line in input.by_ref().lines() {
        let line = line.ok()?.to_lowercase();
        if line.is_empty() {
            break;
        }
        if let Some(length) = line.strip_prefix("content-length:") {
            size = length.trim().parse().ok()?;
        }
        if let Some(bytes) = line.strip_prefix("range: bytes=") {
            let (first, last) = bytes.split_once('-')?;
            let first = first.parse::<usize>().ok()?;
            range = Some((first, last.parse().unwrap_or(media.len() - 1)));
        }
    }
    input.read_exact(&mut vec![0; size]).ok()?;
    let edition = json!({"Id": "original-cut", "Protocol": "File", "SupportsDirectPlay": true,
        "Container": "wav", "MediaStreams": [{"Type": "Audio", "Codec": "pcm_s16le", "Index": 0}]});
    let (status, extra, body) = if request.contains("/PlaybackInfo") {
        let body = json!({"MediaSources": [edition]});
        (200, String::new(), body.to_string().into_bytes())
    } else if request.starts_with(&format!("GET /{route}/{ITEM}/stream?")) {
        let (first, last) = range?;
        let last = last.min(media.len() - 1);
        let extra = format!(
            "Content-Range: bytes {first}-{last}/{}\r\nContent-Type: audio/wav\r\n",
            media.len()
        );
        (206, extra, media[first..=last].to_vec())
    } else if request.starts_with("GET /Items?") {
        let body = json!({"Items": [{"Id": ITEM, "Type": kind, "Name": "Saved track",
            "MediaSources": [edition]}]});
        (200, String::new(), body.to_string().into_bytes())
    } else if request.contains("/AuthenticateByName") {
        let body = json!({"User": {"Id": "00000000000000000000000000000004", "Name": "Viewer"},
            "ServerId": "00000000000000000000000000000005", "AccessToken": "demo-token"});
        (200, String::new(), body.to_string().into_bytes())
    } else {
        (404, String::new(), Vec::new())
    };
    let mut output = client;
    write!(
        output,
        "HTTP/1.1 {status} Test\r\nConnection: close\r\nContent-Length: {}\r\n{extra}\r\n",
        body.len()
    )
    .ok()?;
    output.write_all(&body).ok()
}

/// Serves `media` until the test process ends.
fn serve(media: Vec<u8>, kind: &'static str) -> String {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let media = Arc::new(media);
    std::thread::spawn(move || {
        for client in listener.incoming().map_while(Result::ok) {
            let media = Arc::clone(&media);
            std::thread::spawn(move || answer(&client, &media, kind));
        }
    });
    address
}

/// A client signed in to `server`; also its playlist profile.
fn sign_in(server: &str, viewing: &Path) -> (Jellyfin, Value) {
    let mut client = Jellyfin::default();
    let mut request = |payload: Value| client.request(payload.to_string().as_bytes());
    let login =
        json!({"action": "login", "server": server, "username": "Viewer", "password": "demo"});
    assert_eq!(request(login)["user"], "Viewer");
    let profile = request(json!({"action": "visibility", "show_adult": true,
        "private_libraries": [], "viewing": {"directory": viewing}}))["playlistProfile"]
        .clone();
    (client, profile)
}

fn playlist(session: &Session) -> PlaylistState {
    let QueryResult::Playlist { playlist } = session.query(&Query::Playlist {}) else {
        panic!("missing playlist")
    };
    playlist
}

/// The film and the edition by which a shell keeps its subtitles.
/// None for a song.
fn names(location: &str) -> Option<[Value; 2]> {
    let listed = okp_core::jellyfin::subtitles(location, None)?;
    Some([listed["item"].clone(), listed["edition"].clone()])
}

fn paused_at(snapshot: &SessionSnapshot, seconds: f64) -> bool {
    snapshot.status == Status::Paused
        && snapshot
            .time_pos
            .is_some_and(|time| (time - seconds).abs() < 0.1)
}

#[test]
fn a_jellyfin_row_resumes_paused_where_it_was_once_the_late_sign_in_arrives() {
    comes_back("Audio");
}

#[test]
fn a_film_that_comes_back_has_the_names_its_subtitles_are_kept_by() {
    comes_back("Movie");
}

fn comes_back(kind: &'static str) {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-jellyfin-relaunch");
    let mut config = headless_config(root.path());
    let remote = root.path().join("remote.wav");
    let after = root.path().join("after.wav");
    write_tone(&remote, 120);
    write_tone(&after, 10);
    let server = serve(std::fs::read(&remote).unwrap(), kind);

    let (mut client, profile) = sign_in(&server, root.path());
    let batch = client.request(
        json!({"action": "prepareplaylist", "sources": [
            {"kind": "jellyfin", "profile": profile, "item": ITEM, "edition": "original-cut"}]})
        .to_string()
        .as_bytes(),
    );
    client.request(
        json!({"action": "activateplaylist", "batch": batch["playlistBatch"]})
            .to_string()
            .as_bytes(),
    );
    let before = MediaSource::url(batch["playlistStreams"][0].as_str().unwrap());
    let first;
    {
        let session = Session::new(&config).expect("libmpv starts");
        // This checks what a quit saves, not how fast the disk syncs it.
        session.set_quit_save_timeout(WAIT_LIMIT);
        let opened = session.dispatch(&Command::Playlist {
            action: PlaylistAction::OpenSaved {
                sources: vec![before.clone(), MediaSource::local(&after)],
                index: 0,
                youtube_titles: Vec::new(),
            },
        });
        assert!(
            matches!(opened, DispatchResult::Accepted { .. }),
            "{opened:?}"
        );
        assert!(wait_for(|| paused_at(&session.snapshot(), 0.0)));
        first = names(&before.location);
        session.dispatch(&Command::Seek {
            seconds: 77.0,
            mode: SeekMode::Absolute,
            precision: SeekPrecision::Exact,
        });
        assert!(
            wait_for(|| paused_at(&session.snapshot(), 77.0)),
            "{:?}",
            session.snapshot()
        );
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false,
        });
    }
    drop(client);
    assert_eq!(first.is_some(), kind == "Movie");
    if let Some([item, edition]) = &first {
        assert_eq!(item, ITEM);
        assert!(edition.as_str().is_some_and(|edition| !edition.is_empty()));
    }

    // From here on only the restored queue itself can hold playback.
    config.mpv_options.retain(|option| option.name != "pause");
    let session = Session::new(&config).expect("libmpv starts");
    assert_eq!(
        session.dispatch(&Command::RestoreQueue {}),
        DispatchResult::Applied {}
    );
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(session.snapshot().status, Status::Idle);

    let (client, _) = sign_in(&server, root.path());
    let client = Arc::new(Mutex::new(client));
    let asked = Arc::clone(&client);
    let authorizer: JellyfinAuthorizer =
        Arc::new(move |refs| asked.lock().unwrap().authorize_resume_pins(refs));
    session.set_jellyfin_authorizer(Some(authorizer));
    assert!(
        wait_for(|| paused_at(&session.snapshot(), 77.0)),
        "{:?}",
        session.snapshot()
    );
    let restored = session.snapshot().source.unwrap();
    assert!(is_direct_play(&restored.location));
    assert_ne!(restored, before, "the old grant is not reused");
    // What a shell keeps for this film is found again, though the address is another.
    assert_eq!(names(&restored.location), first);
    let list = playlist(&session);
    assert_eq!(list.current_index, Some(0));
    assert_eq!(list.items[0].title, "Saved track");
    assert_eq!(list.items[1].source, MediaSource::local(&after));

    // Nothing played on its own, and both rows play when asked.
    std::thread::sleep(Duration::from_millis(300));
    assert!(paused_at(&session.snapshot(), 77.0));
    session.dispatch(&Command::SetPaused { paused: false });
    assert!(wait_for(|| {
        let snapshot = session.snapshot();
        snapshot.status == Status::Playing && snapshot.time_pos.is_some_and(|time| time > 77.1)
    }));
    session.dispatch(&Command::Playlist {
        action: PlaylistAction::Next {},
    });
    assert!(wait_for(|| {
        let snapshot = session.snapshot();
        snapshot.status == Status::Playing && snapshot.source == Some(MediaSource::local(&after))
    }));
}
