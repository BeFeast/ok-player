mod common;

use common::{WAIT_LIMIT, engine_lock, headless_config, wait_for};
use okp_session::Session;
use okp_session::protocol::{Command, MediaSource, Status};
use okp_test_fixtures::unique_temp_dir;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::mpsc;

fn film() -> Vec<u8> {
    let mut bytes = b"YUV4MPEG2 W64 H36 F25:1 Ip A1:1 C420jpeg\n".to_vec();
    for _ in 0..50 {
        bytes.extend_from_slice(b"FRAME\n");
        bytes.extend(std::iter::repeat_n(128, 64 * 36 * 3 / 2));
    }
    bytes
}

fn open(session: &Session, source: MediaSource) {
    session.dispatch(&Command::Open {
        source,
        resume_from: None,
        audio_track: None,
        subtitle_track: None,
    });
}

fn presented_paused(session: &Session, source: &MediaSource) -> bool {
    let now = session.snapshot();
    now.source.as_ref() == Some(source)
        && now.status == Status::Paused
        && now.video.is_some()
        && now.presented
}

#[test]
fn pause_right_after_open_of_another_local_film() {
    let _lock = engine_lock();
    let root = unique_temp_dir("okp-pause-open");
    let first = root.path().join("first.y4m");
    let next = root.path().join("next.y4m");
    std::fs::write(&first, film()).unwrap();
    std::fs::write(&next, film()).unwrap();
    let first = MediaSource::local(&first);
    let next = MediaSource::local(&next);
    let rounds =
        std::env::var("OKP_PAUSE_OPEN_ROUNDS").map_or(1, |value| value.parse::<usize>().unwrap());
    let mut failed = 0;
    for round in 0..rounds {
        let session = Session::new(&headless_config(root.path())).unwrap();
        open(&session, first.clone());
        assert!(wait_for(|| presented_paused(&session, &first)));
        session.dispatch(&Command::SetPaused { paused: false });
        open(&session, next.clone());
        session.dispatch(&Command::SetPaused { paused: true });
        assert!(wait_for(
            || presented_paused(&session, &next) || session.snapshot().status == Status::Ended
        ));
        if !presented_paused(&session, &next) {
            failed += 1;
            eprintln!("round {round}: {:?}", session.snapshot());
        }
    }
    assert_eq!(failed, 0, "{failed}/{rounds} pauses lost");
    eprintln!("{rounds}/{rounds} pauses held");
}

#[test]
fn pause_while_the_next_film_is_waiting_for_its_bytes() {
    let _lock = engine_lock();
    let root = unique_temp_dir("okp-pause-open-delayed");
    let first = root.path().join("first.y4m");
    std::fs::write(&first, film()).unwrap();
    let first = MediaSource::local(&first);
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let next = MediaSource::url(format!(
        "http://{}/next.y4m",
        listener.local_addr().unwrap()
    ));
    let (requested, request) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let server = std::thread::spawn(move || {
        let mut accepted = None;
        assert!(wait_for(|| {
            accepted = listener.accept().ok();
            accepted.is_some()
        }));
        let (mut stream, _) = accepted.unwrap();
        stream.set_read_timeout(Some(WAIT_LIMIT)).unwrap();
        stream.set_write_timeout(Some(WAIT_LIMIT)).unwrap();
        let mut reader = BufReader::new(&stream);
        loop {
            let mut line = String::new();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
        }
        requested.send(()).unwrap();
        released.recv_timeout(WAIT_LIMIT).unwrap();
        let bytes = film();
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            bytes.len()
        )
        .unwrap();
        stream.write_all(&bytes).unwrap();
    });
    let session = Session::new(&headless_config(root.path())).unwrap();
    open(&session, first.clone());
    assert!(wait_for(|| presented_paused(&session, &first)));
    session.dispatch(&Command::SetPaused { paused: false });
    open(&session, next.clone());
    request.recv_timeout(WAIT_LIMIT).unwrap();
    assert_eq!(session.snapshot().status, Status::Opening);
    assert!(!session.snapshot().presented);
    session.dispatch(&Command::SetPaused { paused: true });
    release.send(()).unwrap();
    server.join().unwrap();
    assert!(
        wait_for(|| presented_paused(&session, &next) || session.snapshot().status == Status::Ended)
            && presented_paused(&session, &next),
        "{:?}",
        session.snapshot()
    );
    let at = session.snapshot().time_pos.unwrap();
    assert!(at <= 0.08, "did not pause at the start: {at}");
    session.dispatch(&Command::SetPaused { paused: false });
    assert!(wait_for(|| {
        let now = session.snapshot();
        now.status == Status::Playing && now.time_pos.is_some_and(|pos| pos > at + 0.1)
    }));
}
