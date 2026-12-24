use super::*;
use serde_json::Value;

fn query(session: &Session) -> Value {
    let json = session.query_json(include_str!(
        "../../../../fixtures/media_information/query-with-page.json"
    ));
    serde_json::from_str(&json).unwrap()
}

fn inspect(engine: &FakeState, entry: i64) {
    let stream = "http://127.0.0.1:9/video.mp4?sig=private";
    let mut file = okp_mpv::InfoSection::new("File");
    file.add("Container", "MP4");
    file.add("Path", stream);
    *lock(&engine.media_info) = Some((
        entry,
        okp_mpv::MediaInfo {
            title: stream.into(),
            path: Some(stream.into()),
            sections: vec![file],
            tracks: vec![],
        },
    ));
}

#[test]
fn a_direct_stream_cannot_supply_a_browser_destination_or_expose_a_local_route() {
    let (session, engine) = fake_session();
    engine.report_loads.store(true, Ordering::SeqCst);
    let route = "http://127.0.0.1:9/movie.mp4?token=private";
    session.dispatch(&open_url_cmd(route));
    engine.publish_for_loads(
        |obs| obs.title = Some(route.into()),
        vec![(file_loaded(), Some(1))],
    );
    inspect(&engine, 1);
    let result = query(&session);
    let info = &result["result"]["media_information_with_page"]["information"];
    assert_eq!(info["title"], "Network media");
    assert!(info.get("youtube").is_none());
    assert!(info["path"].is_null());
    let text = result.to_string();
    assert!(!text.contains("private") && !text.contains("127.0.0.1"));
}

#[test]
fn youtube_media_information_follows_the_current_load_without_resolving_again() {
    let tmp = TestDir::new();
    let fake = write_fake_yt_dlp(
        tmp.path(),
        r#"echo 1 >> "$0.calls"
case "$*" in
  *fixture0001*) printf '%s\n' '{"id":"fixture0001","title":"First","description":"  First line\n\n第二行 1:20 https://example.org/a  ","channel":"Fixture Channel","channel_id":"UCaaaaaaaaaaaaaaaaaaaaaa","upload_date":"20261220","view_count":1234567,"like_count":890,"categories":["Music"],"tags":["live","encore"],"url":"http://127.0.0.1:9/video.mp4?sig=private"}' ;;
  *) printf '%s\n' '{"id":"fixture0002","description":"  ","url":"http://127.0.0.1:9/video.mp4?sig=private"}' ;;
esac"#,
    );
    let (session, engine) = fake_session();
    engine.report_loads.store(true, Ordering::SeqCst);
    configure_fake(&session, fake);
    let load = |url, entry| {
        session.dispatch(&open_url_cmd(url));
        assert!(wait_for(
            || lock(&engine.resolved_opens).len() == entry as usize
        ));
        assert!(query(&session)["result"]["media_information_with_page"]["information"].is_null());
        engine.publish_for_loads(
            |obs| obs.playback.duration = Some(600.0),
            vec![(file_loaded(), Some(entry))],
        );
        assert!(wait_for(|| session.snapshot().status == Status::Playing));
        assert!(query(&session)["result"]["media_information_with_page"]["information"].is_null());
        inspect(&engine, entry);
    };

    load("https://youtu.be/fixture0001?si=secret", 1);
    let expected: Value = serde_json::from_str(include_str!(
        "../../../../fixtures/media_information/youtube.json"
    ))
    .unwrap();
    assert_eq!(query(&session), expected);
    assert_eq!(query(&session), expected);

    let legacy = session.query_json(include_str!(
        "../../../../fixtures/media_information/query.json"
    ));
    let legacy: Value = serde_json::from_str(&legacy).unwrap();
    let sheet = &legacy["result"]["media_information"]["information"];
    assert_eq!(sheet["title"], "First");
    assert!(sheet.get("youtube").is_none());
    assert!(sheet.get("description_parts").is_none());

    load(
        "https://www.youtube.com/watch?v=fixture0002&token=private",
        2,
    );
    let second = query(&session);
    let info = &second["result"]["media_information_with_page"]["information"];
    assert_eq!(
        info["youtube"]["page_url"],
        "https://www.youtube.com/watch?v=fixture0002"
    );
    assert!(info["youtube"]["description"].is_null());
    let text = second.to_string();
    assert!(!text.contains("private") && !text.contains("127.0.0.1") && !text.contains("First"));

    session.dispatch(&open("/media/local.mkv"));
    engine.publish_for_loads(|_| {}, vec![(file_loaded(), Some(3))]);
    inspect(&engine, 3);
    let local = query(&session);
    let info = &local["result"]["media_information_with_page"]["information"];
    assert_eq!(info["path"], "/media/local.mkv");
    assert!(info.get("youtube").is_none());
    let calls = fs::read_to_string(tmp.path().join("fake-yt-dlp.calls")).unwrap();
    assert_eq!(calls.lines().count(), 2);
}

#[test]
fn a_facebook_video_shows_its_page_and_leaves_nothing_behind() {
    let tmp = TestDir::new();
    let fake = write_fake_yt_dlp(
        tmp.path(),
        r#"echo 1 >> "$0.calls"
case "$*" in
  *reel/123*) printf '%s\n' '{"id":"123","title":"A reel","description":"Drop at 0:05","uploader":"Some Page","uploader_id":"100","upload_date":"20261220","url":"http://127.0.0.1:9/video.mp4?sig=private"}' ;;
  *) printf '%s\n' '{"id":"9","title":"Elsewhere","description":"Other 0:05","url":"http://127.0.0.1:9/video.mp4?sig=private"}' ;;
esac"#,
    );
    let (session, engine) = fake_session();
    engine.report_loads.store(true, Ordering::SeqCst);
    configure_fake(&session, fake);
    // A Private Session shows what the open brought and keeps none of it.
    session.dispatch(&Command::History {
        action: HistoryAction::SetPrivate { enabled: true },
    });
    let load = |url, entry| {
        session.dispatch(&open_url_cmd(url));
        assert!(wait_for(
            || lock(&engine.resolved_opens).len() == entry as usize
        ));
        engine.publish_for_loads(
            |obs| obs.playback.duration = Some(20.0),
            vec![(file_loaded(), Some(entry))],
        );
        assert!(wait_for(|| session.snapshot().status == Status::Playing));
        inspect(&engine, entry);
    };
    load("https://m.facebook.com/reel/123/?mibextid=private", 1);
    let mut expected: Value = serde_json::from_str(include_str!(
        "../../../../fixtures/media_information/web-page.json"
    ))
    .unwrap();
    let first = query(&session);
    expected["result"]["media_information_with_page"]["source_generation"] =
        first["result"]["media_information_with_page"]["source_generation"].clone();
    assert_eq!(first, expected);
    assert_eq!(lock(&session.shared.state).url_resolver.cached_streams(), 0);

    load("https://example.test/video", 2);
    let second = query(&session);
    let info = &second["result"]["media_information_with_page"]["information"];
    assert!(info.get("web_page").is_none() && info.get("description_parts").is_none());
    assert!(!second.to_string().contains("facebook"));
    let calls = fs::read_to_string(tmp.path().join("fake-yt-dlp.calls")).unwrap();
    assert_eq!(calls.lines().count(), 2, "the page costs no extra run");
}

#[test]
fn replay_uses_only_the_current_public_videos_cached_description() {
    use okp_core::media_download::{DownloadJobId, DownloadedMedia};
    use okp_core::replay_cache::ReplayCache;
    use okp_core::replay_handoff::{
        CachedMediaMetadata, TrackDescriptor, compute_content_fingerprint,
    };

    let tmp = TestDir::new();
    let first = "https://www.youtube.com/watch?v=fixture0001";
    let second = "https://www.youtube.com/watch?v=fixture0002";
    let cache = ReplayCache::open(tmp.path().join("replay-cache"), 1024 * 1024).unwrap();
    let mut wav = Vec::with_capacity(44 + 16000);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&16036u32.to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&8000u32.to_le_bytes());
    wav.extend_from_slice(&16000u32.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&16000u32.to_le_bytes());
    wav.resize(44 + 16000, 0);
    for (job, url, vid) in [(1, first, "fixture0001"), (2, second, "fixture0002")] {
        let selector = url_resolver::select_ytdl_format(url, []);
        let staging = cache
            .begin_download_for_format(url, DownloadJobId(job), Some(&selector))
            .unwrap();
        let path = staging
            .download_target()
            .staging_directory
            .join("media.wav");
        fs::write(&path, &wav).unwrap();
        let fp = compute_content_fingerprint(&path).unwrap();
        let meta = CachedMediaMetadata {
            video_id: Some(vid.to_owned()),
            duration_ms: Some(1000),
            verified_duration_ms: Some(1000),
            has_video: Some(false),
            has_audio: Some(true),
            container_verified: true,
            audio_tracks: vec![TrackDescriptor {
                id: 1,
                lang: Some("eng".to_owned()),
                ..Default::default()
            }],
            availability: Some("public".to_owned()),
            ..CachedMediaMetadata::default()
        };
        cache
            .complete_download_with_metadata(
                staging,
                DownloadedMedia::new(path, wav.len() as u64).unwrap(),
                1,
                Some(fp),
                Some(meta),
            )
            .unwrap();
    }
    drop(cache);

    let (session, engine) = fake_session();
    engine.report_loads.store(true, Ordering::SeqCst);
    // Give only the replay cache a directory. No poster downloads in this test.
    lock(&session.shared.state).replay_cache = SessionReplayCache::new(
        Some(tmp.path().to_owned()),
        false,
        1024 * 1024,
        None,
        Arc::new(|| {}),
    );
    configure_fake(
        &session,
        write_fake_yt_dlp(
            tmp.path(),
            r#"echo 1 >> "$0.calls"
echo '{"id":"fixture0001","description":"First video","uploader":"First channel","view_count":42,"url":"http://127.0.0.1:9/video.mp4?sig=private"}'"#,
        ),
    );
    let play = |action, entry| {
        assert!(matches!(
            session.dispatch(&Command::Playlist { action }),
            DispatchResult::Accepted { .. }
        ));
        assert!(wait_for(|| engine.loads.load(Ordering::SeqCst) == entry));
        if entry == 2 {
            // The first stream is open. Make the saved second video available
            // before FileLoaded lets the queue speculate about its successor.
            assert_eq!(
                session.dispatch(&Command::ReplayCache {
                    action: ReplayCacheAction::SetEnabled { enabled: true },
                }),
                DispatchResult::Applied {}
            );
        }
        engine.publish_for_loads(|_| {}, vec![(file_loaded(), Some(entry))]);
        assert!(wait_for(|| session.snapshot().status == Status::Playing));
        inspect(&engine, entry);
    };
    let video = || {
        query(&session)["result"]["media_information_with_page"]["information"]["youtube"].clone()
    };
    play(
        PlaylistAction::OpenSaved {
            sources: vec![
                MediaSource::local(&tmp.path().join("intro.mp4")),
                MediaSource::url(first),
                MediaSource::url(second),
            ],
            index: 0,
            youtube_titles: vec![None, Some("One".into()), Some("Two".into())],
        },
        1,
    );
    // Next cancels a still-running prefetch and starts a foreground resolve.
    // Exercise adoption of a completed result, regardless of process timing.
    assert!(wait_for(|| session.test_queue_prefetch_ready()));
    assert!(session.test_prefetching_url(first));
    play(PlaylistAction::Next {}, 2);
    assert_eq!(video()["description"], "First video");
    assert_eq!(video()["channel"], "First channel");
    assert_eq!(video()["view_count"], 42);
    assert!(!session.test_prefetching_url(second));
    play(PlaylistAction::Next {}, 3);
    assert_eq!(video()["page_url"], second);
    assert!(video()["description"].is_null());
    assert!(
        video()["channel"].is_null(),
        "no facts carry over to another video"
    );
    play(PlaylistAction::Previous {}, 4);
    assert_eq!(lock(&engine.resolved_opens).len(), 1);
    assert_eq!(video()["page_url"], first);
    assert_eq!(video()["description"], "First video");
    assert_eq!(video()["channel"], "First channel");
    for enabled in [true, false] {
        session.dispatch(&Command::History {
            action: HistoryAction::SetPrivate { enabled },
        });
        assert_eq!(video()["page_url"], first);
        assert!(video()["description"].is_null());
    }
    let calls = fs::read_to_string(tmp.path().join("fake-yt-dlp.calls")).unwrap();
    assert_eq!(calls.lines().count(), 1);
}
