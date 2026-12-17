use super::*;

// A synthetic page without a real video id or metadata lookup.
const VIDEO: &str = "https://youtu.be/fixture01";
const DURATION: f64 = 1880.741;

fn setup(dir: &TestDir, private: bool) -> (Session, Arc<FakeState>) {
    let fake = write_fake_yt_dlp(
        dir.path(),
        r#"echo resolve >> "$0.calls"
printf '{"title":"Fixture","duration":1880.741,"url":"http://127.0.0.1:9009/source.mp4"}'"#,
    );
    let (session, engine) = fake_session();
    engine.report_loads.store(true, Ordering::SeqCst);
    configure_fake(&session, fake);
    if private {
        session.dispatch(&Command::History {
            action: HistoryAction::SetPrivate { enabled: true },
        });
    }
    (session, engine)
}

fn open(session: &Session, engine: &FakeState, page: &str, entry: usize) -> u64 {
    let DispatchResult::Accepted { request_id } = session.dispatch(&open_url_cmd(page)) else {
        panic!("expected a URL open");
    };
    play_resolved(session, engine, entry);
    request_id
}

fn position(session: &Session, engine: &FakeState, seconds: f64) {
    engine.publish(
        |obs| {
            obs.playback.duration = Some(DURATION);
            obs.playback.time_pos = Some(seconds);
        },
        vec![],
    );
    assert!(wait_for(|| session.snapshot().time_pos == Some(seconds)));
}

fn end(engine: &FakeState, entry: i64, reason: EndFileReason) {
    engine.publish_for_loads(
        |obs| {
            obs.playback.duration = None;
            obs.playback.time_pos = None;
        },
        vec![(
            MpvEvent::EndFile {
                reason,
                diagnostic_messages: vec![],
                path: None,
                last_duration: Some(DURATION),
            },
            Some(entry),
        )],
    );
}

#[test]
fn premature_guest_eof_resumes_the_waiting_extractor_without_advancing_the_queue() {
    let dir = TestDir::new();
    let (session, engine) = setup(&dir, false);
    let source = |url: &str| MediaSource {
        kind: SourceKind::Url,
        location: url.to_owned(),
        path_bytes: None,
    };
    let DispatchResult::Accepted { request_id } = session.dispatch(&Command::Playlist {
        action: PlaylistAction::Open {
            sources: vec![source(VIDEO), source("https://youtu.be/fixture02")],
            subtitles: Vec::new(),
        },
    }) else {
        panic!("expected a playlist open");
    };
    play_resolved(&session, &engine, 1);
    position(&session, &engine, 36.703);
    let mut alternate = lock(&engine.resolved_opens)[0].0.clone();
    alternate.media_url = "http://127.0.0.1:9010/full.mp4".into();
    lock(&session.shared.state)
        .url_resolver
        .stage_guest_fallback(alternate.clone(), request_id, None);
    // A pump wakeup may publish the unloaded observation before EndFile.
    engine.publish(
        |obs| {
            obs.playback.duration = None;
            obs.playback.time_pos = None;
        },
        vec![],
    );
    assert!(wait_for(|| session.snapshot().time_pos.is_none()));
    end(&engine, 1, EndFileReason::Eof);
    assert!(wait_for(|| lock(&engine.resolved_opens).len() == 2));
    {
        let opens = lock(&engine.resolved_opens);
        assert_eq!(opens[1].0.media_url, alternate.media_url);
        assert_eq!(opens[1].1, Some(36.703));
    }
    let QueryResult::Playlist { playlist } = session.query(&Query::Playlist {}) else {
        panic!("expected playlist");
    };
    assert_eq!(playlist.current_index, Some(0));
    play_resolved(&session, &engine, 2);
    assert!(wait_for(|| !session.snapshot().buffering));
    assert_eq!(session.snapshot().source.unwrap().location, VIDEO);
}

#[test]
fn fresh_vod_gets_one_new_resolution_and_never_loops_even_in_private() {
    for private in [false, true] {
        let dir = TestDir::new();
        let (session, engine) = setup(&dir, private);
        open(&session, &engine, VIDEO, 1);
        position(&session, &engine, 41.074);
        end(&engine, 1, EndFileReason::Eof);
        play_resolved(&session, &engine, 2);
        assert_eq!(lock(&engine.resolved_opens)[1].1, Some(41.074));
        end(&engine, 2, EndFileReason::Eof);
        assert!(wait_for(
            || session.snapshot().end_reason == Some(EndReason::Error)
        ));
        assert_eq!(lock(&engine.resolved_opens).len(), 2);
        let calls = fs::read_to_string(dir.path().join("fake-yt-dlp.calls")).unwrap();
        assert_eq!(calls.lines().count(), 2);
        if private {
            assert_eq!(lock(&session.shared.state).url_resolver.cached_streams(), 0);
        }
    }
}

#[test]
fn normal_tail_stop_and_superseded_entry_do_not_reopen_the_stream() {
    let dir = TestDir::new();
    let (session, engine) = setup(&dir, false);
    open(&session, &engine, VIDEO, 1);
    position(&session, &engine, DURATION - 0.5);
    end(&engine, 1, EndFileReason::Eof);
    assert!(wait_for(
        || session.snapshot().end_reason == Some(EndReason::Eof)
    ));
    open(&session, &engine, "https://youtu.be/fixture02", 2);
    end(&engine, 1, EndFileReason::Eof);
    assert_eq!(session.snapshot().status, Status::Playing);
    end(&engine, 2, EndFileReason::Stop);
    assert!(wait_for(
        || session.snapshot().end_reason == Some(EndReason::Stopped)
    ));
    assert_eq!(lock(&engine.resolved_opens).len(), 2);
}
