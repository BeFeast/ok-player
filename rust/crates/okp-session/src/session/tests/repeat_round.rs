//! A film of a server that repeats goes back to its start in the open stream (#1760).
use super::*;
use crate::playlist::{PlaylistAction, RepeatMode};
use crate::repeat_round::{BROKE_OFF, NOT_STARTED, START_LIMIT};

const FILM: &str = "okpjellyfin://session/Jellyfin.mkv";

const OTHER: &str = "https://example.org/second.mp4";

fn repeat(session: &Session, mode: RepeatMode) {
    let action = PlaylistAction::SetRepeat { mode };
    let _ = session.dispatch(&Command::Playlist { action });
}

fn plays(session: &Session, engine: &FakeState, source: MediaSource) {
    let _ = session.dispatch(&Command::Open {
        source,
        resume_from: None,
        audio_track: None,
        subtitle_track: None,
    });
    loaded(engine, 100.0);
    assert!(wait_for(|| session.snapshot().status == Status::Playing));
    for at in [99.0, 99.2, 99.4] {
        plays_at(session, engine, at);
    }
}

fn film(mode: RepeatMode) -> (Session, Arc<FakeState>) {
    let (session, engine) = fake_session();
    plays(&session, &engine, MediaSource::url(FILM));
    repeat(&session, mode);
    let holds = lock(&engine.end_holds).clone();
    assert_eq!(holds.last() == Some(&true), mode != RepeatMode::Off);
    session.drain_events();
    (session, engine)
}

fn plays_at(session: &Session, engine: &FakeState, at: f64) {
    engine.publish(
        |report| {
            report.playback.time_pos = Some(at);
            report.end = None;
        },
        vec![],
    );
    // Every look counts here, so none may be left to the event thread and its timing.
    session.next_wake();
}

/// The engine stands still at `place`.
fn stands(session: &Session, engine: &FakeState, place: f64) {
    engine.publish(
        |report| {
            report.playback.time_pos = Some(place);
            report.end = Some(Instant::now());
        },
        vec![],
    );
    // Every look counts here, so none may be left to the event thread and its timing.
    session.next_wake();
}

fn opens(engine: &FakeState) -> usize {
    let opened = |command: &&Command| matches!(command, Command::Open { .. });
    engine.forwarded().iter().filter(opened).count()
}

fn restarts(engine: &FakeState) -> usize {
    engine.restarts.load(Ordering::SeqCst)
}

fn rounds(events: &[Event]) -> usize {
    let round = |event: &&Event| matches!(event, Event::FilmRepeated {});
    events.iter().filter(round).count()
}

fn told_ended(events: &[Event]) -> bool {
    changes(events).iter().any(|change| {
        matches!(
            change,
            SnapshotChange::Status {
                value: Status::Ended | Status::Paused
            }
        )
    })
}

#[test]
fn each_round_counts_once_and_nothing_is_opened_or_shown_as_ended() {
    for mode in [RepeatMode::One, RepeatMode::All] {
        let (session, engine) = film(mode);
        let mut events = Vec::new();
        for round in 1..=3 {
            stands(&session, &engine, 100.0);
            assert_eq!(restarts(&engine), round);
            for at in [0.0, 0.2, 0.4, 99.0, 99.2] {
                plays_at(&session, &engine, at);
            }
            events.extend(session.drain_events());
        }
        assert_eq!(rounds(&events), 3);
        let ended = |event: &Event| matches!(event, Event::FilmEnded { .. });
        assert!(!events.iter().any(ended), "a round is not told twice");
        assert!(!told_ended(&events), "{events:?}");
        assert_eq!(session.snapshot().status, Status::Playing);
        assert_eq!(opens(&engine), 1);
        assert_eq!(*lock(&engine.end_holds), [true]);
    }
}

fn fails_with(session: &Session, engine: &FakeState, message: &str) {
    assert_eq!(engine.stopped_for_resolution.load(Ordering::SeqCst), 1);
    assert_eq!(*lock(&engine.end_holds), [true, false]);
    // The engine has let go of the end before the stop reached it.
    engine.publish(|_| {}, vec![ended(EndFileReason::Eof)]);
    assert!(wait_for(|| session.snapshot().status == Status::Ended));
    assert_eq!(session.snapshot().end_reason, Some(EndReason::Error));
    let events = session.drain_events();
    let ended = |event: &Event| matches!(event, Event::FilmEnded { .. });
    assert!(!events.iter().any(ended), "it broke off");
    let failures: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            Event::Error { message, .. } => Some(message.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(failures, [message], "one card");
    assert_eq!(opens(engine), 1, "nothing follows it");
}

#[test]
fn a_connection_that_breaks_off_is_no_round() {
    let (session, engine) = film(RepeatMode::One);
    engine.broke.store(true, Ordering::SeqCst);
    stands(&session, &engine, 40.0);
    assert_eq!(restarts(&engine), 0);
    fails_with(&session, &engine, BROKE_OFF);
}

#[test]
fn a_film_that_does_not_start_again_ends_after_one_try() {
    let (session, engine) = film(RepeatMode::One);
    stands(&session, &engine, 100.0);
    assert_eq!(rounds(&session.drain_events()), 1);
    // The server refused: the engine stands at the end again and nothing has played.
    stands(&session, &engine, 100.0);
    assert_eq!(restarts(&engine), 1);
    fails_with(&session, &engine, NOT_STARTED);
}

#[test]
fn a_start_that_never_comes_is_given_up() {
    let (session, engine) = film(RepeatMode::One);
    stands(&session, &engine, 100.0);
    session.drain_events();
    let late = Instant::now() + START_LIMIT + Duration::from_secs(1);
    lock(&session.shared.state).refresh(&*session.shared.engine, late);
    fails_with(&session, &engine, NOT_STARTED);
}

#[test]
fn an_end_is_let_go_as_soon_as_something_else_follows() {
    let (session, engine) = film(RepeatMode::All);
    let action = PlaylistAction::Queue {
        sources: vec![MediaSource::url(OTHER)],
        mode: crate::playlist::QueueMode::Append,
    };
    let _ = session.dispatch(&Command::Playlist { action });
    assert_eq!(*lock(&engine.end_holds), [true, false]);
    engine.publish(|_| {}, vec![ended(EndFileReason::Eof)]);
    assert!(wait_for(|| opens(&engine) == 2), "the next row opens");
    assert_eq!(restarts(&engine), 0);

    let (session, engine) = film(RepeatMode::One);
    repeat(&session, RepeatMode::Off);
    assert_eq!(*lock(&engine.end_holds), [true, false]);
    engine.publish(|_| {}, vec![ended(EndFileReason::Eof)]);
    assert!(wait_for(|| session.snapshot().status == Status::Ended));
    assert_eq!(session.snapshot().end_reason, Some(EndReason::Eof));
    assert_eq!(opens(&engine), 1);
}

#[test]
fn a_file_on_this_computer_is_opened_again_as_ever() {
    let (session, engine) = fake_session();
    let Command::Open { source, .. } = open("/media/a.mkv") else {
        unreachable!()
    };
    plays(&session, &engine, source);
    repeat(&session, RepeatMode::One);
    engine.publish(|_| {}, vec![ended(EndFileReason::Eof)]);
    assert!(wait_for(|| opens(&engine) == 2));
    assert!(lock(&engine.end_holds).is_empty());
}

#[test]
fn a_seek_of_the_viewer_that_the_server_refuses_is_no_round() {
    let (session, engine) = film(RepeatMode::One);
    plays_at(&session, &engine, 40.0);
    plays_at(&session, &engine, 40.2);
    let _ = session.dispatch(&Command::Seek {
        mode: SeekMode::Relative,
        precision: SeekPrecision::Exact,
        seconds: 10.0,
    });
    engine.broke.store(true, Ordering::SeqCst);
    stands(&session, &engine, 100.0);
    assert_eq!(rounds(&session.drain_events()), 0);
    assert_eq!(restarts(&engine), 0);
}

#[test]
fn next_and_close_work_while_the_end_is_held() {
    for close in [false, true] {
        let (session, engine) = fake_session();
        let action = PlaylistAction::Queue {
            sources: vec![MediaSource::url(OTHER)],
            mode: crate::playlist::QueueMode::Append,
        };
        plays(&session, &engine, MediaSource::url(FILM));
        let _ = session.dispatch(&Command::Playlist { action });
        repeat(&session, RepeatMode::One);
        stands(&session, &engine, 100.0);
        assert_eq!(restarts(&engine), 1);
        if close {
            let _ = session.dispatch(&Command::Close {});
            assert_eq!(session.snapshot().status, Status::Idle);
        } else {
            let action = PlaylistAction::Next {};
            let _ = session.dispatch(&Command::Playlist { action });
            assert_eq!(opens(&engine), 2);
            assert_eq!(session.snapshot().status, Status::Opening);
        }
        // The old end is still what the engine tells.
        publish_and_settle(&engine, |_| {});
        assert_eq!(restarts(&engine), 1);
        let events = session.drain_events();
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::Error { .. }))
        );
    }
}

/// #1762: without Repeat the engine ends the file, and says nothing of the connection.
#[test]
fn a_connection_that_breaks_off_does_not_lead_to_the_next_row() {
    let (session, engine) = fake_session();
    plays(&session, &engine, MediaSource::url(FILM));
    let action = PlaylistAction::Queue {
        sources: vec![MediaSource::url(OTHER)],
        mode: crate::playlist::QueueMode::Append,
    };
    let _ = session.dispatch(&Command::Playlist { action });
    plays_at(&session, &engine, 40.0);
    session.drain_events();
    engine.broke.store(true, Ordering::SeqCst);
    engine.publish(|_| {}, vec![ended(EndFileReason::Eof)]);
    assert!(wait_for(|| session.snapshot().status == Status::Ended));
    assert_eq!(session.snapshot().end_reason, Some(EndReason::Error));
    let QueryResult::StatusSurface { surface } = session.query(&Query::StatusSurface {}) else {
        panic!("no surface");
    };
    assert!(format!("{surface:?}").contains(BROKE_OFF), "{surface:?}");
    let events = session.drain_events();
    let card =
        |event: &&Event| matches!(event, Event::Error { message, .. } if message == BROKE_OFF);
    assert_eq!(events.iter().filter(card).count(), 1);
    assert_eq!(opens(&engine), 1);
}

/// A seek that the server refuses puts the engine at the end of the film. Nobody may keep that. A
/// film that never came to play has no place, and the last report is none either.
#[test]
fn the_place_of_a_broken_film_is_where_it_was_played() {
    for (repeats, played) in [
        (true, Some(40.0)),
        (false, Some(40.0)),
        (true, None),
        (false, None),
    ] {
        let (session, engine) = film(if repeats {
            RepeatMode::One
        } else {
            RepeatMode::Off
        });
        plays_at(&session, &engine, 50.0); // the target of a seek
        *lock(&engine.last_place) = played;
        engine.broke.store(true, Ordering::SeqCst);
        if repeats {
            engine.publish(
                |report| {
                    report.playback.time_pos = Some(40.0);
                    report.engine_position = Some(100.0);
                    report.end = Some(Instant::now());
                },
                vec![],
            );
            session.next_wake();
            // The clock is told ten times a second at most.
            assert!(wait_for(|| session.snapshot().time_pos == Some(40.0)));
        }
        engine.publish(|_| {}, vec![ended(EndFileReason::Eof)]);
        assert!(wait_for(|| session.snapshot().status == Status::Ended));
        assert_eq!(lock(&session.shared.state).failed_at, played);
        let events = session.drain_events();
        let cut = |event: &&Event| matches!(event, Event::FilmCutShort { place } if *place == 40.0);
        let cuts = events.iter().filter(cut).count();
        assert_eq!(cuts, usize::from(played.is_some()), "{events:?}");
    }
}

/// #1762: only an address that the engine reads itself asks the engine how it ended.
#[test]
fn a_lost_web_server_is_no_end_and_concerns_nothing_else() {
    use crate::repeat_round::WEB_BROKE_OFF;
    for (location, card) in [
        ("http://example.org/film.mkv", true),
        (OTHER, true),
        ("https://www.youtube.com/watch?v=0O91lY-CoeE", false),
        (FILM, false),
        ("okpjellyfin://session/Music.flac", false),
        ("smb://server/film.mkv", false),
    ] {
        let source = PlaylistItem::Url(location.into());
        assert_eq!(
            crate::repeat_round::is_plain_address(&source),
            card,
            "{location}"
        );
    }
    let local = MediaSource::local(Path::new("/tmp/http-film.mkv"));
    for (source, card) in [
        (MediaSource::url(OTHER), true),
        (MediaSource::url(FILM), false),
        (local, false),
    ] {
        for mode in [RepeatMode::Off, RepeatMode::One, RepeatMode::All] {
            let (session, engine) = fake_session();
            plays(&session, &engine, source.clone());
            // The end is held for a film that repeats, which has tests of its own.
            if mode != RepeatMode::Off && !card {
                continue;
            }
            repeat(&session, mode);
            *lock(&engine.last_place) = Some(40.0);
            engine.cut_short.store(true, Ordering::SeqCst);
            session.drain_events();
            let before = opens(&engine);
            engine.publish(|_| {}, vec![ended(EndFileReason::Eof)]);
            assert!(
                wait_for(|| session.snapshot().status == Status::Ended),
                "{source:?}"
            );
            session.next_wake();
            let failures: Vec<_> = session
                .drain_events()
                .into_iter()
                .filter_map(|event| match event {
                    Event::Error { message, .. } => Some(message),
                    Event::FilmCutShort { .. } => panic!("no library has it"),
                    _ => None,
                })
                .collect();
            let expected: &[&str] = if card { &[WEB_BROKE_OFF] } else { &[] };
            assert_eq!(failures, expected, "{source:?}, {mode:?}");
            assert_eq!(
                opens(&engine),
                before,
                "{source:?}, {mode:?}: nothing opens"
            );
        }
    }
}

/// #1762: a web address that came whole is an end as any other. The look that sees it opens the next one,
/// and nothing waits to find out whether the server comes back.
#[test]
fn a_whole_web_address_opens_the_next_one_in_the_same_look() {
    const NEXT: &str = "https://example.org/third.mp4";
    let (session, engine) = fake_session();
    let _ = session.dispatch(&Command::Playlist {
        action: PlaylistAction::Open {
            sources: vec![MediaSource::url(OTHER), MediaSource::url(NEXT)],
            subtitles: Default::default(),
        },
    });
    loaded(&engine, 100.0);
    let source = || session.snapshot().source.unwrap().location;
    assert!(wait_for(|| session.snapshot().duration.is_some()));
    assert_eq!(source(), OTHER);
    plays_at(&session, &engine, 99.4);
    session.drain_events();
    let before = opens(&engine);
    assert!(!engine.cut_short.load(Ordering::SeqCst));
    let since = Instant::now();
    engine.publish(|_| {}, vec![ended(EndFileReason::Eof)]);
    session.next_wake();
    assert_eq!(opens(&engine), before + 1);
    assert!(since.elapsed() < Duration::from_millis(900));
    assert_eq!(source(), NEXT);
    let errors = session.drain_events().into_iter();
    let mut errors = errors.filter(|event| matches!(event, Event::Error { .. }));
    assert_eq!(errors.next(), None);
}

/// The stream of a page and a copy of it have rules of their own for an end that comes too early, and
/// a live stream has no end.
#[test]
fn an_address_that_was_looked_up_does_not_ask_how_it_ended() {
    type Change = fn(&mut State);
    let changes: [(&str, Change); 3] = [
        ("a stream that was looked up", |state| {
            state.resolved_engine_url = Some("https://example.org/stream.mp4".to_owned());
        }),
        ("a copy", |state| {
            state.replay_engine_path = Some("/tmp/copy.mp4".into());
        }),
        ("live", |state| state.resolved_is_live = true),
    ];
    let source = PlaylistItem::Url(OTHER.to_owned());
    for (what, change) in changes {
        let (session, engine) = fake_session();
        plays(&session, &engine, MediaSource::url(OTHER));
        let mut state = lock(&session.shared.state);
        assert!(state.reads_plain_address(&source));
        change(&mut state);
        assert!(!state.reads_plain_address(&source), "{what}");
    }
}

#[test]
fn leaving_a_jellyfin_film_reports_only_a_recent_seek_target() {
    for leave in [
        Command::Close {},
        open("next.mp4"),
        Command::CloseForQuit {
            queue_incomplete: true,
        },
    ] {
        for (recent, broke) in [(true, false), (false, false), (true, true)] {
            let (session, engine) = film(RepeatMode::Off);
            let age = if recent {
                Duration::ZERO
            } else {
                okp_mpv::SeekUnderWay::ANSWERS_WITHIN
            };
            engine.publish(
                |report| {
                    report.playback.paused = true;
                    report.playback.time_pos = Some(40.0);
                    report.seeking = true;
                    report.arriving = Some(okp_mpv::SeekUnderWay::since(Instant::now() - age));
                },
                vec![],
            );
            session.next_wake();
            assert!(session.snapshot().seeking);
            engine.broke.store(broke, Ordering::SeqCst);
            let final_places = |events: Vec<Event>| {
                events
                    .into_iter()
                    .filter_map(|event| {
                        if let Event::FilmLeftAtSeek { source, place } = event {
                            assert_eq!(source, MediaSource::url(FILM));
                            Some(place)
                        } else {
                            None
                        }
                    })
                    .collect::<Vec<_>>()
            };
            assert!(final_places(session.drain_events()).is_empty());
            assert!(matches!(
                session.dispatch(&leave),
                DispatchResult::Accepted { .. }
            ));
            assert_eq!(
                final_places(session.drain_events()),
                if recent && !broke { vec![40.0] } else { vec![] }
            );
        }
    }
}
