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
                let Ok(read) = stream.read(&mut request) else {
                    return;
                };
                // libavformat needs a seekable input to determine the
                // duration of raw video, a requirement for VOD replay.
                let offset = String::from_utf8_lossy(&request[..read])
                    .lines()
                    .find_map(|line| line.strip_prefix("Range: bytes="))
                    .and_then(|r| r.split_once('-'))
                    .and_then(|(start, _)| start.parse::<usize>().ok())
                    .filter(|start| *start < body.len());
                let (status, range) = match offset {
                    Some(start) => (
                        "206 Partial Content",
                        format!(
                            "Content-Range: bytes {start}-{}/{}\r\n",
                            body.len() - 1,
                            body.len()
                        ),
                    ),
                    None => ("200 OK", String::new()),
                };
                let content_type = if body.starts_with(b"YUV4MPEG2") {
                    "video/x-raw-yuv"
                } else {
                    "audio/wav"
                };
                let body = &body[offset.unwrap_or(0)..];
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nAccept-Ranges: bytes\r\n{range}Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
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
}

#[test]
fn completion_supplies_distinct_chapter_frames_without_reopening_the_stream() {
    use okp_session::protocol::{
        Event, HistoryAction, ReplayCacheAction, ReplayCacheSourceState, Status,
    };

    let _engine = engine_lock();
    let root = unique_temp_dir("okp-session-url-frame-source");
    // Four seconds of raw frames with two visibly different scenes. The
    // stream and the file written by the downloader contain the same bytes.
    let mut bytes = b"YUV4MPEG2 W64 H36 F10:1 Ip A1:1 C420jpeg\n".to_vec();
    for i in 0..40 {
        bytes.extend_from_slice(b"FRAME\n");
        bytes.extend(std::iter::repeat_n(
            if i < 20 { 40u8 } else { 210u8 },
            64 * 36,
        ));
        bytes.extend_from_slice(&[128; 64 * 36 / 2]);
    }
    fs::write(root.path().join("talk.y4m"), &bytes).unwrap();
    let port = serve(bytes);
    let tool = root.path().join("yt-dlp");
    let script = format!(
        r#"#!/bin/sh
set -eu
while [ "$#" -gt 0 ]; do
    case "$1" in
        --dump-single-json)
            cat <<'JSON'
{{"id":"fixture01","title":"Talk","availability":"public","is_live":false,"duration":4,"url":"http://127.0.0.1:{port}/talk.y4m",
 "chapters":[{{"start_time":0,"title":"Night"}},{{"start_time":2,"title":"Day"}}]}}
JSON
            exit 0 ;;
        --paths)
            cp "$(dirname "$0")/talk.y4m" "$2/media.y4m"
            printf 'OKP-OUTPUT\t"%s"\n' "$2/media.y4m"
            exit 0 ;;
    esac
    shift
done
exit 1
"#
    );
    fs::write(&tool, script).unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
    let session = Session::new(&headless_config(root.path())).unwrap();
    assert_eq!(
        session.dispatch(&Command::ConfigureUrlResolver {
            mode: UrlResolverMode::Executable,
            executable: Some(tool.to_string_lossy().into_owned()),
            timeout_ms: None,
        }),
        DispatchResult::Applied {}
    );
    let source = MediaSource {
        kind: SourceKind::Url,
        location: PAGE.to_owned(),
        path_bytes: None,
    };
    assert!(matches!(
        session.dispatch(&Command::Open {
            source: source.clone(),
            resume_from: None,
            audio_track: None,
            subtitle_track: None,
        }),
        DispatchResult::Accepted { .. }
    ));
    assert!(wait_for(
        || session.snapshot().chapters.len() == 2 && session.snapshot().status == Status::Paused
    ));
    let path = || match session.query(&Query::ChapterFrames {}) {
        QueryResult::ChapterFrames {
            replay_path,
            frames,
        } => {
            assert!(frames.is_empty(), "no storyboard on this page");
            replay_path
        }
        other => panic!("expected a frame source query reply, got {other:?}"),
    };
    assert_eq!(path(), None);
    session.drain_events();
    session.dispatch(&Command::SetPaused { paused: false });
    assert!(
        wait_for(|| path().is_some()),
        "no replay ready: {:?}, snapshot: {:?}",
        session.query(&Query::ReplayCache {}),
        session.snapshot()
    );
    assert!(
        session
            .drain_events()
            .contains(&Event::ChapterFramesChanged {}),
        "the open panel must learn about completed frames without polling"
    );
    session.dispatch(&Command::SetPaused { paused: true });
    let replay = path().unwrap();
    let chapters = chapters_view(&session);
    assert_eq!(chapters.chapters.len(), 2);
    let frame = |i: usize| okp_mpv::decode_frame_at(&replay, chapters.chapters[i].time).unwrap();
    assert_ne!(frame(0), frame(1));
    assert_eq!(session.snapshot().source, Some(source));
    let QueryResult::ReplayCache { replay_cache } = session.query(&Query::ReplayCache {}) else {
        unreachable!()
    };
    assert_eq!(
        replay_cache.active_source_state,
        ReplayCacheSourceState::CachedReady
    );
    assert_eq!(replay_cache.pinned_count, 0);
    session.dispatch(&Command::History {
        action: HistoryAction::SetPrivate { enabled: true },
    });
    assert_eq!(
        path(),
        None,
        "private mode must immediately suppress a public replay"
    );
    assert!(
        session
            .drain_events()
            .contains(&Event::ChapterFramesChanged {})
    );
    session.dispatch(&Command::History {
        action: HistoryAction::SetPrivate { enabled: false },
    });
    assert_eq!(path().as_deref(), Some(replay.as_str()));
    assert!(
        session
            .drain_events()
            .contains(&Event::ChapterFramesChanged {}),
        "leaving Private Session must refresh an open Chapters panel"
    );
    session.dispatch(&Command::ReplayCache {
        action: ReplayCacheAction::Clear {},
    });
    assert_eq!(path(), None);
    assert!(
        session
            .drain_events()
            .contains(&Event::ChapterFramesChanged {})
    );
    assert!(
        !Path::new(&replay).exists(),
        "frame reads must not pin files"
    );
}
