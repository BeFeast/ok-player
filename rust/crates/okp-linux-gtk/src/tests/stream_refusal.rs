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
