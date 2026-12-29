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
        let (url, _) = client.playback(&record).unwrap();
        assert!(url.ends_with("/v1/videos/abcdefghijk/file"));
        let mut malicious = record;
        malicious.file_url = Some("//another.example/file".to_owned());
        assert!(client.playback(&malicious).is_none());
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
