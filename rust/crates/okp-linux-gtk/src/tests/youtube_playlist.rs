use super::*;
use okp_core::url_resolver::UrlResolverMode;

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
    okp_test_fixtures::write_executable(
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
    );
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
            Some(60_000),
        )
        .unwrap();
    Rc::new(RefCell::new(state))
}

fn settle(state: &Rc<RefCell<PlayerState>>) {
    // Longer than the two lookups that one call can wait for: a page, and then its first video.
    let deadline = Instant::now() + Duration::from_secs(150);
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
    // Three rows are on screen whole: the playing item is listed once, by its own row,
    // without a pinned card that would name it a second time.
    assert!(matches!(&entries[0], UpNextEntry::Heading(_)));
    assert!(
        !entries
            .iter()
            .any(|entry| matches!(entry, UpNextEntry::Pinned { .. }))
    );
    assert!(matches!(
        &entries[3],
        UpNextEntry::Item { row, .. } if row.index == 2 && row.title == "One"
    ));
    assert!(matches!(
        &entries[2],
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

fn wait_for_queue_prefetch(state: &Rc<RefCell<PlayerState>>) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !state.borrow_mut().url_resolver.queue_prefetch_ready() {
        assert!(
            Instant::now() < deadline,
            "the queue prefetch never resolved"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn wait_for_calls(calls: &dyn Fn() -> String, needle: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !calls().contains(needle) {
        assert!(Instant::now() < deadline, "yt-dlp never ran for {needle}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The engine's `FileLoaded` for the current source, which these tests never receive.
fn file_loaded(state: &Rc<RefCell<PlayerState>>) {
    state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
}

#[test]
fn next_and_eof_adopt_the_queue_prefetch_instead_of_a_cold_resolve() {
    let root = tempfile::tempdir().unwrap();
    let state = player(root.path());
    fs::write(
        root.path().join("flat.json"),
        r#"{"entries":[{"id":"fixture0001","title":"One"},{"id":"fixture0002","title":"Two"},{"id":"fixture0003","title":"Three"}]}"#,
    )
    .unwrap();
    let calls = || fs::read_to_string(root.path().join("calls")).unwrap_or_default();
    assert_eq!(route_open_url_text(&state, PAGE.to_owned()), None);
    settle(&state);
    assert_eq!(calls().lines().count(), 2, "flat lookup and first track");

    // Resolved but not loaded yet: the engine is still opening One.
    sync_queue_prefetch(&state);
    assert_eq!(state.borrow().url_resolver.queue_prefetch_url(), None);
    assert_eq!(calls().lines().count(), 2, "nothing beside One's open");

    // The shell's poll tick starts resolving the next track while One plays.
    file_loaded(&state);
    sync_queue_prefetch(&state);
    assert_eq!(
        state.borrow().url_resolver.queue_prefetch_url(),
        Some("https://www.youtube.com/watch?v=fixture0002")
    );
    wait_for_calls(&calls, "fixture0002");
    for _ in 0..5 {
        sync_queue_prefetch(&state);
    }
    assert_eq!(
        calls().lines().count(),
        3,
        "ticks never restart the prefetch"
    );

    // Manual Next adopts it once resolved: no further yt-dlp run.
    wait_for_queue_prefetch(&state);
    assert!(navigate_playlist(&state, 1));
    assert_eq!(state.borrow().url_resolver.queue_prefetch_url(), None);
    settle(&state);
    assert_eq!(current_media_title(&state.borrow()), "Two");
    assert_eq!(
        calls().lines().count(),
        3,
        "Next reused the prefetched stream"
    );

    // The end of Two auto-advances to the prefetched Three.
    file_loaded(&state);
    sync_queue_prefetch(&state);
    wait_for_calls(&calls, "fixture0003");
    wait_for_queue_prefetch(&state);
    assert!(advance_playlist_on_eof(&state));
    settle(&state);
    assert_eq!(current_media_title(&state.borrow()), "Three");
    assert_eq!(
        calls().lines().count(),
        4,
        "EOF advance reused the prefetch"
    );

    // Last item without Repeat: nothing left to prefetch.
    file_loaded(&state);
    sync_queue_prefetch(&state);
    assert_eq!(state.borrow().url_resolver.queue_prefetch_url(), None);
}

#[test]
fn private_session_does_not_prefetch_the_queue() {
    let root = tempfile::tempdir().unwrap();
    let state = player(root.path());
    fs::write(
        root.path().join("flat.json"),
        r#"{"entries":[{"id":"fixture0001","title":"One"},{"id":"fixture0002","title":"Two"}]}"#,
    )
    .unwrap();
    assert_eq!(route_open_url_text(&state, PAGE.to_owned()), None);
    settle(&state);
    state.borrow_mut().private_session = true;
    file_loaded(&state);
    sync_queue_prefetch(&state);
    assert_eq!(state.borrow().url_resolver.queue_prefetch_url(), None);
}

#[test]
fn up_next_edit_above_the_playing_track_keeps_the_mpris_position() {
    let root = tempfile::tempdir().unwrap();
    let state = player(root.path());
    fs::write(
        root.path().join("flat.json"),
        r#"{"entries":[{"id":"fixture0001","title":"One"},{"id":"fixture0002","title":"Two"},{"id":"fixture0003","title":"Three"}]}"#,
    )
    .unwrap();
    assert_eq!(route_open_url_text(&state, PAGE.to_owned()), None);
    settle(&state);
    assert!(jump_playlist_index(&state, 1));
    settle(&state);
    let playing = Some(PlaybackState {
        time_pos: Some(95.0),
        duration: Some(200.0),
        ..PlaybackState::default()
    });
    let previous = mpris_snapshot_from_state(&state.borrow(), playing);
    assert_eq!(previous.position_us, 95_000_000);

    // Removing One renumbers Two's tracklist id while Two keeps playing.
    assert!(remove_playlist_item(&state, 0));
    let mut edited = mpris_snapshot_from_state(&state.borrow(), playing);
    assert_ne!(
        edited.track_id, previous.track_id,
        "the edit renumbers the id"
    );
    assert_eq!(
        mpris_track_transition_seek(&previous, &mut edited),
        None,
        "a queue edit must not emit Seeked(0)"
    );
    assert_eq!(edited.position_us, 95_000_000);

    // A real track change still resets the position.
    assert!(navigate_playlist(&state, 1));
    settle(&state);
    let mut changed = mpris_snapshot_from_state(&state.borrow(), playing);
    assert_eq!(mpris_track_transition_seek(&edited, &mut changed), Some(0));
    assert_eq!(changed.position_us, 0);
}

#[test]
fn a_playlist_page_opened_in_a_private_session_names_no_video_that_starts_after_it() {
    let root = tempfile::tempdir().unwrap();
    let state = player(root.path());
    set_private_session(&mut state.borrow_mut(), true);
    assert_eq!(route_open_url_text(&state, PAGE.to_owned()), None);
    set_private_session(&mut state.borrow_mut(), false);
    let is_private = |id: &str| {
        let state = state.borrow();
        let video = format!("https://www.youtube.com/watch?v={id}");
        assert_eq!(state.current_url.as_deref(), Some(video.as_str()));
        state
            .history
            .is_source_suppressed(&PlaylistItem::Url(video))
            && state.remote.is_unnamed(state.source_generation)
            && state.playlist.is_kept_from_next_start()
    };
    // Only this poll takes the answer, and the session is over.
    settle(&state);
    assert!(is_private("fixture0001"));
    assert!(navigate_playlist(&state, 1));
    settle(&state);
    assert!(is_private("fixture0002"));

    let video = "https://www.youtube.com/watch?v=fixture0001";
    assert_eq!(route_open_url_text(&state, video.to_owned()), None);
    settle(&state);
    assert!(!is_private("fixture0001"));
    assert!(!state.borrow().playlist.is_kept_from_next_start());
}

#[test]
fn a_removed_video_stays_out_when_a_queue_comes_to_the_page_that_begins_with_it() {
    let root = tempfile::tempdir().unwrap();
    let state = player(root.path());
    let video = PlaylistItem::Url("https://www.youtube.com/watch?v=fixture0001".to_owned());
    let film = root.path().join("film.mkv");
    fs::write(&film, []).unwrap();
    {
        let mut state = state.borrow_mut();
        state.history.suppress_source(&video);
        state.history.suppress_private(&video);
    }
    let rows = vec![
        PlaylistItem::Local(film),
        PlaylistItem::Url(PAGE.to_owned()),
    ];
    assert!(play_list(&state, rows));
    assert!(advance_playlist_on_eof(&state));
    settle(&state);
    assert_eq!(current_history_source(&state.borrow()), Some(video.clone()));
    let marks = state.borrow().history.marks(&video);
    assert!(marks.removed && marks.private, "it has not loaded");

    assert_eq!(route_open_url_text(&state, PAGE.to_owned()), None);
    settle(&state);
    assert_eq!(current_history_source(&state.borrow()), Some(video.clone()));
    assert!(!state.borrow().history.is_source_suppressed(&video));
}

/// #1657: nobody opened the first video of the page from elsewhere.
#[test]
fn the_first_video_of_a_page_in_the_music_queue_stays_music() {
    let root = tempfile::tempdir().unwrap();
    let state = player(root.path());
    let song = root.path().join("song.flac");
    fs::write(&song, []).unwrap();
    let rows = vec![
        PlaylistItem::Local(song),
        PlaylistItem::Url(PAGE.to_owned()),
    ];
    let music = okp_core::media_lanes::MediaLane::Music;
    assert!(crate::music_lane::start_lane(&state, music, rows, 0, 0.0));
    assert!(advance_playlist_on_eof(&state));
    settle(&state);
    let first = PlaylistItem::Url("https://www.youtube.com/watch?v=fixture0001".to_owned());
    assert_eq!(current_history_source(&state.borrow()), Some(first));
    let state = state.borrow();
    assert_eq!(state.lanes.active(), music);
    assert!(state.lanes.parked().is_none());
}

/// #1641: a song is played before the page is read.
#[test]
fn the_first_video_of_a_page_that_comes_back_from_under_a_song_opens_as_the_page_did() {
    /// When the player refuses another open at once.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Refused {
        Never,
        BeforeTheSong,
        OverTheSong,
    }
    // An address of the library that is gone.
    let refuse = |state: &Rc<RefCell<PlayerState>>| {
        let gone = PlaylistItem::Url("okpjellyfin://later/film.mkv".to_owned());
        let lane = okp_core::media_lanes::MediaLane::Video;
        assert!(!crate::music_lane::start_lane(
            state,
            lane,
            vec![gone],
            0,
            0.0
        ));
    };
    for (chosen, refused) in [
        (false, Refused::Never),
        (false, Refused::BeforeTheSong),
        (false, Refused::OverTheSong),
        (true, Refused::Never),
        (true, Refused::BeforeTheSong),
    ] {
        let root = tempfile::tempdir().unwrap();
        let state = player(root.path());
        let video = PlaylistItem::Url("https://www.youtube.com/watch?v=fixture0001".to_owned());
        let [film, song] = ["film.mkv", "song.flac"].map(|name| {
            let path = root.path().join(name);
            fs::write(&path, []).unwrap();
            PlaylistItem::Local(path)
        });
        state.borrow_mut().history.suppress_source(&video);
        if chosen {
            assert_eq!(route_open_url_text(&state, PAGE.to_owned()), None);
        } else {
            assert!(play_list(
                &state,
                vec![film, PlaylistItem::Url(PAGE.to_owned())]
            ));
            assert!(advance_playlist_on_eof(&state));
        }
        // As the poll of the window does.
        crate::music_lane::sync_loaded(&state, has_loaded_media(&state));
        if refused == Refused::BeforeTheSong {
            refuse(&state);
        }
        let lane = okp_core::media_lanes::MediaLane::Music;
        assert!(crate::music_lane::start_lane(
            &state,
            lane,
            vec![song],
            0,
            0.0
        ));
        if refused == Refused::OverTheSong {
            refuse(&state);
        }
        assert_eq!(
            crate::music_lane::swap_lanes(&state),
            crate::music_lane::LaneReturn::Swapped
        );
        settle(&state);
        assert_eq!(current_history_source(&state.borrow()), Some(video.clone()));
        let removed = state.borrow().history.marks(&video).removed;
        assert_eq!(removed, !chosen, "refused: {refused:?}");
    }
}

/// yt-dlp refuses every video to a guest, and writes down who asked for it.
fn asks_for_a_sign_in(root: &Path, state: &Rc<RefCell<PlayerState>>) {
    okp_test_fixtures::write_executable(
        &root.join("yt-dlp"),
        r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
case "$*" in
    *--flat-playlist*) cat flat.json; exit 0 ;;
    *--cookies*) echo signed >> asked ;;
    *) echo guest >> asked
       echo 'ERROR: [youtube] fixture: Sign in to confirm your age.' >&2
       exit 1 ;;
esac
echo '{"url":"http://127.0.0.1:9/stream.mp4"}'
"#,
    );
    let firefox = okp_core::youtube_access::ExternalCookies::Browser("firefox".to_owned());
    let mut state = state.borrow_mut();
    state.url_resolver.set_external_cookies(Some(firefox));
}

#[test]
fn the_videos_of_a_private_queue_are_looked_up_without_the_sign_in_after_the_session() {
    let video = "https://www.youtube.com/watch?v=fixture0003";
    for list in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let state = player(root.path());
        asks_for_a_sign_in(root.path(), &state);
        let asked = || {
            let path = root.path().join("asked");
            let asked = fs::read_to_string(&path).unwrap_or_default();
            let _ = fs::remove_file(path);
            asked
        };
        set_private_session(&mut state.borrow_mut(), true);
        if list {
            // It is still being read when the session ends.
            let file = root.path().join("list.m3u");
            let next = "https://www.youtube.com/watch?v=fixture0004";
            fs::write(&file, format!("{video}\n{next}\n")).unwrap();
            assert!(open_selected_local_paths(&state, vec![file], ""));
            assert!(state.borrow().playlist.is_opening());
        } else {
            assert_eq!(route_open_url_text(&state, PAGE.to_owned()), None);
        }
        set_private_session(&mut state.borrow_mut(), false);
        // At once: the video that plays may have to be looked up again.
        assert!(state.borrow().url_resolver.is_private());
        settle_playlist(&state);
        settle(&state);
        // The session is off, so the card does not ask to turn it off, and a retry stays private.
        let card = state.borrow().last_load_diagnostic.clone().unwrap().message;
        assert!(card.contains("Open the video again to use it."), "{card}");
        let first = asked();
        assert!(
            first.contains("guest") && !first.contains("signed"),
            "{first}"
        );
        for _ in 0..2 {
            assert!(navigate_playlist(&state, 1));
            settle(&state);
            let next = asked();
            assert!(next.contains("guest") && !next.contains("signed"), "{next}");
            sync_queue_prefetch(&state);
        }

        // Opened anew, it is looked up as usual, and so is what follows.
        let rows = [video, "https://www.youtube.com/watch?v=fixture0005"];
        let rows = rows.map(|url| PlaylistItem::Url(url.to_owned())).to_vec();
        if list {
            assert!(play_list(&state, rows));
        } else {
            assert_eq!(route_open_url_text(&state, video.to_owned()), None);
        }
        settle(&state);
        assert!(asked().contains("signed"), "the first one too");
        if list {
            assert!(navigate_playlist(&state, 1));
            settle(&state);
            assert!(asked().contains("signed"));
        }
    }
}

#[test]
fn a_public_queue_that_comes_back_after_a_private_session_is_looked_up_as_usual() {
    let root = tempfile::tempdir().unwrap();
    let state = player(root.path());
    set_private_session(&mut state.borrow_mut(), true);
    assert_eq!(route_open_url_text(&state, PAGE.to_owned()), None);
    settle(&state);
    set_private_session(&mut state.borrow_mut(), false);
    sync_queue_prefetch(&state);
    assert!(state.borrow().url_resolver.is_private());
    // A file needs no lookup, and the queue around it is public.
    let film = root.path().join("film.mkv");
    fs::write(&film, []).unwrap();
    load_media_path(&state, film);
    sync_queue_prefetch(&state);
    assert!(!state.borrow().url_resolver.is_private());
}

#[test]
fn a_private_page_whose_copy_is_refused_after_the_session_is_looked_up_without_the_sign_in() {
    let root = tempfile::tempdir().unwrap();
    let state = player(root.path());
    asks_for_a_sign_in(root.path(), &state);
    let page = "https://example.com/episode";
    let copy = root.path().join("cached.mp4");
    let item = PlaylistItem::Url(page.to_owned());
    {
        let mut state = state.borrow_mut();
        state.current_url = Some(page.to_owned());
        state.playlist = test_playlist(vec![item.clone()], Some(&item), false);
        let explicit = okp_core::history::HistoryOpenIntent::Explicit;
        state.history.dispatched(item.clone(), true, explicit);
        state.replay_engine_path = Some(copy.clone());
        state.replay_cache = crate::replay_cache::ReplayCacheRuntime::without_tool_for_tests(
            root.path().join("cache"),
        );
        set_private_session(&mut state, true);
        set_private_session(&mut state, false);
    }
    assert!(fallback_cached_replay_to_url(&state, copy.to_str()));
    assert!(state.borrow().url_resolver.is_resolving());
    assert!(state.borrow().url_resolver.is_private());
}

/// The page of a playlist was loaded by nobody's choice, and its first video waits as the page did.
#[test]
fn the_first_video_of_a_page_that_waits_for_play_waits_too() {
    for waits in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let state = player(root.path());
        assert_eq!(route_open_url_text(&state, PAGE.to_owned()), None);
        if waits {
            state.borrow_mut().history.restored_item_loads();
        }
        settle(&state);
        let state = state.borrow();
        let video = state.current_url.as_deref();
        assert_eq!(video, Some("https://www.youtube.com/watch?v=fixture0001"));
        assert_eq!(state.history.awaiting_play(), waits);
    }
}

/// The window shows the page from the moment it is opened, so a film that is still on its way
/// to a busy engine does not play under it (#1669).
#[test]
fn a_film_opened_right_before_a_page_does_not_play_under_it() {
    for has_yt_dlp in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let state = player(root.path());
        let film = root.path().join("film.wav");
        file_choices::silence(&film, 60);
        let silent = [("ao".to_owned(), "null".to_owned())];
        let mut mpv = Mpv::new_headless_with_options(&silent).expect("libmpv is required");
        mpv.start_event_pump_without_audio_devices();
        // Work that is ahead of the film.
        let work = "${pause}".repeat(50_000);
        for _ in 0..12 {
            mpv.command_async_with_userdata(&["expand-text", &work], 0)
                .unwrap();
        }
        state.borrow_mut().mpv = Some(mpv);
        if !has_yt_dlp {
            let resolver = &mut state.borrow_mut().url_resolver;
            resolver
                .configure(UrlResolverMode::Missing, None, Some(60_000))
                .unwrap();
        }

        load_media_path(&state, film);
        let page = "https://www.youtube.com/watch?v=fixture0007";
        load_media_url(&state, page.to_owned());
        assert_eq!(state.borrow().current_url.as_deref(), Some(page));

        let state = state.borrow();
        let mpv = state.mpv.as_ref().unwrap();
        mpv.command_async_with_userdata(&["set", "pause", "yes"], 1669)
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        let (mut answered, mut plays) = (None::<Instant>, false);
        // The engine is through with all of it, and had a second more to open the film.
        while answered.is_none_or(|at| at.elapsed() < Duration::from_secs(1)) {
            for event in mpv.take_lifecycle_events() {
                match event {
                    MpvEvent::CommandReply {
                        request_id: 1669, ..
                    } => answered = Some(Instant::now()),
                    MpvEvent::FileLoaded { .. } => plays = true,
                    MpvEvent::EndFile { .. } => plays = false,
                    _ => {}
                }
            }
            assert!(Instant::now() < deadline, "the engine never answered");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            !plays,
            "the film plays under the page, yt-dlp: {has_yt_dlp}"
        );
    }
}
