//! Chapters navigation and persistent bookmark lifecycle over the real libmpv engine.

mod common;

use std::fs;
use std::path::Path;

use common::{engine_lock, headless_config, wait_for, write_two_audio_fixture};
use okp_session::Session;
use okp_session::protocol::{
    ChaptersAction, ChaptersActionResult, ChaptersView, Command, DispatchResult, HistoryAction,
    MediaSource, MpvOption, Query, QueryResult, SourceKind, Status,
};
use okp_test_fixtures::unique_temp_dir;

fn chapters_view(session: &Session) -> ChaptersView {
    match session.query(&Query::Chapters {}) {
        QueryResult::Chapters { view } => view,
        other => panic!("expected ChaptersView, got {other:?}"),
    }
}

fn open(path: &Path) -> Command {
    Command::Open {
        source: MediaSource {
            kind: SourceKind::Local,
            location: path.to_string_lossy().into_owned(),
            path_bytes: None,
        },
        resume_from: None,
        audio_track: None,
        subtitle_track: None,
    }
}

#[test]
fn real_mpv_chapters_navigate_and_bookmarks_persist_and_rollback_on_unwritable_storage() {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-session-chapters");
    write_two_audio_fixture(root.path());
    let clip = root.path().join("first.wav");

    // Attach 3 deterministic chapters via libmpv's native FFMETADATA1 chapters-file option.
    let chapters_file = root.path().join("chapters.ffmeta");
    fs::write(
        &chapters_file,
        ";FFMETADATA1\n\
         [CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=700\ntitle=Cold Open\n\
         [CHAPTER]\nTIMEBASE=1/1000\nSTART=700\nEND=1400\ntitle=Main Titles\n\
         [CHAPTER]\nTIMEBASE=1/1000\nSTART=1400\nEND=2000\ntitle=Finale\n",
    )
    .expect("write ffmetadata chapters");

    let make_config = || {
        let mut config = headless_config(root.path());
        config.mpv_options.push(MpvOption {
            name: "chapters-file".to_owned(),
            value: chapters_file.to_string_lossy().into_owned(),
        });
        config
    };

    // Session 1: observe chapters, step via Next/Prev/Select, add + rename bookmark.
    {
        let session = Session::new(&make_config()).expect("libmpv starts");
        assert!(matches!(
            session.dispatch(&open(&clip)),
            DispatchResult::Accepted { .. }
        ));
        assert!(
            wait_for(|| {
                let snap = session.snapshot();
                snap.status == Status::Paused && snap.chapters.len() == 3
            }),
            "libmpv never reported the 3 chapters: {:?}",
            session.snapshot()
        );

        let initial = chapters_view(&session);
        assert_eq!(initial.chapters.len(), 3);
        assert_eq!(initial.chapters[0].title, "Cold Open");
        assert_eq!(initial.chapters[1].title, "Main Titles");
        assert_eq!(initial.chapters[2].title, "Finale");
        assert_eq!(initial.current_index, Some(0));
        assert!(!initial.can_previous);
        assert!(initial.can_next);

        assert!(matches!(
            session.dispatch(&Command::Chapters {
                action: ChaptersAction::Next {},
            }),
            DispatchResult::Accepted { .. }
        ));
        assert!(
            wait_for(|| chapters_view(&session).current_index == Some(1)),
            "Next chapter did not land on chapter 1: {:?}",
            chapters_view(&session)
        );

        assert!(matches!(
            session.dispatch(&Command::Chapters {
                action: ChaptersAction::Select { index: 2 },
            }),
            DispatchResult::Accepted { .. }
        ));
        assert!(
            wait_for(|| chapters_view(&session).current_index == Some(2)),
            "Select chapter 2 did not land on chapter 2: {:?}",
            chapters_view(&session)
        );

        assert!(matches!(
            session.dispatch(&Command::Chapters {
                action: ChaptersAction::Previous {},
            }),
            DispatchResult::Accepted { .. }
        ));
        assert!(
            wait_for(|| chapters_view(&session).current_index == Some(1)),
            "Previous chapter did not step back to chapter 1: {:?}",
            chapters_view(&session)
        );

        // Add bookmark at 1.1 s and rename it.
        assert!(matches!(
            session.dispatch(&Command::Chapters {
                action: ChaptersAction::AddBookmark {
                    time: Some(1.1),
                    title: None,
                },
            }),
            DispatchResult::Chapters {
                result: ChaptersActionResult::Done { .. }
            }
        ));
        assert!(matches!(
            session.dispatch(&Command::Chapters {
                action: ChaptersAction::RenameBookmark {
                    time: 1.1,
                    title: "Key moment".to_owned(),
                },
            }),
            DispatchResult::Chapters {
                result: ChaptersActionResult::Done { .. }
            }
        ));
    }

    // Session 2: reopen and verify persistence, jump, private guard, delete, and unwritable rollback.
    {
        let session = Session::new(&make_config()).expect("libmpv restarts");
        assert!(matches!(
            session.dispatch(&open(&clip)),
            DispatchResult::Accepted { .. }
        ));
        assert!(wait_for(|| session.snapshot().status == Status::Paused));

        let reopened = chapters_view(&session);
        assert_eq!(reopened.bookmarks.len(), 1);
        assert_eq!(reopened.bookmarks[0].title, "Key moment");
        assert!((reopened.bookmarks[0].time - 1.1).abs() < 0.01);

        // Jump to bookmark.
        assert!(matches!(
            session.dispatch(&Command::Chapters {
                action: ChaptersAction::JumpBookmark { time: 1.1 },
            }),
            DispatchResult::Accepted { .. }
        ));
        assert!(
            wait_for(|| {
                session
                    .snapshot()
                    .time_pos
                    .is_some_and(|pos| (pos - 1.1).abs() < 0.25)
            }),
            "JumpBookmark did not seek to ~1.1 s: {:?}",
            session.snapshot().time_pos
        );

        // Private Session blocks new bookmarks and renames.
        session.dispatch(&Command::History {
            action: HistoryAction::SetPrivate { enabled: true },
        });
        assert!(matches!(
            session.dispatch(&Command::Chapters {
                action: ChaptersAction::AddBookmark {
                    time: Some(0.3),
                    title: Some("Should not save".to_owned()),
                },
            }),
            DispatchResult::Chapters {
                result: ChaptersActionResult::Suppressed { .. }
            }
        ));
        assert_eq!(chapters_view(&session).bookmarks.len(), 1);

        session.dispatch(&Command::History {
            action: HistoryAction::SetPrivate { enabled: false },
        });

        // Remove bookmark and verify it disappears.
        assert!(matches!(
            session.dispatch(&Command::Chapters {
                action: ChaptersAction::RemoveBookmark { time: 1.1 },
            }),
            DispatchResult::Chapters {
                result: ChaptersActionResult::Done { .. }
            }
        ));
        assert!(chapters_view(&session).bookmarks.is_empty());

        // Turning Private off leaves this occurrence suppressed. Prove that
        // first, then open it explicitly so the rollback check reaches disk.
        assert!(matches!(
            session.dispatch(&Command::Chapters {
                action: ChaptersAction::AddBookmark {
                    time: Some(0.4),
                    title: Some("Still private".to_owned()),
                },
            }),
            DispatchResult::Chapters {
                result: ChaptersActionResult::Suppressed { .. }
            }
        ));
        assert!(chapters_view(&session).bookmarks.is_empty());
        session.dispatch(&Command::Close {});
        assert!(wait_for(|| session.snapshot().status == Status::Idle));
        assert!(matches!(
            session.dispatch(&open(&clip)),
            DispatchResult::Accepted { .. }
        ));
        assert!(wait_for(|| session.snapshot().status == Status::Paused));

        // Make data_dir unwritable (Unix non-root) and verify write failure rolls back cleanly.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let data_dir = root.path().join("data");
            let original_mode = fs::metadata(&data_dir).unwrap().permissions().mode();
            let _ = fs::set_permissions(&data_dir, fs::Permissions::from_mode(0o500));
            // Only assert when the OS actually enforces the mode (e.g. non-root user).
            let probe = data_dir.join(".write-probe");
            let enforced = fs::write(&probe, b"x").is_err();
            let _ = fs::remove_file(&probe);
            let attempted = enforced.then(|| {
                session.dispatch(&Command::Chapters {
                    action: ChaptersAction::AddBookmark {
                        time: Some(0.4),
                        title: Some("Unwritable".to_owned()),
                    },
                })
            });
            // Restore the fixture before any assertion can unwind past cleanup.
            fs::set_permissions(&data_dir, fs::Permissions::from_mode(original_mode)).unwrap();
            if let Some(result) = attempted {
                assert!(
                    matches!(
                        result,
                        DispatchResult::Chapters {
                            result: ChaptersActionResult::Failed { .. }
                        }
                    ),
                    "{result:?}"
                );
                assert!(
                    chapters_view(&session).bookmarks.is_empty(),
                    "failed write must never leave a phantom bookmark"
                );
            }
        }
    }
}
