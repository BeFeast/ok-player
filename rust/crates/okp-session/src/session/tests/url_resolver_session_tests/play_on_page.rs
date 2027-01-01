//! A YouTube video that played when the viewer agreed to an update (#1957). It comes back as a page that
//! waits for Play, and goes on as by that Play. The resolver is a made-up one, YouTube is never asked.
use super::*;

const VIDEO: &str = "https://www.youtube.com/watch?v=SameVideo01";
const DURATION: f64 = 1880.0;

fn session_at(root: &Path) -> (Session, Arc<FakeState>) {
    let engine = Arc::new(FakeState::default());
    let session = Session::start(
        Box::new(FakeEngine(Arc::clone(&engine))),
        SessionHistory::open(&root.join("data")),
        Some(SettingsStore::open_at(root.join("settings.json"))),
    );
    session.set_quit_answer_timeout(WAIT_LIMIT);
    session.set_quit_save_timeout(WAIT_LIMIT);
    let fake = write_fake_yt_dlp(
        root,
        r#": > "$0.started"
while [ -e "$0.holds" ]; do sleep 0.01; done
printf '{"title":"Fixture","duration":1880,"url":"http://127.0.0.1:9/source.mp4"}'"#,
    );
    configure_fake(&session, fake);
    (session, engine)
}

/// The video played to `place`, and the player was closed as for an update.
fn left_at(place: f64, before_the_quit: &[Command]) -> TestDir {
    let dir = TestDir::new();
    let (session, engine) = session_at(dir.path());
    assert!(matches!(
        session.dispatch(&open_url_cmd(VIDEO)),
        DispatchResult::Accepted { .. }
    ));
    play_resolved(&session, &engine, 1);
    engine.publish(
        |state| {
            state.playback.duration = Some(DURATION);
            state.playback.time_pos = Some(place);
        },
        vec![],
    );
    assert!(wait_for(|| session.snapshot().time_pos == Some(place)));
    for command in before_the_quit {
        session.dispatch(command);
    }
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    drop(session);
    let _ = fs::remove_file(dir.path().join(FAKE_INVOCATIONS));
    dir
}

fn press(seconds_ago: u64) -> Command {
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
    Command::PlayOn {
        pressed: (now - seconds_ago).to_string(),
    }
}

fn restored(dir: &TestDir, press: Option<Command>) -> (Session, Arc<FakeState>) {
    let (session, engine) = session_at(dir.path());
    if let Some(press) = press {
        session.dispatch(&press);
    }
    session.dispatch(&Command::RestoreQueue {});
    (session, engine)
}

/// How often the made-up resolver was asked since the quit.
fn asked(dir: &TestDir) -> usize {
    fs::read_to_string(dir.path().join(FAKE_INVOCATIONS)).map_or(0, |calls| calls.lines().count())
}

fn waiting_at(session: &Session) -> Option<u64> {
    match session.query(&Query::Playlist {}) {
        QueryResult::Playlist { playlist } => playlist.waiting_at,
        other => panic!("{other:?}"),
    }
}

/// Waits as a player does, which asks its session again and again: the restored queue moves on by that.
fn comes(session: &Session, mut condition: impl FnMut() -> bool) -> bool {
    wait_for(|| {
        let _ = session.snapshot();
        condition()
    })
}

/// The same for a moment in which nothing may happen.
fn goes_by(session: &Session, millis: u64) {
    let end = Instant::now() + Duration::from_millis(millis);
    while Instant::now() < end {
        let _ = session.snapshot();
        thread::sleep(Duration::from_millis(5));
    }
}

/// Nothing opens by itself, and the video waits for the viewer.
fn stays(dir: &TestDir, session: &Session, engine: &FakeState, place: u64, said: &str) {
    assert!(
        comes(session, || waiting_at(session) == Some(place)),
        "{said}"
    );
    goes_by(session, 200);
    assert_eq!(waiting_at(session), Some(place), "{said}");
    assert_eq!(asked(dir), 0, "{said}");
    assert!(lock(&engine.resolved_opens).is_empty(), "{said}");
}

#[test]
fn a_video_that_played_before_an_update_goes_on_once_from_its_place() {
    let dir = left_at(575.0, &[]);
    let (session, engine) = restored(&dir, Some(press(5)));
    assert!(comes(&session, || !lock(&engine.resolved_opens).is_empty()));
    play_resolved(&session, &engine, 1);
    assert_eq!(lock(&engine.resolved_opens)[0].1, Some(575.0));
    assert_eq!(asked(&dir), 1);
    assert!(lock(&session.shared.state).relaunch.play_on.is_none());
    assert_eq!(waiting_at(&session), None);
}

/// The minute is for the decision. Once it is made, the press is used up, and an address that takes
/// long can not be too late.
#[test]
fn the_press_is_used_up_before_the_address_comes() {
    let dir = left_at(575.0, &[]);
    let holds = dir.path().join("fake-yt-dlp.holds");
    fs::write(&holds, "").unwrap();
    let (session, engine) = restored(&dir, Some(press(5)));
    assert!(comes(&session, || asked(&dir) == 1));
    assert_eq!(session.snapshot().status, Status::Opening);
    assert!(lock(&session.shared.state).relaunch.play_on.is_none());
    assert!(lock(&engine.resolved_opens).is_empty());
    fs::remove_file(&holds).unwrap();
    assert!(comes(&session, || !lock(&engine.resolved_opens).is_empty()));
    play_resolved(&session, &engine, 1);
    assert_eq!(lock(&engine.resolved_opens)[0].1, Some(575.0));
}

#[test]
fn a_video_waits_for_play_without_the_press_too_late_and_near_its_end() {
    for (said, place, press) in [
        ("an ordinary start", 575.0, None),
        ("too late", 575.0, Some(press(61))),
        ("near its end", 1870.0, Some(press(5))),
    ] {
        let dir = left_at(place, &[]);
        let (session, engine) = restored(&dir, press);
        stays(&dir, &session, &engine, place as u64, said);
    }
}

/// The public queue from before the private session may come back, and nothing plays.
#[test]
fn nothing_plays_by_itself_after_a_private_session() {
    let private = Command::History {
        action: HistoryAction::SetPrivate { enabled: true },
    };
    let dir = left_at(575.0, &[private]);
    let (session, engine) = restored(&dir, Some(press(5)));
    goes_by(&session, 600);
    assert_eq!(asked(&dir), 0);
    assert!(lock(&engine.resolved_opens).is_empty());
}

/// Without the length nobody can tell whether the video is at its end.
#[test]
fn a_video_that_history_does_not_know_waits_for_play() {
    let dir = left_at(575.0, &[]);
    fs::remove_file(
        dir.path()
            .join("data")
            .join(crate::history::HISTORY_FILE_NAME),
    )
    .unwrap();
    let (session, engine) = restored(&dir, Some(press(5)));
    stays(&dir, &session, &engine, 575, "unknown length");
}

#[test]
fn what_the_viewer_does_first_or_meanwhile_ends_it() {
    let dir = left_at(575.0, &[]);
    let (session, engine) = session_at(dir.path());
    session.dispatch(&press(5));
    session.dispatch(&Command::SetVolume { volume: 30.0 });
    session.dispatch(&Command::RestoreQueue {});
    stays(&dir, &session, &engine, 575, "the volume first");

    // While the address is looked up.
    for (said, command) in [
        ("pause", Command::SetPaused { paused: true }),
        ("the media key for pause", Command::TogglePause {}),
        ("Space for pause", play_pause()),
        ("close", Command::Close {}),
        ("another film", open("/media/other.mkv")),
    ] {
        let dir = left_at(575.0, &[]);
        let holds = dir.path().join("fake-yt-dlp.holds");
        fs::write(&holds, "").unwrap();
        let (session, engine) = restored(&dir, Some(press(5)));
        assert!(comes(&session, || asked(&dir) == 1), "{said}");
        let answer = session.dispatch(&command);
        assert!(
            matches!(answer, DispatchResult::Accepted { .. }),
            "{said}: {answer:?}"
        );
        fs::remove_file(&holds).unwrap();
        goes_by(&session, 400);
        assert!(lock(&engine.resolved_opens).is_empty(), "{said}");
        if said.ends_with("pause") {
            // It waits again, and the viewer's own Play opens it at the same place.
            assert_eq!(waiting_at(&session), Some(575), "{said}");
            session.dispatch(&Command::TogglePause {});
            assert!(
                comes(&session, || !lock(&engine.resolved_opens).is_empty()),
                "{said}"
            );
            assert_eq!(lock(&engine.resolved_opens)[0].1, Some(575.0), "{said}");
        }
    }
}

/// Space, the menu and the button of the player run this, and only while the registry has it on.
fn play_pause() -> Command {
    invoke("play-pause")
}

fn play_pause_is_on(session: &Session) -> bool {
    registry_row(session, "play-pause").enabled
}

/// What the viewer opened is not theirs to pause before it plays, and the registry says so as before.
#[test]
fn play_pause_is_on_during_the_lookup_only_for_a_video_that_went_on_by_itself() {
    for by_itself in [true, false] {
        let dir = left_at(575.0, &[]);
        fs::write(dir.path().join("fake-yt-dlp.holds"), "").unwrap();
        let (session, _engine) = restored(&dir, by_itself.then(|| press(5)));
        if !by_itself {
            assert!(comes(&session, || waiting_at(&session) == Some(575)));
            session.dispatch(&play_pause());
        }
        assert!(comes(&session, || asked(&dir) == 1));
        assert_eq!(session.snapshot().status, Status::Opening);
        assert_eq!(play_pause_is_on(&session), by_itself);
        fs::remove_file(dir.path().join("fake-yt-dlp.holds")).unwrap();
    }
}

/// The lookup starts again without the old place. The video still went on by itself.
#[test]
fn pause_takes_the_video_back_also_after_its_history_was_cleared() {
    for forget in [
        HistoryAction::Clear {},
        HistoryAction::Remove {
            source: MediaSource::from_item(&PlaylistItem::Url(VIDEO.to_owned())),
        },
    ] {
        let dir = left_at(575.0, &[]);
        let holds = dir.path().join("fake-yt-dlp.holds");
        fs::write(&holds, "").unwrap();
        let (session, engine) = restored(&dir, Some(press(5)));
        assert!(comes(&session, || asked(&dir) == 1));
        session.dispatch(&Command::History { action: forget });
        assert!(
            comes(&session, || asked(&dir) == 2),
            "the lookup starts again"
        );
        assert!(play_pause_is_on(&session));
        session.dispatch(&play_pause());
        fs::remove_file(&holds).unwrap();
        goes_by(&session, 400);
        assert!(lock(&engine.resolved_opens).is_empty());
        assert_eq!(waiting_at(&session), Some(0));
    }
}
