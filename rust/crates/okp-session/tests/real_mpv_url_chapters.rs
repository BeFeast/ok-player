//! A page URL resolved through `yt-dlp` plays with the page's own chapters (the
//! "In this video" sections of a YouTube video), over the real libmpv engine.
//! The resolved stream URL carries no chapters; the session hands libmpv the
//! ones `yt-dlp` reported. A fake `yt-dlp` points at a local HTTP server.
#![cfg(unix)]

mod common;

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::thread;

use common::{engine_lock, headless_config, wait_for, write_two_audio_fixture};
use okp_core::url_resolver::UrlResolverMode;
use okp_session::Session;
use okp_session::protocol::{
    ChaptersView, Command, DispatchResult, MediaSource, Query, QueryResult, SourceKind,
};
use okp_test_fixtures::unique_temp_dir;

const PAGE: &str = "https://www.youtube.com/watch?v=fixture01";

/// Serve `body` to every request on a loopback port until the process exits.
fn serve(body: Vec<u8>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a loopback port");
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let body = body.clone();
            thread::spawn(move || {
                let mut request = [0u8; 4096];
                let _ = stream.read(&mut request);
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            });
        }
    });
    port
}

fn fake_yt_dlp(dir: &Path, json: &str) -> String {
    let path = dir.join("yt-dlp");
    fs::write(&path, format!("#!/bin/sh\ncat <<'JSON'\n{json}\nJSON\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path.to_string_lossy().into_owned()
}

fn chapters_view(session: &Session) -> ChaptersView {
    match session.query(&Query::Chapters {}) {
        QueryResult::Chapters { view } => view,
        other => panic!("expected ChaptersView, got {other:?}"),
    }
}

#[test]
fn a_resolved_page_plays_with_the_chapters_yt_dlp_reported() {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-session-url-chapters");
    write_two_audio_fixture(root.path());
    let port = serve(fs::read(root.path().join("first.wav")).unwrap());
    let tool = fake_yt_dlp(
        root.path(),
        &format!(
            r#"{{"title":"Fixture talk","duration":2,"url":"http://127.0.0.1:{port}/talk.wav",
                "chapters":[{{"start_time":0,"end_time":1,"title":"Бумажуля; вступление"}},
                            {{"start_time":1,"end_time":2,"title":"Second = last"}}]}}"#
        ),
    );

    let session = Session::new(&headless_config(root.path())).expect("libmpv starts");
    assert_eq!(
        session.dispatch(&Command::ConfigureUrlResolver {
            mode: UrlResolverMode::Executable,
            executable: Some(tool),
            timeout_ms: None,
        }),
        DispatchResult::Applied {}
    );
    assert!(matches!(
        session.dispatch(&Command::Open {
            source: MediaSource {
                kind: SourceKind::Url,
                location: PAGE.to_owned(),
                path_bytes: None,
            },
            resume_from: None,
            audio_track: None,
            subtitle_track: None,
        }),
        DispatchResult::Accepted { .. }
    ));

    assert!(
        wait_for(|| session.snapshot().chapters.len() == 2),
        "libmpv never reported the page's chapters: {:?}",
        session.snapshot()
    );
    let view = chapters_view(&session);
    let rows: Vec<(f64, &str)> = view
        .chapters
        .iter()
        .map(|row| (row.time, row.title.as_str()))
        .collect();
    assert_eq!(
        rows,
        vec![(0.0, "Бумажуля; вступление"), (1.0, "Second = last")]
    );
    assert!(
        view.markers.is_empty(),
        "chapters replace the interval markers"
    );
    let snap = session.snapshot();
    assert_eq!(
        snap.frame_source.as_deref(),
        Some(format!("http://127.0.0.1:{port}/talk.wav").as_str()),
        "resolved URL playback exposes the stream URL as frame_source"
    );
}
