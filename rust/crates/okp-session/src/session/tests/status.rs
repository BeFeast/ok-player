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

/// #1833: libmpv has no title once the file is unloaded, and the address stood in its place.
#[test]
fn a_web_video_keeps_its_name_beside_its_failure_card() {
    let (session, engine) = fake_session();
    let web = |name: &str| Command::Open {
        source: MediaSource {
            kind: SourceKind::Url,
            location: format!("https://media.example/{name}"),
            path_bytes: None,
        },
        resume_from: None,
        audio_track: None,
        subtitle_track: None,
    };
    let _ = session.dispatch(&web("one.mkv"));
    engine.publish(
        |observation| observation.title = Some("Long 2".to_owned()),
        vec![MpvEvent::FileLoaded {
            video_dimensions: None,
        }],
    );
    assert!(wait_for(
        || session.snapshot().title.as_deref() == Some("Long 2")
    ));
    engine.publish(
        |observation| observation.title = None,
        vec![MpvEvent::EndFile {
            reason: EndFileReason::Error(-13),
            path: None,
            diagnostic_messages: Vec::new(),
            last_duration: None,
        }],
    );
    assert!(matches!(surface(&session), StatusSurface::Failed { .. }));
    assert_eq!(session.snapshot().title.as_deref(), Some("Long 2"));
    let QueryResult::QueueView { view } = session.query(&Query::QueueView {}) else {
        panic!("no queue view");
    };
    assert_eq!(view.rows[0].title, "Long 2");

    // The next one does not take the name over.
    let _ = session.dispatch(&web("two.mkv"));
    assert_ne!(session.snapshot().title.as_deref(), Some("Long 2"));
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
