//! The waiting video and its queue around what may come between: a private session, another
//! row, a cleared history, a slow disk and a quit.
use super::super::super::network::{
    EDITION_A, ITEM_A, SavedJellyfinQueue, USER_A, jellyfin_item_row, login_reply,
};
use super::*;
use okp_core::jellyfin;
use okp_core::queue_resume::{self, Slot};
use serde_json::{Value, json};

/// A launch with the waiting video, and a film of `saved` as row `index` of its queue.
fn with_a_film(
    saved: &SavedJellyfinQueue,
    index: usize,
) -> (tempfile::TempDir, Session, Arc<FakeState>) {
    let dir = closed_in_a_video();
    let stored = queue_resume::waiting(dir.path(), Slot::YouTube).unwrap();
    let mut queue = stored.unwrap().read().unwrap().unwrap();
    let mut films = queue_resume::take(saved.root()).unwrap().unwrap().entries;
    queue.entries.insert(index, films.remove(0));
    let prepared = queue_resume::prepare_in(dir.path(), Slot::YouTube, &queue);
    prepared.unwrap().commit().unwrap();
    let (session, engine) = with_the_video(dir.path());
    (dir, session, engine)
}

fn clear(session: &Session) {
    session.dispatch(&Command::History {
        action: HistoryAction::Clear {},
    });
}

fn next(session: &Session) -> DispatchResult {
    session.dispatch(&Command::Playlist {
        action: PlaylistAction::Next {},
    })
}

#[test]
fn films_behind_the_video_are_authorized_again_after_a_private_session() {
    let sign_in = |token: &str| -> [Value; 2] {
        [
            login_reply(USER_A, "ViewerA", token),
            json!({ "Items": [jellyfin_item_row(ITEM_A, "Feature", EDITION_A)] }),
        ]
    };
    let replies = [sign_in("tok-2"), sign_in("tok-3")].concat();
    let (saved, address, server) = SavedJellyfinQueue::new(replies);
    let (dir, session, engine) = with_a_film(&saved, 5);
    let root = dir.path();
    let film = || playlist(&session).items[5].source.location.clone();
    let playable = |url: &str| {
        jellyfin::resume_pin(url).is_some() && !jellyfin::is_unavailable_playlist_stream(url)
    };
    session.set_jellyfin_authorizer(Some(saved.signed_in(&address)));
    assert!(wait_for(|| playable(&film())));
    let before = film();

    begin_private(&session);
    open_file(&session, file(root, "private.wav"));
    // The shell signs out for the private session.
    session.set_jellyfin_authorizer(None);
    // The worker that has asked for the rows lets go of the client a moment after its answer.
    assert!(wait_for(|| !playable(&before)));
    end_private(&session);
    assert_waits(&session);
    session.set_jellyfin_authorizer(Some(saved.signed_in(&address)));
    assert!(wait_for(|| playable(&film())));
    assert_ne!(film(), before);

    play_to(&session, &engine, root, 60.0);
    assert_eq!(after_quit(session, root), Some((6, 60.0)));
    server.join().unwrap();
}

#[test]
fn a_forgotten_queue_stays_forgotten_after_a_file_opened_in_private() {
    for step in 0..3 {
        let dir = closed_in_a_video();
        let root = dir.path();
        let (session, _) = with_the_video(root);
        match step {
            0 => clear(&session),
            1 => remove(&session, video(PAGE)),
            _ => {}
        }
        begin_private(&session);
        if step == 2 {
            clear(&session);
        }
        open_file(&session, file(root, "private.wav"));
        end_private(&session);
        assert_eq!(playlist(&session).waiting_at, Some(0), "step {step}");
        assert_eq!(after_quit(session, root), None, "step {step}");
    }
}

#[test]
fn a_quit_keeps_the_queue_at_a_later_video_that_does_not_play_yet() {
    let found = format!("printf '%s' '{PAGE_REPLY}'");
    for (script, plays_first, place) in [
        ("exec sleep 60", false, 0.0),
        ("exit 1", false, 0.0),
        ("exit 1", false, 30.0),
        ("", false, 30.0),
        ("exec sleep 60", true, 60.0),
        (found.as_str(), true, 60.0),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (session, engine) = session_at(root);
        open_mix(&session, &engine, root);
        if plays_first {
            use_yt_dlp(&session, root, &found);
            next(&session);
            assert!(wait_for(|| !lock(&engine.resolved_opens).is_empty()));
            let at = |state: &mut Observation| {
                state.playback.time_pos = Some(60.0);
                state.playback.duration = Some(90.0);
            };
            engine.publish(at, vec![file_loaded()]);
            assert!(wait_for(|| session.snapshot().time_pos == Some(60.0)));
        }
        // Without a script there is no yt-dlp at all, and the open fails at once.
        if !script.is_empty() {
            use_yt_dlp(&session, root, script);
        }
        if plays_first {
            // Its stream broke off, and it connects again.
            let engine = &*session.shared.engine;
            lock(&session.shared.state).reopen_with_fresh_stream(engine, PAGE.to_owned());
        } else {
            next(&session);
        }
        if !plays_first && place > 0.0 {
            // It is asked for at a place, and fails there.
            let engine = &*session.shared.engine;
            let mut state = lock(&session.shared.state);
            state.reopen_with_fresh_stream_at(engine, PAGE.to_owned(), Some(place), true);
        }
        if script.starts_with("printf") {
            // It is found again, and the engine cannot play it.
            assert!(wait_for(|| lock(&engine.resolved_opens).len() == 2));
            let failed = ended(EndFileReason::Error(-13));
            engine.publish(|state| state.playback.time_pos = None, vec![failed]);
        }
        let status = if script.starts_with("exec") {
            Status::Opening
        } else {
            Status::Ended
        };
        let reached = wait_for(|| session.snapshot().status == status);
        let now = session.snapshot().status;
        assert!(reached, "{script}, played: {plays_first}, {now:?}");
        assert_eq!(session.snapshot().source, Some(video(PAGE)));
        assert_eq!(
            after_quit(session, root),
            Some((5, place)),
            "{script}, played: {plays_first}"
        );
        assert!(!pending(root).exists());
    }
}

#[test]
fn a_quit_beside_a_later_video_that_was_forgotten_or_is_private_saves_nothing() {
    for step in 0..3 {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (session, engine) = session_at(root);
        if step == 1 {
            session.dispatch(&private(true));
        }
        open_mix(&session, &engine, root);
        use_yt_dlp(&session, root, "exec sleep 60");
        next(&session);
        match step {
            0 => clear(&session),
            1 => {
                session.dispatch(&private(false));
            }
            // A part of the viewer's queue, beside an album.
            _ => {
                session.dispatch(&Command::CloseForQuit {
                    queue_incomplete: true,
                });
            }
        }
        assert_eq!(after_quit(session, root), None, "step {step}");
    }
}

#[test]
fn up_next_on_a_film_that_waits_too_comes_back_once_in_a_private_session() {
    let (saved, _, server) = SavedJellyfinQueue::new(Vec::new());
    let (_dir, session, engine) = with_a_film(&saved, 2);
    assert_eq!(playlist(&session).next_index, Some(3));
    session.dispatch(&Command::Playlist {
        action: PlaylistAction::Jump { index: 2 },
    });
    assert_eq!(playlist(&session).current_index, Some(2));
    begin_private(&session);
    let changes = || {
        session.snapshot();
        let events = session.drain_events();
        let is_change = |event: &&Event| matches!(event, Event::PlaylistChanged { .. });
        events.iter().filter(is_change).count()
    };
    for _ in 0..3 {
        changes();
    }
    assert_eq!((0..5).map(|_| changes()).sum::<usize>(), 0);
    let shown = playlist(&session);
    assert_eq!((shown.items.len(), shown.current_index), (6, Some(2)));

    end_private(&session);
    let shown = playlist(&session);
    assert_eq!((shown.items.len(), shown.current_index), (6, Some(2)));
    assert!(!shown.guest);
    assert!(lock(&engine.resolved_opens).is_empty());
    server.join().unwrap();
}

#[test]
fn a_quit_in_a_private_session_saves_what_was_added_before_it() {
    let dir = closed_in_a_video();
    let root = dir.path();
    let (session, _) = with_the_video(root);
    insert(&session, file(root, "public.wav"));
    begin_private(&session);
    open_file(&session, file(root, "private.wav"));
    assert_eq!(after_quit(session, root), Some((6, 40.0)));
    let document = fs::read_to_string(video_document(root)).unwrap();
    assert!(document.contains("public.wav") && !document.contains("private.wav"));
}

#[test]
fn a_video_forgotten_during_its_lookup_opens_at_its_start() {
    for (step, place) in [(0, 0.0), (1, 0.0), (2, 40.0)] {
        let dir = closed_in_a_video();
        let root = dir.path();
        let (session, engine) = with_the_video(root);
        let slow = format!("sleep 0.4; printf '%s' '{PAGE_REPLY}'");
        use_yt_dlp(&session, root, &slow);
        press_play(&session);
        match step {
            0 => clear(&session),
            1 => remove(&session, video(PAGE)),
            _ => remove(&session, file(root, "unrelated.wav")),
        }
        assert_eq!(session.snapshot().status, Status::Opening);
        assert!(wait_for(|| !lock(&engine.resolved_opens).is_empty()));
        let opens: Vec<_> = lock(&engine.resolved_opens)
            .iter()
            .map(|open| open.1)
            .collect();
        assert_eq!(opens, [Some(place)], "step {step}");
        assert_eq!(playlist(&session).items.len(), 5);
        report_loaded(&session, &engine);
        after_quit(session, root);
        // The viewer pressed Play before the history was cleared, and not again.
        if step != 1 {
            assert_eq!(history_names(root, "SameVideo01"), step == 2);
        }
    }
}

#[test]
fn a_private_session_during_the_read_of_the_queue_does_not_hide_it() {
    let dir = closed_in_a_video();
    let (session, _) = session_at(dir.path());
    let read = lock(&session.shared.state).relaunch.start_reading_page();
    session.dispatch(&private(true));
    session.snapshot();
    session.dispatch(&private(false));
    let stored = queue_resume::waiting(dir.path(), Slot::YouTube).unwrap();
    let queue = stored.unwrap().read().unwrap().unwrap();
    assert!(read.send(Read::Queue(queue)).is_ok());
    session.shared.signal.notify();
    assert!(wait_for(|| !playlist(&session).items.is_empty()));
    assert_waits(&session);
    assert!(!playlist(&session).guest);
}

#[test]
fn play_ends_a_pause_from_before() {
    for paused in [false, true] {
        let dir = closed_in_a_video();
        let root = dir.path();
        let (session, engine) = with_the_video(root);
        begin_private(&session);
        open_file(&session, file(root, "private.wav"));
        report_loaded(&session, &engine);
        engine.publish(|state| state.playback.paused = paused, vec![]);
        let status = if paused {
            Status::Paused
        } else {
            Status::Playing
        };
        assert!(wait_for(|| session.snapshot().status == status));
        end_private(&session);
        use_yt_dlp(&session, root, "exec sleep 60");
        press_play(&session);
        let play = Command::SetPaused { paused: false };
        assert_eq!(engine.forwarded().contains(&play), paused);
    }
}

#[test]
fn a_public_folder_replaces_the_video_whatever_is_forgotten_during_its_read() {
    let dir = closed_in_a_video();
    let root = dir.path();
    let folder = root.join("folder");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("film.mp4"), b"content").unwrap();
    let (session, _) = with_the_video(root);
    let disk = Arc::new(SlowFolders::default());
    lock(&session.shared.state)
        .playlist
        .set_filesystem(Arc::clone(&disk) as Arc<dyn Filesystem>);
    session.dispatch(&Command::Playlist {
        action: PlaylistAction::Open {
            sources: vec![MediaSource::local(&folder)],
            subtitles: Vec::new(),
        },
    });
    remove(&session, file(root, "unrelated.wav"));
    assert!(video_document(root).exists());
    disk.let_go();
    assert!(wait_for(|| session.snapshot().source.is_some()));
    assert!(!video_document(root).exists());
    assert_eq!(playlist(&session).waiting_at, None);
    assert_eq!(after_quit(session, root), None);
}

/// The video plays from its direct stream up to second 40, and that breaks off. The engine
/// reports the unloaded file first, and then the end of it.
fn broken_guest_stream(root: &Path, extractor_fails: bool) -> (Session, Arc<FakeState>) {
    let (session, engine) = session_at(root);
    open_mix(&session, &engine, root);
    use_yt_dlp(&session, root, &format!("printf '%s' '{PAGE_REPLY}'"));
    let DispatchResult::Accepted { request_id } = next(&session) else {
        panic!("expected an open");
    };
    assert!(wait_for(|| !lock(&engine.resolved_opens).is_empty()));
    let at = |state: &mut Observation| {
        state.playback.time_pos = Some(40.0);
        state.playback.duration = Some(90.0);
    };
    engine.publish(at, vec![file_loaded()]);
    assert!(wait_for(|| session.snapshot().time_pos == Some(40.0)));
    let mut stream = lock(&engine.resolved_opens)[0].0.clone();
    stream.media_url = "http://127.0.0.1:9/other.mp4".into();
    {
        let resolver = &mut lock(&session.shared.state).url_resolver;
        resolver.stage_guest_fallback(stream, request_id, None);
        if extractor_fails {
            resolver.fail_guest_fallback();
        }
    }
    let unloaded = |state: &mut Observation| {
        state.playback.time_pos = None;
        state.playback.duration = None;
    };
    engine.publish(unloaded, vec![]);
    assert!(wait_for(|| session.snapshot().time_pos.is_none()));
    let end = MpvEvent::EndFile {
        reason: EndFileReason::Eof,
        path: None,
        diagnostic_messages: vec![],
        last_duration: Some(90.0),
    };
    engine.publish(unloaded, vec![end]);
    (session, engine)
}

#[test]
fn a_quit_while_another_stream_takes_over_from_a_broken_one_keeps_the_queue() {
    let dir = tempfile::tempdir().unwrap();
    let (session, engine) = broken_guest_stream(dir.path(), false);
    assert!(wait_for(|| lock(&engine.resolved_opens).len() == 2));
    assert_eq!(session.snapshot().time_pos, None);
    assert_eq!(after_quit(session, dir.path()), Some((5, 40.0)));
}

#[test]
fn a_video_whose_streams_both_failed_waits_at_the_place_it_was_at() {
    use okp_core::history::{FileEntry, History};
    for only_history_knows in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        if only_history_knows {
            let mut history = History::default();
            let entry = FileEntry {
                position: 40.0,
                duration: 90.0,
                updated_at_unix: std::time::UNIX_EPOCH.elapsed().unwrap().as_secs() as i64,
                ..FileEntry::default()
            };
            history.files.insert(PAGE.to_owned(), entry);
            fs::create_dir_all(root.join("data")).unwrap();
            let file = root.join("data").join(crate::history::HISTORY_FILE_NAME);
            fs::write(file, serde_json::to_vec(&history).unwrap()).unwrap();
        }
        let (session, _) = broken_guest_stream(root, true);
        assert!(wait_for(|| session.snapshot().status == Status::Ended));
        {
            let known = &mut lock(&session.shared.state).failed_at;
            assert_eq!(*known, Some(40.0));
            if only_history_knows {
                *known = None;
            }
        }
        assert_eq!(
            after_quit(session, root),
            Some((5, 40.0)),
            "only History knows: {only_history_knows}"
        );
    }
}

#[test]
fn a_live_broadcast_that_failed_waits_without_a_place() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (session, engine) = session_at(root);
    open_mix(&session, &engine, root);
    use_yt_dlp(&session, root, &format!("printf '%s' '{PAGE_REPLY}'"));
    next(&session);
    assert!(wait_for(|| !lock(&engine.resolved_opens).is_empty()));
    let at = |state: &mut Observation| state.playback.time_pos = Some(60.0);
    engine.publish(at, vec![file_loaded()]);
    assert!(wait_for(|| session.snapshot().time_pos == Some(60.0)));
    {
        let mut state = lock(&session.shared.state);
        state.resolved_is_live = true;
        state.stream_recovery_used = true;
    }
    engine.publish(|_| {}, vec![ended(EndFileReason::Error(-13))]);
    assert!(wait_for(|| session.snapshot().status == Status::Ended));
    assert_eq!(after_quit(session, root), Some((5, 0.0)));
}
