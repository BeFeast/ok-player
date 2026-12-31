//! #1827: films of Play Next beside a saved queue that this launch could not show, and in a private
//! session that began with nothing open.
use super::private::{act, begins, ends, switches, waits};
use super::*;
use crate::playlist::tests::LABELLED;
use crate::session::relaunch::Read;

/// The last launch stopped in "Film", which is hidden now. Its queue is on the disk, and not to be seen.
fn hidden(player: &Player) -> (Session, Arc<FakeState>) {
    let (session, engine) = player.starts(true);
    player.adds(&session, FILM);
    session.dispatch(&Command::TogglePause {});
    report_loaded(&session, &engine);
    quits(session);
    player.library.lock().unwrap().hides(FILM);
    let (session, engine) = player.starts(true);
    assert!(wait_for(|| lock(&session.shared.state).relaunch.holding()));
    assert!(wait_for(|| shared(player.root.path()).exists()));
    assert_eq!(titles(&session), [] as [&str; 0]);
    (session, engine)
}

/// The film is allowed again, and the shell says so to the session as after every new policy.
fn allows(player: &Player, session: &Session) {
    player.library.lock().unwrap().hides("");
    let library = Arc::clone(&player.library);
    session.set_jellyfin_authorizer(Some(Arc::new(move |refs| {
        library.lock().unwrap().client.authorize_resume_pins(refs)
    })));
}

/// The queue of the last launch comes back in the next one, with what was added beside it.
fn comes_back(player: &Player, added: &[&str], said: &str) {
    player.library.lock().unwrap().hides("");
    let (session, _) = player.starts(true);
    let all = [&["Film"], added].concat();
    let shown = wait_for(|| titles(&session) == all);
    assert!(shown, "{said}: {:?}", titles(&session));
    assert!(!waits(&session), "{said}: it is the one that played");
}

#[test]
fn a_saved_queue_that_may_be_shown_again_opens_over_no_film_that_waits() {
    let player = Player::new();
    let (session, engine) = hidden(&player);
    player.adds(&session, SECOND);
    allows(&player, &session);
    assert!(wait_for(|| !lock(&session.shared.state).relaunch.reading()));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(titles(&session), ["Second"]);
    assert!(waits(&session) && !opened(&engine));
    assert!(shared(player.root.path()).exists());

    // With nothing in its way it comes back, as before.
    let player = Player::new();
    let (session, _) = hidden(&player);
    allows(&player, &session);
    assert!(wait_for(|| titles(&session) == ["Film"]));
}

#[test]
fn a_film_that_waits_leaves_the_saved_queue_that_a_private_session_put_off() {
    for told in [false, true] {
        for taken_out in [false, true] {
            let said = format!("told: {told}, taken out: {taken_out}");
            let player = Player::new();
            let (session, _) = hidden(&player);
            switches(&player, &session, true, told);
            switches(&player, &session, false, told);
            player.adds(&session, SECOND);
            assert!(waits(&session), "{said}");
            if taken_out {
                act(&session, PlaylistAction::Remove { index: 0 });
                assert_eq!(titles(&session), [] as [&str; 0], "{said}");
                assert!(shared(player.root.path()).exists(), "{said}");
            }
            quits(session);
            assert!(shared(player.root.path()).exists(), "{said}");
            let added: &[&str] = if taken_out { &[] } else { &["Second"] };
            comes_back(&player, added, &said);
        }
    }
}

/// A new queue plays, so the hidden one is over, and a private session keeps the films of the new one.
#[test]
fn films_behind_one_that_plays_outlast_a_private_session_beside_a_hidden_queue() {
    for told in [false, true] {
        let player = Player::new();
        let (session, engine) = hidden(&player);
        player.adds(&session, SECOND);
        player.adds(&session, LABELLED);
        session.dispatch(&Command::TogglePause {});
        report_loaded(&session, &engine);
        assert_eq!(titles(&session), ["Labelled", "Second"]);
        switches(&player, &session, true, told);
        assert!(!titles(&session).contains(&"Second".into()), "{told}");
        switches(&player, &session, false, told);
        session.dispatch(&Command::Close {});
        assert!(wait_for(|| titles(&session) == ["Second"]), "{told}");
        assert!(waits(&session), "{told}");
    }
}

/// The session begins with nothing open. What was added there waits again when the film or file before it
/// is closed, and goes with the session. It costs no saved queue.
#[test]
fn films_of_a_private_session_wait_when_the_one_before_them_is_closed() {
    for file in [false, true] {
        let player = Player::new();
        let (session, engine) = hidden(&player);
        begins(&player, &session);
        player.adds(&session, SECOND);
        if file {
            player.opens_a_file(&session, &engine);
        } else {
            player.adds(&session, LABELLED);
            session.dispatch(&Command::TogglePause {});
            report_loaded(&session, &engine);
        }
        assert_eq!(titles(&session)[1..], ["Second"], "file: {file}");
        session.dispatch(&Command::Close {});
        assert_eq!(titles(&session), ["Second"], "file: {file}");
        assert!(waits(&session), "file: {file}");
        ends(&player, &session);
        assert_eq!(titles(&session), [] as [&str; 0], "file: {file}");
        let mode = RepeatMode::All;
        act(&session, PlaylistAction::SetRepeat { mode });
        assert!(shared(player.root.path()).exists(), "file: {file}");
        quits(session);
        comes_back(&player, &[], &format!("file: {file}"));
    }
}

/// Nobody has signed in since the start, so the film from before has no title and does not open.
#[test]
fn a_film_without_its_account_follows_nothing_in_a_private_session() {
    let player = Player::new();
    let (session, _) = player.starts(true);
    player.adds(&session, FILM);
    quits(session);
    let (session, engine) = player.starts(false);
    assert!(wait_for(|| waits(&session)));
    session.dispatch(&private(true));
    assert_eq!(playlist(&session).items.len(), 1, "it is there to look at");
    player.opens_a_file(&session, &engine);
    assert_eq!(playlist(&session).items.len(), 1);
    session.dispatch(&Command::Close {});
    session.dispatch(&private(false));
    assert_eq!(playlist(&session).items.len(), 1);
    assert!(waits(&session));
    quits(session);
    let (session, _) = player.starts(true);
    assert!(wait_for(|| titles(&session) == ["Film"]));
}

/// The queue that waits for Play is still being read, from a slow disk, when a film is added. It is not
/// shown over that film, and it is not lost either, whether the read has answered or not.
#[test]
fn a_film_that_is_added_during_the_read_leaves_the_queue_that_waits() {
    use okp_core::queue_resume::{Slot, waiting};
    for answered in [false, true] {
        for end in ["quit", "taken out", "played", "opened"] {
            let said = format!("answered: {answered}, {end}");
            let player = Player::new();
            let (session, _) = player.starts(true);
            player.adds(&session, FILM);
            quits(session);
            let root = player.root.path();
            assert!(video_document(root).exists(), "{said}");

            let (session, engine) = player.starts_without_a_queue(true);
            let read = lock(&session.shared.state).relaunch.start_reading_page();
            let stored = waiting(root, Slot::YouTube).unwrap().unwrap();
            let queue = stored.read().unwrap().unwrap();
            player.adds(&session, SECOND);
            if answered {
                assert!(read.send(Read::Queue(queue.clone())).is_ok());
                session.shared.signal.notify();
                assert!(wait_for(|| !lock(&session.shared.state).relaunch.reading()));
            }
            assert_eq!(titles(&session), ["Second"], "{said}");
            assert!(waits(&session) && !opened(&engine), "{said}");
            if end == "played" || end == "opened" {
                // That is a new queue, and what waits after it is kept as ever.
                if end == "opened" {
                    player.opens_a_file(&session, &engine);
                } else {
                    session.dispatch(&Command::TogglePause {});
                    report_loaded(&session, &engine);
                }
                assert!(wait_for(|| !video_document(root).exists()), "{said}");
                if end == "opened" {
                    let file = playlist(&session).items[0].source.clone();
                    trash(&session, file);
                } else {
                    session.dispatch(&Command::Close {});
                }
                let left = if end == "opened" {
                    "Second"
                } else {
                    "Labelled"
                };
                if end == "played" {
                    player.adds(&session, LABELLED);
                }
                assert_eq!(titles(&session), [left], "{said}");
                quits(session);
                let (session, _) = player.starts(true);
                assert!(wait_for(|| titles(&session) == [left]), "{said}");
                continue;
            }
            if end == "taken out" {
                act(&session, PlaylistAction::Remove { index: 0 });
                assert_eq!(titles(&session), [] as [&str; 0], "{said}");
                assert!(video_document(root).exists(), "{said}");
                if !answered {
                    // Nothing is in its way any more.
                    assert!(read.send(Read::Queue(queue)).is_ok());
                    session.shared.signal.notify();
                    assert!(wait_for(|| playlist(&session).items.len() == 1), "{said}");
                    assert!(waits(&session), "{said}");
                }
            }
            quits(session);
            let all: &[&str] = if end == "quit" {
                &["Second", "Film"]
            } else {
                &["Film"]
            };
            let (session, engine) = player.starts(true);
            let shown = wait_for(|| titles(&session) == all);
            assert!(shown, "{said}: {:?}", titles(&session));
            assert!(waits(&session) && !opened(&engine), "{said}");
        }
    }
}

/// A folder on a drive that can go away, and the queue of the last launch that stands in a file on it.
struct Drive {
    folder: PathBuf,
    file: PathBuf,
    silence: Option<okp_core::queue_resume::silent_disk::Silence>,
}

impl Drive {
    /// `for_play`: the queue waits for Play. Otherwise its file opens by itself, paused.
    fn new(player: &Player, for_play: bool) -> Self {
        use okp_core::queue_resume::{Slot, prepare_in};
        let folder = player.root.path().join("drive");
        fs::create_dir(&folder).unwrap();
        let file = folder.join("away.wav");
        let last = folder.join("last.wav");
        for path in [&file, &last] {
            fs::write(path, b"media").unwrap();
        }
        let items: Vec<_> = [&file, &last]
            .map(|it| PlaylistItem::Local(it.clone()))
            .into();
        let mut list = okp_core::playlist::Playlist::default();
        list.reset(items, &PlaylistItem::Local(file.clone()));
        let queue = ResumeQueue::capture_for_play(&list, 40.0).unwrap();
        let slot = if for_play {
            Slot::YouTube
        } else {
            Slot::Shared
        };
        let prepared = prepare_in(player.root.path(), slot, &queue).unwrap();
        prepared.commit().unwrap();
        Self {
            folder,
            file,
            silence: None,
        }
    }

    /// Its disk says nothing at all, or that it cannot be read.
    fn goes(&mut self, says_so: bool) {
        if says_so {
            fs::rename(&self.folder, self.folder.with_extension("away")).unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink(&self.folder, &self.folder).unwrap();
        } else {
            let silent = okp_core::queue_resume::silent_disk::Silence::of(&self.file);
            self.silence = Some(silent);
        }
    }

    fn comes(&mut self, said_so: bool) {
        if said_so {
            fs::remove_file(&self.folder).unwrap();
            fs::rename(self.folder.with_extension("away"), &self.folder).unwrap();
        } else {
            self.silence = None;
        }
    }
}

/// A launch without the drive. With an error the read is over before the viewer does anything.
fn starts_without_it(player: &Player, says_so: bool) -> (Session, Arc<FakeState>) {
    let (session, engine) = player.starts(true);
    if says_so {
        assert!(wait_for(|| !lock(&session.shared.state).relaunch.reading()));
    }
    (session, engine)
}

/// The drive is away for one launch or for two, and films are added in each. The queue and all of them
/// are there when it is back, the last one that was added first.
#[test]
#[cfg(unix)]
fn a_queue_on_a_drive_that_is_away_and_the_films_added_meanwhile_come_back() {
    for for_play in [false, true] {
        for says_so in [false, true] {
            for films in [&[SECOND][..], &[SECOND, FILM]] {
                for launches in [1, 2] {
                    let said = format!("{for_play} {says_so} {} {launches}", films.len());
                    let player = Player::new();
                    let mut drive = Drive::new(&player, for_play);
                    drive.goes(says_so);
                    let (session, engine) = starts_without_it(&player, says_so);
                    for film in films {
                        player.adds(&session, film);
                    }
                    assert_eq!(titles(&session).len(), films.len(), "{said}");
                    assert!(waits(&session) && !opened(&engine), "{said}");
                    quits(session);
                    let mut added = vec!["Second"];
                    if films.len() == 2 {
                        added.insert(0, "Film");
                    }
                    if launches == 2 {
                        let (session, _) = starts_without_it(&player, says_so);
                        // They are there again as soon as it is known that the queue is not.
                        if says_so {
                            assert!(wait_for(|| titles(&session) == added), "{said}");
                            assert!(waits(&session), "{said}");
                        }
                        player.adds(&session, LABELLED);
                        added.insert(0, "Labelled");
                        quits(session);
                    }
                    drive.comes(says_so);
                    let (session, engine) = player.starts(true);
                    let all = [&["away.wav"][..], &added, &["last.wav"]].concat();
                    let shown = wait_for(|| titles(&session) == all);
                    assert!(shown, "{said}: {:?}", titles(&session));
                    let state = playlist(&session);
                    assert_eq!(state.current_index, Some(0), "{said}");
                    assert_eq!(state.waiting_at, for_play.then_some(40), "{said}");
                    assert!(wait_for(|| opened(&engine) != for_play), "{said}");
                    // They are in the queue now, and only there.
                    quits(session);
                    let (session, _) = player.starts(true);
                    let shown = wait_for(|| titles(&session) == all);
                    assert!(shown, "{said}, again: {:?}", titles(&session));
                }
            }
        }
    }
}

/// What is taken out while the queue is away, or once it is back, does not come again.
#[test]
#[cfg(unix)]
fn a_film_of_the_last_launch_that_is_taken_out_is_gone() {
    let player = Player::new();
    let mut drive = Drive::new(&player, true);
    drive.goes(true);
    let (session, _) = starts_without_it(&player, true);
    player.adds(&session, LABELLED);
    player.adds(&session, SECOND);
    player.adds(&session, FILM);
    quits(session);
    let (session, _) = starts_without_it(&player, true);
    let all = ["Film", "Second", "Labelled"];
    assert!(wait_for(|| titles(&session) == all));
    act(&session, PlaylistAction::Remove { index: 0 });
    quits(session);
    drive.comes(true);
    let (session, _) = player.starts(true);
    let all = ["away.wav", "Second", "Labelled", "last.wav"];
    assert!(wait_for(|| titles(&session) == all));
    act(&session, PlaylistAction::Remove { index: 1 });
    quits(session);
    let (session, _) = player.starts(true);
    let all = ["away.wav", "Labelled", "last.wav"];
    assert!(wait_for(|| titles(&session) == all));
    for index in [2, 1] {
        act(&session, PlaylistAction::Remove { index });
    }
    quits(session);
    let (session, _) = player.starts(true);
    assert!(wait_for(|| titles(&session) == ["away.wav"]));

    // All of them, and the queue is still away.
    let player = Player::new();
    Drive::new(&player, true).goes(true);
    let (session, _) = starts_without_it(&player, true);
    player.adds(&session, SECOND);
    quits(session);
    let (session, _) = starts_without_it(&player, true);
    assert!(wait_for(|| titles(&session) == ["Second"]));
    act(&session, PlaylistAction::Remove { index: 0 });
    quits(session);
    let (session, _) = starts_without_it(&player, true);
    assert_eq!(titles(&session), [] as [&str; 0]);
}

/// The disk says nothing, so the film of the last launch is not in sight. What plays now replaces the
/// queue on that disk, and not the film. Only a cleared history takes it.
#[test]
#[cfg(unix)]
fn a_film_that_is_not_in_sight_outlasts_what_plays_and_not_a_cleared_history() {
    for cleared in [false, true] {
        let player = Player::new();
        let mut drive = Drive::new(&player, true);
        drive.goes(false);
        let (session, _) = starts_without_it(&player, false);
        player.adds(&session, SECOND);
        quits(session);
        let (session, engine) = starts_without_it(&player, false);
        player.adds(&session, FILM);
        if cleared {
            let action = HistoryAction::Clear {};
            session.dispatch(&Command::History { action });
        }
        session.dispatch(&Command::TogglePause {});
        report_loaded(&session, &engine);
        session.dispatch(&Command::Close {});
        quits(session);
        drive.comes(false);
        let (session, _) = player.starts(true);
        if cleared {
            assert!(wait_for(|| !lock(&session.shared.state).relaunch.reading()));
            assert_eq!(titles(&session), [] as [&str; 0]);
        } else {
            assert!(wait_for(|| titles(&session) == ["Second"]));
        }
    }
}

/// The viewer removes the file of the queue from the history, or moves it to the Trash, while a film
/// waits and nobody has seen that queue.
#[test]
#[cfg(unix)]
fn a_file_that_leaves_the_history_or_goes_to_the_trash_takes_the_unseen_queue_along() {
    for for_play in [false, true] {
        for says_so in [false, true] {
            for trashed in [false, true] {
                let said = format!("{for_play} {says_so}, trashed: {trashed}");
                let player = Player::new();
                let mut drive = Drive::new(&player, for_play);
                drive.goes(says_so);
                let (session, _) = starts_without_it(&player, says_so);
                player.adds(&session, SECOND);
                let source = MediaSource::local(&drive.file);
                if trashed {
                    trash(&session, source);
                } else {
                    let action = HistoryAction::Remove { source };
                    session.dispatch(&Command::History { action });
                }
                let root = player.root.path();
                assert!(
                    !shared(root).exists() && !video_document(root).exists(),
                    "{said}"
                );
                assert_eq!(titles(&session), ["Second"], "{said}");
                quits(session);
                drive.comes(says_so);
                let (session, engine) = player.starts(true);
                assert!(wait_for(|| titles(&session) == ["Second"]), "{said}");
                assert!(waits(&session) && !opened(&engine), "{said}");
            }
        }
    }
}

/// Another entry of the history is no business of that queue.
#[test]
#[cfg(unix)]
fn another_file_that_leaves_the_history_costs_the_unseen_queue_nothing() {
    let player = Player::new();
    let mut drive = Drive::new(&player, true);
    drive.goes(true);
    let (session, _) = starts_without_it(&player, true);
    player.adds(&session, SECOND);
    let source = MediaSource::local(&player.root.path().join("other.wav"));
    let action = HistoryAction::Remove { source };
    session.dispatch(&Command::History { action });
    quits(session);
    drive.comes(true);
    let (session, _) = player.starts(true);
    let all = ["away.wav", "Second", "last.wav"];
    assert!(wait_for(|| titles(&session) == all));
}

/// A video that was added stands in front, Play was pressed, and the page has not opened when the player
/// quits. That is no reason to write over a queue that nobody has seen.
#[test]
#[cfg(unix)]
fn a_page_that_did_not_open_leaves_the_unseen_queue() {
    for for_play in [false, true] {
        let player = Player::new();
        let mut drive = Drive::new(&player, for_play);
        drive.goes(true);
        let (session, _) = starts_without_it(&player, true);
        player.adds(&session, FILM);
        let page = MediaSource::url("https://www.youtube.com/watch?v=SameVideo01");
        let action = PlaylistAction::Queue {
            sources: vec![page.clone()],
            mode: QueueMode::Append,
        };
        act(&session, action);
        assert!(
            wait_for(|| playlist(&session).items.len() == 2),
            "{for_play}"
        );
        act(&session, PlaylistAction::Remove { index: 0 });
        assert!(waits(&session), "{for_play}");
        session.dispatch(&Command::TogglePause {});
        quits(session);
        drive.comes(true);
        let (session, _) = player.starts(true);
        assert!(
            wait_for(|| playlist(&session).items.len() == 3),
            "{for_play}"
        );
        let items = playlist(&session).items;
        assert_eq!(items[0].title, "away.wav", "{for_play}");
        assert_eq!(items[1].source, page, "{for_play}");
    }
}

/// The drive is away, and the viewer tidies up the history. That costs the queue on the drive nothing
/// that it does not hold, and neither the films beside it.
#[test]
#[cfg(unix)]
fn a_tidied_history_costs_the_unseen_queue_nothing() {
    for for_play in [false, true] {
        for says_so in [false, true] {
            for films in [false, true] {
                let said = format!("{for_play} {says_so} films: {films}");
                let player = Player::new();
                let mut drive = Drive::new(&player, for_play);
                drive.goes(says_so);
                let (session, _) = starts_without_it(&player, says_so);
                let other = player.root.path().join("other.wav");
                fs::write(&other, b"media").unwrap();
                let source = MediaSource::local(&other);
                if films {
                    player.adds(&session, SECOND);
                    let action = PlaylistAction::Queue {
                        sources: vec![source.clone()],
                        mode: QueueMode::Append,
                    };
                    act(&session, action);
                    let shown = wait_for(|| titles(&session) == ["Second", "other.wav"]);
                    assert!(shown, "{said}: {:?}", titles(&session));
                }
                let action = HistoryAction::Remove { source };
                session.dispatch(&Command::History { action });
                quits(session);
                drive.comes(says_so);
                let (session, _) = player.starts(true);
                let all: &[&str] = if films {
                    &["away.wav", "Second", "last.wav"]
                } else {
                    &["away.wav", "last.wav"]
                };
                let shown = wait_for(|| titles(&session) == all);
                assert!(shown, "{said}: {:?}", titles(&session));
            }
        }
    }
}

/// The queue with the added film waits for its account, and the player quits in a private session. The
/// film stands there once, and still as one of Play Next.
#[test]
fn an_added_film_does_not_stand_twice_after_a_private_quit() {
    let player = Player::new();
    let (session, _) = hidden(&player);
    player.adds(&session, SECOND);
    quits(session);
    player.library.lock().unwrap().hides("");
    let (session, _) = player.starts(false);
    assert!(wait_for(|| lock(&session.shared.state).relaunch.holding()));
    // The queue that is written now has the film, and nothing beside it is left to come back later.
    let beside = player.root.path().join("queue-resume-added.json");
    assert!(wait_for(
        || shared(player.root.path()).exists() && !beside.exists()
    ));
    session.dispatch(&private(true));
    quits(session);
    let (session, engine) = player.starts(true);
    let shown = wait_for(|| titles(&session) == ["Film", "Second"]);
    assert!(shown, "{:?}", titles(&session));
    report_loaded(&session, &engine);
    session.dispatch(&Command::Close {});
    assert_eq!(titles(&session), ["Second"]);
    assert!(waits(&session));
}

/// What plays takes the old queue along, and not whose the films are that are not in sight.
#[test]
#[cfg(unix)]
fn it_stays_known_whose_the_unseen_films_are() {
    let player = Player::new();
    let mut drive = Drive::new(&player, true);
    drive.goes(false);
    let (session, _) = starts_without_it(&player, false);
    player.adds(&session, SECOND);
    let row = playlist(&session).items[0].source.location.clone();
    let (profile, ..) = okp_core::jellyfin::resume_pin(&row).unwrap();
    quits(session);
    let file = player.root.path().join("queue-resume-viewers.json");
    let known = || fs::read_to_string(&file).is_ok_and(|text| text.contains(&profile));
    assert!(known());
    let (session, engine) = starts_without_it(&player, false);
    player.opens_a_file(&session, &engine);
    assert!(known(), "a file is open");
    session.dispatch(&Command::Close {});
    assert!(known(), "it is closed");
    quits(session);
    assert!(known(), "after the quit");
}

/// A launch without the drive, with "Second" and a file behind it in Up Next.
#[cfg(unix)]
fn with_a_film_and_a_file(
    player: &Player,
    says_so: bool,
) -> (Session, Arc<FakeState>, MediaSource) {
    let (session, engine) = starts_without_it(player, says_so);
    let other = player.root.path().join("other.wav");
    fs::write(&other, b"media").unwrap();
    let source = MediaSource::local(&other);
    player.adds(&session, SECOND);
    queues(&session, &source);
    let shown = wait_for(|| titles(&session) == ["Second", "other.wav"]);
    assert!(shown, "{:?}", titles(&session));
    (session, engine, source)
}

#[cfg(unix)]
fn queues(session: &Session, source: &MediaSource) {
    let action = PlaylistAction::Queue {
        sources: vec![source.clone()],
        mode: QueueMode::Append,
    };
    act(session, action);
}

#[cfg(unix)]
fn leaves_the_history(session: &Session, source: &MediaSource) {
    let source = source.clone();
    let action = HistoryAction::Remove { source };
    session.dispatch(&Command::History { action });
}

/// A private session has put Up Next aside, and what is removed meanwhile is removed from that too.
#[test]
#[cfg(unix)]
fn a_file_that_leaves_the_history_in_a_private_session_does_not_come_back() {
    for says_so in [false, true] {
        for ended in [false, true] {
            let said = format!("{says_so} ended: {ended}");
            let player = Player::new();
            let mut drive = Drive::new(&player, true);
            drive.goes(says_so);
            let (session, _, source) = with_a_film_and_a_file(&player, says_so);
            session.dispatch(&private(true));
            leaves_the_history(&session, &source);
            if ended {
                session.dispatch(&private(false));
            }
            quits(session);
            drive.comes(says_so);
            let (session, _) = player.starts(true);
            let shown = wait_for(|| titles(&session) == ["away.wav", "Second", "last.wav"]);
            assert!(shown, "{said}: {:?}", titles(&session));
        }
    }
}

/// It was removed from the history, and is wanted in Up Next after that.
#[test]
#[cfg(unix)]
fn a_file_that_is_added_after_it_left_the_history_is_kept() {
    for says_so in [false, true] {
        let player = Player::new();
        let mut drive = Drive::new(&player, true);
        drive.goes(says_so);
        let (session, _, source) = with_a_film_and_a_file(&player, says_so);
        leaves_the_history(&session, &source);
        act(&session, PlaylistAction::Remove { index: 1 });
        assert!(wait_for(|| titles(&session) == ["Second"]));
        queues(&session, &source);
        assert!(wait_for(|| titles(&session) == ["Second", "other.wav"]));
        quits(session);
        drive.comes(says_so);
        let (session, _) = player.starts(true);
        let all = ["away.wav", "Second", "other.wav", "last.wav"];
        let shown = wait_for(|| titles(&session) == all);
        assert!(shown, "{says_so}: {:?}", titles(&session));
    }
}

/// The film before it plays. Only the row of that file is not kept, and not the whole queue.
#[test]
#[cfg(unix)]
fn a_file_that_left_the_history_does_not_take_the_playing_queue_along() {
    for says_so in [false, true] {
        let player = Player::new();
        let mut drive = Drive::new(&player, true);
        drive.goes(says_so);
        let (session, engine, source) = with_a_film_and_a_file(&player, says_so);
        leaves_the_history(&session, &source);
        let result = session.dispatch(&Command::TogglePause {});
        assert!(
            matches!(result, DispatchResult::Accepted { .. }),
            "{result:?}"
        );
        report_loaded(&session, &engine);
        assert_eq!(titles(&session), ["Second", "other.wav"], "{says_so}");
        quits(session);
        let (session, _) = player.starts(true);
        let shown = wait_for(|| titles(&session) == ["Second"]);
        assert!(shown, "{says_so}: {:?}", titles(&session));
    }
}
