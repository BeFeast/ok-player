use std::sync::atomic::AtomicUsize;
use std::sync::mpsc;

use super::*;
use crate::protocol::{
    AbLoopView, Command, DispatchResult, Event, LyricsAction, MediaSource, Query, QueryResult,
    SeekDetailsAction, SeekDetailsActionResult, SeekMode, SeekPrecision, SourceKind,
};
use crate::seek_details::PREVIEW_FRAME_BYTES;
use okp_core::ab_loop::AbLoopMarkKind;
use okp_core::seek_preview::PreviewCapability;
use okp_mpv::{Chapter, MpvEvent};

fn open_loaded(
    session: &Session,
    fake: &Arc<FakeState>,
    source: MediaSource,
    time_pos: f64,
    duration: Option<f64>,
    fps: Option<f64>,
    chapters: Vec<Chapter>,
) {
    assert!(matches!(
        session.dispatch(&Command::Open {
            source,
            resume_from: None,
            audio_track: None,
            subtitle_track: None,
        }),
        DispatchResult::Accepted { .. }
    ));
    fake.publish(
        |obs| {
            obs.playback.time_pos = Some(time_pos);
            obs.playback.duration = duration;
            obs.playback.container_fps = fps;
            obs.playback.paused = false;
            obs.chapters = chapters;
        },
        vec![MpvEvent::FileLoaded {
            video_dimensions: None,
        }],
    );
    let _ = session.snapshot();
    let _ = session.drain_events();
}

#[test]
fn frame_step_relative_seek_go_to_time_and_copy_use_real_fps_and_accumulate() {
    let fake = Arc::new(FakeState::default());
    let session = Session::with_engine(Box::new(FakeEngine(Arc::clone(&fake))));
    open_loaded(
        &session,
        &fake,
        MediaSource {
            kind: SourceKind::Local,
            location: "/media/film.mkv".to_owned(),
            path_bytes: None,
        },
        5.0,
        Some(120.0),
        Some(24.0),
        Vec::new(),
    );

    // Query SeekDetails reports real FPS and frame 120.
    let QueryResult::SeekDetails { view } = session.query(&Query::SeekDetails {}) else {
        panic!("expected SeekDetails");
    };
    assert!(view.has_media);
    assert!(view.seekable);
    assert!(!view.live_unknown_duration);
    assert_eq!(view.container_fps, Some(24.0));
    assert_eq!(view.current_frame, Some(120));
    assert_eq!(view.current_readout.as_deref(), Some("00:05 · Frame 120"));
    assert_eq!(view.copy_time_text.as_deref(), Some("0:05"));
    assert_eq!(view.go_to_time_initial, "0:05");
    assert_eq!(view.go_to_time_hint, "Duration 2:00");
    assert_eq!(view.preview_capability, PreviewCapability::LocalThumbnail);

    // Two rapid frame-forward steps before pump updates accumulate to frame 121 then 122.
    let r1 = session.dispatch(&Command::SeekDetails {
        action: SeekDetailsAction::FrameStep { forward: true },
    });
    assert_eq!(
        r1,
        DispatchResult::SeekDetails {
            result: SeekDetailsActionResult::Stepped {
                target: 121.0 / 24.0,
                readout: "00:05 · Frame 121".to_owned(),
            }
        }
    );
    let r2 = session.dispatch(&Command::SeekDetails {
        action: SeekDetailsAction::FrameStep { forward: true },
    });
    assert_eq!(
        r2,
        DispatchResult::SeekDetails {
            result: SeekDetailsActionResult::Stepped {
                target: 122.0 / 24.0,
                readout: "00:05 · Frame 122".to_owned(),
            }
        }
    );
    assert_eq!(*lock(&fake.frame_steps), vec![true, true]);

    // Step backward returns to frame 121.
    let r3 = session.dispatch(&Command::SeekDetails {
        action: SeekDetailsAction::FrameStep { forward: false },
    });
    assert_eq!(
        r3,
        DispatchResult::SeekDetails {
            result: SeekDetailsActionResult::Stepped {
                target: 121.0 / 24.0,
                readout: "00:05 · Frame 121".to_owned(),
            }
        }
    );

    // Invalid Go to Time leaves playback untouched and returns InvalidTimecode.
    let before_forwarded = fake.forwarded().len();
    assert_eq!(
        session.dispatch(&Command::SeekDetails {
            action: SeekDetailsAction::GoToTime {
                text: "not-a-time".to_owned(),
            },
        }),
        DispatchResult::SeekDetails {
            result: SeekDetailsActionResult::InvalidTimecode {
                message: "Enter a valid timecode".to_owned(),
            },
        }
    );
    assert_eq!(fake.forwarded().len(), before_forwarded);

    // Valid Go to Time clamps to duration, dispatches absolute exact seek, and emits FPS readout.
    assert_eq!(
        session.dispatch(&Command::SeekDetails {
            action: SeekDetailsAction::GoToTime {
                text: "1:30".to_owned(),
            },
        }),
        DispatchResult::SeekDetails {
            result: SeekDetailsActionResult::Jumped {
                target: 90.0,
                readout: "01:30 · Frame 2160".to_owned(),
            },
        }
    );
    assert_eq!(
        fake.forwarded().last(),
        Some(&Command::Seek {
            seconds: 90.0,
            mode: SeekMode::Absolute,
            precision: SeekPrecision::Exact,
        })
    );

    // Copy current time emits formatted timecode and confirmation toast.
    let _ = session.drain_events();
    assert_eq!(
        session.dispatch(&Command::SeekDetails {
            action: SeekDetailsAction::CopyCurrentTime {},
        }),
        DispatchResult::SeekDetails {
            result: SeekDetailsActionResult::CopiedTime {
                text: "0:05".to_owned(),
                readout: "Copied 0:05".to_owned(),
            },
        }
    );
    assert!(session.drain_events().contains(&Event::Notice {
        text: "Copied 0:05".to_owned()
    }));

    // Relative seek uses real FPS and emits frame readout notice.
    assert!(matches!(
        session.dispatch(&Command::Seek {
            seconds: 5.0,
            mode: SeekMode::Relative,
            precision: SeekPrecision::Exact,
        }),
        DispatchResult::Accepted { .. }
    ));
    assert!(session.drain_events().contains(&Event::Notice {
        text: "00:10 · Frame 240".to_owned()
    }));
}

#[test]
fn ab_loop_cycles_sets_markers_region_registry_checked_and_clears_on_source_change() {
    let fake = Arc::new(FakeState::default());
    let mut session = Session::with_engine(Box::new(FakeEngine(Arc::clone(&fake))));
    session.commands = CommandRegistry::new(okp_core::Platform::MacOs, &["ab-loop".to_owned()])
        .unwrap()
        .into();
    open_loaded(
        &session,
        &fake,
        MediaSource {
            kind: SourceKind::Local,
            location: "/media/clip.mkv".to_owned(),
            path_bytes: None,
        },
        4.0,
        Some(20.0),
        Some(24.0),
        Vec::new(),
    );

    // 1. Set A at 4.0 s.
    let set_a = session.dispatch(&Command::SeekDetails {
        action: SeekDetailsAction::ToggleAbLoop {},
    });
    let DispatchResult::SeekDetails {
        result: SeekDetailsActionResult::AbLoopUpdated { ab_loop, notice },
    } = set_a
    else {
        panic!("expected AbLoopUpdated, got {set_a:?}");
    };
    assert_eq!(ab_loop.a, Some(4.0));
    assert_eq!(ab_loop.b, None);
    assert!(ab_loop.active);
    assert!(!ab_loop.looping);
    assert!(!ab_loop.clip_export_ready);
    assert_eq!(ab_loop.markers.len(), 1);
    assert_eq!(ab_loop.markers[0].kind, AbLoopMarkKind::Start);
    assert_eq!(ab_loop.markers[0].label, "A");
    assert_eq!(ab_loop.region, None);
    assert_eq!(notice.as_deref(), Some("A-B loop: start at 00:04"));

    // Command registry marks ab-loop checked while active.
    let QueryResult::CommandRegistry { commands } = session.query(&Query::CommandRegistry {
        fullscreen: false,
        mini_player: false,
    }) else {
        panic!("expected CommandRegistry");
    };
    assert!(commands.iter().find(|c| c.id == "ab-loop").unwrap().checked);

    // 2. Move to 12.0 s and set B.
    fake.publish(|obs| obs.playback.time_pos = Some(12.0), vec![]);
    let _ = session.snapshot();
    let set_b = session.dispatch(&Command::SeekDetails {
        action: SeekDetailsAction::ToggleAbLoop {},
    });
    let DispatchResult::SeekDetails {
        result: SeekDetailsActionResult::AbLoopUpdated { ab_loop, notice },
    } = set_b
    else {
        panic!("expected AbLoopUpdated, got {set_b:?}");
    };
    assert_eq!(ab_loop.a, Some(4.0));
    assert_eq!(ab_loop.b, Some(12.0));
    assert!(ab_loop.looping);
    assert!(ab_loop.clip_export_ready);
    assert_eq!(ab_loop.markers.len(), 2);
    assert_eq!(ab_loop.region.unwrap().start_fraction, 0.2);
    assert_eq!(ab_loop.region.unwrap().end_fraction, 0.6);
    assert_eq!(notice.as_deref(), Some("A-B loop: 00:04 - 00:12"));

    // 3. Toggle a third time clears the loop.
    let cleared = session.dispatch(&Command::SeekDetails {
        action: SeekDetailsAction::ToggleAbLoop {},
    });
    let DispatchResult::SeekDetails {
        result: SeekDetailsActionResult::AbLoopUpdated { ab_loop, notice },
    } = cleared
    else {
        panic!("expected AbLoopUpdated");
    };
    assert_eq!(*ab_loop, AbLoopView::default());
    assert_eq!(notice.as_deref(), Some("A-B loop cleared"));

    let QueryResult::CommandRegistry { commands } = session.query(&Query::CommandRegistry {
        fullscreen: false,
        mini_player: false,
    }) else {
        panic!("expected CommandRegistry");
    };
    assert!(!commands.iter().find(|c| c.id == "ab-loop").unwrap().checked);

    // 4. Set A again, then open a new file -> A-B loop must reset cleanly.
    let _ = session.dispatch(&Command::SeekDetails {
        action: SeekDetailsAction::ToggleAbLoop {},
    });
    open_loaded(
        &session,
        &fake,
        MediaSource {
            kind: SourceKind::Local,
            location: "/media/other.mkv".to_owned(),
            path_bytes: None,
        },
        0.0,
        Some(10.0),
        Some(30.0),
        Vec::new(),
    );
    let QueryResult::SeekDetails { view } = session.query(&Query::SeekDetails {}) else {
        panic!("expected SeekDetails");
    };
    assert!(!view.ab_loop.active);
}

#[test]
fn unavailable_jellyfin_handoffs_clear_the_cache_and_never_reach_the_file_decoder() {
    let fake = Arc::new(FakeState::default());
    let session = Session::with_engine(Box::new(FakeEngine(Arc::clone(&fake))));
    let (tx, rx) = mpsc::channel();
    session.set_preview_decoder(
        move |path, _| {
            tx.send(path.to_owned()).unwrap();
            Some(vec![1; PREVIEW_FRAME_BYTES])
        },
        2,
    );
    let mut previous = None;
    for url in [
        "okpjellyfin://expired-one/movie.mp4",
        "okpjellyfin://expired-two/movie.mp4",
        "https://example.com/movie.mp4",
    ] {
        open_loaded(
            &session,
            &fake,
            MediaSource::url(url),
            0.0,
            Some(60.0),
            None,
            Vec::new(),
        );
        let QueryResult::SeekPreview { preview } =
            session.query(&Query::SeekPreview { fraction: 0.5 })
        else {
            panic!("expected stream preview");
        };
        assert!(preview.visible);
        assert_eq!(preview.capability, PreviewCapability::TimeOnly);
        assert_eq!(preview.thumbnail_key, None);
        assert_ne!(previous, Some(preview.source_generation));
        previous = Some(preview.source_generation);
    }
    let path = "/media/local.mkv";
    open_loaded(
        &session,
        &fake,
        MediaSource::local(Path::new(path)),
        0.0,
        Some(60.0),
        None,
        Vec::new(),
    );
    let QueryResult::SeekPreview { preview } = session.query(&Query::SeekPreview { fraction: 0.5 })
    else {
        panic!("expected file preview");
    };
    assert_ne!(previous, Some(preview.source_generation));
    assert_eq!(preview.capability, PreviewCapability::LocalThumbnail);
    assert_eq!(rx.recv_timeout(WAIT_LIMIT).unwrap(), path);
}

#[test]
fn cleared_ab_loop_is_not_resurrected_by_a_stale_pump_report() {
    let fake = Arc::new(FakeState::default());
    let session = Session::with_engine(Box::new(FakeEngine(Arc::clone(&fake))));
    open_loaded(
        &session,
        &fake,
        MediaSource {
            kind: SourceKind::Local,
            location: "/media/clip.mkv".to_owned(),
            path_bytes: None,
        },
        4.0,
        Some(20.0),
        Some(24.0),
        Vec::new(),
    );
    let points = || {
        let QueryResult::SeekDetails { view } = session.query(&Query::SeekDetails {}) else {
            panic!("expected SeekDetails");
        };
        (view.ab_loop.a, view.ab_loop.b)
    };
    // Set A (#1344).
    let toggled = session.dispatch(&Command::SeekDetails {
        action: SeekDetailsAction::ToggleAbLoop {},
    });
    let DispatchResult::SeekDetails {
        result: SeekDetailsActionResult::AbLoopUpdated { ab_loop, .. },
    } = toggled
    else {
        panic!("expected AbLoopUpdated, got {toggled:?}");
    };
    assert_eq!(ab_loop.a, Some(4.0));
    // Clear the loop. The fake's pump cache still shows the A point (the
    // synchronous clear does not update it), and republishing that stale
    // report must not bring the loop back.
    let _ = session.dispatch(&Command::SeekDetails {
        action: SeekDetailsAction::ClearAbLoop {},
    });
    publish_and_settle(&fake, |obs| {
        obs.ab_loop = okp_mpv::AbLoopState {
            a: Some(4.0),
            b: None,
        }
    });
    assert_eq!(points(), (None, None));
    // Once the pump catches up with the clear, later engine-side changes
    // are adopted again.
    report_ab_loop(&fake, (None, None), 2);
    publish_and_settle(&fake, |obs| {
        obs.ab_loop = okp_mpv::AbLoopState {
            a: Some(2.0),
            b: Some(6.0),
        }
    });
    assert_eq!(points(), (Some(2.0), Some(6.0)));
}

type Points = (Option<f64>, Option<f64>);

fn ab_points(session: &Session) -> Points {
    let QueryResult::SeekDetails { view } = session.query(&Query::SeekDetails {}) else {
        panic!("expected SeekDetails");
    };
    (view.ab_loop.a, view.ab_loop.b)
}

fn ab_action(session: &Session, action: SeekDetailsAction) -> Points {
    let result = session.dispatch(&Command::SeekDetails { action });
    let DispatchResult::SeekDetails {
        result: SeekDetailsActionResult::AbLoopUpdated { ab_loop, .. },
    } = result
    else {
        panic!("expected AbLoopUpdated, got {result:?}");
    };
    (ab_loop.a, ab_loop.b)
}

/// Publish a pump report that was read after `writes` A-B writes.
fn report_ab_loop(fake: &FakeState, (a, b): Points, writes: u64) {
    publish_and_settle(fake, |obs| {
        obs.ab_loop = okp_mpv::AbLoopState { a, b };
        obs.ab_loop_writes = writes;
    });
}

/// From now on A-B writes reach the engine but not its reports: the pump lags
/// until the test publishes what it read.
fn lag_ab_reports(fake: &FakeState) {
    *lock(&fake.lagging_ab_loop) = Some(okp_mpv::AbLoopState::default());
}

fn open_ab_clip(session: &Session, fake: &Arc<FakeState>) {
    open_loaded(
        session,
        fake,
        MediaSource::local(Path::new("/media/clip.mkv")),
        4.0,
        Some(20.0),
        Some(24.0),
        Vec::new(),
    );
}

#[test]
fn late_pump_reports_of_quick_ab_changes_never_undo_the_latest_one() {
    const NONE: Points = (None, None);
    const A: Points = (Some(4.0), None);
    let fake = Arc::new(FakeState::default());
    let session = Session::with_engine(Box::new(FakeEngine(Arc::clone(&fake))));
    open_ab_clip(&session, &fake);
    lag_ab_reports(&fake);

    // Set and clear before the pump runs once. Its report from before the set
    // equals the cleared state; the report of the set comes after it.
    assert_eq!(ab_action(&session, SeekDetailsAction::ToggleAbLoop {}), A);
    ab_action(&session, SeekDetailsAction::ClearAbLoop {});
    report_ab_loop(&fake, NONE, 0);
    assert_eq!(ab_points(&session), NONE);
    report_ab_loop(&fake, A, 1);
    assert_eq!(ab_points(&session), NONE, "a late report restored the loop");
    report_ab_loop(&fake, NONE, 2);
    assert_eq!(ab_points(&session), NONE);

    // The reverse: set, clear and set again. The report of the first set equals
    // the final state; the report of the clear comes after it.
    assert_eq!(ab_action(&session, SeekDetailsAction::ToggleAbLoop {}), A);
    ab_action(&session, SeekDetailsAction::ClearAbLoop {});
    assert_eq!(ab_action(&session, SeekDetailsAction::ToggleAbLoop {}), A);
    report_ab_loop(&fake, A, 3);
    assert_eq!(ab_points(&session), A);
    report_ab_loop(&fake, NONE, 4);
    assert_eq!(ab_points(&session), A, "a late report erased the loop");
    report_ab_loop(&fake, A, 5);
    assert_eq!(ab_points(&session), A);

    // A change made outside the session is still adopted.
    report_ab_loop(&fake, (Some(2.0), Some(6.0)), 5);
    assert_eq!(ab_points(&session), (Some(2.0), Some(6.0)));
}

#[test]
fn ab_change_made_outside_before_the_pump_saw_the_session_write_is_adopted() {
    let fake = Arc::new(FakeState::default());
    let session = Session::with_engine(Box::new(FakeEngine(Arc::clone(&fake))));
    open_ab_clip(&session, &fake);
    lag_ab_reports(&fake);
    ab_action(&session, SeekDetailsAction::ToggleAbLoop {});
    // The pump never saw the session's A alone: a key binding removed it first,
    // so the new report equals the last one the session adopted.
    report_ab_loop(&fake, (None, None), 1);
    assert_eq!(ab_points(&session), (None, None));
}

#[test]
fn rehearsal_loop_survives_late_reports_of_the_marker_cleared_before_it() {
    const LOOP: Points = (Some(1.0), Some(5.0));
    let dir = tempfile::tempdir().unwrap();
    let audio = dir.path().join("song.flac");
    std::fs::write(&audio, b"").unwrap();
    std::fs::write(
        audio.with_extension("lrc"),
        "[00:01.00]Sing again\n[00:05.00]Answer\n",
    )
    .unwrap();
    let fake = Arc::new(FakeState::default());
    let session = Session::with_engine(Box::new(FakeEngine(Arc::clone(&fake))));
    lock(&fake.observation).audio_metadata = Some(okp_mpv::AudioMetadata {
        title: None,
        artist: None,
        album: None,
    });
    open_loaded(
        &session,
        &fake,
        MediaSource::local(&audio),
        4.0,
        Some(20.0),
        None,
        Vec::new(),
    );
    let stage = || match session.query(&Query::LyricsStage { at: None }) {
        QueryResult::LyricsStage { lyrics } => lyrics,
        other => panic!("unexpected stage response: {other:?}"),
    };
    assert!(wait_for(|| stage().lines.len() == 2));
    let generation = stage().generation;
    let act = |action| session.dispatch(&Command::Lyrics { action });
    assert_eq!(
        act(LyricsAction::Practice {
            generation,
            role: okp_core::lrc::practice::Role::A,
            hints: okp_core::lrc::practice::Hints::Fade,
        }),
        DispatchResult::Applied {}
    );
    lag_ab_reports(&fake);
    ab_action(&session, SeekDetailsAction::ToggleAbLoop {});
    ab_action(&session, SeekDetailsAction::ClearAbLoop {});
    assert_eq!(
        act(LyricsAction::LoopPhrase {
            generation,
            first_line: 0,
            line_count: 1,
            guide: false,
        }),
        DispatchResult::Applied {}
    );
    let pass = || stage().practice.and_then(|practice| practice.pass);
    for (points, writes) in [
        ((None, None), 0),
        ((Some(4.0), None), 1),
        ((None, None), 2),
        (LOOP, 3),
    ] {
        report_ab_loop(&fake, points, writes);
        assert_eq!(ab_points(&session), LOOP, "after report {writes}");
        assert_eq!(pass(), Some(1), "after report {writes}");
    }
    // Clearing the loop outside the session ends the rehearsal.
    report_ab_loop(&fake, (None, None), 3);
    assert_eq!(ab_points(&session), (None, None));
    assert_eq!(pass(), None);
}

#[test]
fn seek_preview_coalesces_hovers_rejects_stale_source_and_degrades_for_streams() {
    let fake = Arc::new(FakeState::default());
    let session = Session::with_engine(Box::new(FakeEngine(Arc::clone(&fake))));

    // Controlled decoder that blocks the first decode on a gate so we can test
    // rapid hover coalescing and mid-request source switching deterministically.
    let (started_tx, started_rx) = mpsc::channel::<(String, f64)>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let decode_count = Arc::new(AtomicUsize::new(0));
    let decode_count_worker = Arc::clone(&decode_count);

    session.set_preview_decoder(
        move |path, time| {
            let n = decode_count_worker.fetch_add(1, Ordering::SeqCst);
            let _ = started_tx.send((path.to_owned(), time));
            if n == 0 || n == 2 {
                let _ = lock(&release_rx).recv_timeout(WAIT_LIMIT);
            }
            let tag = (time.round() as u8).saturating_add(10);
            Some(vec![tag; PREVIEW_FRAME_BYTES])
        },
        8,
    );

    open_loaded(
        &session,
        &fake,
        MediaSource {
            kind: SourceKind::Local,
            location: "/media/chaptered.mkv".to_owned(),
            path_bytes: None,
        },
        1.0,
        Some(18.0),
        Some(24.0),
        vec![
            Chapter {
                index: 0,
                time: 0.0,
                title: Some("Cold Open".to_owned()),
            },
            Chapter {
                index: 1,
                time: 6.0,
                title: Some("Main Titles".to_owned()),
            },
            Chapter {
                index: 2,
                time: 12.0,
                title: Some("The Confrontation".to_owned()),
            },
        ],
    );

    // Rapidly hover 3 positions: 3s (starts), 9s (queued), 15s (replaces 9s).
    let QueryResult::SeekPreview { preview: p1 } = session.query(&Query::SeekPreview {
        fraction: 3.0 / 18.0,
    }) else {
        panic!("expected SeekPreview");
    };
    assert!(p1.visible);
    assert_eq!(p1.capability, PreviewCapability::LocalThumbnail);
    assert_eq!(p1.time_label, "00:03");
    assert_eq!(p1.chapter_title.as_deref(), Some("Cold Open"));
    assert!(!p1.thumbnail_ready);
    assert_eq!(
        started_rx.recv_timeout(WAIT_LIMIT).unwrap(),
        ("/media/chaptered.mkv".to_owned(), 3.0)
    );

    let _ = session.query(&Query::SeekPreview {
        fraction: 9.0 / 18.0,
    });
    let QueryResult::SeekPreview { preview: p3 } = session.query(&Query::SeekPreview {
        fraction: 15.0 / 18.0,
    }) else {
        panic!("expected SeekPreview");
    };
    assert_eq!(p3.time_label, "00:15");
    assert_eq!(p3.chapter_title.as_deref(), Some("The Confrontation"));
    let latest_key = p3.thumbnail_key.clone().expect("local thumbnail key");

    // Release first decode: worker skips superseded 9s and immediately decodes 15s!
    release_tx.send(()).unwrap();
    assert_eq!(
        started_rx.recv_timeout(WAIT_LIMIT).unwrap(),
        ("/media/chaptered.mkv".to_owned(), 15.0)
    );

    // Wait for latest frame to enter cache.
    let deadline = Instant::now() + WAIT_LIMIT;
    let mut pixels = vec![0u8; PREVIEW_FRAME_BYTES];
    while Instant::now() < deadline {
        if session.copy_preview_frame(&latest_key, &mut pixels) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(session.copy_preview_frame(&latest_key, &mut pixels));
    assert_eq!(pixels[0], 25, "decoded pixels belong to 15.0s, not 3.0s");
    assert_eq!(
        decode_count.load(Ordering::SeqCst),
        2,
        "9.0s was coalesced away"
    );

    // Kick off a decode at 6.0s (decode #2 blocks on gate), then switch mid-request to a finite HTTP stream.
    let QueryResult::SeekPreview { preview: mid } = session.query(&Query::SeekPreview {
        fraction: 6.0 / 18.0,
    }) else {
        panic!("expected SeekPreview");
    };
    let stale_key = mid.thumbnail_key.expect("stale key");
    assert_eq!(
        started_rx.recv_timeout(WAIT_LIMIT).unwrap(),
        ("/media/chaptered.mkv".to_owned(), 6.0)
    );

    open_loaded(
        &session,
        &fake,
        MediaSource {
            kind: SourceKind::Url,
            location: "http://127.0.0.1:9999/stream.mp4".to_owned(),
            path_bytes: None,
        },
        1.0,
        Some(18.0),
        Some(24.0),
        Vec::new(),
    );

    // Release the late local decode: stale pixels MUST NOT enter cache!
    release_tx.send(()).unwrap();
    thread::sleep(Duration::from_millis(40));
    assert!(!session.copy_preview_frame(&stale_key, &mut pixels));
    assert!(!session.copy_preview_frame(&latest_key, &mut pixels));

    // Finite HTTP stream degrades honestly to time-only preview.
    let QueryResult::SeekPreview { preview: stream } =
        session.query(&Query::SeekPreview { fraction: 0.5 })
    else {
        panic!("expected SeekPreview");
    };
    assert!(stream.visible);
    assert_eq!(stream.capability, PreviewCapability::TimeOnly);
    assert_eq!(stream.time_label, "00:09");
    assert_eq!(stream.thumbnail_key, None);
    assert!(!stream.thumbnail_ready);

    // Unknown-duration live stream hides hover preview completely.
    open_loaded(
        &session,
        &fake,
        MediaSource {
            kind: SourceKind::Url,
            location: "http://127.0.0.1:9999/live.ts".to_owned(),
            path_bytes: None,
        },
        4.0,
        None,
        None,
        Vec::new(),
    );
    let QueryResult::SeekDetails { view: live_details } = session.query(&Query::SeekDetails {})
    else {
        panic!("expected SeekDetails");
    };
    assert!(live_details.live_unknown_duration);
    assert!(!live_details.seekable);
    assert_eq!(live_details.go_to_time_hint, "Duration unknown");
    assert_eq!(
        live_details.preview_capability,
        PreviewCapability::Unavailable
    );

    let QueryResult::SeekPreview { preview: live } =
        session.query(&Query::SeekPreview { fraction: 0.5 })
    else {
        panic!("expected SeekPreview");
    };
    assert!(!live.visible);
    assert_eq!(live.capability, PreviewCapability::Unavailable);
    assert_eq!(live.thumbnail_key, None);
}
