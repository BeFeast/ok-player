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
        let url = client.playback_url(&record).unwrap();
        assert!(url.ends_with("/v1/videos/abcdefghijk/file"));
        let mut malicious = record;
        malicious.file_url = Some("//another.example/file".to_owned());
        assert!(client.playback_url(&malicious).is_none());
    }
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
    let stream = PlaybackStream::open(&television, &collection[0]).unwrap();
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(5)))
            .build(),
    );
    let mut reply = agent
        .get(stream.url())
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
    assert_eq!(prefix.len(), 16);
    assert_eq!(&prefix[4..8], b"ftyp");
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
fn completed_positions_restart_without_resetting_short_video_progress() {
    assert_eq!(resume_position(70_000, Some(100_000)), 70_000);
    assert_eq!(resume_position(99_000, Some(100_000)), 0);
    assert_eq!(resume_position(1_000, Some(2_000)), 1_000);
    assert_eq!(resume_position(99_000, None), 99_000);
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
fn a_complete_new_range_clears_an_earlier_interruption() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = test_client(&server, Arc::new(AtomicBool::new(false)));
    let worker = thread::spawn(move || {
        let (mut socket, _) = server.accept().unwrap();
        let (headers, _) = request(&mut socket);
        assert!(headers.contains("range: bytes=0-15"));
        socket.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Length: 16\r\nContent-Range: bytes 0-15/64\r\nConnection: close\r\n\r\npart").unwrap();
        drop(socket);

        let (mut socket, _) = server.accept().unwrap();
        let (headers, _) = request(&mut socket);
        assert!(headers.contains("range: bytes=16-19"));
        socket.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Length: 4\r\nContent-Range: bytes 16-19/64\r\nConnection: close\r\n\r\nnext").unwrap();
    });
    let video = Video {
        id: id(),
        state: State::Ready,
        metadata: Metadata::default(),
        position_ms: 0,
        file_url: Some(id().file_path()),
        error: None,
        progress_revision: Some(0),
    };
    let stream = PlaybackStream::open(&client, &video).unwrap();
    let mut reply = ureq::get(stream.url())
        .header("Range", "bytes=0-15")
        .call()
        .unwrap();
    let _ = reply.body_mut().as_reader().read_to_end(&mut Vec::new());
    assert!(stream.interrupted());
    let mut reply = ureq::get(stream.url())
        .header("Range", "bytes=16-19")
        .call()
        .unwrap();
    let mut bytes = Vec::new();
    reply
        .body_mut()
        .as_reader()
        .read_to_end(&mut bytes)
        .unwrap();
    assert_eq!(bytes, b"next");
    assert!(!stream.interrupted());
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
