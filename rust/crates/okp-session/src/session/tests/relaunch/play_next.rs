//! #1827: films of the Jellyfin library that the viewer added with Play Next, and a quit.
use super::mixed::{closed_in_a_video, opened, video_document};
use super::*;
use crate::playlist::tests::{FILM, Library, SECOND};
use std::sync::Mutex;

mod chains;
mod kept;
mod private;
mod restart;
mod unshown;

struct Player {
    root: tempfile::TempDir,
    library: Arc<Mutex<Library>>,
}

impl Player {
    fn new() -> Self {
        Self {
            root: tempfile::tempdir().unwrap(),
            library: Arc::new(Mutex::new(Library::new())),
        }
    }

    /// A launch. `signed_in`: the library can give the rows new addresses.
    fn starts(&self, signed_in: bool) -> (Session, Arc<FakeState>) {
        let (session, engine) = self.starts_without_a_queue(signed_in);
        session.dispatch(&Command::RestoreQueue {});
        (session, engine)
    }

    fn starts_without_a_queue(&self, signed_in: bool) -> (Session, Arc<FakeState>) {
        let (session, engine) = session_at(self.root.path());
        if signed_in {
            self.signs_in(&session);
        }
        (session, engine)
    }

    fn signs_in(&self, session: &Session) {
        let library = Arc::clone(&self.library);
        session.set_jellyfin_authorizer(Some(Arc::new(move |refs| {
            library.lock().unwrap().client.authorize_resume_pins(refs)
        })));
    }

    fn opens_a_file(&self, session: &Session, engine: &FakeState) {
        let file = self.root.path().join("current.wav");
        fs::write(&file, b"media").unwrap();
        let sources = vec![MediaSource::local(&file)];
        let action = PlaylistAction::OpenSaved {
            sources,
            index: 0,
            youtube_titles: Vec::new(),
        };
        let result = session.dispatch(&Command::Playlist { action });
        assert!(
            matches!(result, DispatchResult::Accepted { .. }),
            "{result:?}"
        );
        report_loaded(session, engine);
    }

    fn adds(&self, session: &Session, film: &str) {
        let row = self.library.lock().unwrap().play_next(film);
        let action = PlaylistAction::Queue {
            sources: vec![MediaSource::from_item(&row)],
            mode: QueueMode::PlayNext,
        };
        let result = session.dispatch(&Command::Playlist { action });
        assert_eq!(result, DispatchResult::Applied {});
    }
}

fn quits(session: Session) {
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
}

fn titles(session: &Session) -> Vec<String> {
    let items = playlist(session).items;
    items.into_iter().map(|item| item.title).collect()
}

fn shared(root: &Path) -> PathBuf {
    root.join("queue-resume.json")
}

#[test]
fn the_whole_queue_comes_back_paused_with_the_films_that_were_added() {
    let player = Player::new();
    let (session, engine) = player.starts(true);
    player.opens_a_file(&session, &engine);
    player.adds(&session, SECOND);
    player.adds(&session, FILM);
    assert_eq!(titles(&session)[1..], ["Film", "Second"]);
    quits(session);
    let written = fs::read_to_string(shared(player.root.path())).unwrap();
    for secret in ["okpjellyfin", "Second", "test-token"] {
        assert!(!written.contains(secret), "{written}");
    }
    let (session, _) = player.starts(true);
    assert!(wait_for(
        || titles(&session).get(1..) == Some(&["Film".into(), "Second".into()])
    ));
    let state = playlist(&session);
    assert_eq!((state.current_index, state.waiting_at), (Some(0), None));
}

/// The film is closed, and others wait. They stay in sight, a quit keeps them, and the next launch
/// shows them again and opens nothing.
#[test]
fn films_that_are_left_wait_for_play_over_a_quit() {
    let player = Player::new();
    let (session, engine) = player.starts(true);
    player.opens_a_file(&session, &engine);
    player.adds(&session, SECOND);
    player.adds(&session, FILM);
    session.dispatch(&Command::Close {});
    let waits = |session: &Session| {
        let state = playlist(session);
        (state.current_index, state.waiting_at) == (Some(0), Some(0))
    };
    assert!(waits(&session));
    assert_eq!(titles(&session), ["Film", "Second"]);
    quits(session);
    let root = player.root.path();
    assert!(video_document(root).exists() && !shared(root).exists());

    // Without a sign-in they stay, say nothing, and are kept for the launch after that.
    let (session, engine) = player.starts(false);
    assert!(wait_for(|| waits(&session)));
    assert_eq!(playlist(&session).items.len(), 2);
    assert!(!titles(&session).concat().contains("Film"));
    assert!(!opened(&engine));
    quits(session);
    assert!(video_document(root).exists());

    let (session, engine) = player.starts(true);
    assert!(wait_for(|| titles(&session) == ["Film", "Second"]));
    assert!(
        waits(&session) && !opened(&engine),
        "nobody has pressed Play"
    );
    let first = playlist(&session).items[0].source.clone();
    let result = session.dispatch(&Command::TogglePause {});
    assert!(
        matches!(result, DispatchResult::Accepted { .. }),
        "{result:?}"
    );
    let sources = engine
        .forwarded()
        .into_iter()
        .filter_map(|command| match command {
            Command::Open { source, .. } => Some(source),
            _ => None,
        });
    assert_eq!(sources.collect::<Vec<_>>(), [first]);
    assert_eq!(titles(&session), ["Film", "Second"]);
}

#[test]
fn films_that_wait_can_be_taken_out_one_by_one() {
    let player = Player::new();
    let (session, engine) = player.starts(true);
    player.opens_a_file(&session, &engine);
    player.adds(&session, SECOND);
    player.adds(&session, FILM);
    session.dispatch(&Command::Close {});
    let remove = Command::Playlist {
        action: PlaylistAction::Remove { index: 0 },
    };
    assert_eq!(session.dispatch(&remove), DispatchResult::Applied {});
    assert_eq!(titles(&session), ["Second"]);
    assert_eq!(playlist(&session).waiting_at, Some(0));
    assert_eq!(session.dispatch(&remove), DispatchResult::Applied {});
    assert_eq!(titles(&session), [""; 0]);
    assert_eq!(playlist(&session).waiting_at, None);
    quits(session);
    let root = player.root.path();
    assert!(!video_document(root).exists() && !shared(root).exists());
}

/// What waits follows the next film that is opened, also the one that was in front.
#[test]
fn films_that_wait_follow_the_next_film_that_is_opened() {
    let player = Player::new();
    let (session, engine) = player.starts(true);
    player.opens_a_file(&session, &engine);
    player.adds(&session, SECOND);
    player.adds(&session, FILM);
    session.dispatch(&Command::Close {});
    player.opens_a_file(&session, &engine);
    assert_eq!(titles(&session)[1..], ["Film", "Second"]);
    assert_eq!(playlist(&session).waiting_at, None);
}

/// There is one document for what waits. A YouTube page and the films share it: the page is in front
/// with its place, and needs no sign-in to the library.
#[test]
fn a_page_and_films_that_wait_do_not_take_the_place_of_each_other() {
    let player = Player {
        root: closed_in_a_video(),
        library: Arc::new(Mutex::new(Library::new())),
    };
    let (session, _) = player.starts(true);
    assert!(wait_for(|| playlist(&session).items.len() == 5));
    player.adds(&session, FILM);
    let rows = playlist(&session);
    assert_eq!((rows.items.len(), rows.current_index), (6, Some(1)));
    assert_eq!((rows.waiting_at, &*rows.items[2].title), (Some(40), "Film"));
    quits(session);

    // The sign-in has ended.
    let (session, _) = player.starts(false);
    assert!(wait_for(|| playlist(&session).items.len() == 6));
    let rows = playlist(&session);
    assert_eq!((rows.current_index, rows.waiting_at), (Some(1), Some(40)));
    assert_ne!(rows.items[2].title, "Film");
    let place = lock(&session.shared.state).page_to_play(&Command::TogglePause {});
    assert_eq!(place, Some(40.0));
    quits(session);

    let (session, _) = player.starts(true);
    assert!(wait_for(|| titles(&session)
        .get(2)
        .is_some_and(|it| it == "Film")));
    assert_eq!(playlist(&session).waiting_at, Some(40));
}

#[test]
fn films_of_a_private_session_are_not_written_down() {
    let player = Player::new();
    let (session, engine) = player.starts(true);
    session.dispatch(&private(true));
    player.library.lock().unwrap().policy(true);
    player.opens_a_file(&session, &engine);
    player.adds(&session, FILM);
    session.dispatch(&Command::Close {});
    let waits = |session: &Session| (titles(session), playlist(session).waiting_at);
    assert_eq!(waits(&session), (vec!["Film".to_owned()], Some(0)));
    // One more while nothing is open: it does not begin to play by itself.
    player.adds(&session, SECOND);
    assert_eq!(titles(&session), ["Second", "Film"]);
    assert_eq!(session.snapshot().source, None);
    session.dispatch(&private(false));
    assert_eq!(
        waits(&session),
        (Vec::new(), None),
        "they end with the session"
    );
    player.library.lock().unwrap().policy(false);
    player.opens_a_file(&session, &engine);
    assert_eq!(playlist(&session).items.len(), 1);
    quits(session);
    let root = player.root.path();
    assert!(!video_document(root).exists());
    let written = fs::read_to_string(shared(root)).unwrap();
    assert!(!written.contains("jellyfin"), "{written}");
}

/// Nothing is open yet. A film that is added waits for Play, and the last one is the first to play.
#[test]
fn films_added_while_nothing_plays_wait_for_play() {
    let player = Player::new();
    let (session, engine) = player.starts(true);
    for (film, expected) in [
        (FILM, &["Film"][..]),
        (SECOND, &["Second", "Film"]),
        (FILM, &["Film", "Second"]),
    ] {
        player.adds(&session, film);
        assert_eq!(titles(&session), expected);
        assert_eq!(playlist(&session).waiting_at, Some(0));
    }
    assert!(!opened(&engine));
    quits(session);
    let (session, _) = player.starts(true);
    assert!(wait_for(|| titles(&session) == ["Film", "Second"]));
}

/// A quit in the private session itself.
#[test]
fn films_that_wait_in_a_private_session_are_not_kept_over_a_quit() {
    let player = Player::new();
    let (session, _) = player.starts(true);
    session.dispatch(&private(true));
    player.library.lock().unwrap().policy(true);
    player.adds(&session, FILM);
    assert_eq!(playlist(&session).waiting_at, Some(0));
    quits(session);
    let root = player.root.path();
    assert!(!video_document(root).exists() && !shared(root).exists());
}

/// The viewer signs out or changes what the library may show. The titles go at once.
#[test]
fn a_film_that_is_not_the_viewers_any_more_has_no_title_in_the_queue() {
    let player = Player::new();
    let (session, engine) = player.starts(true);
    player.opens_a_file(&session, &engine);
    player.adds(&session, FILM);
    assert_eq!(titles(&session)[1], "Film");
    let logout = serde_json::json!({"action":"logout"}).to_string();
    player
        .library
        .lock()
        .unwrap()
        .client
        .request(logout.as_bytes());
    assert!(
        !titles(&session).concat().contains("Film"),
        "{:?}",
        titles(&session)
    );
}

/// A queue that is too long to be kept over a quit would lose everything there.
#[test]
fn a_full_queue_says_so_and_takes_nothing_more() {
    let player = Player::new();
    let (session, engine) = player.starts(true);
    player.opens_a_file(&session, &engine);
    player.adds(&session, FILM);
    let rows = (2..queue_resume::MAX_ENTRIES).map(|n| MediaSource {
        kind: SourceKind::Url,
        location: format!("https://example.test/{n}.mkv"),
        path_bytes: None,
    });
    let fill = PlaylistAction::Queue {
        sources: rows.collect(),
        mode: QueueMode::Append,
    };
    let result = session.dispatch(&Command::Playlist { action: fill });
    assert_eq!(result, DispatchResult::Applied {});
    let row = player.library.lock().unwrap().play_next(SECOND);
    let action = PlaylistAction::Queue {
        sources: vec![MediaSource::from_item(&row)],
        mode: QueueMode::PlayNext,
    };
    let result = session.dispatch(&Command::Playlist { action });
    let DispatchResult::Rejected { message, .. } = result else {
        panic!("{result:?}")
    };
    assert_eq!(message, "Up Next is full. Remove something and try again.");
    assert_eq!(playlist(&session).items.len(), queue_resume::MAX_ENTRIES);
    // The one that is there already only moves.
    player.adds(&session, FILM);
    assert_eq!(playlist(&session).items.len(), queue_resume::MAX_ENTRIES);
}
