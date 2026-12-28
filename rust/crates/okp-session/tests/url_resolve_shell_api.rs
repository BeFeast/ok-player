//! `SessionUrlResolver` driven the way a shell with its own engine drives it (Linux GTK,
//! #993): the Open URL surface asks what to show and what a submitted text does, and a
//! resolution runs off the shell's thread and is drained on its own tick. A fake `yt-dlp`
//! stands in for the real tool.
#![cfg(unix)]

use std::cell::Cell;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use okp_core::url_resolver::{OpenUrlPlan, UrlResolverMode};
use okp_core::youtube_open;
use okp_session::url_resolve::{ResolveCompletion, SessionUrlResolver};
use okp_test_fixtures::unique_temp_dir;

const YOUTUBE: &str = "https://www.youtube.com/watch?v=fixture01";
const X_POST: &str = "https://x.com/someone/status/1234567890";
const DIRECT: &str = "https://cdn.example.test/clip.mp4";

fn fake_yt_dlp(dir: &Path, script: &str) -> PathBuf {
    let path = dir.join("yt-dlp");
    okp_test_fixtures::write_executable(&path, format!("#!/bin/sh\n{script}\n"));
    path
}

fn resolver(mode: UrlResolverMode, executable: Option<&Path>) -> SessionUrlResolver {
    let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
    resolver
        .configure(
            mode,
            executable.map(|path| path.to_string_lossy().into_owned()),
            Some(5_000),
        )
        .unwrap();
    resolver
}

thread_local! {
    /// The longest time that a pause of this test took beyond its own length.
    static OVERSLEPT: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

fn pause(length: Duration) {
    let start = Instant::now();
    std::thread::sleep(length);
    let over = start.elapsed().saturating_sub(length);
    OVERSLEPT.set(OVERSLEPT.get().max(over));
}

/// Poll like the shell's tick until the resolution finished.
fn settle(resolver: &mut SessionUrlResolver) -> Option<ResolveCompletion> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(done) = resolver.poll() {
            return Some(done);
        }
        if Instant::now() > deadline {
            return None;
        }
        pause(Duration::from_millis(10));
    }
}

#[test]
fn without_yt_dlp_open_url_says_so_and_page_urls_get_the_notice() {
    let resolver = resolver(UrlResolverMode::Missing, None);
    let state = resolver.open_url_state();
    assert!(!state.yt_dlp_available);
    assert_eq!(state.yt_dlp_hint, youtube_open::youtube_support_hint(false));
    assert_eq!(state.placeholder, "https://example.com/video.mkv");

    for page in [YOUTUBE, X_POST] {
        assert_eq!(
            resolver.plan_open_url(page),
            OpenUrlPlan::ToolingMissing {
                url: page.to_owned(),
                message: youtube_open::tooling_missing_notice(),
            },
            "{page}"
        );
    }
    assert_eq!(
        resolver.plan_open_url(&format!("  {DIRECT}\n")),
        OpenUrlPlan::PlayDirect {
            url: DIRECT.to_owned()
        },
        "a stream URL plays straight through the engine, trimmed"
    );
    assert_eq!(
        resolver.plan_open_url("not a stream"),
        OpenUrlPlan::Invalid {
            message: "Enter a valid stream URL".to_owned()
        }
    );
}

#[test]
fn with_yt_dlp_page_urls_resolve_off_the_shells_thread() {
    let dir = unique_temp_dir("okp-url-resolve-shell");
    let tool = fake_yt_dlp(
        dir.path(),
        r#"printf '{"title":"Fixture YouTube","duration":120,"is_live":false,"url":"http://127.0.0.1:9/video.mp4"}'"#,
    );
    let mut resolver = resolver(UrlResolverMode::Executable, Some(&tool));
    let state = resolver.open_url_state();
    assert!(state.yt_dlp_available);
    assert_eq!(state.yt_dlp_hint, youtube_open::youtube_support_hint(true));
    assert_eq!(
        resolver.plan_open_url(YOUTUBE),
        OpenUrlPlan::PlayResolved {
            url: YOUTUBE.to_owned()
        }
    );

    let executable = resolver.discover().expect("the configured tool is found");
    assert_eq!(executable, tool);
    resolver.start(executable, YOUTUBE.to_owned(), Some(12.0), 7);
    assert!(resolver.is_resolving());
    let done = settle(&mut resolver).expect("the resolution finishes");
    assert!(!resolver.is_resolving());
    assert_eq!(done.original_url, YOUTUBE);
    assert_eq!(done.resume_from, Some(12.0));
    assert_eq!(done.request_id, 7);
    let stream = done.outcome.expect("the fake tool resolves the page");
    assert_eq!(stream.media_url, "http://127.0.0.1:9/video.mp4");
    assert_eq!(stream.title.as_deref(), Some("Fixture YouTube"));
}

#[test]
fn a_canceled_resolution_never_comes_back() {
    let dir = unique_temp_dir("okp-url-resolve-shell-cancel");
    let tool = fake_yt_dlp(
        dir.path(),
        r#"sleep 1; printf '{"title":"Late","url":"http://127.0.0.1:9/late.mp4"}'"#,
    );
    let mut resolver = resolver(UrlResolverMode::Executable, Some(&tool));
    resolver.start(tool, YOUTUBE.to_owned(), None, 1);
    resolver.cancel();
    assert!(!resolver.is_resolving());
    std::thread::sleep(Duration::from_millis(1_500));
    assert!(
        resolver.poll().is_none(),
        "a late completion of a canceled job is dropped"
    );
}

fn next_probe(listener: &TcpListener) -> (String, TcpStream) {
    let deadline = Instant::now() + Duration::from_secs(5);
    listener.set_nonblocking(true).unwrap();
    let mut socket = loop {
        match listener.accept() {
            Ok((socket, _)) => break socket,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline, "missing loopback probe");
                pause(Duration::from_millis(5));
            }
            Err(error) => panic!("accept probe: {error}"),
        }
    };
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut lines = BufReader::new(&mut socket).lines();
    let request = lines.next().unwrap().unwrap();
    let path = request.split_whitespace().nth(1).unwrap().to_owned();
    let headers: Vec<_> = lines
        .map(|line| line.unwrap().to_ascii_lowercase())
        .take_while(|line| !line.is_empty())
        .collect();
    assert!(headers.iter().any(|line| line == "range: bytes=0-1023"));
    if path != "/recovered" {
        assert!(headers.iter().any(|line| line == "user-agent: fixture/1"));
        let referer = format!("referer: http://{}/page", socket.local_addr().unwrap());
        assert!(headers.contains(&referer));
    }
    (path, socket)
}

fn answer(mut socket: TcpStream, status: u16) {
    write!(
        socket,
        "HTTP/1.1 {status} Fixture\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
}

fn split_tool(dir: &Path, base: &str) -> PathBuf {
    fake_yt_dlp(
        dir,
        &format!(
            r#"case "$*" in
  *--extractor-args*) printf '{{"url":"{base}/recovered"}}' ;;
  *) printf '{{"http_headers":{{"User-Agent":"Fixture/1","Referer":"{base}/page"}},
      "requested_formats":[
        {{"url":"{base}/video","vcodec":"av01","acodec":"none"}},
        {{"url":"{base}/audio","vcodec":"none","acodec":"opus"}}]}}' ;;
esac"#
        ),
    )
}

/// Whether the recovery completes before the peer of the refused track is answered, and whether
/// this test was held up meanwhile.
fn recovers_before_the_peer(refused: &str, status: u16) -> (bool, bool) {
    OVERSLEPT.set(Duration::ZERO);
    let dir = unique_temp_dir("okp-probe-recovery");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let tool = split_tool(dir.path(), &base);
    let mut resolver = resolver(UrlResolverMode::Executable, Some(&tool));
    resolver.start(tool, YOUTUBE.to_owned(), Some(12.0), 7);
    // Neither track answers until both probes are in flight.
    let mut pair = [next_probe(&listener), next_probe(&listener)];
    pair.sort_by_key(|(path, _)| path != refused);
    let [(path, rejected), (_, peer)] = pair;
    assert_eq!(path, refused);
    let (release, gate) = std::sync::mpsc::channel();
    let holding = Instant::now();
    let held = std::thread::spawn(move || {
        // Break a deadlock on the old resolver. A probe gives up after 3 seconds, and past that a
        // resolver that waits for the peer would recover before its answer as well.
        let completed = gate.recv_timeout(Duration::from_millis(1500)).is_ok();
        answer(peer, 206);
        completed
    });
    let start = Instant::now();
    answer(rejected, status);
    let late = Duration::from_millis(200);
    let answered_late = holding.elapsed() > late;
    let (path, recovered) = next_probe(&listener);
    assert_eq!(path, "/recovered");
    answer(recovered, 206);
    let done = settle(&mut resolver).expect("recovery completes");
    let elapsed = start.elapsed();
    let _ = release.send(());
    let before_peer = held.join().unwrap();
    let held_up = answered_late || OVERSLEPT.get() > late;
    if !before_peer {
        // Past the capture of the test harness, so that a green run tells it as well.
        let _ = writeln!(
            std::io::stderr(),
            "refusal={status} recovery_ms={} did not come before the peer, held_up={held_up}",
            elapsed.as_millis()
        );
    }
    assert_eq!(done.request_id, 7);
    assert_eq!(done.resume_from, Some(12.0));
    assert_eq!(done.outcome.unwrap().media_url, format!("{base}/recovered"));
    assert!(resolver.poll().is_none());
    assert!(resolver.take_access_events().is_empty());
    (before_peer, held_up)
}

#[test]
fn a_refused_track_allows_recovery_while_its_peer_is_still_pending() {
    for (refused, status) in [("/video", 403), ("/audio", 410), ("/audio", 429)] {
        // A resolver that waits for the peer always comes after it. A busy machine does so now and
        // then: an attempt in which this test was held up proves nothing. The start of the fake
        // yt-dlp can be slow without a sign of it here, which is forgiven once.
        let mut unexplained = 0;
        let recovered = (0..5).any(|_| {
            let (before_peer, held_up) = recovers_before_the_peer(refused, status);
            unexplained += usize::from(!before_peer && !held_up);
            assert!(unexplained < 2, "recovery waited for a peer of {status}");
            before_peer
        });
        assert!(recovered, "recovery waited for a peer of {status}");
    }
}

#[test]
fn late_probes_cannot_affect_a_replacement_open() {
    let dir = unique_temp_dir("okp-probe-replacement");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let tool = split_tool(dir.path(), &base);
    let mut resolver = resolver(UrlResolverMode::Executable, Some(&tool));
    resolver.start(tool.clone(), YOUTUBE.to_owned(), Some(12.0), 7);
    let (_, first) = next_probe(&listener);
    let (_, late) = next_probe(&listener);
    answer(first, 403);
    let (path, retry) = next_probe(&listener);
    assert_eq!(path, "/recovered");

    // Replace the open while both the old sibling and the retry are pending.
    resolver.cancel();
    resolver.set_private(true);
    let replacement = "https://youtu.be/fixture0002";
    resolver.start(tool, replacement.to_owned(), None, 8);
    let (_, video_or_audio) = next_probe(&listener);
    let (_, other) = next_probe(&listener);
    answer(late, 410);
    answer(retry, 206);
    answer(video_or_audio, 206);
    answer(other, 503); // Not an explicit refusal. The engine still gets the pair.
    let done = settle(&mut resolver).expect("replacement completes");
    assert_eq!(done.request_id, 8);
    assert_eq!(done.original_url, replacement);
    assert_eq!(done.resume_from, None);
    let stream = done.outcome.unwrap();
    assert_eq!(stream.media_url, format!("{base}/video"));
    assert_eq!(stream.audio_url, Some(format!("{base}/audio")));
    assert_eq!(resolver.cached_streams(), 0);
    assert!(resolver.take_access_events().is_empty());
    assert!(resolver.poll().is_none());
}
