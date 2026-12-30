use super::*;

mod waiting;

const PAGE: &str = "https://www.youtube.com/watch?v=SameVideo01";
const SHARE: &str = "https://youtu.be/OtherVid_-2?si=ignored#t=30";
const CANONICAL: &str = "https://www.youtube.com/watch?v=OtherVid_-2";

fn video(url: &str) -> MediaSource {
    MediaSource {
        kind: SourceKind::Url,
        location: url.into(),
        path_bytes: None,
    }
}

fn open_mix(session: &Session, engine: &FakeState, root: &Path) -> MediaSource {
    let path = root.join("current.wav");
    fs::write(&path, b"media").unwrap();
    let current = MediaSource::local(&path);
    let result = session.dispatch(&Command::Playlist {
        action: PlaylistAction::OpenSaved {
            sources: vec![
                current.clone(),
                video(PAGE),
                current.clone(),
                video(PAGE),
                MediaSource::local(&root.join("last.wav")),
            ],
            index: 2,
            youtube_titles: vec![None, Some("Display label".into()), None, None, None],
        },
    });
    assert!(matches!(result, DispatchResult::Accepted { .. }));
    report_loaded(session, engine);
    current
}

fn insert(session: &Session, source: MediaSource) {
    assert_eq!(
        session.dispatch(&Command::Playlist {
            action: PlaylistAction::Queue {
                sources: vec![source],
                mode: QueueMode::PlayNext,
            },
        }),
        DispatchResult::Applied {}
    );
}

fn pending(root: &Path) -> PathBuf {
    root.join("queue-resume.json")
}

#[test]
fn restored_video_rows_reuse_only_visible_titles_without_resolving() {
    use okp_core::history::{FileEntry, History};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (session, engine) = session_at(root);
    open_mix(&session, &engine, root);
    insert(&session, video(SHARE));
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    drop(session);

    let file = root.join("data").join(crate::history::HISTORY_FILE_NAME);
    let mut history = History::load(&fs::read_to_string(&file).unwrap()).unwrap();
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs() as i64;
    for (url, title, age, hidden) in [
        (PAGE, "Old name", 30, false),
        ("https://youtu.be/SameVideo01", "Saved name", 20, false),
        (
            "https://m.youtube.com/watch?v=SameVideo01",
            "Hidden",
            10,
            true,
        ),
        (CANONICAL, "Another hidden title", 5, true),
    ] {
        let mut entry = FileEntry {
            title: Some(title.into()),
            updated_at_unix: now - age,
            ..Default::default()
        };
        entry.view.hidden_from_history = hidden;
        history.files.insert(url.into(), entry);
    }
    let before = serde_json::to_vec(&history).unwrap();
    fs::write(&file, &before).unwrap();
    let (session, engine) = restore_paused(root);
    let rows = playlist(&session).items;
    assert_eq!(rows[1].title, "Saved name");
    assert_eq!(rows[4].title, "Saved name");
    assert_eq!(rows[3].source, video(CANONICAL));
    assert!(!rows[3].title.contains("hidden"));
    let QueryResult::QueueView { view } = session.query(&Query::QueueView {}) else {
        panic!("missing queue");
    };
    assert_eq!(view.rows[1].title, "Saved name");
    assert_eq!(view.rows[4].title, "Saved name");
    assert!(lock(&engine.resolved_opens).is_empty());
    drop(session);
    assert_eq!(fs::read(&file).unwrap(), before);
}

#[test]
fn restores_only_the_local_occurrence_and_does_not_touch_history_until_play() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let saved = root.join("playlists.json");
    fs::write(&saved, b"independent copy").unwrap();
    let (session, engine) = session_at(root);
    let current = open_mix(&session, &engine, root);
    let next = MediaSource::local(&root.join("next.wav"));
    insert(&session, next.clone());
    insert(&session, video(SHARE));
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    drop(session);
    let document = fs::read_to_string(pending(root)).expect("mixed queue");
    for secret in ["https:", "ignored", "Display label", "#t=", "watch?"] {
        assert!(!document.contains(secret));
    }
    let history = root.join("data").join(crate::history::HISTORY_FILE_NAME);
    let before = fs::read(&history).unwrap();
    let (session, engine) = restore_paused(root);
    assert_eq!(session.snapshot().source, Some(current.clone()));
    assert_eq!(session.snapshot().time_pos, Some(77.0));
    assert_eq!(playlist(&session).current_index, Some(2));
    let rows = playlist(&session)
        .items
        .into_iter()
        .map(|row| row.source)
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [
            current.clone(),
            video(PAGE),
            current.clone(),
            video(CANONICAL),
            next,
            video(PAGE),
            MediaSource::local(&root.join("last.wav")),
        ]
    );
    let opens = engine
        .forwarded()
        .into_iter()
        .filter_map(|command| match command {
            Command::Open {
                source,
                resume_from,
                ..
            } => Some((source, resume_from)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(opens, [(current, Some(77.0))]);
    assert!(!lock(&session.shared.state).url_resolver.is_resolving());
    assert!(lock(&engine.resolved_opens).is_empty());
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    drop(session);
    assert_eq!(fs::read(history).unwrap(), before);
    assert_eq!(fs::read(saved).unwrap(), b"independent copy");
    assert_eq!(fs::read_to_string(pending(root)).unwrap(), document);
}

#[test]
fn leaving_private_only_allows_a_new_public_mix_to_be_saved() {
    for entered_before_open in [false, true] {
        for reopen in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let (session, engine) = session_at(root);
            if entered_before_open {
                session.dispatch(&private(true));
            }
            open_mix(&session, &engine, root);
            session.dispatch(&private(true));
            insert(&session, video(SHARE));
            session.dispatch(&private(false));
            session.dispatch(&Command::Playlist {
                action: PlaylistAction::Jump { index: 0 },
            });
            report_loaded(&session, &engine);
            assert!(playlist(&session).guest);
            let rejected = session.dispatch(&Command::Playlist {
                action: PlaylistAction::OpenSaved {
                    sources: vec![video("https://example.org/temp.mp4")],
                    index: 0,
                    youtube_titles: vec![],
                },
            });
            assert!(matches!(rejected, DispatchResult::Rejected { .. }));
            assert!(playlist(&session).guest);
            if reopen {
                open_mix(&session, &engine, root);
                assert!(!playlist(&session).guest);
            }
            session.dispatch(&Command::CloseForQuit {
                queue_incomplete: false,
            });
            drop(session);
            assert_eq!(pending(root).exists(), reopen);
            if reopen {
                let (restored, _) = restore_paused(root);
                assert!(!playlist(&restored).guest);
                assert_eq!(playlist(&restored).items.len(), 5);
            }
            let history =
                fs::read_to_string(root.join("data").join(crate::history::HISTORY_FILE_NAME))
                    .unwrap_or_default();
            assert!(!history.contains("OtherVid"));
        }
    }
}

#[test]
fn passive_mix_cannot_be_saved_after_a_privacy_boundary_close_or_resume_off() {
    for boundary in [
        private(true),
        Command::Close {},
        resume(false),
        Command::History {
            action: HistoryAction::Clear {},
        },
        Command::History {
            action: HistoryAction::Remove {
                source: video(PAGE),
            },
        },
        Command::History {
            action: HistoryAction::Remove {
                source: video("https://youtu.be/SameVideo01?si=alias"),
            },
        },
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (session, engine) = session_at(root);
        open_mix(&session, &engine, root);
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false,
        });
        drop(session);
        assert!(pending(root).exists());
        let (session, _) = restore_paused(root);
        session.dispatch(&boundary);
        if boundary == private(true) {
            session.dispatch(&private(false));
            assert!(playlist(&session).guest);
        }
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false,
        });
        assert!(!pending(root).exists(), "{boundary:?}");
    }
}

#[test]
fn explicit_launch_wins_and_a_different_profile_cannot_claim_the_mix() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (session, engine) = session_at(root);
    open_mix(&session, &engine, root);
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    drop(session);
    let (other, _) = session_at(&root.join("other"));
    assert_eq!(
        other.dispatch(&Command::RestoreQueue {}),
        DispatchResult::NoOp {}
    );
    assert!(pending(root).exists());
    let (session, _) = session_at(root);
    session.dispatch(&Command::DiscardQueueResume {});
    let chosen = root.join("explicit.wav");
    session.dispatch(&open(chosen.to_str().unwrap()));
    assert_eq!(
        session.dispatch(&Command::RestoreQueue {}),
        DispatchResult::NoOp {}
    );
    assert_eq!(session.snapshot().source, Some(MediaSource::local(&chosen)));
    assert!(!pending(root).exists());
}

#[test]
fn a_saved_video_cursor_or_missing_current_never_opens_another_occurrence() {
    for changed_cursor in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (session, engine) = session_at(root);
        let current = open_mix(&session, &engine, root);
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false,
        });
        drop(session);
        if changed_cursor {
            let mut doc: serde_json::Value =
                serde_json::from_slice(&fs::read(pending(root)).unwrap()).unwrap();
            doc["index"] = 1.into();
            fs::write(pending(root), serde_json::to_vec(&doc).unwrap()).unwrap();
        } else {
            fs::remove_file(&current.location).unwrap();
        }
        let (session, engine) = session_at(root);
        assert_eq!(
            session.dispatch(&Command::RestoreQueue {}),
            DispatchResult::Applied {}
        );
        assert!(wait_for(|| !lock(&session.shared.state).relaunch.reading()));
        assert_eq!(session.snapshot().status, Status::Idle);
        assert!(playlist(&session).items.is_empty());
        assert!(
            !engine
                .forwarded()
                .iter()
                .any(|c| matches!(c, Command::Open { .. }))
        );
        assert!(lock(&engine.resolved_opens).is_empty());
        assert!(!pending(root).exists());
    }
}

/// Closed 40 seconds into the video of the mix.
fn closed_in_a_video() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (session, engine) = session_at(root);
    open_mix(&session, &engine, root);
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    drop(session);
    // As the quit in the video itself writes it.
    let mut queue = okp_core::queue_resume::take(root).unwrap().unwrap();
    queue.index = 1;
    queue.position = 40.0;
    let prepared =
        okp_core::queue_resume::prepare_in(root, okp_core::queue_resume::Slot::YouTube, &queue);
    prepared.unwrap().commit().unwrap();
    dir
}

fn video_document(root: &Path) -> PathBuf {
    root.join("queue-resume-youtube.json")
}

fn with_the_video(root: &Path) -> (Session, Arc<FakeState>) {
    let (session, engine) = session_at(root);
    assert_eq!(
        session.dispatch(&Command::RestoreQueue {}),
        DispatchResult::Applied {}
    );
    assert!(wait_for(|| !playlist(&session).items.is_empty()));
    (session, engine)
}

fn opened(engine: &FakeState) -> bool {
    engine
        .forwarded()
        .iter()
        .any(|command| matches!(command, Command::Open { .. }))
        || !lock(&engine.resolved_opens).is_empty()
}

#[test]
fn a_saved_video_waits_for_play_and_stays_for_the_next_launch() {
    let dir = closed_in_a_video();
    let root = dir.path();
    for _ in 0..2 {
        let (session, engine) = with_the_video(root);
        assert_eq!(playlist(&session).current_index, Some(1));
        assert_eq!(session.snapshot().status, Status::Idle);
        assert!(!opened(&engine), "a launch asks YouTube for nothing");
        assert!(lock(&session.shared.state).command_context().page_waits);
        assert!(video_document(root).exists());
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false,
        });
        drop(session);
        assert!(video_document(root).exists());
        assert!(!pending(root).exists());
    }

    // Something else is opened.
    let (session, _) = with_the_video(root);
    let other = root.join("other.wav");
    fs::write(&other, b"other").unwrap();
    session.dispatch(&Command::Open {
        source: MediaSource::local(&other),
        resume_from: None,
        audio_track: None,
        subtitle_track: None,
    });
    assert!(!video_document(root).exists());
}

#[test]
fn play_the_row_and_its_card_start_the_waiting_video_at_its_place_with_its_queue() {
    for step in 0..4 {
        let dir = closed_in_a_video();
        let (session, _engine) = with_the_video(dir.path());
        let before = playlist(&session);
        let page = before.items[1].source.clone();
        let command = match step {
            0 => Command::SetPaused { paused: false },
            1 => Command::TogglePause {},
            2 => Command::Playlist {
                action: PlaylistAction::Jump { index: 1 },
            },
            _ => Command::History {
                action: HistoryAction::Open {
                    source: page,
                    resume_from: None,
                },
            },
        };
        {
            let state = lock(&session.shared.state);
            assert_eq!(state.page_to_play(&command), Some(40.0), "{command:?}");
            let link = Command::Open {
                source: video("https://youtu.be/SameVideo01?t=30"),
                resume_from: None,
                audio_track: None,
                subtitle_track: None,
            };
            assert_eq!(state.page_to_play(&link), Some(30.0));
        }
        // Without yt-dlp on this machine the page fails at once.
        assert!(matches!(
            session.dispatch(&command),
            DispatchResult::Accepted { .. } | DispatchResult::Failed { .. }
        ));
        assert_eq!(playlist(&session).items, before.items);
        assert_eq!(playlist(&session).current_index, Some(1));
        // It may still fail, and a quit now keeps it.
        assert!(video_document(dir.path()).exists());
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false,
        });
        drop(session);
        let slot = okp_core::queue_resume::Slot::YouTube;
        let stored = okp_core::queue_resume::waiting(dir.path(), slot).unwrap();
        assert_eq!(stored.unwrap().read().unwrap().unwrap().position, 40.0);
    }
}

#[test]
fn a_restored_youtube_queue_uses_the_shared_place_unless_the_open_names_a_start() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::time::Duration;

    for (named, expected) in [(false, 80.0), (true, 30.0)] {
        let service = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", service.local_addr().unwrap());
        let worker = std::thread::spawn(move || {
            let (mut socket, _) = service.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut request = String::new();
            BufReader::new(&mut socket).read_line(&mut request).unwrap();
            assert!(request.starts_with("GET /v1/videos "));
            let body = r#"{"videos":[{"id":"SameVideo01","state":"ready","position_ms":80000,"progress_revision":7,"file_url":"/v1/videos/SameVideo01/file"}]}"#;
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        });

        let dir = closed_in_a_video();
        let (session, engine) = with_the_video(dir.path());
        {
            let mut state = lock(&session.shared.state);
            state.replay_cache.set_enabled(true);
            state
                .replay_cache
                .replay_library
                .configure_loopback_fixture(address, "synthetic-token".to_owned())
                .unwrap();
        }
        assert!(wait_for(|| {
            let mut state = lock(&session.shared.state);
            let library = &mut state.replay_cache.replay_library;
            library.poll(
                crate::replay_library::Sample {
                    generation: 0,
                    url: None,
                    position: None,
                    duration: None,
                    playing: false,
                    excluded: false,
                },
                None,
            );
            library.video(PAGE).is_some()
        }));
        let entries = playlist(&session).items;
        let open = if named {
            Command::Open {
                source: video("https://youtu.be/SameVideo01?t=30"),
                resume_from: None,
                audio_track: None,
                subtitle_track: None,
            }
        } else {
            Command::History {
                action: HistoryAction::Open {
                    source: video(PAGE),
                    resume_from: None,
                },
            }
        };
        assert!(matches!(
            session.dispatch(&open),
            DispatchResult::Accepted { .. }
        ));
        assert_eq!(playlist(&session).items, entries);
        assert_eq!(playlist(&session).current_index, Some(1));
        assert!(engine.forwarded().into_iter().any(|command| matches!(
            command,
            Command::Open { source, resume_from: Some(position), .. }
                if source.location.starts_with("http://127.0.0.1:") && position == expected
        )));
        worker.join().unwrap();
    }
}

#[test]
fn a_cleared_history_leaves_the_waiting_video_for_this_run_from_its_start() {
    let dir = closed_in_a_video();
    let (session, _) = with_the_video(dir.path());
    session.dispatch(&Command::History {
        action: HistoryAction::Clear {},
    });
    assert!(!video_document(dir.path()).exists());
    let play = Command::SetPaused { paused: false };
    assert_eq!(lock(&session.shared.state).page_to_play(&play), Some(0.0));
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    drop(session);
    assert!(!video_document(dir.path()).exists());
}

#[test]
fn a_public_mix_is_neither_claimed_nor_replaced_by_a_private_mix() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (session, engine) = session_at(root);
    open_mix(&session, &engine, root);
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    drop(session);
    let before = fs::read(pending(root)).unwrap();
    let (guest, engine) = session_at(root);
    guest.dispatch(&private(true));
    assert_eq!(
        guest.dispatch(&Command::RestoreQueue {}),
        DispatchResult::NoOp {}
    );
    let guest_dir = root.join("guest");
    fs::create_dir(&guest_dir).unwrap();
    open_mix(&guest, &engine, &guest_dir);
    insert(&guest, video(SHARE));
    guest.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    drop(guest);
    assert_eq!(fs::read(pending(root)).unwrap(), before);
    let (restored, _) = restore_paused(root);
    assert_eq!(playlist(&restored).items.len(), 5);
    assert_eq!(
        restored.snapshot().source,
        Some(MediaSource::local(&root.join("current.wav")))
    );
}

#[test]
fn an_unavailable_video_is_only_attempted_on_explicit_next() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (session, engine) = session_at(root);
    let current = open_mix(&session, &engine, root);
    insert(&session, video(SHARE));
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    drop(session);
    let (session, engine) = restore_paused(root);
    // Even an early EOF must not resolve a page before the user acts.
    engine.publish(|_| {}, vec![ended(EndFileReason::Eof)]);
    assert!(wait_for(|| session.snapshot().status == Status::Ended));
    assert_eq!(session.snapshot().source, Some(current));
    assert_eq!(playlist(&session).current_index, Some(2));
    assert!(!lock(&session.shared.state).url_resolver.is_resolving());
    // The unit session has no extractor. Report this exact next page and
    // keep its place instead of playing a later available local file.
    assert!(matches!(
        session.dispatch(&Command::Playlist {
            action: PlaylistAction::Next {}
        }),
        DispatchResult::Failed { .. }
    ));
    let QueryResult::StatusSurface {
        surface: crate::protocol::StatusSurface::Failed { card },
    } = session.query(&Query::StatusSurface {})
    else {
        panic!("expected the failed page");
    };
    assert_eq!(card.source, video(CANONICAL));
    assert_eq!(playlist(&session).current_index, Some(3));
    assert!(lock(&engine.resolved_opens).is_empty());
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    assert!(!pending(root).exists());
}
