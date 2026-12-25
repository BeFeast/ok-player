//! What must not cost the viewer the YouTube video that waits for Play, nor its queue.
use super::*;
use crate::playlist::scan::Filesystem;
use crate::protocol::{ErrorKind, LinkOrigin, UrlResolverMode};
use crate::session::relaunch::Read;
use std::sync::Condvar;

mod again;

fn file(root: &Path, name: &str) -> MediaSource {
    let path = root.join(name);
    fs::write(&path, b"media").unwrap();
    MediaSource::local(&path)
}

fn open_file(session: &Session, source: MediaSource) {
    let result = session.dispatch(&Command::Open {
        source,
        resume_from: None,
        audio_track: None,
        subtitle_track: None,
    });
    assert!(
        matches!(result, DispatchResult::Accepted { .. }),
        "{result:?}"
    );
}

fn link(session: &Session, uri: &str) -> DispatchResult {
    session.dispatch(&Command::HandleLink {
        uri: uri.to_owned(),
        origin: LinkOrigin::LaunchServices,
    })
}

fn link_to_file(action: &str, source: &MediaSource) -> String {
    format!("ok-player://{action}?path={}", source.location)
}

/// Play starts the video at its place, in the queue it was left in.
fn assert_waits(session: &Session) {
    let play = Command::SetPaused { paused: false };
    let state = lock(&session.shared.state);
    assert_eq!(state.page_to_play(&play), Some(40.0));
    drop(state);
    let playlist = playlist(session);
    assert_eq!(playlist.waiting_at, Some(40));
    assert_eq!(
        playlist.items[playlist.current_index.unwrap()].source,
        video(PAGE)
    );
}

/// What the next launch gets after a quit: the number of rows and the place.
fn after_quit(session: Session, root: &Path) -> Option<(usize, f64)> {
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    drop(session);
    let slot = okp_core::queue_resume::Slot::YouTube;
    let stored = okp_core::queue_resume::waiting(root, slot).unwrap()?;
    let queue = stored.read().unwrap()?;
    Some((queue.entries.len(), queue.position))
}

#[test]
fn a_private_session_that_comes_and_goes_leaves_the_video_waiting() {
    let dir = closed_in_a_video();
    let (session, engine) = with_the_video(dir.path());
    session.dispatch(&private(true));
    assert_waits(&session);
    session.dispatch(&private(false));
    assert_waits(&session);
    assert!(!playlist(&session).guest);
    assert!(!opened(&engine));
    assert_eq!(after_quit(session, dir.path()), Some((5, 40.0)));
}

#[test]
fn a_quit_in_a_private_session_keeps_the_waiting_video() {
    let dir = closed_in_a_video();
    let (session, _) = with_the_video(dir.path());
    session.dispatch(&private(true));
    assert_eq!(after_quit(session, dir.path()), Some((5, 40.0)));
}

#[test]
fn a_private_session_that_begins_while_the_queue_is_read_costs_nothing() {
    let dir = closed_in_a_video();
    let (session, _) = session_at(dir.path());
    session.dispatch(&Command::RestoreQueue {});
    session.dispatch(&private(true));
    session.dispatch(&private(false));
    assert_eq!(after_quit(session, dir.path()), Some((5, 40.0)));
}

#[test]
fn the_viewer_still_drops_the_video_after_a_private_session() {
    let dir = closed_in_a_video();
    let (session, _) = with_the_video(dir.path());
    begin_private(&session);
    open_file(&session, file(dir.path(), "private.wav"));
    end_private(&session);
    assert!(video_document(dir.path()).exists());
    open_file(&session, file(dir.path(), "public.wav"));
    assert!(!video_document(dir.path()).exists());
}

#[test]
fn play_next_goes_behind_the_waiting_video() {
    let dir = closed_in_a_video();
    let (session, engine) = with_the_video(dir.path());
    let next = file(dir.path(), "next.wav");
    insert(&session, next.clone());
    assert_waits(&session);
    assert_eq!(playlist(&session).items[2].source, next);
    assert!(!opened(&engine));
    assert_eq!(after_quit(session, dir.path()), Some((6, 40.0)));
}

#[test]
fn a_link_that_opens_nothing_leaves_the_video_waiting() {
    let dir = closed_in_a_video();
    let (session, engine) = with_the_video(dir.path());
    assert!(matches!(
        link(&session, "ok-player://open?nothing=1"),
        DispatchResult::Rejected { .. }
    ));
    let missing = MediaSource::local(&dir.path().join("missing.mp4"));
    link(&session, &link_to_file("open", &missing));
    assert!(wait_for(|| {
        session
            .drain_events()
            .iter()
            .any(|event| matches!(event, Event::Notice { .. }))
    }));
    session.dispatch(&Command::HandleLaunchArgs {
        args: vec!["--fullscreen".to_owned()],
        origin: LinkOrigin::LaunchServices,
    });
    assert_waits(&session);
    assert!(!opened(&engine));
    assert_eq!(after_quit(session, dir.path()), Some((5, 40.0)));
}

#[test]
fn add_and_next_links_go_behind_the_waiting_video() {
    let dir = closed_in_a_video();
    let (session, engine) = with_the_video(dir.path());
    let last = file(dir.path(), "added.mp4");
    let next = file(dir.path(), "next.mp4");
    link(&session, &link_to_file("add", &last));
    assert!(wait_for(|| playlist(&session).items.len() == 6));
    link(&session, &link_to_file("next", &next));
    assert!(wait_for(|| playlist(&session).items.len() == 7));
    let items = playlist(&session).items;
    assert_eq!((&items[2].source, &items[6].source), (&next, &last));
    assert_waits(&session);
    assert!(!opened(&engine));
    assert_eq!(after_quit(session, dir.path()), Some((7, 40.0)));
}

#[test]
fn a_link_that_comes_with_the_launch_waits_for_the_saved_video() {
    let dir = closed_in_a_video();
    let added = file(dir.path(), "added.mp4");
    let (session, engine) = session_at(dir.path());
    let read = lock(&session.shared.state).relaunch.start_reading_page();
    link(&session, &link_to_file("add", &added));
    // Long enough to check the file, which would open now if the link did not wait.
    std::thread::sleep(Duration::from_millis(300));
    assert!(!opened(&engine));

    let slot = okp_core::queue_resume::Slot::YouTube;
    let stored = okp_core::queue_resume::waiting(dir.path(), slot).unwrap();
    let queue = stored.unwrap().read().unwrap().unwrap();
    assert!(read.send(Read::Queue(queue)).is_ok());
    session.shared.signal.notify();
    assert!(wait_for(|| playlist(&session).items.len() == 6));
    assert_waits(&session);
    assert!(!opened(&engine));
}

/// Answers every page with `script` in the place of yt-dlp.
fn use_yt_dlp(session: &Session, root: &Path, script: &str) {
    let path = root.join("fake-yt-dlp");
    okp_test_fixtures::write_executable(&path, format!("#!/bin/sh\n{script}\n"));
    session.dispatch(&Command::ConfigureUrlResolver {
        mode: UrlResolverMode::Executable,
        executable: Some(path.to_string_lossy().into_owned()),
        timeout_ms: Some(60_000),
    });
}

#[test]
fn a_link_to_the_waiting_video_opens_it_with_its_queue() {
    for (address, place) in [
        ("https%3A%2F%2Fyoutu.be%2FSameVideo01", 40.0),
        ("https%3A%2F%2Fyoutu.be%2FSameVideo01&t=30", 30.0),
    ] {
        let dir = closed_in_a_video();
        let (session, engine) = with_the_video(dir.path());
        use_yt_dlp(&session, dir.path(), &format!("printf '%s' '{PAGE_REPLY}'"));
        let before = playlist(&session);
        link(&session, &format!("ok-player://open?url={address}"));
        assert!(wait_for(|| !lock(&engine.resolved_opens).is_empty()));
        assert_eq!(lock(&engine.resolved_opens)[0].1, Some(place), "{address}");
        let after = playlist(&session);
        assert_eq!(after.items, before.items);
        assert_eq!(after.current_index, before.current_index);
    }
}

#[test]
fn a_link_to_something_else_replaces_the_waiting_video() {
    let dir = closed_in_a_video();
    let (session, _) = with_the_video(dir.path());
    let other = file(dir.path(), "other.mp4");
    link(&session, &link_to_file("open", &other));
    assert!(wait_for(|| session.snapshot().source == Some(other.clone())));
    assert!(!video_document(dir.path()).exists());
    assert_eq!(playlist(&session).waiting_at, None);
}

#[test]
fn a_folder_without_media_leaves_the_video_waiting() {
    for playable in [false, true] {
        let dir = closed_in_a_video();
        let folder = dir.path().join("folder");
        fs::create_dir(&folder).unwrap();
        let name = if playable { "film.mp4" } else { "notes.txt" };
        fs::write(folder.join(name), b"content").unwrap();
        let (session, _) = with_the_video(dir.path());
        session.dispatch(&Command::Playlist {
            action: PlaylistAction::Open {
                sources: vec![MediaSource::local(&folder)],
                subtitles: Vec::new(),
            },
        });
        if playable {
            assert!(wait_for(|| session.snapshot().source.is_some()));
            assert!(!video_document(dir.path()).exists());
        } else {
            assert!(wait_for(|| {
                session.drain_events().iter().any(|event| {
                    matches!(
                        event,
                        Event::Error {
                            kind: ErrorKind::NothingPlayable,
                            ..
                        }
                    )
                })
            }));
            assert_waits(&session);
            assert_eq!(after_quit(session, dir.path()), Some((5, 40.0)));
        }
    }
}

#[test]
fn the_shell_hears_when_the_video_begins_and_ceases_to_wait() {
    let dir = closed_in_a_video();
    let (session, _) = with_the_video(dir.path());
    let announced = || {
        session
            .drain_events()
            .into_iter()
            .filter_map(|event| match event {
                Event::PlaylistChanged { playlist } => Some(playlist.waiting_at),
                _ => None,
            })
            .next_back()
    };
    assert!(wait_for(|| announced() == Some(Some(40))));
    // Only its place goes: the rows are the same.
    session.dispatch(&Command::History {
        action: HistoryAction::Clear {},
    });
    assert!(wait_for(|| announced() == Some(Some(0))));
    open_file(&session, file(dir.path(), "other.wav"));
    assert!(wait_for(|| announced() == Some(None)));
}

#[test]
fn a_quit_while_the_waiting_video_is_looked_up_keeps_its_place() {
    let dir = closed_in_a_video();
    let (session, _) = with_the_video(dir.path());
    use_yt_dlp(&session, dir.path(), "exec sleep 60");
    let play = session.dispatch(&Command::SetPaused { paused: false });
    assert!(matches!(play, DispatchResult::Accepted { .. }), "{play:?}");
    assert_eq!(session.snapshot().status, Status::Opening);
    assert_eq!(playlist(&session).waiting_at, None);
    assert_eq!(after_quit(session, dir.path()), Some((5, 40.0)));
}

/// The shell closes what is open just after a private session began or ended.
fn begin_private(session: &Session) {
    session.dispatch(&private(true));
    close_what_is_open(session);
}

fn end_private(session: &Session) {
    session.dispatch(&private(false));
    close_what_is_open(session);
}

fn close_what_is_open(session: &Session) {
    if session.snapshot().source.is_some() {
        session.dispatch(&Command::Close {});
    }
}

const PAGE_REPLY: &str = r#"{"title":"Fixture","duration":90,"url":"http://127.0.0.1:9/a.mp4"}"#;

fn press_play(session: &Session) -> DispatchResult {
    session.dispatch(&Command::SetPaused { paused: false })
}

/// Play the video that waits, up to this second.
fn play_to(session: &Session, engine: &FakeState, root: &Path, seconds: f64) {
    use_yt_dlp(session, root, &format!("printf '%s' '{PAGE_REPLY}'"));
    let before = lock(&engine.resolved_opens).len();
    press_play(session);
    assert!(wait_for(|| lock(&engine.resolved_opens).len() > before));
    engine.publish(
        |state| {
            state.playback.time_pos = Some(seconds);
            state.playback.duration = Some(90.0);
        },
        vec![file_loaded()],
    );
    assert!(wait_for(|| session.snapshot().time_pos == Some(seconds)
        && session.snapshot().status != Status::Opening));
}

fn history_names(root: &Path, name: &str) -> bool {
    let entries = fs::read_to_string(root.join("data/history.json")).unwrap_or_default();
    entries.contains(name)
}

#[test]
fn whatever_a_private_session_leaves_open_the_video_waits_again_at_its_old_place() {
    for step in 0..5 {
        let dir = closed_in_a_video();
        let root = dir.path();
        let (session, engine) = with_the_video(root);
        begin_private(&session);
        match step {
            0 => open_file(&session, file(root, "private.wav")),
            1 => insert(&session, file(root, "private.wav")),
            2 => play_to(&session, &engine, root, 60.0),
            3 => {
                use_yt_dlp(&session, root, "exec sleep 60");
                press_play(&session);
                assert_eq!(session.snapshot().status, Status::Opening);
            }
            _ => {
                use_yt_dlp(&session, root, "exit 1");
                press_play(&session);
                assert!(wait_for(|| session.snapshot().status == Status::Ended));
            }
        }
        assert!(playlist(&session).guest, "step {step}");
        end_private(&session);
        assert_waits(&session);
        let shown = playlist(&session);
        assert!(!shown.guest, "step {step}");
        assert_eq!(shown.items.len(), 5, "what was added in private goes");
        assert_eq!(after_quit(session, root), Some((5, 40.0)), "step {step}");
        assert!(!history_names(root, "private.wav"), "step {step}");
    }
}

#[test]
fn the_video_waits_again_inside_the_private_session_too() {
    let dir = closed_in_a_video();
    let (session, engine) = with_the_video(dir.path());
    begin_private(&session);
    play_to(&session, &engine, dir.path(), 60.0);
    session.dispatch(&Command::Close {});
    assert_waits(&session);
    assert!(playlist(&session).guest);
    assert_eq!(after_quit(session, dir.path()), Some((5, 40.0)));
}

#[test]
fn the_video_played_in_public_after_an_edit_in_private_is_recorded_with_its_queue() {
    let dir = closed_in_a_video();
    let root = dir.path();
    let (session, engine) = with_the_video(root);
    begin_private(&session);
    insert(&session, file(root, "private.wav"));
    end_private(&session);
    play_to(&session, &engine, root, 60.0);
    assert!(!video_document(root).exists(), "it had its turn");
    assert_eq!(after_quit(session, root), Some((5, 60.0)));
    assert!(history_names(root, "SameVideo01"));
    assert!(!history_names(root, "private.wav"));
}

/// The disk, with folders that open only when the test lets them.
#[derive(Default)]
struct SlowFolders {
    open: Mutex<bool>,
    changed: Condvar,
}

impl SlowFolders {
    fn let_go(&self) {
        *lock(&self.open) = true;
        self.changed.notify_all();
    }
}

impl Filesystem for SlowFolders {
    fn read_dir(&self, dir: &Path) -> std::io::Result<Box<dyn Iterator<Item = PathBuf> + '_>> {
        let open = lock(&self.open);
        drop(self.changed.wait_while(open, |open| !*open).unwrap());
        let entries: Vec<_> = fs::read_dir(dir)?.flatten().map(|e| e.path()).collect();
        Ok(Box::new(entries.into_iter()))
    }

    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }

    fn read_to_string(&self, path: &Path) -> std::io::Result<String> {
        fs::read_to_string(path)
    }
}

#[test]
fn a_folder_chosen_in_private_stays_private_when_it_is_read_after_the_session() {
    for playable in [false, true] {
        let dir = closed_in_a_video();
        let root = dir.path();
        let folder = root.join("folder");
        fs::create_dir(&folder).unwrap();
        let name = if playable { "secret.mp4" } else { "secret.txt" };
        fs::write(folder.join(name), b"content").unwrap();
        let (session, engine) = with_the_video(root);
        let disk = Arc::new(SlowFolders::default());
        lock(&session.shared.state)
            .playlist
            .set_filesystem(Arc::clone(&disk) as Arc<dyn Filesystem>);
        begin_private(&session);
        let opening = session.dispatch(&Command::Playlist {
            action: PlaylistAction::Open {
                sources: vec![MediaSource::local(&folder)],
                subtitles: Vec::new(),
            },
        });
        assert_eq!(opening, DispatchResult::Applied {});
        end_private(&session);
        assert!(playlist(&session).guest, "an open is still being read");
        disk.let_go();
        if playable {
            assert!(wait_for(|| session.snapshot().source.is_some()));
            report_loaded(&session, &engine);
            assert!(playlist(&session).guest);
            assert!(video_document(root).exists());
            session.dispatch(&Command::Close {});
        } else {
            assert!(wait_for(|| !playlist(&session).guest));
        }
        assert_waits(&session);
        assert!(!playlist(&session).guest);
        assert_eq!(after_quit(session, root), Some((5, 40.0)));
        assert!(!history_names(root, "secret"));
    }
}

#[test]
fn a_quit_just_after_a_private_session_saves_the_public_queue() {
    for plays_the_page in [false, true] {
        let dir = closed_in_a_video();
        let root = dir.path();
        let (session, engine) = with_the_video(root);
        begin_private(&session);
        if plays_the_page {
            insert(&session, file(root, "private.wav"));
            play_to(&session, &engine, root, 60.0);
        } else {
            open_file(&session, file(root, "private.wav"));
            report_loaded(&session, &engine);
        }
        session.dispatch(&private(false));
        // No Close in between: nothing of the private session may be saved.
        assert_eq!(after_quit(session, root), Some((5, 40.0)));
        assert!(!history_names(root, "private.wav"));
    }
}

#[test]
fn add_and_next_links_go_behind_the_video_that_failed_to_open() {
    let dir = closed_in_a_video();
    let root = dir.path();
    let (session, engine) = with_the_video(root);
    use_yt_dlp(&session, root, "exit 1");
    press_play(&session);
    assert!(wait_for(|| session.snapshot().status == Status::Ended));
    link(&session, &link_to_file("add", &file(root, "added.mp4")));
    assert!(wait_for(|| playlist(&session).items.len() == 6));
    link(&session, &link_to_file("next", &file(root, "next.mp4")));
    assert!(wait_for(|| playlist(&session).items.len() == 7));
    assert_waits(&session);
    assert!(!opened(&engine));
    assert_eq!(after_quit(session, root), Some((7, 40.0)));
}

#[test]
fn asking_for_the_video_again_during_its_lookup_keeps_its_queue() {
    for step in 0..4 {
        let dir = closed_in_a_video();
        let root = dir.path();
        let (session, engine) = with_the_video(root);
        use_yt_dlp(&session, root, "sleep 0.4; exit 1");
        press_play(&session);
        assert_eq!(session.snapshot().status, Status::Opening);
        let page = video("https://youtu.be/SameVideo01");
        match step {
            0 => {
                link(
                    &session,
                    "ok-player://open?url=https%3A%2F%2Fyoutu.be%2FSameVideo01",
                );
            }
            1 => {
                session.dispatch(&Command::Open {
                    source: page,
                    resume_from: None,
                    audio_track: None,
                    subtitle_track: None,
                });
            }
            2 => {
                session.dispatch(&Command::History {
                    action: HistoryAction::Open {
                        source: page,
                        resume_from: None,
                    },
                });
            }
            _ => {
                session.dispatch(&Command::Playlist {
                    action: PlaylistAction::Jump { index: 1 },
                });
            }
        }
        // It fails in the end, and still waits with everything around it.
        assert!(wait_for(|| session.snapshot().status == Status::Ended));
        assert_waits(&session);
        assert_eq!(playlist(&session).items.len(), 5, "step {step}");
        assert!(!opened(&engine));
        assert_eq!(after_quit(session, root), Some((5, 40.0)), "step {step}");
    }
}

#[test]
fn a_cancelled_lookup_leaves_the_video_waiting() {
    let dir = closed_in_a_video();
    let (session, _) = with_the_video(dir.path());
    use_yt_dlp(&session, dir.path(), "exec sleep 60");
    let DispatchResult::Accepted { request_id } = press_play(&session) else {
        panic!("the lookup did not start");
    };
    session.dispatch(&Command::CancelUrlOpen { request_id });
    assert_eq!(session.snapshot().source, None);
    assert_waits(&session);
    assert_eq!(after_quit(session, dir.path()), Some((5, 40.0)));
}

#[test]
fn a_quit_beside_an_album_keeps_only_what_waits() {
    for step in 0..3 {
        let dir = closed_in_a_video();
        let root = dir.path();
        let (session, engine) = with_the_video(root);
        match step {
            0 => {}
            1 => {
                use_yt_dlp(&session, root, "exec sleep 60");
                press_play(&session);
            }
            _ => play_to(&session, &engine, root, 60.0),
        }
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: true,
        });
        drop(session);
        // What played is a part of the viewer's queue, and is not saved as the whole one.
        assert_eq!(video_document(root).exists(), step < 2, "step {step}");
        assert!(!pending(root).exists());
    }
}

#[test]
fn a_quit_while_the_queue_is_read_keeps_it() {
    let dir = closed_in_a_video();
    let (session, _) = session_at(dir.path());
    let _read = lock(&session.shared.state).relaunch.start_reading_page();
    assert_eq!(after_quit(session, dir.path()), Some((5, 40.0)));
}

fn remove(session: &Session, source: MediaSource) {
    session.dispatch(&Command::History {
        action: HistoryAction::Remove { source },
    });
}

#[test]
fn a_removed_row_costs_the_queue_only_when_it_is_in_it() {
    let dir = closed_in_a_video();
    let root = dir.path();
    let (session, _) = with_the_video(root);
    begin_private(&session);
    open_file(&session, file(root, "private.wav"));
    end_private(&session);
    remove(&session, file(root, "unrelated.wav"));
    assert!(video_document(root).exists());
    assert_waits(&session);

    // The video itself: it starts over, and is not saved.
    remove(&session, video(PAGE));
    assert!(!video_document(root).exists());
    assert_eq!(playlist(&session).waiting_at, Some(0));
    assert_eq!(after_quit(session, root), None);
}

/// #1652: nobody knows yet that the file is in the queue.
#[test]
fn a_file_in_the_trash_leaves_a_queue_that_is_still_being_read() {
    let dir = closed_in_a_video();
    let root = dir.path();
    let (session, _) = session_at(root);
    let read = lock(&session.shared.state).relaunch.start_reading_page();
    trash(&session, file(root, "current.wav"));
    let slot = okp_core::queue_resume::Slot::YouTube;
    let stored = okp_core::queue_resume::waiting(root, slot).unwrap();
    let queue = stored.unwrap().read().unwrap().unwrap();
    assert!(read.send(Read::Queue(queue)).is_ok());
    session.shared.signal.notify();
    assert!(wait_for(|| !playlist(&session).items.is_empty()));
    assert_waits(&session);
    assert_eq!(after_quit(session, root), Some((3, 40.0)));
}

/// #1652: the queue is put away for a private session, and one of its files goes to the Trash.
#[test]
fn a_file_in_the_trash_leaves_the_queue_that_is_put_away_and_the_video_waits_on() {
    let dir = closed_in_a_video();
    let root = dir.path();
    for put_away in [true, false] {
        let (session, _) = with_the_video(root);
        if put_away {
            begin_private(&session);
            open_file(&session, file(root, "private.wav"));
            trash(&session, file(root, "last.wav"));
            end_private(&session);
        } else {
            trash(&session, file(root, "current.wav"));
        }
        assert_waits(&session);
        // Four rows without the last one, then two without the one that is in it twice.
        let left = if put_away { 4 } else { 2 };
        assert_eq!(playlist(&session).items.len(), left);
        assert_eq!(after_quit(session, root), Some((left, 40.0)));
    }
}

#[test]
fn a_history_cleared_in_a_private_session_takes_the_saved_queue_with_it() {
    let dir = closed_in_a_video();
    let root = dir.path();
    let (session, _) = with_the_video(root);
    begin_private(&session);
    open_file(&session, file(root, "private.wav"));
    session.dispatch(&Command::History {
        action: HistoryAction::Clear {},
    });
    assert!(!video_document(root).exists());
    end_private(&session);
    assert_eq!(playlist(&session).waiting_at, Some(0));
    assert_eq!(playlist(&session).items.len(), 5);
    assert_eq!(after_quit(session, root), None);
}

#[test]
fn the_viewer_drops_the_video_in_public() {
    for step in 0..4 {
        let dir = closed_in_a_video();
        let root = dir.path();
        let (session, engine) = with_the_video(root);
        assert!(video_document(root).exists());
        match step {
            0 => play_to(&session, &engine, root, 60.0),
            1 => open_file(&session, file(root, "public.wav")),
            2 => {
                use_yt_dlp(&session, root, "exec sleep 60");
                press_play(&session);
                session.dispatch(&Command::Close {});
            }
            _ => {
                session.dispatch(&resume(false));
            }
        }
        assert!(!video_document(root).exists(), "step {step}");
        assert_ne!(playlist(&session).waiting_at, Some(40), "step {step}");
    }
}
