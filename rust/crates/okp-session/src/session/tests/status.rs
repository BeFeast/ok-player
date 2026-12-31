use super::*;
use crate::protocol::{SeekMode, SeekPrecision, StatusSurface};
use crate::status::FailureKind;

fn surface(session: &Session) -> StatusSurface {
    match session.query(&Query::StatusSurface {}) {
        QueryResult::StatusSurface { surface } => surface,
        other => panic!("not a status surface: {other:?}"),
    }
}

fn notices(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Notice { text } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn local(path: &str) -> MediaSource {
    MediaSource {
        kind: SourceKind::Local,
        location: path.to_owned(),
        path_bytes: None,
    }
}

#[test]
fn an_opening_source_is_loading_until_the_engine_has_loaded_it() {
    let (session, engine) = fake_session();
    assert_eq!(surface(&session), StatusSurface::Clear {});
    let _ = session.dispatch(&open("/media/Show/episode.mkv"));
    assert_eq!(
        surface(&session),
        StatusSurface::Loading {
            label: "Opening episode.mkv".to_owned()
        }
    );
    loaded(&engine, 10.0);
    assert!(wait_for(|| surface(&session) == StatusSurface::Clear {}));
}

#[test]
fn a_cache_stall_shows_buffering_with_the_engines_progress() {
    let (session, engine) = fake_session();
    let _ = session.dispatch(&open("/media/a.mkv"));
    loaded(&engine, 10.0);
    engine.publish(
        |observation| {
            observation.buffering = true;
            observation.buffering_percent = Some(38);
        },
        vec![],
    );
    assert_eq!(
        surface(&session),
        StatusSurface::Buffering {
            percent: Some(38),
            label: "Buffering 38%".to_owned()
        }
    );
    engine.publish(|observation| observation.buffering = false, vec![]);
    assert_eq!(surface(&session), StatusSurface::Clear {});
}

#[test]
fn a_load_that_fails_shows_the_cores_card_with_its_source_until_the_next_open() {
    let (session, engine) = fake_session();
    let _ = session.dispatch(&open("/media/missing.mkv"));
    engine.publish(
        |_| {},
        vec![MpvEvent::EndFile {
            reason: EndFileReason::Error(-13),
            path: None,
            diagnostic_messages: vec!["Failed to open /media/missing.mkv.".to_owned()],
            last_duration: None,
        }],
    );
    let StatusSurface::Failed { card } = surface(&session) else {
        panic!("no failure card after a failed load");
    };
    assert_eq!(card.kind, FailureKind::Application);
    assert_eq!(card.title, "Playback failed");
    assert_eq!(card.source, local("/media/missing.mkv"));
    assert!(card.detail.contains("Path: /media/missing.mkv"));

    // Retry opens the card's source again: the failure is gone while it loads.
    let _ = session.dispatch(&Command::Open {
        source: card.source.clone(),
        resume_from: None,
        audio_track: None,
        subtitle_track: None,
    });
    assert!(matches!(surface(&session), StatusSurface::Loading { .. }));
}

#[test]
fn an_open_the_engine_refuses_at_once_shows_a_card_and_a_close_clears_it() {
    let (session, engine) = fake_session();
    *lock(&engine.refuse_with) = Some("loadfile refused".to_owned());
    let _ = session.dispatch(&open("/media/a.mkv"));
    let StatusSurface::Failed { card } = surface(&session) else {
        panic!("no failure card after a refused open");
    };
    assert_eq!(card.source, local("/media/a.mkv"));
    assert!(card.detail.ends_with("Reason: loadfile refused"));
    let _ = session.dispatch(&Command::Close {});
    assert_eq!(surface(&session), StatusSurface::Clear {});
}

#[test]
fn a_failure_of_a_replaced_source_shows_no_card() {
    let (session, engine) = fake_session();
    let _ = session.dispatch(&open("/media/new.mkv"));
    engine.publish(
        |_| {},
        vec![MpvEvent::EndFile {
            reason: EndFileReason::Error(-13),
            path: Some("/media/old.mkv".to_owned()),
            diagnostic_messages: vec![],
            last_duration: None,
        }],
    );
    assert!(matches!(surface(&session), StatusSurface::Loading { .. }));
}

#[test]
fn accepted_commands_queue_one_notice_each_and_refused_ones_none() {
    let (session, engine) = fake_session();
    // Nothing is loaded: a seek is refused, a volume change is not.
    let _ = session.dispatch(&Command::Seek {
        seconds: 5.0,
        mode: SeekMode::Relative,
        precision: SeekPrecision::Keyframe,
    });
    let _ = session.dispatch(&Command::NudgeVolume { delta: -5.0 });
    assert_eq!(notices(&session.drain_events()), vec!["Volume 95%"]);

    let _ = session.dispatch(&open("/media/a.mkv"));
    loaded(&engine, 100.0);
    engine.publish(
        |observation| observation.playback.time_pos = Some(42.0),
        vec![],
    );
    assert!(wait_for(|| session.snapshot().time_pos == Some(42.0)));
    let _ = session.drain_events();
    for command in [
        Command::SetSpeed { speed: 1.5 },
        Command::SetSubtitleDelay { seconds: -0.125 },
        Command::SelectTrack {
            kind: TrackKind::Subtitle,
            id: None,
        },
        Command::ToggleMute {},
        Command::Seek {
            seconds: 10.0,
            mode: SeekMode::Relative,
            precision: SeekPrecision::Exact,
        },
        Command::TogglePause {},
    ] {
        let _ = session.dispatch(&command);
    }
    assert_eq!(
        notices(&session.drain_events()),
        vec![
            "Speed 1.50×",
            "Subtitle delay: -125 ms",
            "Subtitles off",
            "Muted",
            "00:52"
        ]
    );
}

#[test]
fn a_slow_remote_seek_wakes_the_shell_without_a_cache_pause_or_another_engine_event() {
    let (session, engine) = fake_session();
    let _ = session.dispatch(&Command::Open {
        source: MediaSource {
            kind: SourceKind::Url,
            location: "https://example.invalid/media.mp4".to_owned(),
            path_bytes: None,
        },
        resume_from: None,
        audio_track: None,
        subtitle_track: None,
    });
    loaded(&engine, 900.0);
    assert!(wait_for(|| session.snapshot().status == Status::Playing));
    session.drain_events();
    let wakeups = counting_wakeup(&session);
    let before = wakeups.load(Ordering::SeqCst);
    engine.publish(
        |o| {
            o.waiting_for_playback = true;
            // The demuxer can report a full cache while waiting for a new keyframe.
            o.buffering_percent = Some(100);
        },
        vec![],
    );
    assert_eq!(surface(&session), StatusSurface::Clear {});
    assert!(session.next_wake().is_some());
    assert!(wait_for(|| wakeups.load(Ordering::SeqCst) > before));
    assert!(changes(&session.drain_events()).contains(&SnapshotChange::Buffering { value: true }));
    assert!(matches!(
        surface(&session),
        StatusSurface::Buffering { percent: None, .. }
    ));
    engine.publish(|o| o.waiting_for_playback = false, vec![]);
    assert_eq!(surface(&session), StatusSurface::Clear {});
    assert!(!session.snapshot().buffering);
    engine.publish(|o| o.waiting_for_playback = true, vec![]);
    assert_eq!(surface(&session), StatusSurface::Clear {});
    let _ = session.dispatch(&open("/media/new.mkv"));
    loaded(&engine, 60.0);
    assert_eq!(surface(&session), StatusSurface::Clear {});
    assert!(!session.snapshot().buffering);
}

#[test]
fn user_pause_hides_a_stalled_stream_until_resumed() {
    let (session, engine) = fake_session();
    session.dispatch(&open("/media/clip.mkv"));
    loaded(&engine, 60.0);
    engine.publish(
        |o| {
            o.playback.paused = true;
            o.buffering = true;
            o.waiting_for_playback = true;
        },
        vec![],
    );
    assert_eq!(session.snapshot().status, Status::Paused);
    assert_eq!(surface(&session), StatusSurface::Clear {});
    engine.publish(|o| o.playback.paused = false, vec![]);
    assert!(matches!(surface(&session), StatusSurface::Buffering { .. }));
    session.dispatch(&Command::Close {});
    assert_eq!(surface(&session), StatusSurface::Clear {});
}

/// #1922: a file that has loaded has a size, and the surface of a shell can still hold the picture of
/// the film before. A late word about that film does not count for the next one.
#[test]
fn a_source_is_presented_from_its_own_first_frame_to_its_end() {
    let (session, engine) = fake_session();
    engine.report_loads.store(true, Ordering::SeqCst);
    let restart = |load: i64| {
        let first = MpvEvent::PlaybackRestart { path: None };
        engine.publish_for_loads(|_| {}, vec![(first, Some(load))]);
        publish_and_settle(&engine, |_| {});
    };
    let load = |load: i64| {
        engine.publish_for_loads(
            |observation| {
                observation.video = Some(VideoDimensions {
                    width: 1920,
                    height: 1080,
                });
                observation.playback.duration = Some(60.0);
            },
            vec![(file_loaded(), Some(load))],
        );
        assert!(wait_for(|| {
            let snapshot = session.snapshot();
            snapshot.status == Status::Playing && snapshot.video.is_some()
        }));
    };
    let _ = session.dispatch(&open("/media/red.mkv"));
    load(1);
    assert!(!session.snapshot().presented);
    session.drain_events();
    restart(1);
    assert!(session.snapshot().presented);
    let told = changes(&session.drain_events());
    assert!(told.contains(&SnapshotChange::Presented { value: true }));

    // A jump and a pause keep the picture.
    publish_and_settle(&engine, |observation| {
        observation.seeking = true;
        observation.playback.paused = true;
    });
    assert!(session.snapshot().presented);
    publish_and_settle(&engine, |observation| {
        observation.seeking = false;
        observation.playback.paused = false;
    });

    let _ = session.dispatch(&open("/media/blue.mkv"));
    assert!(!session.snapshot().presented);
    restart(1);
    load(2);
    assert!(!session.snapshot().presented, "that was the red film");
    restart(2);
    assert!(session.snapshot().presented);

    let _ = session.dispatch(&Command::Close {});
    assert!(!session.snapshot().presented);
}

fn picture_loads(session: &Session, engine: &FakeState, load: i64) {
    engine.publish_for_loads(
        |observation| {
            observation.video = Some(VideoDimensions {
                width: 1920,
                height: 1080,
            });
            observation.playback.duration = Some(60.0);
        },
        vec![(file_loaded(), Some(load))],
    );
    assert!(wait_for(|| session.snapshot().status == Status::Playing));
    let first = MpvEvent::PlaybackRestart { path: None };
    engine.publish_for_loads(|_| {}, vec![(first, Some(load))]);
    assert!(wait_for(|| session.snapshot().presented));
}

const RED: &str = "/media/red.mkv";

/// A film that has been on the screen, as load 1.
fn shows_red() -> (Session, Arc<FakeState>) {
    let (session, engine) = fake_session();
    engine.report_loads.store(true, Ordering::SeqCst);
    let _ = session.dispatch(&open(RED));
    picture_loads(&session, &engine, 1);
    session.drain_events();
    (session, engine)
}

#[test]
fn repeat_keeps_the_picture_of_the_same_file_from_round_to_round() {
    let (session, engine) = shows_red();
    let action = crate::playlist::PlaylistAction::SetRepeat {
        mode: crate::playlist::RepeatMode::One,
    };
    let _ = session.dispatch(&Command::Playlist { action });
    session.drain_events();
    for round in 1..=2 {
        engine.publish_for_loads(|_| {}, vec![(ended(EndFileReason::Eof), Some(round))]);
        assert!(wait_for(|| session.snapshot().status == Status::Opening));
        let next = session.snapshot();
        assert!(next.picture_kept && !next.presented, "round {round}");
        let told = statuses_of(&session.drain_events());
        assert!(!told.contains(&Status::Ended), "round {round}: {told:?}");
        picture_loads(&session, &engine, round + 1);
        assert!(
            !session.snapshot().picture_kept,
            "it has a picture of its own"
        );
        session.drain_events();
    }
}

#[test]
fn a_picture_is_not_kept_past_another_film_a_close_or_a_private_switch() {
    let private = |enabled| Command::History {
        action: HistoryAction::SetPrivate { enabled },
    };
    let ways: [(&str, Vec<Command>); 5] = [
        ("another film", vec![open("/media/blue.mkv")]),
        ("close", vec![Command::Close {}]),
        ("private", vec![private(true)]),
        ("private and back", vec![private(true), private(false)]),
        ("nothing", vec![]),
    ];
    for (way, commands) in ways {
        let (session, _engine) = shows_red();
        for command in &commands {
            let _ = session.dispatch(command);
        }
        let _ = session.dispatch(&open(RED));
        let next = session.snapshot();
        assert_eq!(next.status, Status::Opening, "{way}");
        assert_eq!(next.picture_kept, commands.is_empty(), "{way}");
    }
}

#[test]
fn a_file_that_does_not_open_again_keeps_no_picture() {
    let (session, engine) = shows_red();
    let _ = session.dispatch(&open(RED));
    assert!(session.snapshot().picture_kept);
    engine.publish_for_loads(|_| {}, vec![(ended(EndFileReason::Error(-13)), Some(2))]);
    assert!(wait_for(|| session.snapshot().status == Status::Ended));
    assert!(!session.snapshot().picture_kept);
}
