use super::*;
use okp_core::url_resolver::UrlResolverMode;
use std::os::unix::fs::PermissionsExt;

const PAGE: &str = "https://music.youtube.com/playlist?list=PLfixture&si=discard";
const WATCH: &str = "https://music.youtube.com/watch?v=fixture0007&list=PLfixture";

fn player(root: &Path) -> Rc<RefCell<PlayerState>> {
    let executable = root.join("yt-dlp");
    let entries: Vec<_> = (1..=48)
        .map(|i| serde_json::json!({"id":format!("fixture{i:04}"),"title":format!("Song {i}")}))
        .collect();
    fs::write(
        root.join("flat.json"),
        serde_json::json!({"entries":entries}).to_string(),
    )
    .unwrap();
    fs::write(
        &executable,
        r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
for url do :; done
printf '%s\n' "$url" >> calls
case "$*" in
    *--flat-playlist*) cat flat.json ;;
    *--no-playlist*) echo '{"url":"http://127.0.0.1:9/stream.mp4"}' ;;
    *) exit 2 ;;
esac
"#,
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

#[test]
fn open_url_expands_youtube_music_in_order_and_resolves_only_reached_tracks() {
    let root = tempfile::tempdir().unwrap();
    let state = player(root.path());
    let calls = || fs::read_to_string(root.path().join("calls")).unwrap();
    assert_eq!(route_open_url_text(&state, PAGE.to_owned()), None);
    settle(&state);
    {
        let state = state.borrow();
        assert_eq!(state.playlist.list().len(), 48);
        let snapshot = mpris_snapshot_from_state(&state, None);
        assert!(snapshot.can_go_next);
        assert_eq!(snapshot.title, "Song 1");
        assert_eq!(snapshot.tracklist.len(), 48);
        for (index, track) in snapshot.tracklist.iter().enumerate() {
            let i = index + 1;
            assert_eq!(track.title, format!("Song {i}"));
            assert_eq!(
                track.uri,
                Some(format!("https://www.youtube.com/watch?v=fixture{i:04}"))
            );
        }
        assert_eq!(
            calls().lines().count(),
            2,
            "flat lookup and first track only"
        );
        assert!(!calls().contains("si="));
    }
    assert!(navigate_playlist(&state, 1));
    settle(&state);
    assert_eq!(current_media_title(&state.borrow()), "Song 2");
    assert!(advance_playlist_on_eof(&state));
    settle(&state);
    assert_eq!(current_media_title(&state.borrow()), "Song 3");
    assert_eq!(calls().lines().count(), 4);
    assert_eq!(route_open_url_text(&state, WATCH.to_owned()), None);
    settle(&state);
    let state = state.borrow();
    assert_eq!(state.current_url.as_deref(), Some(WATCH));
    assert_eq!(state.playlist.list().len(), 1);
    assert!(!mpris_snapshot_from_state(&state, None).can_go_next);
    assert_eq!(calls().matches("/playlist?").count(), 1);
}

#[test]
fn repeated_video_keeps_its_mpris_occurrence_and_duration() {
    let root = tempfile::tempdir().unwrap();
    let state = player(root.path());
    fs::write(
        root.path().join("flat.json"),
        r#"{"entries":[{"id":"fixture0001","title":"One"},{"id":"fixture0002","title":"Two"},{"id":"fixture0001","title":"One"}]}"#,
    )
    .unwrap();
    assert_eq!(route_open_url_text(&state, PAGE.to_owned()), None);
    settle(&state);
    assert!(jump_playlist_index(&state, 2));
    settle(&state);
    let state = state.borrow();
    let snapshot = mpris_snapshot_from_state(
        &state,
        Some(PlaybackState {
            duration: Some(42.0),
            ..PlaybackState::default()
        }),
    );
    assert_eq!(snapshot.track_id, snapshot.tracklist[2].id);
    assert_ne!(snapshot.track_id, snapshot.tracklist[0].id);
    assert_eq!(snapshot.tracklist[0].duration_us, None);
    assert_eq!(snapshot.tracklist[2].duration_us, Some(42_000_000));

    let entries = up_next_entries(&SidePanelSnapshot {
        playlist: state.playlist.list().items().to_vec(),
        titled_queue: Some(state.playlist.queue_view(None)),
        ..SidePanelSnapshot::default()
    });
    assert!(matches!(
        &entries[0],
        UpNextEntry::Pinned { row, .. } if row.index == 2 && row.title == "One"
    ));
    assert!(matches!(
        &entries[3],
        UpNextEntry::Item { row, .. } if row.index == 1 && row.title == "Two"
    ));
}

#[test]
fn unavailable_playlist_stops_loading_and_keeps_canonical_retry() {
    let root = tempfile::tempdir().unwrap();
    let state = player(root.path());
    fs::write(root.path().join("flat.json"), r#"{"entries":[]}"#).unwrap();
    assert_eq!(route_open_url_text(&state, PAGE.to_owned()), None);
    settle(&state);
    let state = state.borrow();
    assert!(!state.url_resolver.is_resolving());
    assert_eq!(
        state.media_load_state,
        network_media::MediaLoadState::Failed
    );
    let page = "https://www.youtube.com/playlist?list=PLfixture";
    assert_eq!(state.current_url.as_deref(), Some(page));
    assert_eq!(
        state.retry_load_source,
        Some(network_media::LoadFailureSource::url(page))
    );
    let diagnostic = state.last_load_diagnostic.as_ref().unwrap();
    assert_eq!(diagnostic.title, "No playable playlist entries");
    assert!(!diagnostic.detail.contains("PLfixture"));
}
