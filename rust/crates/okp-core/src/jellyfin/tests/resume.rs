//! A queue that stops in a Jellyfin title, from the quit of one start of a shell with an
//! engine of its own to the next one (#1476).
use super::*;
use crate::media_lanes::MediaLane;
use crate::playlist::{Playlist, PlaylistItem};
use crate::queue_handoff::{FrontQueue, ShellQueueResume};
use crate::queue_resume::{self, JellyfinRef, ResumeQueue, Slot, may_have_pending_queue};
use std::path::Path;

const DOCUMENT: &str = "queue-resume-jellyfin.json";
const MINE: &str = "a";

struct Shell {
    dir: tempfile::TempDir,
    side: ShellQueueResume,
    list: Playlist,
}

fn reference(profile: &str) -> JellyfinRef {
    JellyfinRef {
        profile: profile.repeat(64),
        item: Uuid::from_u128(3),
        edition: "cut".into(),
    }
}

/// A film of `profile` between two files, and a title of another account.
fn queue(dir: &Path, profile: &str) -> Playlist {
    let file = |name: &str| {
        let path = dir.join(name);
        std::fs::write(&path, b"media").unwrap();
        PlaylistItem::Local(path)
    };
    let film = PlaylistItem::Url(reference(profile).unavailable_row());
    let items = vec![
        file("a.mkv"),
        film.clone(),
        PlaylistItem::Url(reference("b").unavailable_row()),
        file("c.mkv"),
    ];
    Playlist::from_items(items, Some(&film), false)
}

fn front(list: &Playlist) -> FrontQueue<'_> {
    FrontQueue {
        playlist: Some(list),
        lane: MediaLane::Video,
        source: None,
        position: None,
        private_session: false,
        resume_enabled: true,
    }
}

fn leave(dir: &Path, list: &Playlist, position: f64) {
    let queue = ResumeQueue::capture_waiting(list, position).unwrap();
    queue_resume::prepare_in(dir, Slot::Jellyfin, &queue)
        .unwrap()
        .commit()
        .unwrap();
}

fn begin(dir: &Path) -> ShellQueueResume {
    let mut side = ShellQueueResume::default();
    side.launch(Some(dir), false, false, true);
    side.player_ready();
    side
}

/// What the next plain start shows, as a shell does it.
fn show(dir: &Path) -> Option<(ShellQueueResume, Playlist, f64)> {
    let mut side = begin(dir);
    let deadline = Instant::now() + SERVER_WAIT;
    let queue = loop {
        match side.take() {
            Some(queue) => break queue,
            None if !side.is_reading() => return None,
            None => assert!(Instant::now() < deadline, "the queue was never read"),
        }
        thread::sleep(Duration::from_millis(2));
    };
    assert!(queue.current_is_jellyfin());
    let position = queue.position;
    let rows = queue.unavailable_jellyfin_rows();
    let mut list = Playlist::default();
    assert!(queue.restore_rows(&mut list, rows));
    side.wait(list.current().unwrap().clone(), position);
    Some((side, list, position))
}

impl Shell {
    /// The next start of a player that was closed 77.5 seconds into the film.
    fn shown() -> Self {
        let dir = tempfile::tempdir().unwrap();
        leave(dir.path(), &queue(dir.path(), MINE), 77.5);
        let (side, list, position) = show(dir.path()).unwrap();
        assert_eq!(position, 77.5);
        Self { dir, side, list }
    }

    fn saved(&self) -> bool {
        self.dir.path().join(DOCUMENT).exists()
    }

    fn quit(&mut self, change: impl FnOnce(&mut FrontQueue<'_>)) {
        let mut front = front(&self.list);
        change(&mut front);
        if let Some(writer) = self.side.quit(&front, SERVER_WAIT) {
            writer.join().unwrap();
        }
    }

    fn quit_playing(&mut self, source: &PlaylistItem, position: f64) {
        let front = FrontQueue {
            source: Some(source),
            position: Some(position),
            ..front(&self.list)
        };
        let writer = self.side.quit(&front, SERVER_WAIT);
        writer.expect("a writer").join().unwrap();
    }

    /// The client of `profile` gives every row it is asked for `end`.
    fn answer(&mut self, profile: &str, end: &str) -> Option<f64> {
        let asked = self
            .side
            .jellyfin_rows(&self.list, Some(&profile.repeat(64)));
        let count = asked.request()["sources"].as_array().unwrap().len();
        let streams = (0..count)
            .map(|_| format!("okpjellyfin://{}/{end}", Uuid::new_v4().simple()))
            .collect();
        let answered = self.side.answered(&asked, streams, &self.list).unwrap();
        for (row, stream) in answered.rows {
            assert!(self.list.replace_item(&row, stream));
        }
        answered.start
    }
}

#[test]
fn a_film_closed_in_the_middle_waits_on_disk_for_its_account_and_starts_where_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let account = serde_json::to_vec(&json!({"User":{"Id":Uuid::from_u128(1),"Name":"Viewer"},
        "ServerId":Uuid::from_u128(801),"AccessToken":"private-token"}))
    .unwrap();
    let mut page: Value = serde_json::from_slice(&item_page()).unwrap();
    let info: Value = serde_json::from_slice(&playback_info("original")).unwrap();
    page["Items"][0]["MediaSources"] = info["MediaSources"].clone();
    let (address, calls) = serve_with_headers(vec![
        (200, account, ""),
        (200, item_page(), ""),
        (200, playback_info("original"), ""),
        (206, vec![7], PROBE),
        (200, serde_json::to_vec(&page).unwrap(), ""),
        (200, playback_info("original"), ""),
        (206, vec![9], PROBE),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let profile = request(
        &mut client,
        json!({"action":"visibility","show_adult":true,"private_libraries":[],
            "viewing":{"directory":dir.path()},"private_session":false}),
    )["playlistProfile"]
        .clone();
    let profile = profile.as_str().unwrap();
    request(&mut client, json!({"action":"resume"}));
    let stream = request(&mut client, json!({"action":"play","id":ID}))["stream"].clone();
    let film = PlaylistItem::Url(stream.as_str().unwrap().to_owned());

    // A shell that plays it closes.
    let after = dir.path().join("after.mkv");
    std::fs::write(&after, b"media").unwrap();
    let list = Playlist::from_items(
        vec![film.clone(), PlaylistItem::Local(after)],
        Some(&film),
        false,
    );
    let front = FrontQueue {
        source: Some(&film),
        position: Some(77.5),
        ..front(&list)
    };
    let writer = begin(dir.path()).quit(&front, SERVER_WAIT);
    writer.expect("a writer").join().unwrap();
    let document = std::fs::read_to_string(dir.path().join(DOCUMENT)).unwrap();
    for secret in ["okpjellyfin", "private-token", "127.0.0.1", "A Night"] {
        assert!(!document.contains(secret), "{secret}");
    }

    // An older version takes and drops the document it knows. This one is not there.
    assert!(!may_have_pending_queue(dir.path()));
    assert_eq!(queue_resume::take(dir.path()).unwrap(), None);

    let (mut side, list, _) = show(dir.path()).unwrap();
    assert!(
        dir.path().join(DOCUMENT).exists(),
        "gone before it could play"
    );
    let row = list.current().unwrap().clone();
    assert!(side.place_of(&row).is_some());
    assert!(side.jellyfin_rows(&list, None).is_empty());
    assert!(side.jellyfin_rows(&list, Some(&"f".repeat(64))).is_empty());
    let asked = side.jellyfin_rows(&list, Some(profile));
    assert!(asked.still_in(&list));
    let reply = request(&mut client, asked.request());
    let fresh = reply["playlistStreams"][0].as_str().unwrap().to_owned();
    request(
        &mut client,
        json!({"action":"activateplaylist","batch":reply["playlistBatch"]}),
    );
    let answered = side.answered(&asked, vec![fresh.clone()], &list).unwrap();
    assert_eq!(answered.start, Some(77.5));
    assert_eq!(answered.rows, [(row, PlaylistItem::Url(fresh.clone()))]);
    assert!(DirectStream::open(&fresh).is_some());
    calls.join().unwrap();
}

#[test]
fn a_queue_nobody_signed_in_for_is_there_the_next_time_with_its_place() {
    let mut shell = Shell::shown();
    shell.quit(|_| {});
    let (side, list, position) = show(shell.dir.path()).unwrap();
    assert_eq!((position, list.current_index()), (77.5, Some(1)));
    shell = Shell {
        side,
        list,
        ..shell
    };

    // Changes the viewer made to it meanwhile stay.
    assert!(shell.list.remove(3));
    shell.quit(|_| {});
    let (_, list, _) = show(shell.dir.path()).unwrap();
    assert_eq!(list.len(), 3);

    // Closed before it was on screen.
    let empty = Playlist::default();
    let writer = begin(shell.dir.path()).quit(&front(&empty), SERVER_WAIT);
    assert!(writer.is_none(), "its document stays as it is");
    assert!(show(shell.dir.path()).is_some());
}

#[test]
fn another_account_gets_only_its_own_rows_and_starts_nothing() {
    let mut shell = Shell::shown();
    let film = shell.list.current().unwrap().clone();
    assert_eq!(shell.answer("b", "Jellyfin.mkv"), None);
    assert_eq!(shell.list.current(), Some(&film));
    assert!(!is_unavailable_playlist_stream(
        match shell.list.get(2).unwrap() {
            PlaylistItem::Url(url) => url,
            PlaylistItem::Local(_) => panic!("a file"),
        }
    ));
    assert!(shell.side.place_of(&film).is_some());
    // Its own account comes later.
    assert_eq!(shell.answer(MINE, "Jellyfin.mkv"), Some(77.5));
}

#[test]
fn a_late_answer_changes_nothing_once_something_else_was_opened() {
    let mut shell = Shell::shown();
    let asked = shell
        .side
        .jellyfin_rows(&shell.list, Some(&MINE.repeat(64)));
    shell.side.cancel();
    assert!(!shell.saved(), "the opened file replaced the queue");
    let opened = Playlist::from_items(vec![shell.list.items()[0].clone()], None, false);
    assert!(!asked.still_in(&opened));
    let stream = "okpjellyfin://1/Jellyfin.mkv".to_owned();
    let late = shell.side.answered(&asked, vec![stream.clone()], &opened);
    assert_eq!(late.unwrap().start, None);

    // The viewer went on to another row of the same queue.
    let mut shell = Shell::shown();
    assert!(shell.list.set_current_index(0));
    let late = shell.side.answered(&asked, vec![stream], &shell.list);
    assert_eq!(late.unwrap().start, None);
    assert_eq!(shell.answer(MINE, "Jellyfin.mkv"), None);

    // Fewer streams than rows, and one that is none.
    for streams in [vec![], vec!["file:///a.mkv".to_owned()]] {
        assert_eq!(shell.side.answered(&asked, streams, &shell.list), None);
    }
}

#[test]
fn a_private_session_starts_nothing_and_leaves_the_queue_on_disk() {
    let mut shell = Shell::shown();
    let document = std::fs::read(shell.dir.path().join(DOCUMENT)).unwrap();
    let asked = shell
        .side
        .jellyfin_rows(&shell.list, Some(&MINE.repeat(64)));
    shell.side.set_private(true);
    let stream = "okpjellyfin://1/Jellyfin.mkv".to_owned();
    let late = shell.side.answered(&asked, vec![stream], &shell.list);
    assert_eq!(late.unwrap().start, None);
    let none = shell
        .side
        .jellyfin_rows(&shell.list, Some(&MINE.repeat(64)));
    assert!(none.is_empty());
    shell.quit(|front| front.private_session = true);
    let unchanged = || std::fs::read(shell.dir.path().join(DOCUMENT)).unwrap() == document;
    assert!(unchanged());

    // Something is opened in it, and it ends.
    shell.side.cancel();
    shell.side.set_private(false);
    assert!(unchanged());
    shell.quit(|front| front.playlist = None);
    assert!(show(shell.dir.path()).is_some());
}

#[test]
fn the_title_still_waits_after_a_private_session() {
    let mut shell = Shell::shown();
    shell.side.set_private(true);
    shell.side.set_private(false);
    assert_eq!(shell.answer(MINE, "Jellyfin.mkv"), Some(77.5));
}

#[test]
fn what_was_forgotten_removed_or_switched_off_does_not_come_back() {
    type Leave = fn(&mut Shell);
    let ways: [(&str, Leave); 4] = [
        ("History cleared", |shell| {
            shell.side.discard_kept();
            assert!(!shell.saved());
            shell.quit(|front| front.playlist = None);
        }),
        ("Resume playback off", |shell| {
            shell.quit(|front| front.resume_enabled = false);
        }),
        ("another row chosen", |shell| {
            assert!(shell.list.set_current_index(0));
            shell.quit(|_| {});
        }),
        ("the queue closed", |shell| {
            shell.side.cancel();
            shell.list.clear();
            shell.quit(|_| {});
        }),
    ];
    for (way, leave) in ways {
        let mut shell = Shell::shown();
        leave(&mut shell);
        assert!(!shell.saved(), "{way}");
    }
    // Something else left History: what waits is known by now and does not hold it.
    let mut shell = Shell::shown();
    shell.side.discard_unread();
    assert!(shell.saved());
    assert_eq!(shell.answer(MINE, "Jellyfin.mkv"), Some(77.5));
}

#[test]
fn a_queue_still_being_read_goes_with_history_or_another_open() {
    for forget in [ShellQueueResume::cancel, ShellQueueResume::discard_unread] {
        let dir = tempfile::tempdir().unwrap();
        leave(dir.path(), &queue(dir.path(), MINE), 5.0);
        let mut side = begin(dir.path());
        forget(&mut side);
        assert!(!dir.path().join(DOCUMENT).exists());
    }
}

#[test]
fn a_title_that_does_not_open_keeps_its_place() {
    // The server has it no more, or did not answer when the engine opened it.
    for (end, start) in [("Unavailable", None), ("Jellyfin.mkv", Some(77.5))] {
        let dir = tempfile::tempdir().unwrap();
        let film = PlaylistItem::Url(reference(MINE).unavailable_row());
        let list = Playlist::from_items(vec![film.clone()], Some(&film), false);
        let mut side = begin(dir.path());
        side.wait(film, 77.5);
        let asked = side.jellyfin_rows(&list, Some(&MINE.repeat(64)));
        // A stand-in with a reference, as the core's own stream has one.
        let mut stream = reference(MINE).unavailable_row();
        if start.is_some() {
            stream = format!("okpjellyfin://1/{end}");
        }
        let answered = side.answered(&asked, vec![stream], &list).unwrap();
        assert_eq!(answered.start, start, "{end}");
        let row = answered.rows[0].1.clone();
        if start.is_some() {
            side.cancel(); // it loads
            side.restoring(row.clone(), 77.5);
        }
        assert!(side.place_of(&row).is_some());
        let list = Playlist::from_items(vec![row.clone()], Some(&row), false);
        let mut place = 77.5;
        if start.is_some() {
            side.plays(&row, 99.0); // and breaks off then
            place = 99.0;
        }
        side.quit(&front(&list), SERVER_WAIT)
            .expect("a writer")
            .join()
            .unwrap();
        assert_eq!(show(dir.path()).unwrap().2, place);
    }
}

#[test]
fn the_player_that_closed_last_decides_which_queue_comes_back() {
    let dir = tempfile::tempdir().unwrap();
    let list = queue(dir.path(), MINE);
    leave(dir.path(), &list, 5.0);
    let file = list.items()[0].clone();
    let files = Playlist::from_items(vec![file.clone()], Some(&file), false);
    let shared = ResumeQueue::capture(&files, 3.0).unwrap();
    queue_resume::save(dir.path(), &shared).unwrap();
    let mut side = begin(dir.path());
    let deadline = Instant::now() + SERVER_WAIT;
    let taken = loop {
        if let Some(queue) = side.take() {
            break queue;
        }
        assert!(side.is_reading() && Instant::now() < deadline);
        thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(taken.position, 3.0);
    assert!(
        queue_resume::waiting(dir.path(), Slot::Jellyfin)
            .unwrap()
            .is_none()
    );

    // A quit in a file leaves one document as well, also when this start was private.
    leave(dir.path(), &list, 5.0);
    let mut side = ShellQueueResume::default();
    side.launch(Some(dir.path()), false, true, true);
    side.set_private(false);
    let front = FrontQueue {
        source: Some(&file),
        position: Some(4.0),
        ..front(&files)
    };
    side.quit(&front, SERVER_WAIT)
        .expect("a writer")
        .join()
        .unwrap();
    assert!(may_have_pending_queue(dir.path()));
    assert!(!dir.path().join(DOCUMENT).exists());
}

#[test]
fn an_address_that_died_with_its_policy_costs_neither_the_queue_nor_the_place() {
    // These streams have no ticket, like the ones that the core withdrew.
    let mut shell = Shell::shown();
    assert_eq!(shell.answer(MINE, "Jellyfin.mkv"), Some(77.5));
    let dead = shell.list.current().unwrap().clone();
    let list = shell.list.clone();
    shell.quit_playing(&dead, 88.0);
    let (_, back, position) = show(shell.dir.path()).unwrap();
    assert_eq!((position, back.len()), (88.0, 4));

    // A file is in front, and its queue holds such rows.
    let file = list.items()[0].clone();
    assert!(shell.list.set_current_index(0));
    shell.quit_playing(&file, 88.0);
    assert!(may_have_pending_queue(shell.dir.path()));

    // The same sign-in under its new policy asks for them, another one does not.
    let again = shell.side.wait_again(&list, false);
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].0, dead);
    shell.list = list;
    assert!(shell.list.replace_item(&dead, again[0].1.clone()));
    let new = "c".repeat(64);
    let none = shell.side.jellyfin_rows(&shell.list, Some(&new));
    assert!(none.is_empty());
    let earlier = [MINE.repeat(64)];
    let asked = shell
        .side
        .jellyfin_rows_since(&shell.list, Some(&new), &earlier);
    let request = asked.request();
    assert_eq!(request["sources"].as_array().unwrap().len(), 1);
    assert_eq!(request["sources"][0]["profile"], new);
}

#[test]
fn a_start_in_a_private_session_does_not_drop_a_queue_it_never_showed() {
    let dir = tempfile::tempdir().unwrap();
    leave(dir.path(), &queue(dir.path(), MINE), 5.0);
    let start = || {
        let mut side = ShellQueueResume::default();
        side.launch(Some(dir.path()), false, true, true);
        side.set_private(false);
        side
    };
    let empty = Playlist::default();
    assert!(start().quit(&front(&empty), SERVER_WAIT).is_none());
    assert!(dir.path().join(DOCUMENT).exists());

    let mut side = start();
    side.discard_unread();
    assert!(side.quit(&front(&empty), SERVER_WAIT).is_none());
    assert!(!dir.path().join(DOCUMENT).exists());
}

#[test]
fn a_song_over_the_waiting_title_leaves_it_on_disk_until_it_is_back() {
    let mut shell = Shell::shown();
    let film = shell.list.current().unwrap().clone();
    shell.side.set_aside();
    shell.side.cancel(); // the song opens
    assert!(shell.saved());
    shell.side.set_private(true);
    shell.quit(|front| front.private_session = true);
    assert!(show(shell.dir.path()).is_some(), "nothing was lost");

    // It is back, and something replaces it.
    let mut shell = Shell::shown();
    shell.side.set_aside();
    shell.side.cancel();
    shell.side.wait(film, 77.5);
    shell.side.cancel();
    assert!(!shell.saved());

    // History is cleared while it is parked.
    let mut shell = Shell::shown();
    shell.side.set_aside();
    shell.side.discard_kept();
    assert!(!shell.saved());
}

#[test]
fn the_only_copy_of_a_waiting_queue_is_never_gone() {
    let shell = Shell::shown();
    let path = shell.dir.path().join(DOCUMENT);
    let written = std::fs::metadata(&path).unwrap().modified().unwrap();
    // Reading it neither moves nor rewrites it, so a full disk or a crash costs nothing.
    let stored = queue_resume::waiting(shell.dir.path(), Slot::Jellyfin)
        .unwrap()
        .unwrap();
    assert!(path.exists());
    assert!(stored.read().unwrap().is_some());
    assert!(show(shell.dir.path()).is_some());
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        written
    );
}

#[test]
fn a_quit_while_a_refused_title_is_asked_for_again_keeps_it() {
    let mut shell = Shell::shown();
    let asked = shell
        .side
        .jellyfin_rows(&shell.list, Some(&MINE.repeat(64)));
    // The server does not offer it now. The core keeps such a row with its reference.
    let refused = reference(MINE).unavailable_row();
    let answered = shell.side.answered(&asked, vec![refused], &shell.list);
    let (old, row) = answered.unwrap().rows[0].clone();
    assert!(shell.list.replace_item(&old, row.clone()));
    // Retry: the engine opens it, and the window closes before the server has answered.
    shell.side.cancel();
    shell.side.restoring(row.clone(), 77.5);
    let front = FrontQueue {
        source: Some(&row),
        ..front(&shell.list)
    };
    let writer = shell.side.quit(&front, SERVER_WAIT);
    writer.expect("a writer").join().unwrap();
    assert_eq!(show(shell.dir.path()).unwrap().2, 77.5);
}

#[test]
fn a_library_film_is_kept_also_when_a_new_policy_withdrew_its_address() {
    let dir = tempfile::tempdir().unwrap();
    let account = serde_json::to_vec(&json!({"User":{"Id":Uuid::from_u128(1),"Name":"Viewer"},
        "ServerId":Uuid::from_u128(801),"AccessToken":"private-token"}))
    .unwrap();
    let (address, calls) = serve_with_headers(vec![
        (200, account, ""),
        (200, item_page(), ""),
        (200, playback_info("original"), ""),
        (206, vec![7], PROBE),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let policy = json!({"action":"visibility","show_adult":true,"private_libraries":[],
        "viewing":{"directory":dir.path()},"private_session":false});
    request(&mut client, policy.clone());
    request(&mut client, json!({"action":"resume"}));
    let stream = request(&mut client, json!({"action":"play","id":ID}))["stream"].clone();
    let stream = stream.as_str().unwrap().to_owned();
    let film = PlaylistItem::Url(stream.clone());
    let file = dir.path().join("a.mkv");
    std::fs::write(&file, b"media").unwrap();
    let file = PlaylistItem::Local(file);

    let mut side = begin(dir.path());
    side.opened_film(&stream);
    request(&mut client, policy);
    assert!(resume_pin(&stream).is_none(), "the policy withdrew it");
    let list = Playlist::from_items(vec![file.clone(), film.clone()], Some(&film), false);
    let playing = FrontQueue {
        source: Some(&film),
        position: Some(40.0),
        ..front(&list)
    };
    let writer = side.quit(&playing, SERVER_WAIT);
    writer.expect("a writer").join().unwrap();
    let (_, back, position) = show(dir.path()).unwrap();
    assert_eq!((back.len(), position), (2, 40.0));

    // Also when a file is in front of it.
    let list = Playlist::from_items(vec![file.clone(), film], Some(&file), false);
    let playing = FrontQueue {
        source: Some(&file),
        position: Some(4.0),
        ..front(&list)
    };
    let writer = side.quit(&playing, SERVER_WAIT);
    writer.expect("a writer").join().unwrap();
    assert!(may_have_pending_queue(dir.path()));
    calls.join().unwrap();
}

#[test]
fn a_choice_that_may_open_nothing_does_not_cost_a_queue_still_being_read() {
    let dir = tempfile::tempdir().unwrap();
    leave(dir.path(), &queue(dir.path(), MINE), 5.0);
    let mut side = begin(dir.path());
    side.leave_unread();
    assert!(!side.is_reading());
    let empty = Playlist::default();
    assert!(side.quit(&front(&empty), SERVER_WAIT).is_none());
    assert_eq!(show(dir.path()).unwrap().2, 5.0);

    // Something opens after all.
    let mut side = begin(dir.path());
    side.leave_unread();
    side.cancel();
    assert!(!dir.path().join(DOCUMENT).exists());
}

#[test]
fn a_title_that_could_open_but_has_not_is_known_while_it_is_parked() {
    let mut shell = Shell::shown();
    assert_eq!(shell.answer(MINE, "Jellyfin.mkv"), Some(77.5));
    let film = shell.list.current().unwrap().clone();
    shell.side.set_aside();
    shell.side.cancel(); // the song opens
    assert!(shell.side.is_parked(&film) && shell.saved());
    // It is back in front, and then something else opens.
    shell.side.restoring(film.clone(), 77.5);
    assert!(!shell.side.is_parked(&film));
    shell.side.cancel();
    assert!(!shell.saved());
}
