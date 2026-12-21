//! A resolved YouTube stream the host refuses when libmpv opens it (HTTP 403 on
//! the media URL, or on the separate audio URL, which would leave the video
//! silent) is resolved again once, in place (#1273).

use super::*;
use okp_core::url_resolver::UrlResolverMode;
use std::os::unix::fs::PermissionsExt;

const PAGE: &str = "https://music.youtube.com/playlist?list=PLfixture";
const WATCH: &str = "https://www.youtube.com/watch?v=fixture0009";
const REFUSED: &str = "ffmpeg: https: HTTP error 403 Forbidden";

/// A fake `yt-dlp` that logs every run's arguments and answers with a video
/// and a separate audio stream that stay valid for hours.
fn player(root: &Path) -> Rc<RefCell<PlayerState>> {
    let executable = root.join("yt-dlp");
    fs::write(
        root.join("flat.json"),
        r#"{"entries":[{"id":"fixture0001","title":"One"},{"id":"fixture0002","title":"Two"},{"id":"fixture0003","title":"Three"}]}"#,
    )
    .unwrap();
    let expire = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 6 * 60 * 60;
    let base = format!("http://127.0.0.1:9/videoplayback?expire={expire}");
    fs::write(
        &executable,
        format!(
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
printf '%s\n' "$*" >> calls
case "$*" in
    *--flat-playlist*) cat flat.json ;;
    *--no-playlist*) printf '%s\n' '{{"title":"Song","duration":600,"requested_formats":[{{"url":"{base}&itag=399","vcodec":"av01","acodec":"none"}},{{"url":"{base}&itag=251","vcodec":"none","acodec":"opus"}}]}}' ;;
    *) exit 2 ;;
esac
"#
        ),
    )
    .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
    let mut state = PlayerState {
        mpv: Some(Mpv::new().unwrap()),
        history: history::HistoryStore::open_test(root.join("history.json")),
        ..PlayerState::default()
    };
    state
        .url_resolver
        .configure(
            UrlResolverMode::Executable,
            Some(executable.to_string_lossy().into_owned()),
            Some(3000),
        )
        .unwrap();
    Rc::new(RefCell::new(state))
}

fn settle(state: &Rc<RefCell<PlayerState>>) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while state.borrow().url_resolver.is_resolving() {
        poll_url_resolution(state);
        assert!(Instant::now() < deadline, "Open URL failed to complete");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn calls(root: &Path) -> Vec<String> {
    fs::read_to_string(root.join("calls"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn engine_url(state: &Rc<RefCell<PlayerState>>) -> String {
    state
        .borrow()
        .resolved_engine_url
        .clone()
        .expect("a resolved stream is loaded")
}

fn messages(lines: &[&str]) -> Vec<String> {
    lines.iter().map(|line| (*line).to_owned()).collect()
}

#[test]
fn ordinary_url_eof_is_left_to_the_playlist_even_if_still_loading() {
    let source = "https://example.org/video.mp4";
    let state = Rc::new(RefCell::new(PlayerState {
        resolved_engine_url: Some(source.into()),
        media_load_state: network_media::MediaLoadState::Loading,
        ..PlayerState::default()
    }));
    assert!(!handle_interrupted_eof(&state, Some(source), Some(90.0)));
    assert!(!state.borrow().url_resolver.is_resolving());
}

#[test]
fn a_refused_main_stream_resolves_the_track_again_once_and_keeps_up_next() {
    let root = tempfile::tempdir().unwrap();
    let state = player(root.path());
    assert_eq!(route_open_url_text(&state, PAGE.to_owned()), None);
    settle(&state);
    assert_eq!(calls(root.path()).len(), 2, "flat lookup and first track");
    assert_eq!(state.borrow().url_resolver.cached_streams(), 1);

    // libmpv ended the fresh stream with an error after a 403 (EndFile).
    let refused = engine_url(&state);
    assert!(retry_refused_stream(
        &state,
        Some(&refused),
        &messages(&[REFUSED])
    ));
    assert!(state.borrow().url_resolver.is_resolving());
    assert_eq!(
        state.borrow().media_load_state,
        network_media::MediaLoadState::Loading
    );
    assert_eq!(
        state.borrow().url_resolver.cached_streams(),
        0,
        "the refused stream left the cache"
    );
    settle(&state);
    let runs = calls(root.path());
    assert_eq!(runs.len(), 3, "one fresh resolve: {runs:?}");
    assert!(runs[2].contains("fixture0001") && runs[2].contains("--extractor-args"));
    {
        let state = state.borrow();
        assert_eq!(state.playlist.list().len(), 3, "Up Next survives the retry");
        assert_eq!(current_media_title(&state), "One");
        assert!(state.resolved_engine_url.is_some());
    }

    // Refused again: the retry is spent and the ordinary failure applies.
    let refused = engine_url(&state);
    assert!(!retry_refused_stream(
        &state,
        Some(&refused),
        &messages(&[REFUSED])
    ));
    assert!(!state.borrow().url_resolver.is_resolving());
    assert_eq!(calls(root.path()).len(), 3, "no loop of re-resolves");
}

#[test]
fn a_refused_audio_stream_is_a_refusal_not_a_silent_video() {
    let root = tempfile::tempdir().unwrap();
    let state = player(root.path());
    assert_eq!(route_open_url_text(&state, WATCH.to_owned()), None);
    settle(&state);
    assert_eq!(calls(root.path()).len(), 1);

    // The audio URL (`audio-file`) got 403: libmpv logs that it could not
    // open the external file and plays the video on without sound.
    let media = engine_url(&state);
    let audio_refused = messages(&[
        REFUSED,
        "cplayer: Can not open external file http://127.0.0.1:9/videoplayback?itag=251.",
    ]);
    assert!(retry_refused_stream(&state, Some(&media), &audio_refused));
    settle(&state);
    let runs = calls(root.path());
    assert_eq!(runs.len(), 2, "{runs:?}");
    assert!(runs[1].contains("--extractor-args"));
    assert_eq!(state.borrow().current_url.as_deref(), Some(WATCH));
    assert!(!retry_refused_stream(
        &state,
        Some(&engine_url(&state)),
        &audio_refused
    ));
}

#[test]
fn a_refused_kept_stream_resolves_afresh() {
    let root = tempfile::tempdir().unwrap();
    let state = player(root.path());
    assert_eq!(route_open_url_text(&state, WATCH.to_owned()), None);
    settle(&state);
    // Reopening the page reuses the kept stream without running yt-dlp.
    assert_eq!(route_open_url_text(&state, WATCH.to_owned()), None);
    settle(&state);
    assert_eq!(calls(root.path()).len(), 1, "the kept stream was reused");

    let kept = engine_url(&state);
    assert!(retry_refused_stream(
        &state,
        Some(&kept),
        &messages(&[REFUSED])
    ));
    settle(&state);
    let runs = calls(root.path());
    assert_eq!(runs.len(), 2, "resolved afresh, not from the cache");
    assert!(!runs[1].contains("--extractor-args"), "from the first step");
}

#[test]
fn other_failures_and_stale_events_are_not_retried() {
    let root = tempfile::tempdir().unwrap();
    let state = player(root.path());
    assert_eq!(route_open_url_text(&state, WATCH.to_owned()), None);
    settle(&state);
    let media = engine_url(&state);
    assert!(!retry_refused_stream(
        &state,
        Some(&media),
        &messages(&["stream: HTTP error 404 Not Found"])
    ));
    assert!(!retry_refused_stream(
        &state,
        Some("http://127.0.0.1:9/an-older-source"),
        &messages(&[REFUSED])
    ));
    assert!(!state.borrow().url_resolver.is_resolving());
    assert_eq!(calls(root.path()).len(), 1);
}

#[test]
fn controlled_refusal_in_private_session_recovers_without_cache_or_cookies() {
    let root = tempfile::tempdir().unwrap();
    let state = player(root.path());
    {
        let mut s = state.borrow_mut();
        s.private_session = true;
        s.url_resolver.set_private(true);
        s.url_resolver.set_external_cookies(Some(
            okp_core::youtube_access::ExternalCookies::Browser("firefox".to_owned()),
        ));
    }
    assert_eq!(route_open_url_text(&state, WATCH.to_owned()), None);
    settle(&state);
    assert_eq!(
        state.borrow().url_resolver.cached_streams(),
        0,
        "private session must not cache streams"
    );

    let media = engine_url(&state);
    assert!(retry_refused_stream(
        &state,
        Some(&media),
        &messages(&[REFUSED])
    ));
    settle(&state);
    let runs = calls(root.path());
    assert_eq!(runs.len(), 2, "{runs:?}");
    assert!(
        runs[1].contains("tv_embedded") && runs[1].contains("android_sdkless"),
        "expected updated alternative clients on refusal recovery: {}",
        runs[1]
    );
    for run in &runs {
        assert!(
            !run.contains("--cookies"),
            "private session must never pass cookies: {run}"
        );
    }
    assert_eq!(state.borrow().url_resolver.cached_streams(), 0);
    assert!(state.borrow().resolved_engine_url.is_some());
    assert_ne!(
        state.borrow().media_load_state,
        network_media::MediaLoadState::Failed
    );
}

#[test]
fn poll_url_resolution_handles_take_refused_without_refcell_panic() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let refuse_probe = Arc::new(AtomicBool::new(false));
    let server_refuse = Arc::clone(&refuse_probe);
    std::thread::spawn(move || {
        for stream in listener.incoming().take(12) {
            let Ok(mut socket) = stream else { break };
            let mut reader = BufReader::new(&mut socket);
            let mut headers = String::new();
            let mut line = String::new();
            while let Ok(n) = reader.read_line(&mut line) {
                if n == 0 || line == "\r\n" || line == "\n" {
                    break;
                }
                headers.push_str(&line);
                line.clear();
            }
            let is_range_probe =
                headers.contains("Range: bytes=0-1023") || headers.contains("range: bytes=0-1023");
            let status = if is_range_probe && server_refuse.swap(false, Ordering::AcqRel) {
                "403 Forbidden"
            } else {
                "206 Partial Content"
            };
            let _ = socket.write_all(
                format!("HTTP/1.1 {status}\r\nContent-Length: 4\r\nConnection: close\r\n\r\nclip")
                    .as_bytes(),
            );
        }
    });

    let root = tempfile::tempdir().unwrap();
    let expire = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 6 * 60 * 60;
    let executable = root.path().join("yt-dlp");
    fs::write(
        &executable,
        format!(
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
printf '%s\n' "$*" >> calls
printf '%s\n' '{{"title":"Song","duration":600,"url":"http://127.0.0.1:{port}/video?expire={expire}"}}'
"#
        ),
    )
    .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();

    let mut state = PlayerState {
        mpv: Some(Mpv::new().unwrap()),
        history: history::HistoryStore::open_test(root.path().join("history.json")),
        ..PlayerState::default()
    };
    state
        .url_resolver
        .configure(
            UrlResolverMode::Executable,
            Some(executable.to_string_lossy().into_owned()),
            Some(3000),
        )
        .unwrap();
    let state = Rc::new(RefCell::new(state));

    // First open caches the stream (probe #0 -> 206).
    assert_eq!(route_open_url_text(&state, WATCH.to_owned()), None);
    settle(&state);
    assert_eq!(calls(root.path()).len(), 1);

    // Reopen uses the kept stream; alongside check returns 403 so
    // poll_url_resolution must process take_refused() -> Some(url) without panicking.
    refuse_probe.store(true, Ordering::Release);
    assert_eq!(route_open_url_text(&state, WATCH.to_owned()), None);
    let deadline = Instant::now() + Duration::from_secs(5);
    while calls(root.path()).len() < 2 {
        poll_url_resolution(&state);
        assert!(
            Instant::now() < deadline,
            "take_refused did not trigger a fresh resolve"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    settle(&state);
    assert!(state.borrow().resolved_engine_url.is_some());
    assert_ne!(
        state.borrow().media_load_state,
        network_media::MediaLoadState::Failed
    );
}

#[test]
fn system_mode_guest_metadata_and_post_refusal_recovery_work_through_poll_url_resolution() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().take(10) {
            let Ok(mut socket) = stream else { break };
            let mut line = String::new();
            let _ = BufReader::new(&mut socket).read_line(&mut line);
            let _ = socket.write_all(
                b"HTTP/1.1 206 Partial Content\r\nContent-Length: 4\r\nConnection: close\r\n\r\nclip",
            );
        }
    });

    let root = tempfile::tempdir().unwrap();
    let yt_spec = okp_core::managed_tools::ToolSpec::yt_dlp().unwrap();
    let managed = okp_core::managed_tools::ManagedTool::new(root.path(), yt_spec).executable_path();
    fs::create_dir_all(managed.parent().unwrap()).unwrap();
    fs::write(
        root.path().join("tools").join("yt-dlp").join("state.json"),
        r#"{"checked_at":4102444800}"#,
    )
    .unwrap();
    if let Some(deno_spec) = okp_core::managed_tools::ToolSpec::deno() {
        let deno =
            okp_core::managed_tools::ManagedTool::new(root.path(), deno_spec).executable_path();
        fs::create_dir_all(deno.parent().unwrap()).unwrap();
        fs::write(&deno, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&deno, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(
            root.path().join("tools").join("deno").join("state.json"),
            r#"{"checked_at":4102444800}"#,
        )
        .unwrap();
    }
    let expire = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 6 * 60 * 60;
    let flag = root.path().join("botwall");
    fs::write(
        &managed,
        format!(
            r#"#!/bin/sh
cd "{dir}" || exit 1
printf '%s\n' "$*" >> calls
if [ -f botwall ]; then
  echo 'ERROR: [youtube] fixture0009: Sign in to confirm you are not a bot.' >&2
  exit 1
fi
sleep 0.05
printf '%s\n' '{{"title":"Full Title","duration":600,"url":"http://127.0.0.1:{port}/full?expire={expire}"}}'
"#,
            dir = root.path().display()
        ),
    )
    .unwrap();
    fs::set_permissions(&managed, fs::Permissions::from_mode(0o755)).unwrap();

    let guest_stream = okp_core::url_resolver::ResolvedUrlStream {
        original_url: WATCH.to_owned(),
        media_url: format!("http://127.0.0.1:{port}/guest-video"),
        audio_url: Some(format!("http://127.0.0.1:{port}/guest-audio")),
        title: Some("Guest Title".to_owned()),
        duration: Some(600.0),
        is_live: false,
        user_agent: None,
        referrer: None,
        chapters: Vec::new(),
        thumbnail_url: None,
        youtube: None,
        storyboard: None,
        storyboard_timeline: None,
        media_content_length: None,
        audio_content_length: None,
        media_ext: None,
        audio_ext: None,
        video_height: None,
    };
    let ephemeral_hits = Arc::new(AtomicUsize::new(0));
    let ephemeral_hits_clone = Arc::clone(&ephemeral_hits);

    let mut state = PlayerState {
        mpv: Some(Mpv::new().unwrap()),
        history: history::HistoryStore::open_test(root.path().join("history.json")),
        ..PlayerState::default()
    };
    state
        .url_resolver
        .configure(UrlResolverMode::System, None, Some(3000))
        .unwrap();
    state
        .url_resolver
        .set_data_dir(Some(root.path().to_path_buf()));
    state.url_resolver.configure_access(false, true);
    let guest_for_open = guest_stream.clone();
    state.url_resolver.set_guest_resolvers(
        Some(Arc::new(move |_, _, _| Some(guest_for_open.clone()))),
        Some(Arc::new(move |_, _, _| {
            ephemeral_hits_clone.fetch_add(1, Ordering::AcqRel);
            Some(guest_stream.clone())
        })),
    );
    let state = Rc::new(RefCell::new(state));

    // 1. Direct guest wins first; racing extractor finishes with "Full Title"
    // and poll_url_resolution applies take_guest_metadata() without panicking.
    assert_eq!(route_open_url_text(&state, WATCH.to_owned()), None);
    let deadline = Instant::now() + Duration::from_secs(5);
    while state.borrow().resolved_url_title.as_deref() != Some("Full Title") {
        poll_url_resolution(&state);
        assert!(
            Instant::now() < deadline,
            "guest metadata was not applied through poll_url_resolution"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    // 2. Genuine post-refusal recovery in System mode: disable cached guest so
    // yt-dlp Default wins, then refuse it and make JsRuntime/AlternativeClients
    // hit BotWall; ephemeral guest rescues without BotWall.
    let watch2 = "https://www.youtube.com/watch?v=fixture0010";
    let guest_for_retry = okp_core::url_resolver::ResolvedUrlStream {
        original_url: watch2.to_owned(),
        media_url: format!("http://127.0.0.1:{port}/retry-guest-video"),
        audio_url: Some(format!("http://127.0.0.1:{port}/retry-guest-audio")),
        title: Some("Recovered Guest".to_owned()),
        duration: Some(600.0),
        is_live: false,
        user_agent: None,
        referrer: None,
        chapters: Vec::new(),
        thumbnail_url: None,
        youtube: None,
        storyboard: None,
        storyboard_timeline: None,
        media_content_length: None,
        audio_content_length: None,
        media_ext: None,
        audio_ext: None,
        video_height: None,
    };
    let ephemeral_hits2 = Arc::clone(&ephemeral_hits);
    state.borrow_mut().url_resolver.set_guest_resolvers(
        Some(Arc::new(|_, _, _| None)),
        Some(Arc::new(move |_, _, _| {
            ephemeral_hits2.fetch_add(1, Ordering::AcqRel);
            Some(guest_for_retry.clone())
        })),
    );
    assert_eq!(route_open_url_text(&state, watch2.to_owned()), None);
    settle(&state);
    assert_eq!(
        state.borrow().resolved_url_title.as_deref(),
        Some("Full Title")
    );

    fs::write(&flag, "").unwrap();
    let refused = engine_url(&state);
    assert!(retry_refused_stream(
        &state,
        Some(&refused),
        &messages(&[REFUSED])
    ));
    settle(&state);
    assert_eq!(ephemeral_hits.load(Ordering::Acquire), 1);
    assert_eq!(
        state.borrow().resolved_url_title.as_deref(),
        Some("Recovered Guest")
    );
    assert_ne!(
        state.borrow().media_load_state,
        network_media::MediaLoadState::Failed
    );
}
