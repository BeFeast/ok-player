use super::*;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::Mutex;

pub(super) const ITEM_A: &str = "00000000-0000-0000-0000-0000000000a1";
const ITEM_B: &str = "00000000-0000-0000-0000-0000000000b2";
pub(super) const USER_A: &str = "00000000-0000-0000-0000-000000000001";
const USER_B: &str = "00000000-0000-0000-0000-000000000099";
const SERVER_ID: &str = "00000000-0000-0000-0000-000000000002";
pub(super) const EDITION_A: &str = "cut-a";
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

pub(super) fn jellyfin_item_row(id: &str, name: &str, edition: &str) -> Value {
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
        let mut viewer = Value::Null;
        for payload in responses.into_iter().flat_map(|reply| {
            if reply["User"]["Id"].is_string() {
                viewer = json!({"Id":reply["User"]["Id"],"Policy":{"EnableAllFolders":true}});
            }
            let policy = reply["Items"]
                .as_array()
                .is_some_and(|rows| !rows.is_empty())
                .then(|| viewer.clone());
            std::iter::once(reply).chain(policy)
        }) {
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

pub(super) fn login_reply(user_id: &str, user_name: &str, token: &str) -> Value {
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
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false
        }),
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
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false
        }),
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
    assert!(wait_for(|| !playlist(&session).items.is_empty()));
    assert_refused_with_local_row(&session, &engine, &local);
    // The whole queue stays saved for a launch signed in as profile A.
    assert_eq!(saved_jellyfin_items(root), vec![ITEM_A.to_owned()]);

    drop(session);
    drop(jf_b);
    server_thread.join().unwrap();
}

/// Nothing opened, the Jellyfin row is current but unavailable, and the local
/// row after it is in Up Next.
fn assert_refused_with_local_row(session: &Session, engine: &FakeState, local: &Path) {
    assert_eq!(session.snapshot().status, Status::Idle);
    assert!(session.snapshot().source.is_none());
    assert!(no_open_forwarded(engine));
    let list = playlist(session);
    assert_eq!(list.items.len(), 2);
    assert_eq!(list.current_index, Some(0));
    assert!(okp_core::jellyfin::is_unavailable_playlist_stream(
        &list.items[0].source.location
    ));
    assert_eq!(list.items[1].source, MediaSource::local(local));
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
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false,
        });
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
        assert!(wait_for(|| !playlist(&session).items.is_empty()));
        assert_refused_with_local_row(&session, &engine, &local);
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
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false,
        });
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
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false,
        });
        assert!(!pending(root).exists(), "boundary={boundary:?}");
    }

    // Explicit launch overrides a pending network queue.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (session, engine) = session_at(root);
    let smb = url_source("smb://nas.example/share/track.mkv");
    open_working_queue(&session, &engine, &[smb], 0);
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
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
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false
        }),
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

/// A server for one play from the library: the sign-in, a shelf, the editions and the first byte.
fn library_film(viewing: &Path) -> (okp_core::jellyfin::Jellyfin, Value, String) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let row = jellyfin_item_row(ITEM_A, "Feature", EDITION_A);
    let answers = [
        login_reply(USER_A, "ViewerA", "tok-1").to_string(),
        json!({ "Items": [row] }).to_string(),
        json!({ "MediaSources": row["MediaSources"] }).to_string(),
        "x".to_owned(),
    ];
    let server = std::thread::spawn(move || {
        for (at, body) in answers.into_iter().enumerate() {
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
            reader.read_exact(&mut vec![0; size]).unwrap();
            let status = if at == 3 {
                "206 Partial Content\r\nContent-Range: bytes 0-0/2097155\r\nETag: \"one\""
            } else {
                "200 OK"
            };
            write!(
                socket,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let mut client = okp_core::jellyfin::Jellyfin::default();
    let mut ask = |request: Value| {
        let reply = client.request(request.to_string().as_bytes());
        assert!(reply.get("error").is_none(), "{request}: {reply}");
        reply
    };
    let policy = json!({"action": "visibility", "show_adult": true, "private_libraries": [],
        "viewing": {"directory": viewing}, "private_session": false});
    ask(json!({"action": "login", "server": address, "username": "ViewerA", "password": "pw"}));
    ask(policy.clone());
    let shelf = ask(json!({"action": "resume"}));
    let film = ask(json!({"action": "play", "id": shelf["items"][0]["id"]}));
    let stream = film["stream"].as_str().unwrap().to_owned();
    server.join().unwrap();
    (client, policy, stream)
}

/// #1673: a film of the library plays on under a new content policy, which takes the reference of
/// its address away. The quit still saves all of Up Next, also from the title behind the film.
#[test]
fn a_film_that_plays_on_under_a_new_policy_costs_no_queue() {
    for moves_on in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let viewing = dir.path().join("jf-view");
        fs::create_dir_all(&viewing).unwrap();
        let (mut client, policy, stream) = library_film(&viewing);
        let file = dir.path().join("after.flac");
        fs::write(&file, b"local").unwrap();
        let (session, engine) = session_at(dir.path());
        let rows = [url_source(&stream), MediaSource::local(&file)];
        open_working_queue(&session, &engine, &rows, usize::from(moves_on));
        client.request(policy.to_string().as_bytes());
        assert!(okp_core::jellyfin::resume_pin(&stream).is_none());
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false,
        });
        assert_eq!(saved_jellyfin_items(dir.path()), [ITEM_A], "{moves_on}");
        let document: Value =
            serde_json::from_slice(&fs::read(pending(dir.path())).unwrap()).unwrap();
        assert_eq!(document["paths"].as_array().unwrap().len(), 2);
        assert_eq!(document["index"], usize::from(moves_on));
        assert_eq!(document["position"], 77.0);
        assert!(!document.to_string().contains("okpjellyfin"));
    }
}

/// It is remembered only while it is in Up Next, and never from a private session.
#[test]
fn a_film_is_forgotten_with_its_row_and_not_remembered_in_a_private_session() {
    let dir = tempfile::tempdir().unwrap();
    let viewing = dir.path().join("jf-view");
    fs::create_dir_all(&viewing).unwrap();
    let (_client, _, stream) = library_film(&viewing);
    let file = dir.path().join("after.flac");
    fs::write(&file, b"local").unwrap();
    let films = |session: &Session| lock(&session.shared.state).relaunch.films_known();
    for closes in [true, false] {
        let (session, engine) = session_at(dir.path());
        let rows = [url_source(&stream), MediaSource::local(&file)];
        open_working_queue(&session, &engine, &rows, 1);
        assert_eq!(films(&session), 1);
        session.dispatch(&if closes {
            Command::Close {}
        } else {
            // As the shell does at a sign-out.
            Command::Playlist {
                action: PlaylistAction::Remove { index: 0 },
            }
        });
        assert!(wait_for(|| films(&session) == 0), "closes: {closes}");
    }
    let (session, engine) = session_at(dir.path());
    session.dispatch(&private(true));
    open_working_queue(&session, &engine, &[url_source(&stream)], 0);
    assert_eq!(films(&session), 0);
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
            session.dispatch(&Command::CloseForQuit {
                queue_incomplete: false
            }),
            DispatchResult::Accepted { .. }
        ));
        assert!(pending(root).exists());
    }
    drop(jf);
    server_thread.join().unwrap();

    // This shell has no Jellyfin client.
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
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false
        }),
        DispatchResult::Accepted { .. }
    ));
    assert_eq!(saved_jellyfin_items(root), vec![ITEM_A.to_owned()]);
    assert!(
        !fs::read_to_string(pending(root))
            .unwrap()
            .contains("okpjellyfin://")
    );
}

/// #1652
#[test]
fn a_file_in_the_trash_leaves_the_queue_that_waits_for_jellyfin() {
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
    let [gone, stays] = ["gone.flac", "stays.flac"].map(|name| {
        let path = root.join(name);
        fs::write(&path, b"local").unwrap();
        MediaSource::local(&path)
    });
    let rows = vec![gone.clone(), url_source(&streams[0]), stays];
    quit_on(root, rows, 1);
    drop(jf);
    server_thread.join().unwrap();

    let (session, _) = session_at(root);
    session.dispatch(&Command::RestoreQueue {});
    assert!(wait_for(|| {
        let state = lock(&session.shared.state);
        !state.relaunch.reading() && state.relaunch.holding()
    }));
    trash(&session, gone);
    assert!(lock(&session.shared.state).relaunch.holding());
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    drop(session);
    assert_eq!(saved_jellyfin_items(root), vec![ITEM_A.to_owned()]);
    let document = fs::read_to_string(pending(root)).unwrap();
    assert!(document.contains("stays.flac") && !document.contains("gone.flac"));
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
    assert!(wait_for(|| pending(root).exists()));
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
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
fn a_waiting_queue_starts_over_after_the_history_was_cleared_and_is_not_saved_again() {
    let clear = Command::History {
        action: HistoryAction::Clear {},
    };
    let (saved, address, server) = SavedJellyfinQueue::new(vec![
        login_reply(USER_A, "ViewerA", "tok-2"),
        json!({ "Items": [jellyfin_item_row(ITEM_A, "Feature", EDITION_A)] }),
    ]);
    let document = fs::read(pending(saved.root())).unwrap();
    let (session, _) = saved.waiting();
    session.dispatch(&clear);
    assert!(lock(&session.shared.state).relaunch.waits());
    assert!(!pending(saved.root()).exists());
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    drop(session);
    assert!(!pending(saved.root()).exists());

    fs::write(pending(saved.root()), document).unwrap();
    let (session, engine) = saved.waiting();
    session.dispatch(&clear);
    session.set_jellyfin_authorizer(Some(saved.signed_in(&address)));
    assert!(wait_for(|| session.snapshot().status == Status::Opening));
    loaded(&engine, 180.0);
    assert!(wait_for(|| session.snapshot().status == Status::Paused));
    assert!(session.snapshot().time_pos.is_none_or(|at| at < 1.0));
    assert_eq!(playlist(&session).items.len(), 2);
    drop(session);
    server.join().unwrap();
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
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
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

/// A queue saved with one Jellyfin row, current, and then one local row.
pub(super) struct SavedJellyfinQueue {
    dir: tempfile::TempDir,
    local: PathBuf,
    /// Another file, outside the queue.
    other: PathBuf,
}

impl SavedJellyfinQueue {
    /// `replies` answer the relaunch, after the sign-in and the rows that
    /// built the queue.
    pub(super) fn new(replies: Vec<Value>) -> (Self, String, std::thread::JoinHandle<()>) {
        Self::with_local_row(replies, true)
    }

    fn with_local_row(
        replies: Vec<Value>,
        include_local: bool,
    ) -> (Self, String, std::thread::JoinHandle<()>) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let viewing = root.join("jf-view");
        fs::create_dir_all(&viewing).unwrap();
        let mut answers = vec![
            login_reply(USER_A, "ViewerA", "tok-1"),
            json!({ "Items": [jellyfin_item_row(ITEM_A, "Feature", EDITION_A)] }),
        ];
        answers.extend(replies);
        let (address, server) = spawn_mock_jellyfin(answers);
        let (mut jf, profile) = sign_in_jellyfin(&address, &viewing, USER_A, "ViewerA", "pw");
        let streams = prepare_and_activate(&mut jf, &profile, &[(ITEM_A, EDITION_A)]);
        let local = root.join("after.flac");
        fs::write(&local, b"local").unwrap();
        fs::create_dir_all(root.join("elsewhere")).unwrap();
        let other = root.join("elsewhere/other.flac");
        fs::write(&other, b"other").unwrap();
        let mut sources = vec![url_source(&streams[0])];
        if include_local {
            sources.push(MediaSource::local(&local));
        }
        quit_on(root, sources, 0);
        (Self { dir, local, other }, address, server)
    }

    pub(super) fn root(&self) -> &Path {
        self.dir.path()
    }

    pub(super) fn signed_in(&self, address: &str) -> JellyfinAuthorizer {
        let viewing = self.root().join("jf-view");
        let (jf, _) = sign_in_jellyfin(address, &viewing, USER_A, "ViewerA", "pw");
        authorizer_for(Arc::new(Mutex::new(jf)))
    }

    /// Launch without an authorizer until the queue waits for one and its
    /// document is back on disk.
    fn waiting(&self) -> (Session, Arc<FakeState>) {
        let (session, engine) = session_at(self.root());
        assert_eq!(
            session.dispatch(&Command::RestoreQueue {}),
            DispatchResult::Applied {}
        );
        assert!(wait_for(|| lock(&session.shared.state).relaunch.holding()));
        assert!(wait_for(|| pending(self.root()).exists()));
        (session, engine)
    }

    /// Launch with a client that is signed out, until its refusal arrives.
    fn refused(&self) -> (Session, Arc<FakeState>) {
        let (session, engine) = session_at(self.root());
        session.set_jellyfin_authorizer(Some(Arc::new(|_| None)));
        session.dispatch(&Command::RestoreQueue {});
        assert!(wait_for(|| !playlist(&session).items.is_empty()));
        assert_refused_with_local_row(&session, &engine, &self.local);
        assert!(pending(self.root()).exists());
        (session, engine)
    }
}

const WAITING_NOTICE: &str = "This Jellyfin title waits for its sign-in and server";

fn notices(session: &Session) -> Vec<String> {
    session
        .drain_events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Notice { text } => Some(text),
            _ => None,
        })
        .collect()
}

fn open_serial(session: &Session) -> u64 {
    lock(&session.shared.state).user_open_serial
}

fn waiting_step(action: PlaylistAction) -> Command {
    Command::Playlist { action }
}

#[test]
fn waiting_jellyfin_open_commands_keep_the_stand_in_out_of_the_engine() {
    let (saved, _, server) = SavedJellyfinQueue::new(Vec::new());
    server.join().unwrap();
    let (session, engine) = saved.refused();
    let before = playlist(&session);
    let source = before.items[0].source.clone();
    assert!(okp_core::jellyfin::is_resume_placeholder(&source.location));
    let serial = open_serial(&session);
    notices(&session);
    for command in [
        Command::Open {
            source: source.clone(),
            resume_from: None,
            audio_track: None,
            subtitle_track: None,
        },
        Command::History {
            action: HistoryAction::Open {
                source,
                resume_from: Some(30.0),
            },
        },
    ] {
        let result = session.dispatch(&command);
        assert!(no_open_forwarded(&engine), "{command:?}: {result:?}");
        assert_eq!(result, DispatchResult::NoOp {}, "{command:?}");
        assert_eq!(playlist(&session), before);
        assert_eq!(open_serial(&session), serial);
        assert_eq!(notices(&session), [WAITING_NOTICE]);
    }
}

#[test]
fn waiting_jellyfin_survives_refused_links_and_empty_launch_args() {
    let (saved, _, server) = SavedJellyfinQueue::new(Vec::new());
    server.join().unwrap();
    let (session, engine) = saved.refused();
    let before = playlist(&session);
    let serial = open_serial(&session);
    notices(&session);
    for (command, expected_notices) in [
        (
            Command::HandleLink {
                uri: "ok-player://open?nothing=1".to_owned(),
                origin: LinkOrigin::LaunchServices,
            },
            1,
        ),
        (
            Command::HandleLaunchArgs {
                args: Vec::new(),
                origin: LinkOrigin::CommandLine,
            },
            0,
        ),
    ] {
        session.dispatch(&command);
        assert_eq!(notices(&session).len(), expected_notices);
        let result = session.dispatch(&waiting_step(PlaylistAction::Jump { index: 0 }));
        assert!(no_open_forwarded(&engine), "{command:?}: {result:?}");
        assert_eq!(result, DispatchResult::NoOp {}, "{command:?}");
        assert_eq!(playlist(&session), before);
        assert_eq!(open_serial(&session), serial);
        assert_eq!(notices(&session), [WAITING_NOTICE]);
    }
}

#[test]
fn waiting_jellyfin_no_op_steps_do_not_supersede_links() {
    let (saved, _, server) = SavedJellyfinQueue::with_local_row(Vec::new(), false);
    server.join().unwrap();
    let (session, engine) = saved.waiting();
    let serial = open_serial(&session);
    for (action, expected_notices) in [
        (PlaylistAction::Jump { index: 99 }, &[][..]),
        (PlaylistAction::Next {}, &[WAITING_NOTICE][..]),
    ] {
        let command = waiting_step(action);
        assert_eq!(session.dispatch(&command), DispatchResult::NoOp {});
        assert_eq!(open_serial(&session), serial, "{command:?}");
        assert_eq!(notices(&session), expected_notices);
    }
    assert!(no_open_forwarded(&engine));
}

#[test]
fn waiting_jellyfin_play_space_and_next_each_retry_authorization() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (saved, _, server) = SavedJellyfinQueue::with_local_row(Vec::new(), false);
    server.join().unwrap();
    let (session, engine) = session_at(saved.root());
    let requests = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&requests);
    session.set_jellyfin_authorizer(Some(Arc::new(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        None
    })));
    session.dispatch(&Command::RestoreQueue {});
    assert!(wait_for(|| lock(&session.shared.state).relaunch.holding()));
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    let serial = open_serial(&session);
    notices(&session);
    for (index, command) in [
        Command::SetPaused { paused: false },
        Command::TogglePause {},
        waiting_step(PlaylistAction::Next {}),
    ]
    .iter()
    .enumerate()
    {
        assert_eq!(
            session.dispatch(command),
            DispatchResult::NoOp {},
            "{command:?}"
        );
        assert_eq!(open_serial(&session), serial, "{command:?}");
        assert_eq!(notices(&session), [WAITING_NOTICE], "{command:?}");
        assert!(
            wait_for(|| {
                let state = lock(&session.shared.state);
                state.relaunch.holding()
                    && state.relaunch.settled()
                    && requests.load(Ordering::SeqCst) == index + 2
            }),
            "{command:?} did not request fresh authorization"
        );
        assert!(no_open_forwarded(&engine), "{command:?}");
    }
}

#[test]
fn every_way_to_open_something_else_drops_the_queue_that_waits_for_jellyfin() {
    let (saved, _, server) = SavedJellyfinQueue::new(Vec::new());
    server.join().unwrap();
    let document = fs::read(pending(saved.root())).unwrap();
    let other = saved.other.to_str().unwrap().to_owned();
    let source = MediaSource::local(&saved.other);
    let link = "ok-player://open?url=https%3A%2F%2Fmedia.example.org%2Fexplicit.mp4".to_owned();
    let opens = [
        Command::Playlist {
            action: PlaylistAction::Open {
                sources: vec![source.clone()],
                subtitles: Vec::new(),
            },
        },
        Command::Playlist {
            action: PlaylistAction::OpenTitle {
                source: source.clone(),
                resume_from: None,
            },
        },
        Command::Playlist {
            action: PlaylistAction::OpenSaved {
                sources: vec![source],
                index: 0,
                youtube_titles: Vec::new(),
            },
        },
        Command::HandleLink {
            uri: link,
            origin: crate::integration::LinkOrigin::LaunchServices,
        },
        Command::HandleLaunchArgs {
            args: vec![other],
            origin: crate::integration::LinkOrigin::CommandLine,
        },
    ];
    for open in opens {
        fs::write(pending(saved.root()), &document).unwrap();
        let (session, _) = saved.waiting();
        let result = session.dispatch(&open);
        assert!(
            matches!(
                result,
                DispatchResult::Accepted { .. } | DispatchResult::Applied {}
            ),
            "{open:?}: {result:?}"
        );
        // A link is looked at first, and may be refused. The queue goes when it opens.
        assert!(wait_for(|| session.snapshot().source.is_some()), "{open:?}");
        // A crash from here on must not bring the old queue back.
        assert!(!pending(saved.root()).exists(), "{open:?}");
        // Neither must a quit in private mode, which saves nothing itself.
        session.dispatch(&private(true));
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false,
        });
        drop(session);
        assert!(!pending(saved.root()).exists(), "{open:?}");
    }
}

#[test]
fn a_step_that_plays_nothing_keeps_the_queue_that_waits_for_jellyfin() {
    let (saved, address, server) = SavedJellyfinQueue::new(vec![
        login_reply(USER_A, "ViewerA", "tok-2"),
        json!({ "Items": [jellyfin_item_row(ITEM_A, "Feature", EDITION_A)] }),
    ]);
    let (session, engine) = saved.waiting();
    for action in [
        PlaylistAction::Next {},
        PlaylistAction::Previous {},
        PlaylistAction::Jump { index: 1 },
    ] {
        assert_eq!(
            session.dispatch(&Command::Playlist { action }),
            DispatchResult::NoOp {}
        );
    }
    assert!(pending(saved.root()).exists());
    session.set_jellyfin_authorizer(Some(saved.signed_in(&address)));
    assert!(wait_for(|| session.snapshot().status == Status::Opening));
    loaded(&engine, 180.0);
    assert!(wait_for(|| session.snapshot().status == Status::Paused));
    assert_eq!(session.snapshot().time_pos, Some(77.0));
    drop(session);
    server.join().unwrap();
}

#[test]
fn a_refused_queue_offers_its_other_rows_and_resumes_on_a_launch_that_can_authorize_it() {
    let (saved, address, server) = SavedJellyfinQueue::new(vec![
        login_reply(USER_A, "ViewerA", "tok-2"),
        json!({ "Items": [jellyfin_item_row(ITEM_A, "Feature", EDITION_A)] }),
    ]);
    // Quitting without playing anything keeps the queue, launch after launch.
    for _ in 0..2 {
        let (session, engine) = saved.refused();
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false,
        });
        assert!(no_open_forwarded(&engine));
        drop(session);
        assert_eq!(saved_jellyfin_items(saved.root()), vec![ITEM_A.to_owned()]);
    }
    let (session, engine) = session_at(saved.root());
    session.set_jellyfin_authorizer(Some(saved.signed_in(&address)));
    session.dispatch(&Command::RestoreQueue {});
    assert!(wait_for(|| session.snapshot().status == Status::Opening));
    loaded(&engine, 180.0);
    assert!(wait_for(|| session.snapshot().status == Status::Paused));
    assert_eq!(session.snapshot().time_pos, Some(77.0));
    assert!(!pending(saved.root()).exists());
    drop(session);
    server.join().unwrap();
}

#[test]
fn playing_another_row_of_a_refused_queue_takes_over_from_the_saved_one() {
    let (saved, _, server) = SavedJellyfinQueue::new(Vec::new());
    server.join().unwrap();
    let (session, engine) = saved.refused();
    // The unavailable row itself only fails, so the saved queue stays.
    session.dispatch(&Command::Playlist {
        action: PlaylistAction::Jump { index: 0 },
    });
    assert!(pending(saved.root()).exists());
    assert!(matches!(
        session.dispatch(&Command::Playlist {
            action: PlaylistAction::Next {},
        }),
        DispatchResult::Accepted { .. }
    ));
    assert!(!pending(saved.root()).exists());
    report_loaded(&session, &engine);
    assert_eq!(
        session.snapshot().source,
        Some(MediaSource::local(&saved.local))
    );
    // The next quit saves the queue as it plays now, with both rows.
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    let doc: Value =
        serde_json::from_str(&fs::read_to_string(pending(saved.root())).unwrap()).unwrap();
    assert_eq!(doc["index"], 1);
    assert_eq!(saved_jellyfin_items(saved.root()), vec![ITEM_A.to_owned()]);
}

#[test]
fn a_late_authorizer_makes_restored_rows_playable_without_touching_what_plays() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let viewing = root.join("jf-view");
    fs::create_dir_all(&viewing).unwrap();
    let (address, server) = spawn_mock_jellyfin(vec![
        login_reply(USER_A, "ViewerA", "tok-1"),
        json!({ "Items": [
            jellyfin_item_row(ITEM_A, "Feature", EDITION_A),
            jellyfin_item_row(ITEM_B, "Encore", EDITION_B),
        ] }),
        login_reply(USER_A, "ViewerA", "tok-2"),
        // The second item is gone from the server by now.
        json!({ "Items": [jellyfin_item_row(ITEM_A, "Feature", EDITION_A)] }),
    ]);
    let (mut jf, profile) = sign_in_jellyfin(&address, &viewing, USER_A, "ViewerA", "pw");
    let streams = prepare_and_activate(
        &mut jf,
        &profile,
        &[(ITEM_A, EDITION_A), (ITEM_B, EDITION_B)],
    );
    let local = root.join("current.flac");
    fs::write(&local, b"local").unwrap();
    quit_on(
        root,
        vec![
            url_source(&streams[0]),
            MediaSource::local(&local),
            url_source(&streams[1]),
        ],
        1,
    );
    drop(jf);

    let (session, engine) = session_at(root);
    session.dispatch(&Command::RestoreQueue {});
    assert!(wait_for(|| session.snapshot().status == Status::Opening));
    loaded(&engine, 180.0);
    assert!(wait_for(|| session.snapshot().status == Status::Paused));
    let unavailable = |session: &Session| -> Vec<bool> {
        playlist(session)
            .items
            .iter()
            .map(|row| okp_core::jellyfin::is_unavailable_playlist_stream(&row.source.location))
            .collect()
    };
    assert_eq!(unavailable(&session), [true, false, true]);
    // A client that is signed out changes nothing, and does not use up the
    // chance of a later sign-in.
    session.set_jellyfin_authorizer(Some(Arc::new(|_| None)));
    let opens = engine.forwarded().len();

    let (jf2, _) = sign_in_jellyfin(&address, &viewing, USER_A, "ViewerA", "pw");
    let jf2 = Arc::new(Mutex::new(jf2));
    session.set_jellyfin_authorizer(Some(authorizer_for(Arc::clone(&jf2))));
    assert!(wait_for(|| unavailable(&session) == [false, false, true]));
    let list = playlist(&session);
    assert_eq!(list.current_index, Some(1));
    assert_eq!(list.items[0].title, "Feature");
    assert_eq!(session.snapshot().source, Some(MediaSource::local(&local)));
    assert_eq!(session.snapshot().status, Status::Paused);
    assert_eq!(engine.forwarded().len(), opens);
    // Installing it again asks the server for nothing: a second grant would
    // revoke the streams in the queue.
    let asked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let again = Arc::clone(&asked);
    session.set_jellyfin_authorizer(Some(Arc::new(move |_| {
        again.store(true, std::sync::atomic::Ordering::SeqCst);
        None
    })));
    std::thread::sleep(Duration::from_millis(50));
    assert!(!asked.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(playlist(&session), list);

    // The authorized row opens, and the queue is saved whole on quit.
    assert!(matches!(
        session.dispatch(&Command::Playlist {
            action: PlaylistAction::Previous {},
        }),
        DispatchResult::Accepted { .. }
    ));
    assert_eq!(
        session.snapshot().source,
        Some(list.items[0].source.clone())
    );
    report_loaded(&session, &engine);
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    assert_eq!(
        saved_jellyfin_items(root),
        vec![ITEM_A.to_owned(), ITEM_B.to_owned()]
    );
    drop(session);
    drop(jf2);
    server.join().unwrap();
}

#[test]
fn a_quit_saves_the_waiting_queue_even_if_its_document_never_got_back_on_disk() {
    let (saved, _, server) = SavedJellyfinQueue::new(Vec::new());
    server.join().unwrap();
    let (session, _) = saved.waiting();
    // As after a failed write, or a quit before the worker wrote it.
    fs::remove_file(pending(saved.root())).unwrap();
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    drop(session);
    assert_eq!(saved_jellyfin_items(saved.root()), vec![ITEM_A.to_owned()]);
}

/// #1678: the queue waits for Jellyfin, and one of its files goes to the Trash. The document of
/// a queue that this launch then gives up is the only thing the next one has.
#[test]
fn a_file_in_the_trash_does_not_come_back_with_a_queue_that_was_given_up() {
    let (saved, _, server) = SavedJellyfinQueue::new(Vec::new());
    server.join().unwrap();
    let root = saved.root().to_owned();
    let [gone, stays] = ["gone.flac", "stays.flac"].map(|name| {
        let path = root.join(name);
        fs::write(&path, b"local").unwrap();
        path
    });
    // The rows around the Jellyfin one, as a quit would have written them.
    let mut queue = queue_resume::claim(&root)
        .unwrap()
        .unwrap()
        .1
        .read()
        .unwrap()
        .unwrap();
    queue
        .entries
        .extend([&gone, &stays].map(|path| queue_resume::Entry::Local(path.clone())));
    let _ = queue_resume::clear(&root);
    queue_resume::save(&root, &queue).unwrap();
    let document = fs::read(pending(&root)).unwrap();
    for written in [true, false] {
        for private_first in [false, true] {
            fs::write(pending(&root), &document).unwrap();
            let (session, _) = session_at(&root);
            session.dispatch(&Command::RestoreQueue {});
            assert!(wait_for(|| {
                let state = lock(&session.shared.state);
                !state.relaunch.reading() && state.relaunch.holding()
            }));
            assert!(wait_for(|| pending(&root).exists()));
            if !written {
                // As when the worker has not come to it yet.
                fs::remove_file(pending(&root)).unwrap();
            }
            if private_first {
                session.dispatch(&private(true));
            }
            trash(&session, MediaSource::local(&gone));
            session.dispatch(&private(true));
            assert!(wait_for(|| pending(&root).exists()));
            session.dispatch(&Command::CloseForQuit {
                queue_incomplete: false,
            });
            drop(session);
            let kept = fs::read_to_string(pending(&root)).unwrap();
            assert!(
                kept.contains("stays.flac") && !kept.contains("gone.flac"),
                "written: {written}, private first: {private_first}: {kept}"
            );
        }
    }
}

#[test]
fn a_discarded_queue_does_not_come_back_from_a_write_that_was_still_running() {
    let (saved, _, server) = SavedJellyfinQueue::new(Vec::new());
    server.join().unwrap();
    let document = fs::read(pending(saved.root())).unwrap();
    for _ in 0..20 {
        fs::write(pending(saved.root()), &document).unwrap();
        // The worker asks the authorizer only after it has put the document back.
        let (written, written_rx) = std::sync::mpsc::channel();
        let (session, _) = session_at(saved.root());
        session.set_jellyfin_authorizer(Some(Arc::new(move |_| {
            let _ = written.send(());
            None
        })));
        session.dispatch(&Command::RestoreQueue {});
        assert!(wait_for(|| lock(&session.shared.state).relaunch.waits()));
        session.dispatch(&Command::DiscardQueueResume {});
        written_rx.recv_timeout(WAIT_LIMIT).unwrap();
        assert!(!pending(saved.root()).exists());
    }
}

#[test]
fn an_authorizer_is_asked_whenever_it_arrives_during_the_relaunch() {
    let (saved, _, server) = SavedJellyfinQueue::new(Vec::new());
    server.join().unwrap();
    let document = fs::read(pending(saved.root())).unwrap();
    // Cover the read, the write-back and the wait that follows them.
    for step in 0..40 {
        fs::write(pending(saved.root()), &document).unwrap();
        let (session, _) = session_at(saved.root());
        session.dispatch(&Command::RestoreQueue {});
        std::thread::sleep(Duration::from_micros(step * 250));
        let (asked, asked_rx) = std::sync::mpsc::channel();
        session.set_jellyfin_authorizer(Some(Arc::new(move |_| {
            let _ = asked.send(());
            None
        })));
        assert!(
            asked_rx.recv_timeout(WAIT_LIMIT).is_ok(),
            "never asked when installed after {} us",
            step * 250
        );
    }
}

#[test]
fn review_1667_two_failed_retries_leave_the_restored_document() {
    let (saved, address, server) = SavedJellyfinQueue::new(vec![
        login_reply(USER_A, "ViewerA", "tok-2"),
        json!({"Items":[]}),
    ]);
    let (session, engine) = session_at(saved.root());
    session.set_jellyfin_authorizer(Some(saved.signed_in(&address)));
    session.dispatch(&Command::RestoreQueue {});
    assert!(wait_for(|| !playlist(&session).items.is_empty()));
    assert_refused_with_local_row(&session, &engine, &saved.local);
    server.join().unwrap();
    for _ in 0..2 {
        session.dispatch(&Command::Playlist {
            action: PlaylistAction::Jump { index: 0 },
        });
        let item = lock(&session.shared.state)
            .machine
            .machine()
            .snapshot()
            .source
            .clone();
        let Some(PlaylistItem::Url(url)) = item else {
            panic!("expected a saved row")
        };
        assert!(okp_core::jellyfin::DirectStream::open(&url).is_none());
        fail(&session, &engine);
    }
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    drop(session);
    assert_eq!(saved_jellyfin_items(saved.root()), vec![ITEM_A.to_owned()]);
}
