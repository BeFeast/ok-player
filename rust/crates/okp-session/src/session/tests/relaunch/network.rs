use super::*;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::Mutex;

const ITEM_A: &str = "00000000-0000-0000-0000-0000000000a1";
const ITEM_B: &str = "00000000-0000-0000-0000-0000000000b2";
const USER_A: &str = "00000000-0000-0000-0000-000000000001";
const USER_B: &str = "00000000-0000-0000-0000-000000000099";
const SERVER_ID: &str = "00000000-0000-0000-0000-000000000002";
const EDITION_A: &str = "cut-a";
const EDITION_B: &str = "cut-b";
const YT_PAGE: &str = "https://www.youtube.com/watch?v=SameVideo01";

fn url_source(url: &str) -> MediaSource {
    MediaSource {
        kind: SourceKind::Url,
        location: url.into(),
        path_bytes: None,
    }
}

fn pending(root: &Path) -> PathBuf {
    root.join("queue-resume.json")
}

fn insert_play_next(session: &Session, source: MediaSource) {
    assert_eq!(
        session.dispatch(&Command::Playlist {
            action: PlaylistAction::Queue {
                sources: vec![source],
                mode: QueueMode::PlayNext,
            },
        }),
        DispatchResult::Applied {}
    );
}

/// Build an arbitrary working queue (including SMB, direct HTTP, Jellyfin,
/// YouTube, and local rows) and jump to `index`, reporting loaded at 01:17.
fn open_working_queue(
    session: &Session,
    engine: &FakeState,
    sources: &[MediaSource],
    index: usize,
) {
    assert!(!sources.is_empty());
    let first = session.dispatch(&Command::Open {
        source: sources[0].clone(),
        resume_from: None,
        audio_track: None,
        subtitle_track: None,
    });
    assert!(
        matches!(first, DispatchResult::Accepted { .. }),
        "{first:?}"
    );
    report_loaded(session, engine);
    if sources.len() > 1 {
        assert_eq!(
            session.dispatch(&Command::Playlist {
                action: PlaylistAction::Queue {
                    sources: sources[1..].to_vec(),
                    mode: QueueMode::Append,
                },
            }),
            DispatchResult::Applied {}
        );
    }
    if index != 0 {
        let jumped = session.dispatch(&Command::Playlist {
            action: PlaylistAction::Jump { index },
        });
        assert!(
            matches!(jumped, DispatchResult::Accepted { .. }),
            "{jumped:?}"
        );
        report_loaded(session, engine);
    }
}

fn jellyfin_item_row(id: &str, name: &str, edition: &str) -> Value {
    json!({
        "Id": id.replace('-', ""),
        "Name": name,
        "Type": "Movie",
        "MediaSources": [{
            "Id": edition,
            "Protocol": "File",
            "Container": "mkv",
            "SupportsDirectPlay": true,
            "Size": 1024
        }]
    })
}

/// Spawns a single-purpose mock Jellyfin HTTP server that answers `responses`
/// in order and terminates cleanly.
fn spawn_mock_jellyfin(responses: Vec<Value>) -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let worker = std::thread::spawn(move || {
        for payload in responses {
            let (mut socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&socket);
            let mut size = 0usize;
            for line in (&mut reader).lines().map(Result::unwrap) {
                if line.is_empty() {
                    break;
                }
                if let Some(length) = line.to_lowercase().strip_prefix("content-length:") {
                    size = length.trim().parse().unwrap();
                }
            }
            if size > 0 {
                reader.read_exact(&mut vec![0; size]).unwrap();
            }
            let body = payload.to_string();
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    (address, worker)
}

fn sign_in_jellyfin(
    address: &str,
    viewing_dir: &Path,
    user_id: &str,
    user_name: &str,
    password: &str,
) -> (okp_core::jellyfin::Jellyfin, String) {
    let mut library = okp_core::jellyfin::Jellyfin::default();
    let login = library.request(
        json!({
            "action": "login",
            "server": address,
            "username": user_name,
            "password": password,
        })
        .to_string()
        .as_bytes(),
    );
    assert_eq!(login["user"], user_name, "login failed: {login}");
    let vis = library.request(
        json!({
            "action": "visibility",
            "show_adult": true,
            "private_libraries": [],
            "viewing": { "directory": viewing_dir },
            "private_session": false,
        })
        .to_string()
        .as_bytes(),
    );
    let profile = vis["playlistProfile"]
        .as_str()
        .expect("playlistProfile")
        .to_owned();
    assert_eq!(profile.len(), 64);
    let _ = user_id;
    (library, profile)
}

fn login_reply(user_id: &str, user_name: &str, token: &str) -> Value {
    json!({
        "User": { "Id": user_id.replace('-', ""), "Name": user_name },
        "ServerId": SERVER_ID.replace('-', ""),
        "AccessToken": token,
    })
}

fn prepare_and_activate(
    library: &mut okp_core::jellyfin::Jellyfin,
    profile: &str,
    items: &[(&str, &str)],
) -> Vec<String> {
    let sources: Vec<Value> = items
        .iter()
        .map(|(item, edition)| {
            json!({
                "kind": "jellyfin",
                "profile": profile,
                "item": item,
                "edition": edition,
            })
        })
        .collect();
    let prepared = library.request(
        json!({ "action": "prepareplaylist", "sources": sources })
            .to_string()
            .as_bytes(),
    );
    let batch = prepared["playlistBatch"]
        .as_str()
        .expect("playlistBatch")
        .to_owned();
    let streams: Vec<String> = prepared["playlistStreams"]
        .as_array()
        .expect("playlistStreams")
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    let activated = library.request(
        json!({ "action": "activateplaylist", "batch": batch })
            .to_string()
            .as_bytes(),
    );
    assert!(activated.get("error").is_none(), "{activated}");
    streams
}

fn authorizer_for(library: Arc<Mutex<okp_core::jellyfin::Jellyfin>>) -> JellyfinAuthorizer {
    Arc::new(move |refs| library.lock().unwrap().authorize_resume_pins(refs))
}

#[test]
fn mixed_48_row_network_queue_restores_row_27_at_01_17_with_both_play_next_insertions_and_fresh_auth()
 {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let viewing_dir = root.join("jf-viewing");
    fs::create_dir_all(&viewing_dir).unwrap();
    let saved_copy = root.join("playlists.json");
    fs::write(&saved_copy, b"saved-playlists-must-stay-untouched").unwrap();

    // Server answers:
    // 1. Pre-quit login (Profile A, secret-jf-token-alpha)
    // 2. Pre-quit prepareplaylist (Items A & B)
    // 3. Relaunch login (Profile A, fresh-relaunch-token-alpha)
    // 4. Relaunch authorize_resume_pins (Items A & B)
    let items_payload = json!({
        "Items": [
            jellyfin_item_row(ITEM_A, "Jellyfin Feature", EDITION_A),
            jellyfin_item_row(ITEM_B, "Jellyfin Encore", EDITION_B),
        ]
    });
    let (address, server_thread) = spawn_mock_jellyfin(vec![
        login_reply(USER_A, "ViewerA", "secret-jf-token-alpha"),
        items_payload.clone(),
        login_reply(USER_A, "ViewerA", "fresh-relaunch-token-alpha"),
        items_payload,
    ]);

    let (mut pre_quit_jf, profile_a) =
        sign_in_jellyfin(&address, &viewing_dir, USER_A, "ViewerA", "jf-pass-1");
    // Prepare 11 Jellyfin rows (including duplicates of ITEM_A and ITEM_B).
    let pre_specs: Vec<(&str, &str)> = (0..11)
        .map(|i| {
            if i % 2 == 0 {
                (ITEM_A, EDITION_A)
            } else {
                (ITEM_B, EDITION_B)
            }
        })
        .collect();
    let pre_streams = prepare_and_activate(&mut pre_quit_jf, &profile_a, &pre_specs);

    // Build a 48-row working queue containing SMB (with inline credentials),
    // Local (with duplicates), direct HTTP(S), YouTube, and Jellyfin rows.
    let smb_with_creds =
        url_source("smb://mediauser:smb-secret-pass@nas.example/share/track-27.mkv");
    let smb_clean = url_source("smb://nas.example/share/track-27.mkv");

    let (session, engine) = session_at(root);
    let opened = session.dispatch(&Command::Open {
        source: smb_with_creds.clone(),
        resume_from: None,
        audio_track: None,
        subtitle_track: None,
    });
    assert!(
        matches!(opened, DispatchResult::Accepted { .. }),
        "{opened:?}"
    );
    report_loaded(&session, &engine);

    // Append 36 rows via Queue(Append): Local, HTTP(S), and YouTube (1 + 36 = 37 rows).
    let mut appended: Vec<MediaSource> = Vec::with_capacity(36);
    for i in 0..36usize {
        let src = match i {
            0..=9 => url_source(&format!("https://cdn.example.org/streams/row-{i:02}.mp4")),
            10 => url_source(YT_PAGE),
            _ => {
                let p = root.join(format!("track-{i:02}.flac"));
                fs::write(&p, b"local").unwrap();
                MediaSource::local(&p)
            }
        };
        appended.push(src);
    }
    assert_eq!(
        session.dispatch(&Command::Playlist {
            action: PlaylistAction::Queue {
                sources: appended,
                mode: QueueMode::Append,
            },
        }),
        DispatchResult::Applied {}
    );
    // Append 11 Jellyfin rows via queue_direct_play_items (including duplicates
    // of ITEM_A and ITEM_B: 37 + 11 = 48 rows).
    let jf_items: Vec<PlaylistItem> = pre_streams[..11]
        .iter()
        .map(|s| PlaylistItem::Url(s.clone()))
        .collect();
    {
        let mut state = lock(&session.shared.state);
        let current = state.machine.machine().snapshot().source.clone();
        assert_eq!(
            state
                .playlist
                .queue_direct_play_items(jf_items, current.as_ref()),
            crate::playlist::QueueOutcome::Queued(11)
        );
    }
    assert_eq!(playlist(&session).items.len(), 48);

    // Move the active SMB row from index 0 to row 27 (0-indexed 26).
    assert_eq!(
        session.dispatch(&Command::Playlist {
            action: PlaylistAction::Move { from: 0, to: 26 },
        }),
        DispatchResult::Applied {}
    );
    assert_eq!(playlist(&session).current_index, Some(26));

    // Insert two Play Next rows (play_next_first then play_next_second, so
    // Next transitions to play_next_second first, then play_next_first).
    let play_next_first = url_source("https://cdn.example.org/streams/play-next-1.mp4");
    let play_next_second = url_source("https://cdn.example.org/streams/play-next-2.mp4");
    insert_play_next(&session, play_next_first.clone());
    insert_play_next(&session, play_next_second.clone());
    assert_eq!(playlist(&session).items.len(), 50);

    assert!(matches!(
        session.dispatch(&Command::CloseForQuit {}),
        DispatchResult::Accepted { .. }
    ));
    drop(session);
    drop(pre_quit_jf);

    // Inspect the serialized file on disk: zero credentials, tokens, passwords,
    // or live okpjellyfin:// grants.
    let written = fs::read_to_string(pending(root)).expect("queue-resume.json written");
    for secret in [
        "secret-jf-token-alpha",
        "jf-pass-1",
        "smb-secret-pass",
        "mediauser",
        "okpjellyfin://",
        "Authorization",
        "X-Emby-Token",
    ] {
        assert!(
            !written.contains(secret),
            "secret {secret} leaked in {written}"
        );
    }
    let doc: Value = serde_json::from_str(&written).unwrap();
    assert_eq!(doc["version"], 3);
    assert_eq!(doc["index"], 26);
    assert_eq!(doc["position"], 77.0);
    assert!(doc.get("current").is_none());
    assert_eq!(
        doc["paths"][26],
        json!({"smb": "smb://nas.example/share/track-27.mkv"})
    );

    // Relaunch with fresh Jellyfin authorization on the same profile.
    let (relaunch_jf, profile_a_again) =
        sign_in_jellyfin(&address, &viewing_dir, USER_A, "ViewerA", "jf-pass-2");
    assert_eq!(profile_a_again, profile_a);
    let relaunch_jf = Arc::new(Mutex::new(relaunch_jf));
    let (session, engine) = session_at(root);
    session.set_jellyfin_authorizer(Some(authorizer_for(Arc::clone(&relaunch_jf))));
    assert_eq!(
        session.dispatch(&Command::RestoreQueue {}),
        DispatchResult::Applied {}
    );
    assert!(wait_for(|| session.snapshot().status == Status::Opening));
    loaded(&engine, 240.0);
    assert!(wait_for(|| session.snapshot().status == Status::Paused));
    assert_eq!(session.snapshot().time_pos, Some(77.0));
    assert_eq!(session.snapshot().source, Some(smb_clean.clone()));

    let restored = playlist(&session);
    assert_eq!(restored.items.len(), 50);
    assert_eq!(restored.current_index, Some(26));
    assert_eq!(restored.items[26].source, smb_clean);
    assert_eq!(restored.items[27].source, play_next_second);
    assert_eq!(restored.items[28].source, play_next_first);
    // Fresh Jellyfin authorization must mint new grant URIs distinct from pre-quit grants.
    let restored_jf: Vec<&str> = restored
        .items
        .iter()
        .filter(|row| okp_core::jellyfin::is_direct_play(&row.source.location))
        .map(|row| row.source.location.as_str())
        .collect();
    assert_eq!(restored_jf.len(), 11);
    for fresh in restored_jf {
        assert!(!pre_streams.iter().any(|old| old == fresh));
    }

    // Verify both Play Next transitions in order.
    assert!(matches!(
        session.dispatch(&Command::Playlist {
            action: PlaylistAction::Next {},
        }),
        DispatchResult::Accepted { .. }
    ));
    assert_eq!(playlist(&session).current_index, Some(27));
    assert_eq!(session.snapshot().source, Some(play_next_second));

    assert!(matches!(
        session.dispatch(&Command::Playlist {
            action: PlaylistAction::Next {},
        }),
        DispatchResult::Accepted { .. }
    ));
    assert_eq!(playlist(&session).current_index, Some(28));
    assert_eq!(session.snapshot().source, Some(play_next_first));

    // Saved copies stay unchanged.
    assert_eq!(
        fs::read(&saved_copy).unwrap(),
        b"saved-playlists-must-stay-untouched"
    );
    assert!(!pending(root).exists());

    drop(session);
    drop(relaunch_jf);
    server_thread.join().unwrap();
}

#[test]
fn profile_change_between_quit_and_relaunch_does_not_reuse_old_jellyfin_authorization() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let viewing_a = root.join("jf-a");
    let viewing_b = root.join("jf-b");
    fs::create_dir_all(&viewing_a).unwrap();
    fs::create_dir_all(&viewing_b).unwrap();

    // Note: Profile B must fail the profile check locally inside Jellyfin::prepare
    // without even hitting /Items, so the server only expects 3 requests:
    // login A, prepareplaylist A, login B.
    let (address, server_thread) = spawn_mock_jellyfin(vec![
        login_reply(USER_A, "ViewerA", "token-profile-a"),
        json!({ "Items": [jellyfin_item_row(ITEM_A, "Private Movie", EDITION_A)] }),
        login_reply(USER_B, "ViewerB", "token-profile-b"),
    ]);

    let (mut jf_a, profile_a) = sign_in_jellyfin(&address, &viewing_a, USER_A, "ViewerA", "pass-a");
    let streams_a = prepare_and_activate(&mut jf_a, &profile_a, &[(ITEM_A, EDITION_A)]);
    let local = root.join("fallback.flac");
    fs::write(&local, b"local").unwrap();

    let (session, engine) = session_at(root);
    assert!(matches!(
        session.dispatch(&Command::Playlist {
            action: PlaylistAction::OpenSaved {
                sources: vec![url_source(&streams_a[0]), MediaSource::local(&local)],
                index: 0,
                youtube_titles: Vec::new(),
            },
        }),
        DispatchResult::Accepted { .. }
    ));
    report_loaded(&session, &engine);
    assert!(matches!(
        session.dispatch(&Command::CloseForQuit {}),
        DispatchResult::Accepted { .. }
    ));
    drop(session);
    drop(jf_a);
    assert!(pending(root).exists());

    // Relaunch signed in as a different Jellyfin profile (Profile B).
    let (jf_b, profile_b) = sign_in_jellyfin(&address, &viewing_b, USER_B, "ViewerB", "pass-b");
    assert_ne!(profile_a, profile_b);
    let jf_b = Arc::new(Mutex::new(jf_b));
    let (session, engine) = session_at(root);
    session.set_jellyfin_authorizer(Some(authorizer_for(Arc::clone(&jf_b))));
    assert_eq!(
        session.dispatch(&Command::RestoreQueue {}),
        DispatchResult::Applied {}
    );
    assert!(wait_for(|| !lock(&session.shared.state).relaunch.reading()));
    assert_eq!(session.snapshot().status, Status::Idle);
    assert!(playlist(&session).items.is_empty());
    assert!(
        !engine
            .forwarded()
            .iter()
            .any(|cmd| matches!(cmd, Command::Open { .. }))
    );
    assert!(!pending(root).exists());

    drop(session);
    drop(jf_b);
    server_thread.join().unwrap();
}

#[test]
fn unavailable_jellyfin_current_row_never_starts_replacement_while_other_unavailable_rows_are_marked()
 {
    // Case A: current row is Jellyfin ITEM_A, which becomes unavailable before relaunch.
    {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let viewing = root.join("jf-view");
        fs::create_dir_all(&viewing).unwrap();
        let (address, server_thread) = spawn_mock_jellyfin(vec![
            login_reply(USER_A, "ViewerA", "tok-1"),
            json!({ "Items": [jellyfin_item_row(ITEM_A, "Gone Movie", EDITION_A)] }),
            login_reply(USER_A, "ViewerA", "tok-2"),
            json!({ "Items": [] }),
        ]);

        let (mut jf, profile) = sign_in_jellyfin(&address, &viewing, USER_A, "ViewerA", "pw");
        let streams = prepare_and_activate(&mut jf, &profile, &[(ITEM_A, EDITION_A)]);
        let local = root.join("other.flac");
        fs::write(&local, b"local").unwrap();

        let (session, engine) = session_at(root);
        assert!(matches!(
            session.dispatch(&Command::Playlist {
                action: PlaylistAction::OpenSaved {
                    sources: vec![url_source(&streams[0]), MediaSource::local(&local)],
                    index: 0,
                    youtube_titles: Vec::new(),
                },
            }),
            DispatchResult::Accepted { .. }
        ));
        report_loaded(&session, &engine);
        session.dispatch(&Command::CloseForQuit {});
        drop(session);
        drop(jf);

        let (jf2, _) = sign_in_jellyfin(&address, &viewing, USER_A, "ViewerA", "pw");
        let jf2 = Arc::new(Mutex::new(jf2));
        let (session, engine) = session_at(root);
        session.set_jellyfin_authorizer(Some(authorizer_for(Arc::clone(&jf2))));
        assert_eq!(
            session.dispatch(&Command::RestoreQueue {}),
            DispatchResult::Applied {}
        );
        assert!(wait_for(|| !lock(&session.shared.state).relaunch.reading()));
        assert_eq!(session.snapshot().status, Status::Idle);
        assert!(playlist(&session).items.is_empty());
        assert!(
            !engine
                .forwarded()
                .iter()
                .any(|cmd| matches!(cmd, Command::Open { .. }))
        );
        drop(session);
        drop(jf2);
        server_thread.join().unwrap();
    }

    // Case B: current row is direct HTTP, next row is Jellyfin ITEM_B which becomes
    // unavailable on relaunch, followed by an available SMB row.
    {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let viewing = root.join("jf-view");
        fs::create_dir_all(&viewing).unwrap();
        let (address, server_thread) = spawn_mock_jellyfin(vec![
            login_reply(USER_A, "ViewerA", "tok-1"),
            json!({ "Items": [jellyfin_item_row(ITEM_B, "Missing Row", EDITION_B)] }),
            login_reply(USER_A, "ViewerA", "tok-2"),
            json!({ "Items": [] }),
        ]);

        let (mut jf, profile) = sign_in_jellyfin(&address, &viewing, USER_A, "ViewerA", "pw");
        let streams = prepare_and_activate(&mut jf, &profile, &[(ITEM_B, EDITION_B)]);
        let http_row = url_source("https://media.example.org/current.mp4");
        let smb_row = url_source("smb://nas.example/share/after.mkv");

        let (session, engine) = session_at(root);
        let opened = session.dispatch(&Command::Open {
            source: smb_row.clone(),
            resume_from: None,
            audio_track: None,
            subtitle_track: None,
        });
        assert!(matches!(opened, DispatchResult::Accepted { .. }));
        report_loaded(&session, &engine);
        assert_eq!(
            session.dispatch(&Command::Playlist {
                action: PlaylistAction::Queue {
                    sources: vec![http_row.clone()],
                    mode: QueueMode::Append,
                },
            }),
            DispatchResult::Applied {}
        );
        {
            let mut state = lock(&session.shared.state);
            let current = state.machine.machine().snapshot().source.clone();
            assert_eq!(
                state.playlist.queue_direct_play_items(
                    vec![PlaylistItem::Url(streams[0].clone())],
                    current.as_ref(),
                ),
                crate::playlist::QueueOutcome::Queued(1)
            );
        }
        // Order is [smb_row, http_row, jellyfin_row]; move http_row to 0 and
        // jellyfin_row to 1 -> [http_row, jellyfin_row, smb_row], then jump to 0.
        assert_eq!(
            session.dispatch(&Command::Playlist {
                action: PlaylistAction::Move { from: 1, to: 0 },
            }),
            DispatchResult::Applied {}
        );
        assert_eq!(
            session.dispatch(&Command::Playlist {
                action: PlaylistAction::Move { from: 2, to: 1 },
            }),
            DispatchResult::Applied {}
        );
        assert!(matches!(
            session.dispatch(&Command::Playlist {
                action: PlaylistAction::Jump { index: 0 },
            }),
            DispatchResult::Accepted { .. }
        ));
        report_loaded(&session, &engine);
        session.dispatch(&Command::CloseForQuit {});
        drop(session);
        drop(jf);

        let (jf2, _) = sign_in_jellyfin(&address, &viewing, USER_A, "ViewerA", "pw");
        let jf2 = Arc::new(Mutex::new(jf2));
        let (session, engine) = session_at(root);
        session.set_jellyfin_authorizer(Some(authorizer_for(Arc::clone(&jf2))));
        assert_eq!(
            session.dispatch(&Command::RestoreQueue {}),
            DispatchResult::Applied {}
        );
        assert!(wait_for(|| session.snapshot().status == Status::Opening));
        loaded(&engine, 180.0);
        assert!(wait_for(|| session.snapshot().status == Status::Paused));
        assert_eq!(session.snapshot().source, Some(http_row));
        assert_eq!(session.snapshot().time_pos, Some(77.0));
        let rows = playlist(&session).items;
        assert_eq!(rows.len(), 3);
        assert!(okp_core::jellyfin::is_unavailable_playlist_stream(
            &rows[1].source.location
        ));
        assert_eq!(rows[2].source, smb_row);
        drop(session);
        drop(jf2);
        server_thread.join().unwrap();
    }
}

#[test]
fn network_queue_honors_private_mode_disabled_resume_close_media_and_explicit_launch() {
    for boundary in [private(true), resume(false), Command::Close {}] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (session, engine) = session_at(root);
        let smb = url_source("smb://nas.example/share/track.mkv");
        let http = url_source("https://media.example.org/track.mp4");
        open_working_queue(&session, &engine, &[smb, http], 0);
        session.dispatch(&boundary);
        session.dispatch(&Command::CloseForQuit {});
        assert!(!pending(root).exists(), "boundary={boundary:?}");
    }

    // Explicit launch overrides a pending network queue.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (session, engine) = session_at(root);
    let smb = url_source("smb://nas.example/share/track.mkv");
    open_working_queue(&session, &engine, &[smb], 0);
    session.dispatch(&Command::CloseForQuit {});
    drop(session);
    assert!(pending(root).exists());

    let (session, _) = session_at(root);
    session.dispatch(&Command::DiscardQueueResume {});
    let explicit = url_source("https://media.example.org/explicit.mp4");
    session.dispatch(&Command::Open {
        source: explicit.clone(),
        resume_from: None,
        audio_track: None,
        subtitle_track: None,
    });
    assert_eq!(
        session.dispatch(&Command::RestoreQueue {}),
        DispatchResult::NoOp {}
    );
    assert_eq!(session.snapshot().source, Some(explicit));
    assert!(!pending(root).exists());
}

/// Quit on `index` of a saved-playlist queue built from `sources`, with a
/// signed-in client that issued the Jellyfin streams in it.
fn quit_on(root: &Path, sources: Vec<MediaSource>, index: usize) {
    let (session, engine) = session_at(root);
    assert!(matches!(
        session.dispatch(&Command::Playlist {
            action: PlaylistAction::OpenSaved {
                sources,
                index,
                youtube_titles: Vec::new(),
            },
        }),
        DispatchResult::Accepted { .. }
    ));
    report_loaded(&session, &engine);
    assert!(matches!(
        session.dispatch(&Command::CloseForQuit {}),
        DispatchResult::Accepted { .. }
    ));
    assert!(pending(root).exists());
}

fn saved_jellyfin_items(root: &Path) -> Vec<String> {
    let doc: Value = serde_json::from_str(&fs::read_to_string(pending(root)).unwrap()).unwrap();
    doc["paths"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row["jellyfin"]["item"].as_str().map(str::to_owned))
        .collect()
}

fn no_open_forwarded(engine: &FakeState) -> bool {
    !engine
        .forwarded()
        .iter()
        .any(|cmd| matches!(cmd, Command::Open { .. }))
}

#[test]
fn a_shell_without_an_authorizer_restores_a_mixed_queue_and_saves_its_jellyfin_rows_again() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let viewing = root.join("jf-view");
    fs::create_dir_all(&viewing).unwrap();
    let (address, server_thread) = spawn_mock_jellyfin(vec![
        login_reply(USER_A, "ViewerA", "tok-1"),
        json!({ "Items": [jellyfin_item_row(ITEM_A, "Feature", EDITION_A)] }),
    ]);
    let (mut jf, profile) = sign_in_jellyfin(&address, &viewing, USER_A, "ViewerA", "pw");
    let streams = prepare_and_activate(&mut jf, &profile, &[(ITEM_A, EDITION_A)]);
    let local = root.join("current.flac");
    fs::write(&local, b"local").unwrap();
    let smb = url_source("smb://nas.example/share/after.mkv");
    {
        let (session, engine) = session_at(root);
        open_working_queue(
            &session,
            &engine,
            &[smb.clone(), MediaSource::local(&local)],
            1,
        );
        let mut state = lock(&session.shared.state);
        let current = state.machine.machine().snapshot().source.clone();
        assert_eq!(
            state.playlist.queue_direct_play_items(
                vec![PlaylistItem::Url(streams[0].clone())],
                current.as_ref(),
            ),
            crate::playlist::QueueOutcome::Queued(1)
        );
        drop(state);
        assert!(matches!(
            session.dispatch(&Command::CloseForQuit {}),
            DispatchResult::Accepted { .. }
        ));
        assert!(pending(root).exists());
    }
    drop(jf);
    server_thread.join().unwrap();

    // Like every shell today: no authorizer is installed.
    let (session, engine) = session_at(root);
    assert_eq!(
        session.dispatch(&Command::RestoreQueue {}),
        DispatchResult::Applied {}
    );
    assert!(wait_for(|| session.snapshot().status == Status::Opening));
    loaded(&engine, 180.0);
    assert!(wait_for(|| session.snapshot().status == Status::Paused));
    assert_eq!(session.snapshot().source, Some(MediaSource::local(&local)));
    assert_eq!(session.snapshot().time_pos, Some(77.0));
    let rows = playlist(&session).items;
    assert_eq!(rows.len(), 3);
    assert_eq!(playlist(&session).current_index, Some(1));
    assert!(okp_core::jellyfin::is_unavailable_playlist_stream(
        &rows[2].source.location
    ));
    assert_eq!(rows[0].source, smb);

    // The Jellyfin row survives the next quit as the same reference.
    assert!(matches!(
        session.dispatch(&Command::CloseForQuit {}),
        DispatchResult::Accepted { .. }
    ));
    assert_eq!(saved_jellyfin_items(root), vec![ITEM_A.to_owned()]);
    assert!(
        !fs::read_to_string(pending(root))
            .unwrap()
            .contains("okpjellyfin://")
    );
}

#[test]
fn a_jellyfin_current_row_waits_for_a_late_authorizer_across_quits_and_then_resumes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let viewing = root.join("jf-view");
    fs::create_dir_all(&viewing).unwrap();
    let items = json!({ "Items": [jellyfin_item_row(ITEM_A, "Feature", EDITION_A)] });
    let (address, server_thread) = spawn_mock_jellyfin(vec![
        login_reply(USER_A, "ViewerA", "tok-1"),
        items.clone(),
        login_reply(USER_A, "ViewerA", "tok-2"),
        items,
    ]);
    let (mut jf, profile) = sign_in_jellyfin(&address, &viewing, USER_A, "ViewerA", "pw");
    let streams = prepare_and_activate(&mut jf, &profile, &[(ITEM_A, EDITION_A)]);
    let local = root.join("after.flac");
    fs::write(&local, b"local").unwrap();
    quit_on(
        root,
        vec![url_source(&streams[0]), MediaSource::local(&local)],
        0,
    );
    drop(jf);

    // No authorizer: nothing starts, the queue stays saved, a quit keeps it.
    let (session, engine) = session_at(root);
    assert_eq!(
        session.dispatch(&Command::RestoreQueue {}),
        DispatchResult::Applied {}
    );
    assert!(wait_for(|| {
        let state = lock(&session.shared.state);
        !state.relaunch.reading() && state.relaunch.holding()
    }));
    assert!(no_open_forwarded(&engine));
    assert!(pending(root).exists());
    session.dispatch(&Command::CloseForQuit {});
    drop(session);
    assert_eq!(saved_jellyfin_items(root), vec![ITEM_A.to_owned()]);

    // The next launch installs its authorizer only after RestoreQueue.
    let (jf2, _) = sign_in_jellyfin(&address, &viewing, USER_A, "ViewerA", "pw");
    let jf2 = Arc::new(Mutex::new(jf2));
    let (session, engine) = session_at(root);
    assert_eq!(
        session.dispatch(&Command::RestoreQueue {}),
        DispatchResult::Applied {}
    );
    assert!(wait_for(|| lock(&session.shared.state).relaunch.holding()));
    session.set_jellyfin_authorizer(Some(authorizer_for(Arc::clone(&jf2))));
    assert!(wait_for(|| session.snapshot().status == Status::Opening));
    loaded(&engine, 180.0);
    assert!(wait_for(|| session.snapshot().status == Status::Paused));
    assert_eq!(session.snapshot().time_pos, Some(77.0));
    let current = session.snapshot().source.expect("restored source");
    assert!(okp_core::jellyfin::is_direct_play(&current.location));
    assert_ne!(current.location, streams[0]);
    let rows = playlist(&session).items;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].source, MediaSource::local(&local));
    // Restored once: the document put back while waiting is consumed.
    assert!(!pending(root).exists());
    drop(session);
    drop(jf2);
    server_thread.join().unwrap();
}

#[test]
fn a_waiting_queue_is_replaced_by_a_new_open() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let viewing = root.join("jf-view");
    fs::create_dir_all(&viewing).unwrap();
    let (address, server_thread) = spawn_mock_jellyfin(vec![
        login_reply(USER_A, "ViewerA", "tok-1"),
        json!({ "Items": [jellyfin_item_row(ITEM_A, "Feature", EDITION_A)] }),
    ]);
    let (mut jf, profile) = sign_in_jellyfin(&address, &viewing, USER_A, "ViewerA", "pw");
    let streams = prepare_and_activate(&mut jf, &profile, &[(ITEM_A, EDITION_A)]);
    quit_on(root, vec![url_source(&streams[0])], 0);
    drop(jf);
    server_thread.join().unwrap();

    let (session, _) = session_at(root);
    session.dispatch(&Command::RestoreQueue {});
    assert!(wait_for(|| lock(&session.shared.state).relaunch.holding()));
    let explicit = url_source("https://media.example.org/explicit.mp4");
    assert!(matches!(
        session.dispatch(&Command::Open {
            source: explicit.clone(),
            resume_from: None,
            audio_track: None,
            subtitle_track: None,
        }),
        DispatchResult::Accepted { .. }
    ));
    assert!(!lock(&session.shared.state).relaunch.holding());
    assert!(!pending(root).exists());
    assert_eq!(session.snapshot().source, Some(explicit));
}

#[test]
fn after_a_profile_change_a_local_current_row_resumes_and_jellyfin_rows_stay_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let viewing_a = root.join("jf-a");
    let viewing_b = root.join("jf-b");
    fs::create_dir_all(&viewing_a).unwrap();
    fs::create_dir_all(&viewing_b).unwrap();
    let (address, server_thread) = spawn_mock_jellyfin(vec![
        login_reply(USER_A, "ViewerA", "token-profile-a"),
        json!({ "Items": [jellyfin_item_row(ITEM_A, "Feature", EDITION_A)] }),
        login_reply(USER_B, "ViewerB", "token-profile-b"),
    ]);
    let (mut jf_a, profile_a) = sign_in_jellyfin(&address, &viewing_a, USER_A, "ViewerA", "a");
    let streams = prepare_and_activate(&mut jf_a, &profile_a, &[(ITEM_A, EDITION_A)]);
    let local = root.join("current.flac");
    fs::write(&local, b"local").unwrap();
    quit_on(
        root,
        vec![MediaSource::local(&local), url_source(&streams[0])],
        0,
    );
    drop(jf_a);

    let (jf_b, profile_b) = sign_in_jellyfin(&address, &viewing_b, USER_B, "ViewerB", "b");
    assert_ne!(profile_a, profile_b);
    let jf_b = Arc::new(Mutex::new(jf_b));
    let (session, engine) = session_at(root);
    session.set_jellyfin_authorizer(Some(authorizer_for(Arc::clone(&jf_b))));
    assert_eq!(
        session.dispatch(&Command::RestoreQueue {}),
        DispatchResult::Applied {}
    );
    assert!(wait_for(|| session.snapshot().status == Status::Opening));
    loaded(&engine, 180.0);
    assert!(wait_for(|| session.snapshot().status == Status::Paused));
    assert_eq!(session.snapshot().source, Some(MediaSource::local(&local)));
    let rows = playlist(&session).items;
    assert_eq!(rows.len(), 2);
    assert!(okp_core::jellyfin::is_unavailable_playlist_stream(
        &rows[1].source.location
    ));
    assert!(!pending(root).exists());
    // Profile A's reference is kept for when A signs in again.
    session.dispatch(&Command::CloseForQuit {});
    assert_eq!(saved_jellyfin_items(root), vec![ITEM_A.to_owned()]);
    drop(session);
    drop(jf_b);
    server_thread.join().unwrap();
}

#[test]
fn a_new_open_during_jellyfin_authorization_leaves_no_stale_queue_behind() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let viewing = root.join("jf-view");
    fs::create_dir_all(&viewing).unwrap();
    let (address, server_thread) = spawn_mock_jellyfin(vec![
        login_reply(USER_A, "ViewerA", "tok-1"),
        json!({ "Items": [jellyfin_item_row(ITEM_A, "Feature", EDITION_A)] }),
    ]);
    let (mut jf, profile) = sign_in_jellyfin(&address, &viewing, USER_A, "ViewerA", "pw");
    let streams = prepare_and_activate(&mut jf, &profile, &[(ITEM_A, EDITION_A)]);
    quit_on(root, vec![url_source(&streams[0])], 0);
    drop(jf);
    server_thread.join().unwrap();

    // An authorizer that is still talking to the server when the user opens
    // something else.
    let (entered, entered_rx) = std::sync::mpsc::channel();
    let (release, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Mutex::new(release_rx);
    let slow: JellyfinAuthorizer = Arc::new(move |_| {
        let _ = entered.send(());
        let _ = release_rx.lock().unwrap().recv();
        None
    });
    let (session, _) = session_at(root);
    session.set_jellyfin_authorizer(Some(slow));
    session.dispatch(&Command::RestoreQueue {});
    assert!(wait_for(|| {
        session.snapshot();
        entered_rx.try_recv().is_ok()
    }));
    // The document is back on disk while authorization runs.
    assert!(pending(root).exists());
    let explicit = url_source("https://media.example.org/explicit.mp4");
    assert!(matches!(
        session.dispatch(&Command::Open {
            source: explicit.clone(),
            resume_from: None,
            audio_track: None,
            subtitle_track: None,
        }),
        DispatchResult::Accepted { .. }
    ));
    assert!(!pending(root).exists());
    release.send(()).unwrap();
    assert!(wait_for(|| !lock(&session.shared.state).relaunch.reading()));
    session.snapshot();
    assert!(!pending(root).exists());
    assert_eq!(session.snapshot().source, Some(explicit));
}
