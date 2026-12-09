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
    ChaptersView, Command, DispatchResult, MediaSource, Query, QueryResult, ReplayCacheAction,
    ReplayCacheSourceState, ReplayCacheStatusKind, SeekMode, SeekPrecision, SourceKind, Status,
};
use okp_test_fixtures::unique_temp_dir;

const PAGE: &str = "https://www.youtube.com/watch?v=fixture01";

/// Serve `body` to every request on a loopback port until the process exits,
/// supporting `Range: bytes=start-end` so libmpv sees a seekable finite duration.
fn serve(body: Vec<u8>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a loopback port");
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let body = body.clone();
            thread::spawn(move || {
                let mut request = [0u8; 4096];
                let n = stream.read(&mut request).unwrap_or(0);
                let req = String::from_utf8_lossy(&request[..n]);
                let total = body.len();
                let range = req.lines().find_map(|line| {
                    let rest = line
                        .strip_prefix("Range: bytes=")
                        .or_else(|| line.strip_prefix("range: bytes="))?;
                    let (start_s, end_s) = rest.trim().split_once('-')?;
                    let start: usize = start_s.parse().ok()?;
                    let end: usize = if end_s.is_empty() {
                        total.saturating_sub(1)
                    } else {
                        end_s.parse::<usize>().ok()?.min(total.saturating_sub(1))
                    };
                    (start <= end && start < total).then_some((start, end))
                });
                if let Some((start, end)) = range {
                    let slice = &body[start..=end];
                    let head = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Type: audio/wav\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        slice.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(slice);
                } else {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nAccept-Ranges: bytes\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&body);
                }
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

#[test]
fn a_resolved_page_switches_seamlessly_to_local_replay_cache_when_download_completes() {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-session-url-replay-switch");
    write_two_audio_fixture(root.path());
    let media_path = root.path().join("first.wav");
    let media_bytes = fs::read(&media_path).unwrap();
    let port = serve(media_bytes.clone());

    let page_url = "https://www.youtube.com/watch?v=fixture02";
    let json = format!(
        r#"{{"id":"fixture02","title":"Fixture talk","is_live":false,"duration":2,"url":"http://127.0.0.1:{port}/talk.wav","chapters":[{{"start_time":0,"end_time":1,"title":"Intro"}},{{"start_time":1,"end_time":2,"title":"Second = last"}}]}}"#
    );
    let tool_path = root.path().join("yt-dlp");
    let script = format!(
        r#"#!/usr/bin/env bash
set -eu
paths=""
for ((i=1; i<=$#; i++)); do
  if [[ "${{!i}}" == "--dump-single-json" ]]; then
    cat <<'JSON'
{json}
JSON
    exit 0
  fi
  if [[ "${{!i}}" == "--paths" ]]; then
    next=$((i+1))
    paths="${{!next}}"
  fi
done
[[ -n "$paths" ]] || exit 1
out="$paths/media.wav"
cp "{media}" "$out"
size=$(wc -c < "$out" | tr -d ' ')
printf 'OKP-PROGRESS\t%s\t%s\t%s\n' "$size" "$size" "$size"
printf 'OKP-OUTPUT\t"%s"\n' "$out"
"#,
        json = json,
        media = media_path.display()
    );
    fs::write(&tool_path, script).unwrap();
    fs::set_permissions(&tool_path, fs::Permissions::from_mode(0o755)).unwrap();
    let tool = tool_path.to_string_lossy().into_owned();

    let mut cfg = headless_config(root.path());
    let cache_dir = root.path().join("cache");
    cfg.cache_dir = cache_dir;
    let session = Session::new(&cfg).expect("libmpv starts");
    assert_eq!(
        session.dispatch(&Command::ConfigureUrlResolver {
            mode: UrlResolverMode::Executable,
            executable: Some(tool),
            timeout_ms: None,
        }),
        DispatchResult::Applied {}
    );
    assert!(matches!(
        session.dispatch(&Command::ReplayCache {
            action: ReplayCacheAction::SetEnabled { enabled: true },
        }),
        DispatchResult::Applied {} | DispatchResult::NoOp {}
    ));
    assert!(matches!(
        session.dispatch(&Command::Open {
            source: MediaSource {
                kind: SourceKind::Url,
                location: page_url.to_owned(),
                path_bytes: None,
            },
            resume_from: None,
            audio_track: None,
            subtitle_track: None,
        }),
        DispatchResult::Accepted { .. }
    ));

    assert!(
        wait_for(|| session.snapshot().chapters.len() == 2
            && session.snapshot().duration.is_some()),
        "initial resolved playback never loaded with chapters and duration: {:?}",
        session.snapshot()
    );

    // Set playback parameters and unpause so replay cache downloads and switches live.
    let _ = session.dispatch(&Command::SetVolume { volume: 73.0 });
    let _ = session.dispatch(&Command::SetSpeed { speed: 1.25 });
    let _ = session.dispatch(&Command::SetPaused { paused: false });

    assert!(
        wait_for(|| match session.query(&Query::ReplayCache {}) {
            QueryResult::ReplayCache { replay_cache } => {
                replay_cache.active_source_state == ReplayCacheSourceState::PlayingCached
                    && replay_cache.status == ReplayCacheStatusKind::PlayingCached
            }
            _ => false,
        }),
        "session never switched to local replay cache: {:?}",
        session.query(&Query::ReplayCache {})
    );

    // Wait for the switched local file to report chapters and preserve playback properties.
    assert!(
        wait_for(|| {
            let s = session.snapshot();
            s.chapters.len() == 2
                && s.frame_source
                    .as_deref()
                    .is_some_and(|p| !p.starts_with("http://") && p.contains("replay-cache"))
                && matches!(s.status, Status::Playing | Status::Paused | Status::Ended)
        }),
        "switched snapshot missing local frame_source or page chapters: {:?}",
        session.snapshot()
    );

    let switched = session.snapshot();
    assert_eq!(
        switched.source,
        Some(MediaSource {
            kind: SourceKind::Url,
            location: page_url.to_owned(),
            path_bytes: None,
        }),
        "source identity must remain the original page URL"
    );
    assert_eq!(switched.volume, Some(73.0));
    assert_eq!(switched.speed, Some(1.25));
    let view = chapters_view(&session);
    let rows: Vec<(f64, &str)> = view
        .chapters
        .iter()
        .map(|row| (row.time, row.title.as_str()))
        .collect();
    assert_eq!(rows, vec![(0.0, "Intro"), (1.0, "Second = last")]);

    // Seeking on the switched local replay file works immediately.
    let _ = session.dispatch(&Command::SetPaused { paused: true });
    assert!(matches!(
        session.dispatch(&Command::Seek {
            seconds: 1.0,
            mode: SeekMode::Absolute,
            precision: SeekPrecision::Exact,
        }),
        DispatchResult::Accepted { .. }
    ));
}
