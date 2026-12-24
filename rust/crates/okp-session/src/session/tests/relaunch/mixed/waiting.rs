//! What must not cost the viewer the YouTube video that waits for Play, nor its queue.
use super::*;
use crate::protocol::{ErrorKind, LinkOrigin, UrlResolverMode};
use crate::session::relaunch::Read;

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
    session.dispatch(&Command::CloseForQuit {});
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
fn what_a_private_session_adds_or_opens_is_not_saved_and_costs_no_queue() {
    for opens in [false, true] {
        let dir = closed_in_a_video();
        let (session, _) = with_the_video(dir.path());
        session.dispatch(&private(true));
        let other = file(dir.path(), "private.wav");
        if opens {
            open_file(&session, other);
            session.dispatch(&Command::Close {});
        } else {
            insert(&session, other);
            assert!(playlist(&session).guest);
        }
        session.dispatch(&private(false));
        assert_eq!(
            after_quit(session, dir.path()),
            Some((5, 40.0)),
            "opens: {opens}"
        );
    }
}

#[test]
fn a_private_session_that_closes_the_video_during_its_lookup_costs_no_queue() {
    let dir = closed_in_a_video();
    let (session, _) = with_the_video(dir.path());
    use_yt_dlp(&session, dir.path(), "exec sleep 60");
    session.dispatch(&Command::SetPaused { paused: false });
    assert_eq!(session.snapshot().status, Status::Opening);
    // The shell closes what is open when a private session begins.
    session.dispatch(&private(true));
    session.dispatch(&Command::Close {});
    session.dispatch(&private(false));
    assert_eq!(after_quit(session, dir.path()), Some((5, 40.0)));
}

#[test]
fn the_viewer_still_drops_the_video_after_a_private_session() {
    let dir = closed_in_a_video();
    let (session, _) = with_the_video(dir.path());
    session.dispatch(&private(true));
    open_file(&session, file(dir.path(), "private.wav"));
    session.dispatch(&Command::Close {});
    session.dispatch(&private(false));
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
    const REPLY: &str = r#"{"title":"Fixture","duration":90,"url":"http://127.0.0.1:9/a.mp4"}"#;
    for (address, place) in [
        ("https%3A%2F%2Fyoutu.be%2FSameVideo01", 40.0),
        ("https%3A%2F%2Fyoutu.be%2FSameVideo01&t=30", 30.0),
    ] {
        let dir = closed_in_a_video();
        let (session, engine) = with_the_video(dir.path());
        use_yt_dlp(&session, dir.path(), &format!("printf '%s' '{REPLY}'"));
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
