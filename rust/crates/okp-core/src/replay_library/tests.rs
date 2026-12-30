use super::*;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;

fn test_client(server: &TcpListener, cancel: Arc<AtomicBool>) -> Client {
    Client::connect(
        &format!("http://{}", server.local_addr().unwrap()),
        "test-token",
        cancel,
        true,
    )
    .unwrap()
}

fn request(stream: &mut TcpStream) -> (String, Vec<u8>) {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut reader = BufReader::new(stream);
    let mut headers = String::new();
    loop {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        headers.push_str(&line.to_ascii_lowercase());
    }
    assert!(headers.contains("authorization: bearer test-token\r\n"));
    let length = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .map_or(0, |value| value.parse().unwrap());
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    (headers, body)
}

fn reply(stream: &mut TcpStream, json: &str) {
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
        json.len()
    )
    .unwrap();
}

fn id() -> VideoId {
    VideoId::from_url("https://youtu.be/abcdefghijk?t=20").unwrap()
}

#[test]
fn private_client_makes_no_requests() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = test_client(&server, Arc::new(AtomicBool::new(true)));
    assert_eq!(client.list(), Err(Error::Private));
    assert_eq!(client.get(&id()), Err(Error::Private));
    assert_eq!(
        client.request_copy(&id(), None, &Metadata::default()),
        Err(Error::Private)
    );
    assert_eq!(
        client.upload(&id(), "video/mp4", 0, "", &[][..]),
        Err(Error::Private)
    );
    assert_eq!(client.progress(&id(), 1000), Err(Error::Private));
    assert_eq!(client.save(&id()), Err(Error::Private));
    assert_eq!(client.delete(&id()), Err(Error::Private));
    server.set_nonblocking(true).unwrap();
    assert_eq!(
        server.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
}

#[test]
fn unavailable_service_has_no_playback_target() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = test_client(&server, Arc::new(AtomicBool::new(false)));
    drop(server);
    assert_eq!(client.get(&id()), Err(Error::Unavailable));
}

#[test]
fn interrupted_transfer_can_be_replayed_with_the_same_id_and_checksum() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = test_client(&server, Arc::new(AtomicBool::new(false)));
    let ready = r#"{"id":"abcdefghijk","state":"ready","file_url":"/v1/videos/abcdefghijk/file","position_ms":70321}"#;
    let body = b"fixture";
    let hash: String = Sha256::digest(body)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let expected_hash = hash.clone();
    let worker = thread::spawn(move || {
        for attempt in 0..5 {
            let (mut stream, _) = server.accept().unwrap();
            let (headers, request_body) = request(&mut stream);
            if attempt < 2 {
                assert!(headers.starts_with("post /v1/videos "));
                let json: serde_json::Value = serde_json::from_slice(&request_body).unwrap();
                assert_eq!(json["url"], "https://www.youtube.com/watch?v=abcdefghijk");
                reply(
                    &mut stream,
                    r#"{"id":"abcdefghijk","state":"needs_upload"}"#,
                );
            } else {
                assert!(headers.starts_with("put /v1/videos/abcdefghijk/file "));
                assert!(headers.contains(&format!("x-content-sha256: {expected_hash}\r\n")));
                assert_eq!(request_body, body);
                if attempt != 2 {
                    reply(&mut stream, ready);
                } // The connection closed before the client received a response.
            }
        }
    });
    for _ in 0..2 {
        assert!(
            client
                .request_copy(&id(), Some(1080), &Metadata::default())
                .unwrap()
                .needs_upload()
        );
    }
    assert_eq!(
        client.upload(&id(), "video/mp4", 7, &hash, &body[..]),
        Err(Error::Unavailable)
    );
    for _ in 0..2 {
        let record = client
            .upload(&id(), "video/mp4", 7, &hash, &body[..])
            .unwrap();
        assert_eq!(record.position_ms, 70321);
        assert_eq!(
            record.file_url.as_deref(),
            Some("/v1/videos/abcdefghijk/file")
        );
    }
    worker.join().unwrap();
}

#[test]
fn only_a_public_download_can_be_uploaded_even_with_public_video_metadata() {
    use crate::media_download::{DownloadJobId, DownloadedMedia};
    use crate::replay_handoff::{CachedMediaMetadata, compute_content_fingerprint};

    let folder = tempfile::tempdir().unwrap();
    let video = id();
    let url = video.watch_url();
    let bytes = concat!(
        "\x00\x00\x00\x18ftypisom\x00\x00\x00\x00isomiso2",
        "\x00\x00\x00\x20moov\x00\x00\x00\x18mvhd",
        "\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00",
        "\x00\x00\x00\x0fmdatsamples",
    )
    .as_bytes();
    let make_copy = |public| {
        let name = if public { "public" } else { "isolated" };
        let cache = ReplayCache::open(folder.path().join(name), 1024).unwrap();
        let mut stage = cache.begin_download(&url, DownloadJobId(1)).unwrap();
        stage.record_public_download(public);
        let path = stage.download_target().staging_directory.join("media.mp4");
        std::fs::write(&path, bytes).unwrap();
        let fingerprint = compute_content_fingerprint(&path).unwrap();
        cache
            .complete_download_with_metadata(
                stage,
                DownloadedMedia::new(path, bytes.len() as u64).unwrap(),
                1,
                Some(fingerprint),
                Some(CachedMediaMetadata {
                    availability: Some("public".to_owned()),
                    video_id: Some("abcdefghijk".to_owned()),
                    container_verified: true,
                    verified_duration_ms: Some(8_000),
                    has_video: Some(true),
                    has_audio: Some(false),
                    ..CachedMediaMetadata::default()
                }),
            )
            .unwrap();
        cache
    };
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = test_client(&server, Arc::new(AtomicBool::new(false)));
    let isolated_cache = make_copy(false);
    assert_eq!(
        client.upload_cached(&video, &isolated_cache, None),
        Ok(None)
    );
    server.set_nonblocking(true).unwrap();
    assert_eq!(
        server.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    server.set_nonblocking(false).unwrap();

    let public_cache = make_copy(true);
    let worker = thread::spawn(move || {
        let (mut stream, _) = server.accept().unwrap();
        let (header, payload) = request(&mut stream);
        assert!(header.starts_with("put /v1/videos/abcdefghijk/file "));
        assert_eq!(payload, bytes);
        reply(&mut stream, r#"{"id":"abcdefghijk","state":"ready"}"#);
    });
    assert!(
        client
            .upload_cached(&video, &public_cache, None)
            .unwrap()
            .is_some()
    );
    worker.join().unwrap();
}

#[test]
fn only_observed_playback_time_counts() {
    let mut watch = WatchTime::default();
    let second = Duration::from_secs(1);
    assert!(!watch.sample(Duration::ZERO, true));
    for _ in 0..59 {
        assert!(!watch.sample(second, true));
    }
    assert!(!watch.sample(second, false));
    assert!(!watch.sample(Duration::from_secs(200), true));
    assert!(watch.sample(second, true));
}

#[test]
#[ignore = "requires the replay service and a synthetic video fixture"]
fn replay_service_roundtrip() {
    let endpoint = std::env::var("OKP_REPLAY_TEST_ENDPOINT").unwrap();
    let fixture = std::fs::read(std::env::var_os("OKP_REPLAY_TEST_MP4").unwrap()).unwrap();
    let client = |token: &str| {
        Client::connect(&endpoint, token, Arc::new(AtomicBool::new(false)), true).unwrap()
    };
    let desktop = client("synthetic-desktop-device-token-123456");
    let television = client("synthetic-tv-device-token-123456789");
    let id = id();
    desktop.delete(&id).unwrap();
    let requested = desktop
        .request_copy(
            &id,
            Some(720),
            &Metadata {
                title: Some("Replay fixture".to_owned()),
                channel: Some("Test channel".to_owned()),
                published_at: Some("2024-01-15".to_owned()),
                chapters: vec![Chapter {
                    start_ms: 0,
                    title: "Start".to_owned(),
                }],
                ..Metadata::default()
            },
        )
        .unwrap();
    assert_eq!(requested.id, id);
    let await_state = |state: State| {
        for _ in 0..100 {
            let record = desktop.get(&id).unwrap().unwrap();
            if record.state == state {
                return record;
            }
            thread::sleep(Duration::from_millis(100));
        }
        panic!("service did not reach {state:?}");
    };
    let pending = await_state(State::NeedsUpload);
    let first_revision = pending.progress_revision.unwrap();
    let desktop_update = desktop
        .conditional_progress(&id, 1_000, first_revision)
        .unwrap();
    assert_ne!(desktop_update.progress_revision, Some(first_revision));
    let hash: String = Sha256::digest(&fixture)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let address = endpoint.strip_prefix("http://").unwrap();
    let mut broken = TcpStream::connect(address).unwrap();
    write!(
        broken,
        "PUT {} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer synthetic-desktop-device-token-123456\r\nContent-Length: {}\r\nContent-Type: video/mp4\r\nX-Content-SHA256: {hash}\r\n\r\n",
        id.file_path(), fixture.len()
    ).unwrap();
    broken.write_all(&fixture[..16]).unwrap();
    await_state(State::Uploading);
    drop(broken);
    await_state(State::NeedsUpload);
    desktop
        .upload(&id, "video/mp4", fixture.len() as u64, &hash, &fixture[..])
        .unwrap();
    await_state(State::Ready);
    desktop
        .upload(&id, "video/mp4", fixture.len() as u64, &hash, &fixture[..])
        .unwrap();
    let collection = television.list().unwrap();
    assert_eq!(collection.len(), 1);
    assert_eq!(collection[0].position_ms, 1_000);
    let mut reply = television
        .agent
        .get(format!("{endpoint}{}", id.file_path()))
        .header("Authorization", television.authorization.clone())
        .header("Range", "bytes=0-15")
        .call()
        .unwrap();
    assert_eq!(reply.status(), 206);
    let mut prefix = Vec::new();
    reply
        .body_mut()
        .as_reader()
        .read_to_end(&mut prefix)
        .unwrap();
    assert_eq!(&prefix, &fixture[..16]);
    let television_revision = collection[0].progress_revision.unwrap();
    television
        .conditional_progress(&id, 1_750, television_revision)
        .unwrap();
    assert!(matches!(
        desktop.conditional_progress(&id, 1_250, television_revision),
        Err(Error::Status(409))
    ));
    assert_eq!(desktop.get(&id).unwrap().unwrap().position_ms, 1_750);
    assert_eq!(desktop.save(&id).unwrap().state, State::Saved);
    assert_eq!(television.get(&id).unwrap().unwrap().state, State::Saved);
    desktop.delete(&id).unwrap();
    desktop.delete(&id).unwrap();
    assert!(television.list().unwrap().is_empty());
}

#[test]
fn a_position_write_carries_its_expected_revision_and_detects_conflicts() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = test_client(&server, Arc::new(AtomicBool::new(false)));
    let worker = thread::spawn(move || {
        for revision in [4, 5] {
            let (mut stream, _) = server.accept().unwrap();
            let (headers, payload) = request(&mut stream);
            assert!(headers.starts_with("put /v1/videos/abcdefghijk/progress "));
            let json: serde_json::Value = serde_json::from_slice(&payload).unwrap();
            assert_eq!(json["expected_revision"], revision);
            assert_eq!(json["position_ms"], 70000);
            if revision == 4 {
                reply(
                    &mut stream,
                    r#"{"id":"abcdefghijk","state":"ready","position_ms":70000,"progress_revision":5}"#,
                );
            } else {
                stream
                    .write_all(
                        b"HTTP/1.1 409 Conflict\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .unwrap();
            }
        }
    });
    assert_eq!(
        client
            .conditional_progress(&id(), 70_000, 4)
            .unwrap()
            .progress_revision,
        Some(5)
    );
    assert_eq!(
        client.conditional_progress(&id(), 70_000, 5),
        Err(Error::Status(409))
    );
    worker.join().unwrap();
}

#[test]
fn lost_reply_adopts_only_the_devices_own_position() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = test_client(&server, Arc::new(AtomicBool::new(false)));
    let worker = thread::spawn(move || {
        let (mut socket, _) = server.accept().unwrap();
        let (_, payload) = request(&mut socket);
        let sent: serde_json::Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!(sent["position_ms"], 60_000);
        assert_eq!(sent["expected_revision"], 3);
        drop(socket);
        for (revision, position) in [(4, 60_000), (5, 90_000)] {
            let (mut socket, _) = server.accept().unwrap();
            assert!(request(&mut socket).0.starts_with("get "));
            reply(
                &mut socket,
                &serde_json::json!({
                    "id": "abcdefghijk", "state": "ready",
                    "position_ms": position, "progress_revision": revision,
                })
                .to_string(),
            );
        }
    });
    let mut cursor = ProgressCursor::new(3);
    let revision = cursor.attempt(60_000);
    assert!(
        client
            .conditional_progress(&id(), 60_000, revision)
            .is_err()
    );
    assert!(cursor.reconcile(&client.get(&id()).unwrap().unwrap()));
    assert_eq!(cursor.revision(), 4);
    assert!(!cursor.reconcile(&client.get(&id()).unwrap().unwrap()));
    worker.join().unwrap();
}
