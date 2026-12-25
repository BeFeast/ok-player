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

#[test]
fn a_refused_guest_is_replaced_before_releasing_audio_or_publishing_playback() {
    let dir = TestDir::new();
    let (session, engine) = setup(&dir, false);
    let DispatchResult::Accepted { request_id } = session.dispatch(&open_url_cmd(VIDEO)) else {
        panic!("expected open");
    };
    assert!(wait_for(|| lock(&engine.resolved_opens).len() == 1));
    let mut alternate = lock(&engine.resolved_opens)[0].0.clone();
    alternate.media_url = "http://127.0.0.1:9010/full.mp4".into();
    {
        let mut state = lock(&session.shared.state);
        state
            .url_resolver
            .stage_guest_fallback(alternate.clone(), request_id, None);
        state.guest_start = Some(GuestStart::Loading);
        *lock(&engine.youtube_refusal) = Some(403);
        engine.publish_for_loads(
            |obs| {
                obs.playback.duration = Some(DURATION);
                obs.playback.time_pos = Some(0.0);
                obs.playback.paused = true;
            },
            vec![(
                MpvEvent::FileLoaded {
                    video_dimensions: None,
                },
                Some(1),
            )],
        );
    }
    assert!(wait_for(|| lock(&engine.resolved_opens).len() == 2));
    assert_eq!(
        lock(&engine.resolved_opens)[1].0.media_url,
        alternate.media_url
    );
    assert_eq!(session.snapshot().status, Status::Opening);
    assert_eq!(engine.stopped_for_resolution.load(Ordering::SeqCst), 1);
    assert!(
        !engine
            .forwarded()
            .iter()
            .any(|cmd| matches!(cmd, Command::SetPaused { paused: false }))
    );
    *lock(&engine.youtube_refusal) = None;
    engine.publish(|obs| obs.playback.paused = false, vec![]);
    play_resolved(&session, &engine, 2);
}

#[test]
fn a_late_refusal_resolves_under_the_playing_prefix_and_uses_the_latest_position() {
    let dir = TestDir::new();
    let (session, engine) = setup(&dir, false);
    let fake = write_fake_yt_dlp(
        dir.path(),
        r#"if test -e "$0.first"; then
touch "$0.preparing"
while ! test -e "$0.ready"; do sleep 0.01; done
echo '{"title":"Fixture","duration":1880.741,"url":"http://127.0.0.1:9009/second.mp4"}'
else
touch "$0.first"
echo '{"title":"Fixture","duration":1880.741,"url":"http://127.0.0.1:9009/first.mp4"}'
fi"#,
    );
    configure_fake(&session, fake);
    open(&session, &engine, VIDEO, 1);
    position(&session, &engine, 15.0);
    engine.publish(|obs| obs.playback.cache_duration = Some(40.0), vec![]);
    *lock(&engine.youtube_refusal) = Some(403);
    engine.publish(|_| {}, vec![]);
    assert!(wait_for(|| dir
        .path()
        .join("fake-yt-dlp.preparing")
        .exists()));
    assert_eq!(engine.stopped_for_resolution.load(Ordering::SeqCst), 0);
    assert_eq!(session.snapshot().status, Status::Playing);
    assert!(!session.snapshot().buffering);
    position(&session, &engine, 20.875);
    fs::write(dir.path().join("fake-yt-dlp.ready"), "").unwrap();
    assert!(wait_for(|| lock(&engine.resolved_opens).len() == 2));
    assert_eq!(lock(&engine.resolved_opens)[1].1, Some(20.875));
    *lock(&engine.youtube_refusal) = None;
    play_resolved(&session, &engine, 2);
    assert!(wait_for(|| !session.snapshot().buffering));
    assert_eq!(session.snapshot().source.unwrap().location, VIDEO);
}

#[test]
fn a_refused_track_is_not_loaded_twice_or_retried_on_user_pause() {
    let dir = TestDir::new();
    let (session, engine) = setup(&dir, false);
    open(&session, &engine, VIDEO, 1);
    engine.publish(|obs| obs.playback.paused = true, vec![]);
    assert!(wait_for(|| session.snapshot().status == Status::Paused));
    *lock(&engine.youtube_refusal) = Some(403);
    engine.publish(|obs| obs.playback.cache_duration = Some(40.0), vec![]);
    assert_eq!(session.snapshot().status, Status::Paused);
    assert_eq!(lock(&engine.resolved_opens).len(), 1);
    engine.publish(|obs| obs.playback.paused = false, vec![]);
    let log = dir.path().join("fake-yt-dlp.calls");
    assert!(wait_for(|| fs::read_to_string(&log)
        .unwrap()
        .lines()
        .count()
        == 2));
    assert!(wait_for(|| !lock(&session.shared.state)
        .url_resolver
        .is_resolving()));
    assert_eq!(lock(&engine.resolved_opens).len(), 1);
    end(&engine, 1, EndFileReason::Eof);
    assert!(wait_for(
        || session.snapshot().end_reason == Some(EndReason::Error)
    ));
    assert_eq!(fs::read_to_string(log).unwrap().lines().count(), 2);
}

#[derive(Clone, Copy, PartialEq)]
enum Private {
    Never,
    BeforeTheOpen,
    WhileItOpens,
    /// It ends again before the lookup does.
    ForAMomentWhileItOpens,
    WhileTheCookiesAreUsed,
}

#[test]
fn the_viewers_youtube_cookies_stay_out_of_a_private_session() {
    for private in [
        Private::Never,
        Private::BeforeTheOpen,
        Private::WhileItOpens,
        Private::ForAMomentWhileItOpens,
        Private::WhileTheCookiesAreUsed,
    ] {
        let dir = TestDir::new();
        // YouTube refuses everybody who is not signed in, once the test lets it answer.
        let fake = write_fake_yt_dlp(
            dir.path(),
            r#"case "$*" in
  *--cookies*) [ -e "$0.hold" ] && : > "$0.signed" && exec sleep 600
    printf '{"title":"Fixture","duration":60,"url":"http://127.0.0.1:9/source.mp4"}'; exit 0 ;;
esac
n=0
while [ ! -e "$0.answer" ] && [ $n -lt 1000 ]; do sleep 0.02; n=$((n + 1)); done
echo "ERROR: [youtube] fixture0001: Sign in to confirm you are not a bot." >&2
exit 1"#,
        );
        let answer = format!("{fake}.answer");
        let signed = PathBuf::from(format!("{fake}.signed"));
        let used = private == Private::WhileTheCookiesAreUsed;
        if used {
            fs::write(format!("{fake}.hold"), "").unwrap();
        }
        let (session, engine) = fake_session();
        configure_fake(&session, fake);
        let firefox = okp_core::youtube_access::ExternalCookies::Browser("firefox".to_owned());
        lock(&session.shared.state)
            .url_resolver
            .set_external_cookies(Some(firefox));
        let set_private = |enabled| {
            session.dispatch(&Command::History {
                action: HistoryAction::SetPrivate { enabled },
            });
        };

        if private == Private::BeforeTheOpen {
            set_private(true);
        }
        session.dispatch(&open_url_cmd("https://youtu.be/fixture0001"));
        assert!(wait_for(|| dir.path().join(FAKE_INVOCATIONS).exists()));
        match private {
            Private::WhileItOpens => set_private(true),
            Private::ForAMomentWhileItOpens => {
                set_private(true);
                set_private(false);
            }
            _ => {}
        }
        fs::write(&answer, "").unwrap();
        if used {
            assert!(wait_for(|| signed.exists()));
            set_private(true);
        }
        let mut refused = false;
        assert!(wait_for(|| {
            refused |= session
                .drain_events()
                .iter()
                .any(|event| matches!(event, Event::Error { .. }));
            refused || !lock(&engine.resolved_opens).is_empty()
        }));

        let calls = fake_invocations(dir.path());
        let public = private == Private::Never;
        let with_cookies = calls.matches("--cookies").count();
        assert_eq!(with_cookies, usize::from(public || used), "{calls}");
        assert_eq!(refused, !public, "{calls}");
    }
}

#[test]
fn a_video_whose_lookup_a_private_session_met_reaches_neither_history_nor_the_replay_cache() {
    for ends_at_once in [false, true] {
        let dir = TestDir::new();
        let answer = dir.path().join("answer");
        let fake = write_fake_yt_dlp(
            dir.path(),
            &format!(
                r#"while [ ! -e '{}' ]; do sleep 0.02; done
printf '{{"title":"Fixture","duration":4000,"url":"http://127.0.0.1:9/source.mp4"}}'"#,
                answer.display()
            ),
        );
        let handle = Arc::new(FakeState::default());
        let session = Session::start_with_cache(
            Box::new(FakeEngine(Arc::clone(&handle))),
            SessionHistory::open(&dir.path().join("data")),
            None,
            Some(dir.path().join("cache")),
        );
        configure_fake(&session, fake);
        session.dispatch(&open_url_cmd("https://youtu.be/fixture0001"));
        assert!(wait_for(|| dir.path().join(FAKE_INVOCATIONS).exists()));
        for enabled in [true, false] {
            if enabled || ends_at_once {
                session.dispatch(&Command::History {
                    action: HistoryAction::SetPrivate { enabled },
                });
            }
        }
        fs::write(&answer, "").unwrap();
        play_resolved(&session, &handle, 1);
        position(&session, &handle, 900.0);
        {
            let state = lock(&session.shared.state);
            assert!(state.replay_cache.is_private());
            assert_eq!(state.replay_cache.armed_url(), None);
            assert_eq!(state.url_resolver.cached_streams(), 0);
        }
        session.dispatch(&Command::Close {});
        drop(session);
        let history = fs::read_to_string(dir.path().join("data/history.json")).unwrap_or_default();
        assert!(!history.contains("fixture0001"), "{history}");
    }
}
