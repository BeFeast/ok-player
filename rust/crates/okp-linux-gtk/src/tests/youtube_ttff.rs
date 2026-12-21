//! Linux Open URL YouTube startup optimizations and stage progress (#1250):
//! dialog prefetch adoption, kept-stream fallback, and portable stage labels.

use super::*;
use okp_core::url_resolver::UrlResolverMode;
use okp_session::status::UrlOpenStep;
use std::os::unix::fs::PermissionsExt;

const WATCH: &str = "https://www.youtube.com/watch?v=fixture1250";

fn player_with_fake_yt_dlp(root: &Path, body: &str) -> Rc<RefCell<PlayerState>> {
    let executable = root.join("yt-dlp");
    let script = format!(
        "#!/bin/sh\ncd \"$(dirname \"$0\")\" || exit 1\nprintf '%s\\n' \"$*\" >> calls\n{body}\n"
    );
    fs::write(&executable, script).unwrap();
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
            Some(5000),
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

fn valid_stream_json() -> String {
    let expire = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 6 * 60 * 60;
    format!(
        r#"{{"title":"Fast Start","duration":120,"url":"http://127.0.0.1:9/videoplayback?expire={expire}"}}"#
    )
}

#[test]
fn open_url_dialog_prefetch_is_adopted_without_a_second_yt_dlp_run() {
    let root = tempfile::tempdir().unwrap();
    let json = valid_stream_json();
    // Every run holds until the test lets it finish, so the open below always
    // meets a prefetch whose `yt-dlp` is already running (#1340).
    let state = player_with_fake_yt_dlp(
        root.path(),
        &format!("while [ ! -f proceed ]; do sleep 0.02; done\nprintf '%s\\n' '{json}'"),
    );

    state.borrow_mut().url_resolver.prefetch(Some(WATCH));
    assert_eq!(
        state.borrow().url_resolver.dialog_prefetch_url(),
        Some(WATCH)
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while calls(root.path()).is_empty() {
        assert!(Instant::now() < deadline, "prefetch never started yt-dlp");
        std::thread::sleep(Duration::from_millis(5));
    }

    assert_eq!(route_open_url_text(&state, WATCH.to_owned()), None);
    fs::write(root.path().join("proceed"), "").unwrap();
    settle(&state);

    let runs = calls(root.path());
    assert_eq!(
        runs.len(),
        1,
        "submitting a prefetched YouTube URL must adopt the in-flight resolve instead of running yt-dlp twice: {runs:?}"
    );
    assert!(state.borrow().resolved_engine_url.is_some());
    assert_eq!(
        state.borrow().url_resolver.open_progress_step(),
        Some(UrlOpenStep::OpeningStream {})
    );
}

#[test]
fn kept_stream_engine_error_retries_in_place_via_fallback_guest_or_kept_stream() {
    let root = tempfile::tempdir().unwrap();
    let json = valid_stream_json();
    let state = player_with_fake_yt_dlp(root.path(), &format!("printf '%s\\n' '{json}'"));

    // First open populates the resolved-stream cache.
    assert_eq!(route_open_url_text(&state, WATCH.to_owned()), None);
    settle(&state);
    assert_eq!(calls(root.path()).len(), 1);

    // Second open reuses the cached stream without running yt-dlp.
    assert_eq!(route_open_url_text(&state, WATCH.to_owned()), None);
    settle(&state);
    assert_eq!(calls(root.path()).len(), 1);
    let kept = state
        .borrow()
        .resolved_engine_url
        .clone()
        .expect("cached stream loaded");

    // Engine rejects the kept stream: fallback_guest_or_kept_stream re-resolves afresh in place.
    assert!(fallback_guest_or_kept_stream(&state, Some(&kept)));
    assert!(state.borrow().url_resolver.is_resolving());
    assert_eq!(
        state.borrow().media_load_state,
        network_media::MediaLoadState::Loading
    );
    settle(&state);
    assert_eq!(
        calls(root.path()).len(),
        2,
        "resolved afresh after kept-stream failure"
    );
}

#[test]
fn url_open_progress_label_reflects_bot_wall_retry_and_clears_on_error() {
    let root = tempfile::tempdir().unwrap();
    let json = valid_stream_json();
    let body = format!(
        r#"case "$*" in
  *player_client=tv,android_vr,*)
    sleep 0.15
    printf '%s\n' '{json}'
    ;;
  *)
    printf "ERROR: [youtube] fixture1250: Sign in to confirm you're not a bot.\n" >&2
    exit 1
    ;;
esac"#
    );
    let state = player_with_fake_yt_dlp(root.path(), &body);

    assert_eq!(route_open_url_text(&state, WATCH.to_owned()), None);

    let mut saw_retry_label = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while state.borrow().url_resolver.is_resolving() {
        if let Some(label) = state.borrow().url_resolver.open_progress_label()
            && label.contains("YouTube asked for verification")
        {
            saw_retry_label = true;
        }
        poll_url_resolution(&state);
        assert!(Instant::now() < deadline, "Open URL failed to complete");
        std::thread::sleep(Duration::from_millis(5));
    }

    assert!(
        saw_retry_label,
        "bot-wall recovery must surface a clear stage label while retrying"
    );
    assert_eq!(
        state.borrow().url_resolver.open_progress_label().as_deref(),
        Some("Opening the stream…")
    );
    let runs = calls(root.path());
    assert_eq!(runs.len(), 2, "{runs:?}");
    assert!(runs[1].contains("player_client=tv,android_vr,"));
    assert!(!runs[1].contains("player_client=default,"));
}

#[test]
fn guest_start_metadata_arrival_in_poll_url_resolution_does_not_double_borrow_state() {
    let root = tempfile::tempdir().unwrap();
    let json = valid_stream_json();
    // Make the racing extractor finish slightly after the instant guest stream starts.
    let state =
        player_with_fake_yt_dlp(root.path(), &format!("sleep 0.1\nprintf '%s\\n' '{json}'"));

    let guest_stream = okp_core::url_resolver::ResolvedUrlStream {
        original_url: WATCH.to_owned(),
        media_url: "http://127.0.0.1:9/guest-video".to_owned(),
        audio_url: None,
        title: Some("Guest Title".to_owned()),
        duration: Some(120.0),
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
    state
        .borrow_mut()
        .url_resolver
        .set_guest_resolver(std::sync::Arc::new(move |_, _, _| {
            Some(guest_stream.clone())
        }));

    assert_eq!(route_open_url_text(&state, WATCH.to_owned()), None);

    // Poll until both the instant guest stream and the racing extractor metadata arrive.
    let deadline = Instant::now() + Duration::from_secs(5);
    while state.borrow().resolved_url_title.as_deref() != Some("Fast Start") {
        poll_url_resolution(&state);
        assert!(
            Instant::now() < deadline,
            "racing extractor metadata never applied (title={:?})",
            state.borrow().resolved_url_title
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    assert_eq!(
        state.borrow().resolved_url_title.as_deref(),
        Some("Fast Start")
    );
    assert!(
        state.borrow().url_posters.is_some(),
        "guest metadata must initialize url_posters without RefCell double-borrow"
    );
}
