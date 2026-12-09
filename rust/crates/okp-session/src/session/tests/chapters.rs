//! Chapters selection, OSC Prev/Next chapter navigation, and bookmark persistence
//! through the session's `chapters` command and query.

use super::*;
use crate::protocol::{SeekMode, SeekPrecision};

fn take_forwarded(engine: &Arc<FakeState>) -> Vec<Command> {
    lock(&engine.forwarded)
        .drain(..)
        .map(|(command, _)| command)
        .collect()
}

fn chapters_view(session: &Session) -> ChaptersView {
    match session.query(&Query::Chapters {}) {
        QueryResult::Chapters { view } => view,
        other => panic!("expected ChaptersView, got {other:?}"),
    }
}

fn open_local_playing(
    session: &Session,
    engine: &Arc<FakeState>,
    path: &str,
    chapters: Vec<Chapter>,
    time_pos: f64,
    duration: f64,
) {
    assert!(matches!(
        session.dispatch(&Command::Open {
            source: MediaSource {
                kind: SourceKind::Local,
                location: path.to_owned(),
                path_bytes: None
            },
            resume_from: None,
            audio_track: None,
            subtitle_track: None,
        }),
        DispatchResult::Accepted { .. }
    ));
    engine.publish(
        |obs| {
            obs.chapters = chapters;
            obs.playback.time_pos = Some(time_pos);
            obs.playback.duration = Some(duration);
            obs.playback.paused = false;
        },
        vec![MpvEvent::FileLoaded {
            video_dimensions: None,
        }],
    );
    assert!(wait_for(|| session.snapshot().status == Status::Playing));
    session.drain_events();
    take_forwarded(engine);
}

#[test]
fn chapter_select_and_prev_next_seek_and_respect_boundaries() {
    let (session, engine) = fake_session();
    let chapters = vec![
        Chapter {
            index: 0,
            time: 0.0,
            title: Some("Cold Open".to_owned()),
        },
        Chapter {
            index: 1,
            time: 30.0,
            title: Some("Main Titles".to_owned()),
        },
        Chapter {
            index: 2,
            time: 90.0,
            title: Some("Finale".to_owned()),
        },
    ];
    open_local_playing(&session, &engine, "/media/film.mkv", chapters, 5.0, 180.0);

    let view = chapters_view(&session);
    assert_eq!(view.current_index, Some(0));
    assert!(!view.can_previous);
    assert!(view.can_next);

    // At chapter 0, Previous is a no-op and Next seeks to chapter 1 (30.0 s).
    assert_eq!(
        session.dispatch(&Command::Chapters {
            action: ChaptersAction::Previous {},
        }),
        DispatchResult::NoOp {}
    );
    assert!(take_forwarded(&engine).is_empty());

    assert!(matches!(
        session.dispatch(&Command::Chapters {
            action: ChaptersAction::Next {},
        }),
        DispatchResult::Accepted { .. }
    ));
    assert_eq!(
        take_forwarded(&engine),
        vec![Command::Seek {
            seconds: 30.0,
            mode: SeekMode::Absolute,
            precision: SeekPrecision::Exact,
        }]
    );

    // Select chapter 2 directly.
    assert!(matches!(
        session.dispatch(&Command::Chapters {
            action: ChaptersAction::Select { index: 2 },
        }),
        DispatchResult::Accepted { .. }
    ));
    assert_eq!(
        take_forwarded(&engine),
        vec![Command::Seek {
            seconds: 90.0,
            mode: SeekMode::Absolute,
            precision: SeekPrecision::Exact,
        }]
    );

    // Out-of-bounds select is rejected.
    assert!(matches!(
        session.dispatch(&Command::Chapters {
            action: ChaptersAction::Select { index: 9 },
        }),
        DispatchResult::Rejected {
            reason: RejectReason::InvalidArgument,
            ..
        }
    ));

    // Move playhead into chapter 2: Next is a no-op, Previous seeks to chapter 1.
    engine.publish(|obs| obs.playback.time_pos = Some(95.0), Vec::new());
    assert!(wait_for(|| chapters_view(&session).current_index == Some(2)));
    let last_view = chapters_view(&session);
    assert!(last_view.can_previous);
    assert!(!last_view.can_next);
    assert_eq!(
        session.dispatch(&Command::Chapters {
            action: ChaptersAction::Next {},
        }),
        DispatchResult::NoOp {}
    );
    assert!(matches!(
        session.dispatch(&Command::Chapters {
            action: ChaptersAction::Previous {},
        }),
        DispatchResult::Accepted { .. }
    ));
    assert_eq!(
        take_forwarded(&engine),
        vec![Command::Seek {
            seconds: 30.0,
            mode: SeekMode::Absolute,
            precision: SeekPrecision::Exact,
        }]
    );
}

#[test]
fn bookmarks_add_rename_jump_remove_and_honor_private_session() {
    let (session, engine) = fake_session();
    open_local_playing(
        &session,
        &engine,
        "/media/film.mkv",
        Vec::new(),
        42.0,
        120.0,
    );

    let initial = chapters_view(&session);
    assert!(initial.chapters.is_empty());
    // Two minutes without chapter metadata: interval markers every 30 s, as on Linux.
    assert_eq!(
        initial
            .markers
            .iter()
            .map(|marker| marker.time)
            .collect::<Vec<_>>(),
        [0.0, 30.0, 60.0, 90.0]
    );
    assert_eq!(initial.empty_message, None);
    assert!(initial.bookmarks.is_empty());

    // Add bookmark at current playhead (42.0 s).
    assert!(matches!(
        session.dispatch(&Command::Chapters {
            action: ChaptersAction::AddBookmark {
                time: None,
                title: None,
            },
        }),
        DispatchResult::Chapters {
            result: ChaptersActionResult::Done { .. }
        }
    ));
    let after_add = chapters_view(&session);
    assert_eq!(after_add.bookmarks.len(), 1);
    assert_eq!(after_add.bookmarks[0].time, 42.0);
    assert_eq!(after_add.bookmarks[0].title, "Bookmark");
    assert_eq!(after_add.bookmark_ticks, vec![42.0 / 120.0]);

    // Near-duplicate at 42.2 s is unchanged.
    assert!(matches!(
        session.dispatch(&Command::Chapters {
            action: ChaptersAction::AddBookmark {
                time: Some(42.2),
                title: None,
            },
        }),
        DispatchResult::Chapters {
            result: ChaptersActionResult::Unchanged { .. }
        }
    ));

    // Rename bookmark to "Key scene".
    assert!(matches!(
        session.dispatch(&Command::Chapters {
            action: ChaptersAction::RenameBookmark {
                time: 42.0,
                title: "  Key scene  ".to_owned(),
            },
        }),
        DispatchResult::Chapters {
            result: ChaptersActionResult::Done { .. }
        }
    ));
    assert_eq!(chapters_view(&session).bookmarks[0].title, "Key scene");

    // Jump to bookmark forwards an exact seek.
    assert!(matches!(
        session.dispatch(&Command::Chapters {
            action: ChaptersAction::JumpBookmark { time: 42.0 },
        }),
        DispatchResult::Accepted { .. }
    ));
    assert_eq!(
        take_forwarded(&engine),
        vec![Command::Seek {
            seconds: 42.0,
            mode: SeekMode::Absolute,
            precision: SeekPrecision::Exact,
        }]
    );

    // Enable Private Session: add and rename are suppressed; existing bookmark stays readable and removable.
    assert_eq!(
        session.dispatch(&Command::History {
            action: HistoryAction::SetPrivate { enabled: true },
        }),
        DispatchResult::History {
            result: HistoryActionResult::Done {}
        }
    );
    let private_view = chapters_view(&session);
    assert!(private_view.private_session);
    assert!(!private_view.can_add_bookmark);
    assert!(private_view.privacy_notice.is_some());
    assert_eq!(private_view.bookmarks.len(), 1);

    assert!(matches!(
        session.dispatch(&Command::Chapters {
            action: ChaptersAction::AddBookmark {
                time: Some(80.0),
                title: Some("Private mark".to_owned()),
            },
        }),
        DispatchResult::Chapters {
            result: ChaptersActionResult::Suppressed { .. }
        }
    ));
    assert!(matches!(
        session.dispatch(&Command::Chapters {
            action: ChaptersAction::RenameBookmark {
                time: 42.0,
                title: "Blocked".to_owned(),
            },
        }),
        DispatchResult::Chapters {
            result: ChaptersActionResult::Suppressed { .. }
        }
    ));
    assert_eq!(chapters_view(&session).bookmarks.len(), 1);
    assert_eq!(chapters_view(&session).bookmarks[0].title, "Key scene");

    // Explicit deletion still works in Private Session.
    assert!(matches!(
        session.dispatch(&Command::Chapters {
            action: ChaptersAction::RemoveBookmark { time: 42.0 },
        }),
        DispatchResult::Chapters {
            result: ChaptersActionResult::Done { .. }
        }
    ));
    assert!(chapters_view(&session).bookmarks.is_empty());
}

#[test]
fn detect_chapters_resolves_honestly_per_media_item() {
    let (session, engine) = fake_session();
    assert!(matches!(
        session.dispatch(&Command::Chapters {
            action: ChaptersAction::DetectChapters {},
        }),
        DispatchResult::Rejected {
            reason: RejectReason::NoActiveMedia,
            ..
        }
    ));

    open_local_playing(&session, &engine, "/media/clip.mkv", Vec::new(), 1.0, 8.0);
    let idle = chapters_view(&session);
    let row = idle
        .detection
        .expect("chapterless media offers Detect chapters");
    assert_eq!(row.title, "Detect chapters");
    assert!(row.can_detect);
    assert_eq!(
        idle.empty_message.as_deref(),
        Some("No chapters in this media yet.")
    );

    assert_eq!(
        session.dispatch(&Command::Chapters {
            action: ChaptersAction::DetectChapters {},
        }),
        DispatchResult::Chapters {
            result: ChaptersActionResult::Failed {
                message: "Scene detection isn't available yet".to_owned(),
            },
        }
    );
    assert!(
        take_forwarded(&engine).is_empty(),
        "detection never touches playback"
    );
    let unavailable = chapters_view(&session)
        .detection
        .expect("the section stays with its status");
    assert_eq!(unavailable.title, "Scene detection isn't available yet");
    assert!(!unavailable.can_detect);

    open_local_playing(&session, &engine, "/media/next.mkv", Vec::new(), 1.0, 8.0);
    let next = chapters_view(&session).detection.expect("next item");
    assert_eq!(
        (next.title.as_str(), next.can_detect),
        ("Detect chapters", true),
        "an unavailable result never leaks into the next file"
    );

    // Back to the first file without detecting on the second: the result stayed with
    // the earlier visit and does not come back.
    open_local_playing(&session, &engine, "/media/clip.mkv", Vec::new(), 1.0, 8.0);
    let back = chapters_view(&session).detection.expect("first item again");
    assert_eq!(
        (back.title.as_str(), back.can_detect),
        ("Detect chapters", true),
        "a reopened item starts with detection idle"
    );
}
