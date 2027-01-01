//! The history rules driven through a session over a scripted engine: what the
//! session forwards on open, what lands in the history file and when, and what
//! the history queries and events report.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use okp_core::history::{FileEntry, History};
use okp_core::player::{PlayerEvent, PropertyChange};
use okp_mpv::{EndFileReason, EntryEvent, MpvEvent};
use okp_test_fixtures::unique_temp_dir;

use super::*;
use crate::engine::{ChangeListener, Observation};
use crate::machine::SessionMachine;
use crate::protocol::{DispatchResult, Route, SeekMode, SeekPrecision, SourceKind};
use crate::session::Session;

/// An engine the test scripts: it records what it is told and reports what the
/// test publishes.
#[derive(Default)]
struct Script {
    forwarded: Mutex<Vec<Command>>,
    observation: Mutex<Observation>,
    events: Mutex<Vec<EntryEvent>>,
    listener: Mutex<Option<ChangeListener>>,
}

struct ScriptedEngine(Arc<Script>);

impl Engine for ScriptedEngine {
    fn forward(&self, command: &Command, _request_id: u64) -> Result<Option<i64>, String> {
        lock(&self.0.forwarded).push(command.clone());
        Ok(None)
    }

    fn observe(&self) -> Observation {
        lock(&self.0.observation).clone()
    }

    fn take_events(&self) -> Vec<EntryEvent> {
        std::mem::take(&mut *lock(&self.0.events))
    }

    fn set_listener(&self, listener: Option<ChangeListener>) {
        *lock(&self.0.listener) = listener;
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A session over the scripted engine, with its history in `data_dir`.
struct Harness {
    session: Session,
    script: Arc<Script>,
    data_dir: PathBuf,
    writer: writer::Probe,
}

impl Harness {
    fn new(data_dir: &Path) -> Self {
        Self::with_store(HistoryStore::open(data_dir), data_dir)
    }

    fn with_store(store: HistoryStore, data_dir: &Path) -> Self {
        Self::with_history(SessionHistory::with_store(store), data_dir)
    }

    fn with_history(history: SessionHistory, data_dir: &Path) -> Self {
        let script = Arc::new(Script::default());
        let writer = history.probe().expect("the history is kept in a file");
        let session = Session::start(Box::new(ScriptedEngine(Arc::clone(&script))), history, None);
        Self {
            session,
            script,
            data_dir: data_dir.to_owned(),
            writer,
        }
    }

    /// The entry for `key` in the history file, once every save handed to the
    /// writer has been written.
    fn saved(&self, key: &str) -> Option<FileEntry> {
        self.writer.settle();
        saved(&self.data_dir, key)
    }

    /// The history file's bytes, once every save has been written.
    fn file(&self) -> Vec<u8> {
        self.writer.settle();
        fs::read(history_path(&self.data_dir)).expect("the history file")
    }

    fn dispatch(&self, command: Command) -> DispatchResult {
        self.session.dispatch(&command)
    }

    fn open(&self, location: &str) {
        let reply = self.dispatch(open(location, None));
        assert!(
            matches!(reply, DispatchResult::Accepted { .. }),
            "{reply:?}"
        );
    }

    /// Change what the engine reports and queue its events, then let the
    /// session fold them in (a query refreshes on the calling thread).
    fn publish(&self, change: impl FnOnce(&mut Observation), events: Vec<MpvEvent>) {
        change(&mut lock(&self.script.observation));
        lock(&self.script.events).extend(events.into_iter().map(|event| EntryEvent {
            event,
            playlist_entry_id: None,
        }));
        let _ = self.session.snapshot();
    }

    fn load(&self, duration: f64, tracks: Vec<okp_mpv::Track>) {
        self.publish(
            |observation| {
                observation.playback.duration = Some(duration);
                observation.playback.time_pos = Some(0.0);
                observation.tracks = tracks;
            },
            vec![MpvEvent::FileLoaded {
                video_dimensions: None,
            }],
        );
    }

    fn play_to(&self, position: f64) {
        self.publish(
            |observation| observation.playback.time_pos = Some(position),
            vec![],
        );
    }

    fn forwarded(&self) -> Vec<Command> {
        lock(&self.script.forwarded).clone()
    }

    /// The open the engine was handed last.
    fn last_open(&self) -> Command {
        self.forwarded()
            .into_iter()
            .rev()
            .find(|command| matches!(command, Command::Open { .. }))
            .expect("an open was forwarded")
    }

    fn history_events(&self) -> Vec<HistoryEvent> {
        self.session
            .drain_events()
            .into_iter()
            .filter_map(|event| match event {
                Event::History { event } => Some(event),
                _ => None,
            })
            .collect()
    }

    fn act(&self, action: HistoryAction) -> HistoryActionResult {
        match self.dispatch(Command::History { action }) {
            DispatchResult::History { result } => result,
            other => panic!("a history action answered {other:?}"),
        }
    }

    fn page(&self, search: &str, utc_offset_seconds: i32) -> (bool, Vec<HistorySection>) {
        match self.session.query(&crate::protocol::Query::History {
            query: HistoryQuery::Page {
                search: search.to_owned(),
                utc_offset_seconds,
            },
        }) {
            crate::protocol::QueryResult::History {
                result:
                    HistoryQueryResult::Page {
                        private_session,
                        sections,
                        ..
                    },
            } => (private_session, sections),
            other => panic!("the page query answered {other:?}"),
        }
    }

    /// What the History page says about reading the file: whether it failed,
    /// and where the unreadable file was moved.
    fn read_status(&self) -> (bool, Option<String>) {
        match self.session.query(&crate::protocol::Query::History {
            query: HistoryQuery::Page {
                search: String::new(),
                utc_offset_seconds: 0,
            },
        }) {
            crate::protocol::QueryResult::History {
                result:
                    HistoryQueryResult::Page {
                        read_failed,
                        unreadable_copy,
                        ..
                    },
            } => (read_failed, unreadable_copy),
            other => panic!("the page query answered {other:?}"),
        }
    }
}

fn open(location: &str, resume_from: Option<f64>) -> Command {
    Command::Open {
        source: MediaSource {
            kind: if location.contains("://") {
                SourceKind::Url
            } else {
                SourceKind::Local
            },
            location: location.to_owned(),
            path_bytes: None,
        },
        resume_from,
        audio_track: None,
        subtitle_track: None,
    }
}

fn resume_of(command: &Command) -> Option<f64> {
    match command {
        Command::Open { resume_from, .. } => *resume_from,
        other => panic!("{other:?} is not an open"),
    }
}

fn track(kind: okp_mpv::TrackKind, id: i64) -> okp_mpv::Track {
    okp_mpv::Track {
        id,
        kind,
        selected: id == 1 && kind == okp_mpv::TrackKind::Audio,
        external: false,
        external_filename: None,
        default: id == 1,
        forced: false,
        hearing_impaired: false,
        visual_impaired: false,
        title: None,
        lang: None,
        codec: None,
        audio_channels: None,
    }
}

fn two_of_each() -> Vec<okp_mpv::Track> {
    vec![
        track(okp_mpv::TrackKind::Audio, 1),
        track(okp_mpv::TrackKind::Audio, 2),
        track(okp_mpv::TrackKind::Subtitle, 1),
        track(okp_mpv::TrackKind::Subtitle, 2),
    ]
}

fn history_path(dir: &Path) -> PathBuf {
    dir.join(HISTORY_FILE_NAME)
}

#[test]
fn youtube_titles_recover_matching_visible_history_only_without_writing_at_startup() {
    let root = unique_temp_dir("okp-history-youtube-titles");
    let path = history_path(root.path());
    let mut previous = History::default();
    let target = "https://youtu.be/fixture0001?si=example";
    let missing = "https://www.youtube.com/watch?v=fixture0002&list=example";
    for (url, title, hidden, updated) in [
        (target, "Untitled media", false, 8),
        (missing, "Untitled media", false, 7),
        (
            "https://www.youtube.com/watch?v=fixture0001",
            "Episode",
            false,
            4,
        ),
        (
            "https://www.youtube.com/shorts/fixture0001",
            "Older",
            false,
            3,
        ),
        ("https://youtu.be/fixture0002", "Hidden", true, 6),
        (
            "https://www.youtube.com/watch?v=fixture0002&v=fixture0001",
            "Ambiguous",
            false,
            5,
        ),
    ] {
        let mut item = FileEntry {
            position: 22.0,
            duration: 160.0,
            updated_at_unix: updated,
            title: Some(title.to_owned()),
            ..Default::default()
        };
        item.view.hidden_from_history = hidden;
        previous.files.insert(url.to_owned(), item);
    }
    let bytes = serde_json::to_vec(&previous).unwrap();
    fs::write(&path, &bytes).unwrap();
    {
        let history = SessionHistory::open(root.path());
        let rows = history.store.search("");
        assert_eq!(rows[0].path, target);
        assert_eq!(rows[0].title, "Episode");
        assert_eq!(rows[0].updated_at_unix, 8);
        assert_eq!(rows[0].position, 22.0);
        assert_eq!(rows[1].path, missing);
        assert_eq!(rows[1].title, "YouTube · fixture0002");
        assert!(!history.store.is_dirty());
    }
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
fn youtube_titles_use_only_matching_saved_labels_outside_private_mode() {
    use okp_core::playlist_library::{PlaylistEntry, PlaylistLibrary, PlaylistSource};
    let root = unique_temp_dir("okp-history-youtube-queue");
    let dir = root.path();
    let keys = [
        "https://youtu.be/fixture0001",
        "https://youtu.be/fixture0002",
        "https://youtu.be/fixture0003",
        "https://youtu.be/fixture0004",
    ];
    seed(dir, &keys.map(|key| (key, 30.0, 200.0)));
    let before = fs::read(history_path(dir)).unwrap();
    let config = dir.join("config");
    let library = PlaylistLibrary::new(&config).unwrap();
    let entries = keys
        .into_iter()
        .zip(["Evening", "Video 2", "YouTube video 3", "Untitled media"])
        .map(|(url, label)| PlaylistEntry {
            label: label.to_owned(),
            source: PlaylistSource::YouTube {
                url: url.to_owned(),
            },
        })
        .collect::<Vec<_>>();
    library.save_snapshot("Saved", &entries).unwrap();

    let mut history = SessionHistory::open(dir);
    let mut queue = Coalescer::new();
    let (sender, receiver) = mpsc::channel();
    history.set_waker(Arc::new(move || {
        let _ = sender.send(());
    }));
    history.act(&HistoryAction::SetPrivate { enabled: true }, &mut queue);
    history.load_snapshot_titles(&config);
    assert!(history.snapshot_titles.is_none());
    history.act(&HistoryAction::SetPrivate { enabled: false }, &mut queue);
    history.load_snapshot_titles(&config);
    receiver.recv_timeout(crate::WAIT_LIMIT).unwrap();
    history.collect(&mut queue);
    assert_eq!(history.saved_youtube_title(keys[0]), Some("Evening"));
    for key in &keys[1..] {
        assert_eq!(history.saved_youtube_title(key), None);
    }
    assert_eq!(history.store.document().files[keys[0]].position, 30.0);
    assert!(!history.store.is_dirty());
    assert_eq!(fs::read(history_path(dir)).unwrap(), before);
}

fn saved(dir: &Path, key: &str) -> Option<FileEntry> {
    let text = fs::read_to_string(history_path(dir)).ok()?;
    History::load(&text)?.files.remove(key)
}

/// Write a history file holding `entries` of (key, position, duration).
fn seed(dir: &Path, entries: &[(&str, f64, f64)]) {
    let mut history = History::default();
    for (key, position, duration) in entries {
        history.files.insert(
            (*key).to_owned(),
            FileEntry {
                position: *position,
                duration: *duration,
                updated_at_unix: 1_700_000_000,
                ..FileEntry::default()
            },
        );
    }
    fs::create_dir_all(dir).expect("data directory");
    fs::write(
        history_path(dir),
        serde_json::to_vec_pretty(&history).expect("history serialises"),
    )
    .expect("seed history");
}

#[test]
fn library_marks_return_only_requested_local_rows_and_never_probe_for_files() {
    let root = unique_temp_dir("okp-library-marks");
    let path = root.path().join("not-mounted.mkv");
    let unrequested = root.path().join("not-requested.mkv");
    let key = path.to_str().unwrap();
    let url = "https://example.com/video";
    seed(
        root.path(),
        &[
            (key, 1800.0, 3600.0),
            (unrequested.to_str().unwrap(), 240.0, 960.0),
            (url, 480.0, 960.0),
            ("other", 360.0, 720.0),
        ],
    );
    let harness = Harness::new(root.path());
    let marks = || {
        let reply = harness.session.query(&crate::protocol::Query::History {
            query: HistoryQuery::LibraryMarks {
                paths: vec![
                    key.to_owned(),
                    key.to_owned(),
                    url.to_owned(),
                    "other".to_owned(),
                ],
            },
        });
        let crate::protocol::QueryResult::History {
            result:
                HistoryQueryResult::LibraryMarks {
                    private_session,
                    marks,
                },
        } = reply
        else {
            panic!("expected library marks")
        };
        (private_session, marks)
    };
    let (private, rows) = marks();
    assert!(!private);
    assert!(!path.exists());
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].path, key);
    assert_eq!(rows[0].progress, 0.5);
    assert_eq!(rows[0].resume_from, Some(1800.0));
    harness.act(HistoryAction::SetPrivate { enabled: true });
    assert_eq!(marks(), (true, vec![]));
    harness.act(HistoryAction::SetPrivate { enabled: false });
    harness.act(HistoryAction::SetHistoryHidden {
        source: MediaSource::local(&path),
        hidden: true,
    });
    assert_eq!(marks(), (false, vec![]));
}

#[test]
fn reopening_resumes_by_the_core_rules_at_their_boundaries() {
    let root = unique_temp_dir("okp-session-history-resume-rules");
    // 1000 s: the first 5% ends at 50 s and the last 30 s start at 970 s. A
    // 100 s file ends with its last 5% (95 s) instead. In 10 hours the opening
    // part is at most a minute of sound and six minutes of video.
    let cases = [
        ("/media/below-five-percent.mkv", 49.0, 1000.0, None),
        ("/media/at-five-percent.mkv", 50.0, 1000.0, None),
        ("/media/past-five-percent.mkv", 50.5, 1000.0, Some(50.5)),
        ("/media/before-last-30s.mkv", 969.5, 1000.0, Some(969.5)),
        ("/media/at-last-30s.mkv", 970.0, 1000.0, None),
        ("/media/inside-last-30s.mkv", 985.0, 1000.0, None),
        ("/media/short-before-last-5pct.mkv", 94.0, 100.0, Some(94.0)),
        ("/media/short-at-last-5pct.mkv", 95.0, 100.0, None),
        ("/media/audiobook.m4b", 300.0, 36_000.0, Some(300.0)),
        ("/media/audiobook-opening.m4b", 60.0, 36_000.0, None),
        ("/media/long-video.mkv", 600.0, 36_000.0, Some(600.0)),
        ("/media/long-video-opening.mkv", 300.0, 36_000.0, None),
    ];
    seed(
        root.path(),
        &cases
            .iter()
            .map(|(key, position, duration, _)| (*key, *position, *duration))
            .collect::<Vec<_>>(),
    );
    let harness = Harness::new(root.path());

    for (key, _, _, expected) in cases {
        harness.open(key);
        assert_eq!(resume_of(&harness.last_open()), expected, "{key}");
    }
    // A position the opener names wins over the remembered one.
    let _ = harness.dispatch(open("/media/past-five-percent.mkv", Some(5.0)));
    assert_eq!(resume_of(&harness.last_open()), Some(5.0));
}

#[test]
fn a_resumed_open_announces_where_it_started_once_loaded() {
    let root = unique_temp_dir("okp-session-history-resumed-event");
    seed(root.path(), &[("/media/film.mkv", 120.0, 600.0)]);
    let harness = Harness::new(root.path());

    harness.open("/media/film.mkv");
    assert_eq!(harness.history_events(), vec![], "nothing before the load");
    harness.load(600.0, vec![]);
    assert_eq!(
        harness.history_events(),
        vec![HistoryEvent::Resumed { position: 120.0 }]
    );

    // An explicit start position is the opener's own choice: no announcement.
    let _ = harness.dispatch(open("/media/film.mkv", Some(30.0)));
    harness.load(600.0, vec![]);
    assert!(
        !harness
            .history_events()
            .iter()
            .any(|event| matches!(event, HistoryEvent::Resumed { .. }))
    );
}

#[test]
fn a_resumed_open_is_announced_to_the_toast_with_the_clock_time() {
    let root = unique_temp_dir("okp-session-history-resumed-notice");
    seed(root.path(), &[("/media/film.mkv", 754.5, 3600.0)]);
    let harness = Harness::new(root.path());

    harness.open("/media/film.mkv");
    harness.load(3600.0, vec![]);
    let notices: Vec<String> = harness
        .session
        .drain_events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Notice { text } => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(notices, vec!["Resumed at 12:34".to_owned()]);
}

/// Play `key` to 120 s of 600 s with nothing saved yet.
fn playing(root: &Path, key: &str) -> Harness {
    let harness = Harness::new(root);
    harness.open(key);
    harness.load(600.0, vec![]);
    harness.play_to(120.0);
    assert_eq!(
        harness.saved(key),
        None,
        "nothing is saved before the cadence"
    );
    harness
}

#[test]
fn pausing_saves_progress() {
    let root = unique_temp_dir("okp-session-history-pause");
    let harness = playing(root.path(), "/media/a.mkv");
    let _ = harness.dispatch(Command::SetPaused { paused: true });
    assert_eq!(
        harness.saved("/media/a.mkv").map(|entry| entry.position),
        Some(120.0)
    );
}

#[test]
fn closing_saves_progress() {
    let root = unique_temp_dir("okp-session-history-close");
    let harness = playing(root.path(), "/media/a.mkv");
    let _ = harness.dispatch(Command::Close {});
    let entry = harness
        .saved("/media/a.mkv")
        .expect("closing saved the entry");
    assert_eq!((entry.position, entry.duration), (120.0, 600.0));
}

#[test]
fn opening_the_next_media_saves_the_progress_of_the_one_it_replaces() {
    let root = unique_temp_dir("okp-session-history-item-change");
    let harness = playing(root.path(), "/media/a.mkv");
    harness.open("/media/b.mkv");
    assert_eq!(
        harness.saved("/media/a.mkv").map(|entry| entry.position),
        Some(120.0)
    );
    assert_eq!(harness.saved("/media/b.mkv"), None, "b has not loaded");
}

#[test]
fn closing_the_session_saves_progress() {
    let root = unique_temp_dir("okp-session-history-quit");
    let harness = playing(root.path(), "/media/a.mkv");
    drop(harness);
    assert_eq!(
        saved(root.path(), "/media/a.mkv").map(|entry| entry.position),
        Some(120.0)
    );
}

#[test]
fn the_engine_quitting_saves_progress() {
    let root = unique_temp_dir("okp-session-history-engine-quit");
    let harness = playing(root.path(), "/media/a.mkv");
    harness.publish(|_| {}, vec![MpvEvent::Shutdown]);
    assert_eq!(
        harness.saved("/media/a.mkv").map(|entry| entry.position),
        Some(120.0)
    );
}

#[test]
fn a_short_video_reaching_eof_before_its_first_periodic_save_is_kept() {
    let root = unique_temp_dir("okp-session-history-short-eof");
    let harness = Harness::new(root.path());
    let path = "/media/short.mkv";
    harness.open(path);
    harness.load(8.0, vec![]);
    harness.play_to(7.8);
    harness.publish(
        |observation| {
            observation.playback.time_pos = None;
            observation.playback.duration = None;
        },
        vec![end_of_file(vec![])],
    );
    let entry = harness
        .saved(path)
        .expect("the completed short video is kept");
    assert!(entry.finished);
    assert_eq!(entry.duration, 8.0);
    assert_eq!(entry.position, 0.0);
}

#[test]
fn issue_1975_retry_that_loads_and_ends_in_one_report_is_watched() {
    let root = unique_temp_dir("okp-history-retry-eof");
    let first = "http://127.0.0.1/first.mp4";
    let second = "http://127.0.0.1/second.mp4";
    let harness = Harness::new(root.path());
    let sources = vec![MediaSource::url(first), MediaSource::url(second)];
    let _ = harness.dispatch(Command::Playlist {
        action: crate::protocol::PlaylistAction::Open {
            sources,
            subtitles: Default::default(),
        },
    });
    harness.load(600.0, vec![]);
    harness.play_to(120.0);
    harness.publish(
        |_| {},
        vec![MpvEvent::EndFile {
            reason: EndFileReason::Error(-13),
            path: None,
            diagnostic_messages: vec![],
            last_duration: Some(600.0),
        }],
    );
    assert!(!harness.saved(first).unwrap().finished);

    let _ = harness.dispatch(Command::Playlist {
        action: crate::protocol::PlaylistAction::Jump { index: 0 },
    });
    harness.publish(
        |observation| {
            observation.playback.time_pos = None;
            observation.playback.duration = None;
        },
        vec![
            MpvEvent::FileLoaded {
                video_dimensions: None,
            },
            end_of_file(vec![]),
        ],
    );

    assert_eq!(harness.session.snapshot().source.unwrap().location, second);
    assert!(harness.saved(first).unwrap().finished);
}

#[test]
fn playing_to_the_end_marks_the_entry_finished() {
    let root = unique_temp_dir("okp-session-history-finished");
    let harness = playing(root.path(), "/media/a.mkv");
    let _ = harness.dispatch(Command::SetPaused { paused: true });
    let _ = harness.dispatch(Command::SetPaused { paused: false });
    // At the end the engine has unloaded the file and reports no position.
    harness.publish(
        |observation| {
            observation.playback.time_pos = None;
            observation.playback.duration = None;
        },
        vec![MpvEvent::EndFile {
            reason: EndFileReason::Eof,
            path: None,
            diagnostic_messages: vec![],
            last_duration: None,
        }],
    );
    let entry = harness.saved("/media/a.mkv").expect("the entry is kept");
    assert!(entry.finished);
    assert_eq!(entry.position, 0.0);

    // Nothing later moves it back, and reopening starts at the beginning.
    let _ = harness.dispatch(Command::Close {});
    harness.open("/media/a.mkv");
    assert_eq!(resume_of(&harness.last_open()), None);
    assert!(
        harness
            .saved("/media/a.mkv")
            .is_some_and(|entry| entry.finished)
    );
}

/// An engine report with no title and no failed end of file.
fn report(loaded: bool) -> Report<'static> {
    Report {
        loaded,
        end_failed: false,
        hold_playhead: false,
        arriving: None,
        title: None,
    }
}

/// The end of file the engine reports when media plays to its end, with the
/// messages it logged on the way.
fn end_of_file(diagnostic_messages: Vec<String>) -> MpvEvent {
    MpvEvent::EndFile {
        reason: EndFileReason::Eof,
        path: None,
        diagnostic_messages,
        last_duration: None,
    }
}

#[test]
fn a_failed_command_before_a_clean_end_of_file_still_finishes_the_entry() {
    let root = unique_temp_dir("okp-session-history-failed-reply");
    let harness = playing(root.path(), "/media/a.mkv");
    let _ = harness.dispatch(Command::SetPaused { paused: true });
    let _ = harness.dispatch(Command::SetPaused { paused: false });
    // The stream refuses a seek; the engine's reply fails long before the end.
    let DispatchResult::Accepted { request_id } = harness.dispatch(Command::Seek {
        seconds: 300.0,
        mode: SeekMode::Absolute,
        precision: SeekPrecision::Keyframe,
    }) else {
        panic!("the seek was not accepted")
    };
    harness.publish(
        |_| {},
        vec![MpvEvent::CommandReply {
            request_id,
            error: -12,
        }],
    );
    harness.play_to(590.0);
    harness.publish(
        |observation| {
            observation.playback.time_pos = None;
            observation.playback.duration = None;
        },
        vec![end_of_file(vec![])],
    );

    let entry = harness.saved("/media/a.mkv").expect("the entry is kept");
    assert!(entry.finished, "{entry:?}");
    assert_eq!(entry.position, 0.0);
}

#[test]
fn an_end_of_file_after_a_decoder_failure_keeps_the_progress_unfinished() {
    let root = unique_temp_dir("okp-session-history-decoder-failure");
    let harness = playing(root.path(), "/media/a.mkv");
    harness.publish(
        |_| {},
        vec![end_of_file(vec![
            "Failed to initialize a decoder for codec 'hevc'.".to_owned(),
        ])],
    );

    let entry = harness.saved("/media/a.mkv").expect("the progress is kept");
    assert!(!entry.finished, "{entry:?}");
    assert_eq!(entry.position, 120.0);
}

#[test]
fn many_preference_changes_are_written_once_with_the_next_save() {
    let root = unique_temp_dir("okp-session-history-rapid-preferences");
    let harness = playing(root.path(), "/media/a.mkv");
    let _ = harness.dispatch(Command::SetPaused { paused: true });
    let _ = harness.dispatch(Command::SetPaused { paused: false });
    let before = harness.file();
    let writes = harness.writer.writes();

    // A dragged volume slider and a held subtitle-delay key.
    for step in 1..=30 {
        for command in [
            Command::SetVolume {
                volume: f64::from(step),
            },
            Command::SetSubtitleDelay {
                seconds: f64::from(step) / 10.0,
            },
        ] {
            assert!(matches!(
                harness.dispatch(command),
                DispatchResult::Accepted { .. }
            ));
        }
    }
    assert_eq!(
        harness.file(),
        before,
        "nothing is written while the values change"
    );
    assert_eq!(harness.writer.writes(), writes);

    let _ = harness.dispatch(Command::SetPaused { paused: true });
    let entry = harness.saved("/media/a.mkv").expect("the entry is kept");
    assert_eq!(
        harness.writer.writes(),
        writes + 1,
        "one write for all of it"
    );
    assert_eq!(entry.preferences.volume, Some(30.0));
    assert_eq!(entry.preferences.subtitle_delay, Some(3.0));
}

#[test]
fn a_volume_nudge_and_a_mute_toggle_are_remembered_as_the_level_they_set() {
    let root = unique_temp_dir("okp-session-history-volume-nudge");
    let harness = playing(root.path(), "/media/a.mkv");
    let remembered = || {
        harness
            .saved("/media/a.mkv")
            .and_then(|entry| entry.preferences.volume)
    };
    let accepted = |command: Command| {
        let reply = harness.dispatch(command.clone());
        assert!(
            matches!(reply, DispatchResult::Accepted { .. }),
            "{command:?}: {reply:?}"
        );
    };
    accepted(Command::SetVolume { volume: 60.0 });
    accepted(Command::NudgeVolume { delta: -5.0 });
    accepted(Command::SetPaused { paused: true });
    assert_eq!(remembered(), Some(55.0), "the nudged level, not the nudge");

    accepted(Command::SetPaused { paused: false });
    accepted(Command::ToggleMute {});
    accepted(Command::SetPaused { paused: true });
    assert_eq!(remembered(), Some(0.0), "the mute level");
    assert_eq!(
        harness
            .forwarded()
            .into_iter()
            .filter(|command| matches!(command, Command::SetVolume { .. }))
            .collect::<Vec<_>>(),
        [60.0, 55.0, 0.0].map(|volume| Command::SetVolume { volume })
    );
}

/// While the disk takes its time over a save, the session keeps answering: the
/// file is written on the writer thread, not under the session lock.
#[cfg(unix)]
#[test]
fn a_slow_disk_never_holds_up_the_session() {
    let root = unique_temp_dir("okp-session-history-slow-disk");
    let harness = playing(root.path(), "/media/a.mkv");
    // The writer's temporary file is a pipe nobody reads yet, so the next
    // write blocks until the test reads it.
    let temporary = root.path().join("history.json.tmp");
    let made = std::process::Command::new("mkfifo")
        .arg(&temporary)
        .status()
        .expect("mkfifo runs");
    assert!(made.success(), "mkfifo failed: {made}");

    let (answered, document) = std::thread::scope(|scope| {
        let (done, finished) = std::sync::mpsc::channel();
        let harness = &harness;
        scope.spawn(move || {
            let _ = harness.dispatch(Command::SetPaused { paused: true });
            let _ = harness.dispatch(Command::SetVolume { volume: 50.0 });
            let _ = harness.session.snapshot();
            let _ = harness.page("", 0);
            let _ = harness.session.drain_events();
            let _ = done.send(());
        });
        let answered = finished.recv_timeout(crate::WAIT_LIMIT).is_ok();
        // Reading the pipe lets the stuck write through either way.
        let document = fs::read(&temporary).expect("read what the writer wrote");
        (answered, document)
    });
    assert!(answered, "the session waited for the disk");
    assert!(
        String::from_utf8_lossy(&document).contains("/media/a.mkv"),
        "the pause handed its save to the writer"
    );
}

#[test]
fn the_event_thread_wakes_for_a_timed_save() {
    let root = unique_temp_dir("okp-session-history-timed-wake");
    let harness = playing(root.path(), "/media/a.mkv");
    let _ = harness.dispatch(Command::SetPaused { paused: true });
    assert_eq!(harness.session.next_wake(), None, "paused, nothing is due");

    let before = Instant::now();
    let _ = harness.dispatch(Command::SetVolume { volume: 40.0 });
    let after = Instant::now();
    let wake = harness
        .session
        .next_wake()
        .expect("the waiting change wakes the event thread");
    assert!(
        wake >= before + PROGRESS_SAVE_INTERVAL && wake <= after + PROGRESS_SAVE_INTERVAL,
        "woken {:?} after the change",
        wake - before
    );
}

#[test]
fn a_failed_save_is_written_again_with_the_next_save() {
    let root = unique_temp_dir("okp-session-history-save-retry");
    let data = root.path().join("data");
    fs::write(&data, b"not a directory").expect("blocking file");
    let harness = Harness::new(&data);
    harness.open("/media/a.mkv");
    harness.load(600.0, vec![]);
    harness.play_to(120.0);
    let _ = harness.dispatch(Command::SetVolume { volume: 40.0 });
    let _ = harness.dispatch(Command::Close {});
    harness.writer.settle();
    harness.publish(|_| {}, vec![]);

    // Nothing changes after the failure; closing the session still writes it.
    fs::remove_file(&data).expect("unblock the data directory");
    drop(harness);
    let entry = saved(&data, "/media/a.mkv").expect("the retried save wrote the entry");
    assert_eq!(entry.position, 120.0);
    assert_eq!(entry.preferences.volume, Some(40.0));
}

#[test]
fn a_preference_change_while_paused_is_saved_after_the_interval() {
    let root = unique_temp_dir("okp-session-history-paused-preference");
    let script = Arc::new(Script::default());
    let engine = ScriptedEngine(Arc::clone(&script));
    let mut history = SessionHistory::open(root.path());
    let writer = history.probe().expect("the history is kept in a file");
    let mut machine = SessionMachine::new();
    let mut queue = Coalescer::new();
    let mut dispatch = |history: &mut SessionHistory, command: Command| {
        let command = history.prepare(&command, &mut queue).into_owned();
        let Route::Player(core) = command.route() else {
            panic!("{command:?} goes to the player")
        };
        let _ = machine.dispatch(&core, |_, _| Ok(()));
        history.dispatched(
            &command,
            true,
            okp_core::history::HistoryOpenIntent::Explicit,
            machine.machine(),
            &engine,
            &mut queue,
        );
        if matches!(command, Command::Open { .. }) {
            machine.apply_event(PlayerEvent::Loaded {
                duration: Some(600.0),
            });
            history.refresh(
                report(true),
                machine.machine(),
                &engine,
                &mut queue,
                Instant::now(),
                &mut |_| {},
            );
        }
    };
    dispatch(&mut history, open("/media/a.mkv", None));
    dispatch(&mut history, Command::SetPaused { paused: true });
    assert_eq!(history.next_save(), None, "nothing waits for a save");
    dispatch(&mut history, Command::SetVolume { volume: 40.0 });
    let due = history
        .next_save()
        .expect("the change waits for a timed save");

    let mut refresh_at = |history: &mut SessionHistory, at: Instant| {
        history.refresh(
            report(false),
            machine.machine(),
            &engine,
            &mut queue,
            at,
            &mut |_| {},
        );
        writer.settle();
        saved(root.path(), "/media/a.mkv").and_then(|entry| entry.preferences.volume)
    };
    assert_eq!(
        refresh_at(&mut history, due - Duration::from_millis(1)),
        None
    );
    assert_eq!(refresh_at(&mut history, due), Some(40.0));
    assert_eq!(history.next_save(), None);
    assert_eq!(writer.writes(), 1);
}

#[test]
fn an_unreadable_history_file_is_kept_when_the_first_save_writes_a_new_one() {
    let root = unique_temp_dir("okp-session-history-unreadable");
    let data = root.path().join("data");
    fs::create_dir_all(&data).expect("data directory");
    // A history from a newer build, which this one cannot read.
    let original =
        br#"{"version":3,"files":{"/media/keep.mkv":{"position":120.0,"duration":600.0}}}"#;
    fs::write(history_path(&data), original).expect("unreadable history");
    let harness = Harness::new(&data);
    assert_eq!(harness.read_status(), (true, None));

    harness.open("/media/a.mkv");
    harness.load(600.0, vec![]);
    harness.play_to(120.0);
    let _ = harness.dispatch(Command::SetPaused { paused: true });

    assert_eq!(
        harness.saved("/media/a.mkv").map(|entry| entry.position),
        Some(120.0)
    );
    let kept: Vec<PathBuf> = fs::read_dir(&data)
        .expect("data directory")
        .map(|entry| entry.expect("directory entry").path())
        .filter(|path| {
            path.file_name().is_some_and(|name| {
                name.to_string_lossy()
                    .starts_with("history.json.unreadable-")
            })
        })
        .collect();
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(
        fs::read(&kept[0]).expect("the kept file"),
        original,
        "the unreadable file survives byte for byte"
    );
    // The page keeps its warning and says where the file went.
    assert_eq!(
        harness.read_status(),
        (true, Some(kept[0].to_string_lossy().into_owned()))
    );
}

#[test]
fn progress_is_saved_every_ten_seconds_while_playing() {
    let root = unique_temp_dir("okp-session-history-cadence");
    let script = Arc::new(Script::default());
    let engine = ScriptedEngine(Arc::clone(&script));
    let mut history = SessionHistory::open(root.path());
    let mut machine = SessionMachine::new();
    let mut queue = Coalescer::new();

    let command = history
        .prepare(&open("/media/a.mkv", None), &mut queue)
        .into_owned();
    let Route::Player(core) = command.route() else {
        panic!("an open goes to the player")
    };
    let _ = machine.dispatch(&core, |_, _| Ok(()));
    history.dispatched(
        &command,
        true,
        okp_core::history::HistoryOpenIntent::Explicit,
        machine.machine(),
        &engine,
        &mut queue,
    );
    machine.apply_event(PlayerEvent::Loaded {
        duration: Some(600.0),
    });
    let start = Instant::now();
    history.refresh(
        report(true),
        machine.machine(),
        &engine,
        &mut queue,
        start,
        &mut |_| {},
    );
    let writer = history.probe().expect("the history is kept in a file");

    let mut at = |seconds: f64| {
        machine.apply_event(PlayerEvent::Property(PropertyChange::TimePos(Some(
            100.0 + seconds,
        ))));
        history.refresh(
            report(false),
            machine.machine(),
            &engine,
            &mut queue,
            start + Duration::from_secs_f64(seconds),
            &mut |_| {},
        );
        writer.settle();
        saved(root.path(), "/media/a.mkv").map(|entry| entry.position)
    };
    assert_eq!(at(9.9), None);
    assert_eq!(at(10.0), Some(110.0));
    assert_eq!(at(19.0), Some(110.0));
    assert_eq!(at(20.0), Some(120.0));
    assert_eq!(PROGRESS_SAVE_INTERVAL, Duration::from_secs(10));
}

#[test]
fn tracks_subtitle_delay_volume_and_speed_are_restored_on_reopen() {
    let root = unique_temp_dir("okp-session-history-preferences");
    let first = Harness::new(root.path());
    first.open("/media/film.mkv");
    first.load(600.0, two_of_each());
    for command in [
        Command::SelectTrack {
            kind: TrackKind::Audio,
            id: Some(2),
        },
        Command::SelectTrack {
            kind: TrackKind::Subtitle,
            id: None,
        },
        Command::SetSubtitleDelay { seconds: 0.3 },
        Command::SetVolume { volume: 40.0 },
        Command::SetSpeed { speed: 1.5 },
    ] {
        assert!(matches!(
            first.dispatch(command),
            DispatchResult::Accepted { .. }
        ));
    }
    drop(first);

    let second = Harness::new(root.path());
    second.open("/media/film.mkv");
    // Engine-global values go out with the open, before the media plays.
    assert_eq!(
        second.forwarded()[1..],
        [
            Command::SetVolume { volume: 40.0 },
            Command::SetSpeed { speed: 1.5 },
        ]
    );
    second.load(600.0, two_of_each());
    assert_eq!(
        second.forwarded()[3..],
        [
            Command::SelectTrack {
                kind: TrackKind::Audio,
                id: Some(2),
            },
            Command::SelectTrack {
                kind: TrackKind::Subtitle,
                id: None,
            },
            Command::SetSubtitleDelay { seconds: 0.3 },
        ]
    );
}

#[test]
fn a_remembered_track_the_file_lacks_is_left_to_the_engine() {
    let root = unique_temp_dir("okp-session-history-missing-track");
    let first = Harness::new(root.path());
    first.open("/media/film.mkv");
    first.load(600.0, two_of_each());
    let _ = first.dispatch(Command::SelectTrack {
        kind: TrackKind::Audio,
        id: Some(2),
    });
    drop(first);

    let second = Harness::new(root.path());
    second.open("/media/film.mkv");
    second.load(600.0, vec![track(okp_mpv::TrackKind::Audio, 1)]);
    assert_eq!(second.forwarded().len(), 1, "{:?}", second.forwarded());
}

#[test]
fn what_the_viewer_forgets_before_the_file_loads_is_not_applied() {
    let source = MediaSource {
        kind: SourceKind::Local,
        location: "/media/film.mkv".to_owned(),
        path_bytes: None,
    };
    for forget in [
        HistoryAction::SetPrivate { enabled: true },
        HistoryAction::Clear {},
        HistoryAction::Remove { source },
    ] {
        let root = unique_temp_dir("okp-session-history-forgotten");
        let first = playing(root.path(), "/media/film.mkv");
        first.publish(|observation| observation.tracks = two_of_each(), vec![]);
        assert!(matches!(
            first.dispatch(Command::SelectTrack {
                kind: TrackKind::Audio,
                id: Some(2),
            }),
            DispatchResult::Accepted { .. }
        ));
        drop(first);

        let second = Harness::new(root.path());
        second.open("/media/film.mkv");
        assert_eq!(resume_of(&second.last_open()), Some(120.0));
        assert_eq!(second.act(forget.clone()), HistoryActionResult::Done {});
        second.load(600.0, two_of_each());
        assert_eq!(second.forwarded().len(), 1, "{forget:?}");
        assert!(
            !second
                .history_events()
                .iter()
                .any(|event| matches!(event, HistoryEvent::Resumed { .. })),
            "{forget:?}"
        );
    }
}

#[test]
fn an_opens_own_track_wins_over_the_remembered_one() {
    let root = unique_temp_dir("okp-session-history-explicit-track");
    let first = Harness::new(root.path());
    first.open("/media/film.mkv");
    first.load(600.0, two_of_each());
    let _ = first.dispatch(Command::SelectTrack {
        kind: TrackKind::Audio,
        id: Some(2),
    });
    drop(first);

    let second = Harness::new(root.path());
    let _ = second.dispatch(Command::Open {
        source: MediaSource {
            kind: SourceKind::Local,
            location: "/media/film.mkv".to_owned(),
            path_bytes: None,
        },
        resume_from: None,
        audio_track: Some(1),
        subtitle_track: None,
    });
    second.load(600.0, two_of_each());
    let audio: Vec<_> = second
        .forwarded()
        .into_iter()
        .filter_map(|command| match command {
            Command::SelectTrack {
                kind: TrackKind::Audio,
                id,
            } => Some(id),
            _ => None,
        })
        .collect();
    assert_eq!(
        audio,
        vec![Some(2), Some(1)],
        "the open's choice comes last"
    );
}

#[test]
fn a_private_session_leaves_the_history_file_byte_identical() {
    let root = unique_temp_dir("okp-session-history-private");
    let media = root.path().join("media");
    fs::create_dir_all(&media).expect("media directory");
    let watched = media.join("watched.mkv");
    let fresh = media.join("fresh.mkv");
    for path in [&watched, &fresh] {
        fs::write(path, b"media").expect("media fixture");
    }
    let watched_key = watched.to_string_lossy().into_owned();
    let fresh_key = fresh.to_string_lossy().into_owned();
    let data = root.path().join("data");
    let deleted_key = media.join("deleted.mkv").to_string_lossy().into_owned();
    seed(
        &data,
        &[(&watched_key, 120.0, 600.0), (&deleted_key, 60.0, 600.0)],
    );
    let before = fs::read(history_path(&data)).expect("seeded history");

    let harness = Harness::new(&data);
    assert_eq!(
        harness.act(HistoryAction::SetPrivate { enabled: true }),
        HistoryActionResult::Done {}
    );
    assert_eq!(
        harness.history_events(),
        vec![HistoryEvent::PrivateSession { enabled: true }]
    );
    assert_eq!(
        harness.act(HistoryAction::SetPrivate { enabled: true }),
        HistoryActionResult::Unchanged {}
    );

    harness.open(&watched_key);
    assert_eq!(
        resume_of(&harness.last_open()),
        None,
        "nothing remembered is applied"
    );
    for edit in [
        HistoryAction::SetHistoryHidden {
            source: MediaSource::local(&watched),
            hidden: true,
        },
        HistoryAction::Relocate {
            source: MediaSource::local(&watched),
            to: MediaSource::local(&fresh),
        },
        HistoryAction::RemoveMissing {
            sources: vec![MediaSource::local(&media.join("deleted.mkv"))],
        },
    ] {
        assert_eq!(
            harness.act(edit.clone()),
            HistoryActionResult::Unchanged {},
            "{edit:?}"
        );
    }
    harness.load(600.0, two_of_each());
    for command in [
        Command::SetVolume { volume: 30.0 },
        Command::SetSpeed { speed: 2.0 },
        Command::SelectTrack {
            kind: TrackKind::Audio,
            id: Some(2),
        },
        Command::SetSubtitleDelay { seconds: 1.0 },
    ] {
        let _ = harness.dispatch(command);
    }
    harness.play_to(300.0);
    let _ = harness.dispatch(Command::SetPaused { paused: true });
    harness.open(&fresh_key);
    harness.load(900.0, vec![]);
    harness.play_to(400.0);
    harness.publish(
        |_| {},
        vec![MpvEvent::EndFile {
            reason: EndFileReason::Eof,
            path: None,
            diagnostic_messages: vec![],
            last_duration: None,
        }],
    );

    // A guest must not see anything from before the private session.
    let (private_session, sections) = harness.page("", 0);
    assert!(private_session);
    assert!(sections.is_empty());
    harness.act(HistoryAction::SetPrivate { enabled: false });
    assert_eq!(
        harness.page("", 0).1[0].entries[0].source.location,
        watched_key
    );
    drop(harness);

    assert_eq!(
        fs::read(history_path(&data)).expect("history file"),
        before,
        "a private session must not touch the history file"
    );
    assert!(!data.join("history.json.tmp").exists());
}

#[test]
fn a_brief_rewind_does_not_replace_the_main_resume_point() {
    let root = unique_temp_dir("okp-session-history-glimpse");
    let key = "/media/film.mkv";
    seed(root.path(), &[(key, 3120.0, 7200.0)]);
    let harness = Harness::new(root.path());
    harness.open(key);
    harness.load(7200.0, vec![]);
    harness.play_to(3121.0);
    harness.play_to(180.0);
    let _ = harness.dispatch(Command::Close {});
    let entry = harness.saved(key).unwrap();
    assert_eq!(entry.position, 3120.0);
    assert_eq!(entry.preview_from, Some(180.0));
    harness.open(key);
    assert_eq!(resume_of(&harness.last_open()), Some(3120.0));
}

#[test]
fn closing_a_private_open_after_turning_privacy_off_leaves_no_trace() {
    let root = unique_temp_dir("okp-session-history-private-close");
    let key = "/media/guest.mkv";
    let harness = Harness::new(root.path());
    harness.act(HistoryAction::SetPrivate { enabled: true });
    harness.open(key);
    harness.load(7200.0, vec![]);
    harness.play_to(180.0);
    harness.act(HistoryAction::SetPrivate { enabled: false });
    let _ = harness.dispatch(Command::Close {});
    assert!(harness.saved(key).is_none());
}

#[test]
fn removing_an_entry_persists_and_stops_recording_the_playing_media() {
    let root = unique_temp_dir("okp-session-history-remove");
    let harness = playing(root.path(), "/media/a.mkv");
    let _ = harness.dispatch(Command::SetPaused { paused: true });
    let _ = harness.history_events();
    let source = MediaSource {
        kind: SourceKind::Local,
        location: "/media/a.mkv".to_owned(),
        path_bytes: None,
    };

    assert_eq!(
        harness.act(HistoryAction::Remove {
            source: source.clone()
        }),
        HistoryActionResult::Done {}
    );
    assert_eq!(harness.history_events(), vec![HistoryEvent::Changed {}]);
    assert_eq!(harness.saved("/media/a.mkv"), None);

    // The removed media keeps playing without coming back into the history.
    let _ = harness.dispatch(Command::SetPaused { paused: false });
    harness.play_to(200.0);
    let _ = harness.dispatch(Command::SetVolume { volume: 50.0 });
    let _ = harness.dispatch(Command::SetPaused { paused: true });
    assert_eq!(harness.saved("/media/a.mkv"), None);
    assert_eq!(
        harness.act(HistoryAction::Remove { source }),
        HistoryActionResult::Unchanged {}
    );

    // Opening it again records it again.
    harness.open("/media/a.mkv");
    harness.load(600.0, vec![]);
    harness.play_to(90.0);
    let _ = harness.dispatch(Command::Close {});
    assert_eq!(
        harness.saved("/media/a.mkv").map(|entry| entry.position),
        Some(90.0)
    );
}

#[test]
fn a_failed_save_is_reported_once_until_one_succeeds() {
    let root = unique_temp_dir("okp-session-history-save-failed");
    // A file where the data directory should be makes every save fail.
    let data = root.path().join("data");
    fs::write(&data, b"not a directory").expect("blocking file");
    let harness = Harness::new(&data);
    harness.open("/media/a.mkv");
    harness.load(600.0, vec![]);
    let save_at = |position: f64| {
        let _ = harness.dispatch(Command::SetPaused { paused: false });
        harness.play_to(position);
        let _ = harness.dispatch(Command::SetPaused { paused: true });
        harness.writer.settle();
        // The session collects what the writer did with its next look.
        harness.publish(|_| {}, vec![]);
        harness
            .history_events()
            .into_iter()
            .filter(|event| matches!(event, HistoryEvent::SaveFailed { .. }))
            .count()
    };
    assert_eq!(save_at(120.0), 1);
    assert_eq!(save_at(130.0), 0, "a failure is reported once");

    // Once a save succeeds, the next failure is news again.
    fs::remove_file(&data).expect("unblock the data directory");
    assert_eq!(save_at(140.0), 0);
    assert_eq!(
        saved(&data, "/media/a.mkv").map(|entry| entry.position),
        Some(140.0)
    );
    fs::remove_dir_all(&data).expect("remove the data directory");
    fs::write(&data, b"not a directory").expect("block it again");
    assert_eq!(save_at(150.0), 1);
}

fn fixed_now() -> i64 {
    // 2023-11-14 22:13:20 UTC
    1_700_000_000
}

#[test]
fn history_windows_keep_the_same_prefix_and_report_missing_rows() {
    let root = unique_temp_dir("okp-session-history-window");
    let data = root.path().join("data");
    fs::create_dir(&data).unwrap();
    let missing = root.path().join("a-missing.mkv");
    let local = root.path().join("b-present.mkv");
    fs::write(&local, b"media").unwrap();
    let paths = [missing, local];
    let mut history = History::default();
    for path in &paths {
        history.files.insert(
            path.to_str().unwrap().to_owned(),
            FileEntry {
                position: 20.0,
                duration: 90.0,
                updated_at_unix: fixed_now(),
                ..FileEntry::default()
            },
        );
    }
    history.files.insert(
        "https://example.invalid/older.mkv".to_owned(),
        FileEntry {
            duration: 90.0,
            updated_at_unix: fixed_now() - 3 * 86_400,
            ..FileEntry::default()
        },
    );
    fs::write(history_path(&data), serde_json::to_vec(&history).unwrap()).unwrap();
    let harness = Harness::with_store(
        HistoryStore::open_path_with_clock(history_path(&data), fixed_now),
        &data,
    );
    let page = |search: &str, limit| {
        let result = harness.session.query(&crate::protocol::Query::History {
            query: HistoryQuery::PageWindow {
                search: search.to_owned(),
                utc_offset_seconds: 0,
                limit,
            },
        });
        match result {
            crate::protocol::QueryResult::History {
                result:
                    HistoryQueryResult::Page {
                        sections, end_cap, ..
                    },
            } => (
                sections
                    .into_iter()
                    .flat_map(|section| section.entries)
                    .collect::<Vec<_>>(),
                end_cap,
            ),
            answer => panic!("unexpected history window: {answer:?}"),
        }
    };
    // The disk is asked in the background.
    let deadline = Instant::now() + Duration::from_secs(10);
    while page("", 1).0[0].available.is_none() {
        assert!(Instant::now() < deadline, "the missing file is not marked");
        std::thread::sleep(Duration::from_millis(2));
    }
    let (first, end) = page("", 1);
    assert!(end.is_empty());
    assert_eq!(first[0].source.location, paths[0].to_str().unwrap());
    assert_eq!(first[0].available, Some(false));
    assert_eq!(first[0].resume_from, None);
    let (second, end) = page("", 2);
    assert!(end.is_empty());
    assert_eq!(&second[..1], first);
    assert_eq!(second.len(), 2, "the limit spans every day bucket");
    assert_eq!(second[1].source.location, paths[1].to_str().unwrap());
    assert_eq!(second[1].resume_from, Some(20.0));
    let (all, end) = page("", 3);
    assert_eq!(&all[..2], second);
    assert_eq!(all[2].title, "older");
    assert!(!end.is_empty());
    assert_eq!(page(" PRESENT ", 1).0, second[1..]);
}

#[test]
fn the_history_page_groups_entries_by_local_day_and_searches() {
    let root = unique_temp_dir("okp-session-history-page");
    let media = root.path().join("Shows").join("Season 01");
    fs::create_dir_all(&media).expect("media directory");
    let data = root.path().join("data");
    let mut history = History::default();
    let mut keys = Vec::new();
    for (name, updated_at_unix, position) in [
        // 00:56 on the 15th, three hours east of UTC.
        ("one.mkv", 1_699_999_000, 300.0),
        // 22:26 on the 14th there; still the 14th in UTC as well.
        ("two.mkv", 1_699_990_000, 0.0),
        ("three.mkv", 1_699_700_000, 1_000.0),
        ("four.mkv", 1_690_000_000, 20.0),
    ] {
        let path = media.join(name);
        fs::write(&path, b"media").expect("media fixture");
        let key = path.to_string_lossy().into_owned();
        history.files.insert(
            key.clone(),
            FileEntry {
                position,
                duration: 1_200.0,
                updated_at_unix,
                ..FileEntry::default()
            },
        );
        keys.push(key);
    }
    fs::create_dir_all(&data).expect("data directory");
    fs::write(
        history_path(&data),
        serde_json::to_vec_pretty(&history).expect("history serialises"),
    )
    .expect("history fixture");
    let harness = Harness::with_store(
        HistoryStore::open_path_with_clock(history_path(&data), fixed_now),
        &data,
    );

    let (_, sections) = harness.page("", 3 * 3_600);
    let summary: Vec<_> = sections
        .iter()
        .map(|section| {
            (
                section.bucket,
                section.header.as_str(),
                section
                    .entries
                    .iter()
                    .map(|entry| (entry.title.as_str(), entry.when_label.as_str()))
                    .collect::<Vec<_>>(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            (HistoryBucket::Today, "TODAY", vec![("one", "Today 00:56")]),
            (
                HistoryBucket::Yesterday,
                "YESTERDAY",
                vec![("two", "Yest. 22:26")]
            ),
            (
                HistoryBucket::EarlierThisWeek,
                "EARLIER THIS WEEK",
                vec![("three", "Sat 13:53")]
            ),
            (HistoryBucket::Earlier, "EARLIER", vec![("four", "22 Jul")]),
        ]
    );
    let one = &sections[0].entries[0];
    assert_eq!(one.location, "Shows › Season 01");
    assert_eq!(one.state, HistoryState::Progress);
    assert_eq!(one.state_label, "15m left");
    assert_eq!(one.resume_from, Some(300.0));
    assert_eq!(sections[1].entries[0].resume_from, None);
    assert_eq!(sections[3].entries[0].state, HistoryState::Barely);

    // In UTC the first two are both on the 14th.
    let (_, utc) = harness.page("", 0);
    assert_eq!(utc[0].bucket, HistoryBucket::Today);
    assert_eq!(utc[0].entries.len(), 2);

    let (_, found) = harness.page("THREE", 0);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].entries[0].source.location, keys[2]);

    let shelf = harness.session.query(&crate::protocol::Query::History {
        query: HistoryQuery::WelcomeShelf {
            limit: 2,
            utc_offset_seconds: 0,
        },
    });
    let crate::protocol::QueryResult::History {
        result: HistoryQueryResult::WelcomeShelf { entries, .. },
    } = shelf
    else {
        panic!("the shelf query answered {shelf:?}")
    };
    let titles: Vec<_> = entries.iter().map(|entry| entry.title.as_str()).collect();
    assert_eq!(titles, vec!["one", "two"]);
}

/// The Linux build's history file, with its media under `/home/example/Videos`.
fn linux_history_fixture() -> String {
    fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/data/linux-history.json"
    ))
    .expect("the Linux history fixture")
}

#[test]
fn a_history_file_written_by_the_linux_build_loads_and_keeps_its_fields() {
    let fixture = linux_history_fixture();
    let parsed = History::load(&fixture).expect("the Linux document loads");
    assert_eq!(
        serde_json::to_vec_pretty(&parsed).expect("history serialises"),
        fixture.as_bytes(),
        "the fixture is exactly what the Linux store writes, and so is ours"
    );

    let root = unique_temp_dir("okp-session-history-linux-file");
    let media = root.path().join("Videos");
    // JSON takes `/` as it is, and Windows accepts it as a separator.
    let media_root = media.to_string_lossy().replace('\\', "/");
    let episode_key = format!("{media_root}/Severance/Season 02/Severance S02E03.mkv");
    let episode = PathBuf::from(&episode_key);
    fs::create_dir_all(episode.parent().expect("episode folder")).expect("media folders");
    for path in [
        episode.clone(),
        media.join("barely.webm"),
        media.join("finished.mp4"),
    ] {
        fs::write(path, b"media").expect("media fixture");
    }
    let data = root.path().join("data");
    fs::create_dir_all(&data).expect("data directory");
    fs::write(
        history_path(&data),
        fixture.replace("/home/example/Videos", &media_root),
    )
    .expect("history fixture");

    let harness = Harness::new(&data);
    let (_, sections) = harness.page("", 0);
    let entries: Vec<_> = sections
        .iter()
        .flat_map(|section| section.entries.iter())
        .map(|entry| (entry.title.as_str(), entry.state, entry.resume_from))
        .collect();
    assert_eq!(
        entries,
        vec![
            (
                "Severance — Who Is Alive?",
                HistoryState::Progress,
                Some(1325.5)
            ),
            ("Example talk", HistoryState::Progress, Some(300.0)),
            ("finished", HistoryState::Finished, None),
            ("barely", HistoryState::Barely, None),
        ]
    );

    harness.open(&episode_key);
    assert_eq!(resume_of(&harness.last_open()), Some(1325.5));
    harness.load(3120.0, {
        let mut tracks = two_of_each();
        tracks.push(track(okp_mpv::TrackKind::Subtitle, 3));
        tracks
    });
    assert_eq!(
        harness.forwarded()[1..],
        [
            Command::SetSpeed { speed: 1.25 },
            Command::SelectTrack {
                kind: TrackKind::Audio,
                id: Some(2),
            },
            Command::SelectTrack {
                kind: TrackKind::Subtitle,
                id: None,
            },
            Command::SetSubtitleScale { scale: 1.1 },
            Command::AudioSettings {
                action: crate::protocol::AudioSettingsAction::SetDelay { seconds: 0.12 },
            },
            // For the subtitle that is on, which is known only now.
            Command::SetSubtitleDelay { seconds: -0.35 },
        ]
    );

    harness.play_to(1400.0);
    let _ = harness.dispatch(Command::SetPaused { paused: true });
    let written = String::from_utf8(harness.file()).expect("history file");
    let reloaded = History::load(&written).expect("the Linux store loads what we write");
    let entry = &reloaded.files[&episode_key];
    let original = &parsed.files["/home/example/Videos/Severance/Season 02/Severance S02E03.mkv"];
    assert_eq!(entry.position, 1400.0);
    assert_eq!(entry.title, original.title);
    assert_eq!(entry.bookmarks, original.bookmarks);
    assert_eq!(entry.preferences, original.preferences);
    assert_eq!(reloaded.files.len(), parsed.files.len());
}

#[test]
fn local_time_follows_the_offset_across_days_and_years() {
    assert_eq!(
        local_datetime(1_700_000_000, 0),
        LocalDateTime::new(2023, 11, 14, 22, 13)
    );
    assert_eq!(
        local_datetime(1_700_000_000, 2 * 3_600),
        LocalDateTime::new(2023, 11, 15, 0, 13)
    );
    assert_eq!(
        local_datetime(1_704_067_199, -5 * 3_600),
        LocalDateTime::new(2023, 12, 31, 18, 59)
    );
    assert_eq!(local_datetime(0, 0), LocalDateTime::new(1970, 1, 1, 0, 0));
    assert_eq!(
        local_datetime(951_782_400, 0),
        LocalDateTime::new(2000, 2, 29, 0, 0)
    );
}

#[test]
fn retention_persists_prunes_older_entries_updates_labels_and_applies_on_startup() {
    let root = unique_temp_dir("okp-session-history-retention");
    let data = root.path().join("data");
    let config = root.path().join("config");
    fs::create_dir_all(&data).unwrap();
    fs::create_dir_all(&config).unwrap();
    let recent = root.path().join("recent.mkv");
    let aged = root.path().join("aged.mkv");
    let ancient = root.path().join("ancient.mkv");
    for path in [&recent, &aged, &ancient] {
        fs::write(path, b"media").unwrap();
    }
    let mut history = History::default();
    for (path, age_days) in [(&recent, 2_i64), (&aged, 45_i64), (&ancient, 120_i64)] {
        history.files.insert(
            path.to_str().unwrap().to_owned(),
            FileEntry {
                position: 40.0,
                duration: 200.0,
                updated_at_unix: fixed_now() - age_days * 86_400,
                ..FileEntry::default()
            },
        );
    }
    fs::write(history_path(&data), serde_json::to_vec(&history).unwrap()).unwrap();

    let settings_path = config.join("settings.json");
    let settings = okp_core::settings_store::SettingsStore::open_at(settings_path.clone());
    let script = Arc::new(Script::default());
    let store = HistoryStore::open_path_with_clock(history_path(&data), fixed_now);
    let session = Session::start(
        Box::new(ScriptedEngine(Arc::clone(&script))),
        SessionHistory::with_store_and_retention(store, settings.history_retention()),
        Some(settings),
    );

    // Initially Forever: all three remain and labels reflect Forever.
    match session.query(&crate::protocol::Query::History {
        query: HistoryQuery::Privacy {},
    }) {
        crate::protocol::QueryResult::History {
            result:
                HistoryQueryResult::Privacy {
                    private_session,
                    retention,
                    retention_options,
                    cleared,
                    entry_count,
                },
        } => {
            assert!(!private_session);
            assert_eq!(retention, HistoryRetention::Forever);
            assert_eq!(retention_options.len(), HistoryRetention::ALL.len());
            assert!(!cleared);
            assert_eq!(entry_count, 3);
        }
        other => panic!("unexpected privacy reply: {other:?}"),
    }

    // Set retention to 90 days: prunes `ancient` (120d) and persists to settings.json.
    assert_eq!(
        session.dispatch(&Command::History {
            action: HistoryAction::SetRetention {
                retention: HistoryRetention::Days90,
            },
        }),
        DispatchResult::History {
            result: HistoryActionResult::Done {},
        }
    );
    assert_eq!(
        session.dispatch(&Command::History {
            action: HistoryAction::SetRetention {
                retention: HistoryRetention::Days90,
            },
        }),
        DispatchResult::History {
            result: HistoryActionResult::Unchanged {},
        }
    );
    let reloaded_settings = okp_core::settings_store::SettingsStore::open_at(settings_path.clone());
    assert_eq!(
        reloaded_settings.history_retention(),
        HistoryRetention::Days90
    );
    assert!(saved(&data, recent.to_str().unwrap()).is_some());
    assert!(saved(&data, aged.to_str().unwrap()).is_some());
    assert!(saved(&data, ancient.to_str().unwrap()).is_none());

    match session.query(&crate::protocol::Query::History {
        query: HistoryQuery::Page {
            search: String::new(),
            utc_offset_seconds: 0,
        },
    }) {
        crate::protocol::QueryResult::History {
            result: HistoryQueryResult::Page {
                summary, end_cap, ..
            },
        } => {
            assert_eq!(summary, "Everything you’ve opened · keeping last 90 days");
            assert_eq!(end_cap, "End of history · keeping last 90 days");
        }
        other => panic!("unexpected page reply: {other:?}"),
    }
    drop(session);

    // On a fresh launch with 30-day retention persisted in settings.json, startup pruning
    // drops `aged` (45d) automatically and leaves `recent` (2d) intact.
    let _ = okp_core::settings_store::SettingsStore::edit_history_retention_at(
        settings_path.clone(),
        HistoryRetention::Days30,
    )
    .unwrap();
    let relaunched_settings = okp_core::settings_store::SettingsStore::open_at(settings_path);
    let relaunched_store = HistoryStore::open_path_with_clock(history_path(&data), fixed_now);
    let relaunched = Session::start(
        Box::new(ScriptedEngine(Arc::new(Script::default()))),
        SessionHistory::with_store_and_retention(
            relaunched_store,
            relaunched_settings.history_retention(),
        ),
        Some(relaunched_settings),
    );
    assert!(saved(&data, recent.to_str().unwrap()).is_some());
    assert!(saved(&data, aged.to_str().unwrap()).is_none());
    match relaunched.query(&crate::protocol::Query::History {
        query: HistoryQuery::Page {
            search: String::new(),
            utc_offset_seconds: 0,
        },
    }) {
        crate::protocol::QueryResult::History {
            result:
                HistoryQueryResult::Page {
                    summary,
                    end_cap,
                    sections,
                    ..
                },
        } => {
            assert_eq!(summary, "Everything you’ve opened · keeping last 30 days");
            assert_eq!(end_cap, "End of history · keeping last 30 days");
            let entries: Vec<_> = sections
                .into_iter()
                .flat_map(|section| section.entries)
                .collect();
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].source.location, recent.to_str().unwrap());
        }
        other => panic!("unexpected page reply after relaunch: {other:?}"),
    }
}

#[test]
fn clear_removes_persisted_rows_suppresses_active_playback_and_rolls_back_on_error() {
    let root = unique_temp_dir("okp-session-history-clear");
    let media = root.path().join("keep.mkv");
    fs::write(&media, b"user media").unwrap();
    let media_key = media.to_string_lossy().into_owned();
    let data = root.path().join("data");
    let harness = playing(&data, &media_key);
    let _ = harness.dispatch(Command::SetPaused { paused: true });
    assert!(harness.saved(&media_key).is_some());
    let _ = harness.history_events();

    assert_eq!(
        harness.act(HistoryAction::Clear {}),
        HistoryActionResult::Done {}
    );
    assert_eq!(harness.history_events(), vec![HistoryEvent::Changed {}]);
    assert!(harness.saved(&media_key).is_none());
    assert!(media.is_file(), "clearing history must never delete media");
    assert_eq!(
        harness.act(HistoryAction::Clear {}),
        HistoryActionResult::Unchanged {}
    );

    match harness.session.query(&crate::protocol::Query::History {
        query: HistoryQuery::Privacy {},
    }) {
        crate::protocol::QueryResult::History {
            result:
                HistoryQueryResult::Privacy {
                    cleared,
                    entry_count,
                    ..
                },
        } => {
            assert!(cleared);
            assert_eq!(entry_count, 0);
        }
        other => panic!("unexpected privacy reply: {other:?}"),
    }

    // Continuing playback of the active media does not resurrect it until explicit reopen.
    let _ = harness.dispatch(Command::SetPaused { paused: false });
    harness.play_to(240.0);
    let _ = harness.dispatch(Command::SetPaused { paused: true });
    assert!(harness.saved(&media_key).is_none());

    // Explicit reopen starts a fresh history and clears the `cleared` flag.
    harness.open(&media_key);
    harness.load(600.0, vec![]);
    harness.play_to(90.0);
    let _ = harness.dispatch(Command::Close {});
    assert_eq!(
        harness.saved(&media_key).map(|entry| entry.position),
        Some(90.0)
    );

    // A write failure during Clear restores the prior in-memory entries.
    fs::remove_dir_all(&data).unwrap();
    fs::write(&data, b"blocking file").unwrap();
    assert!(matches!(
        harness.act(HistoryAction::Clear {}),
        HistoryActionResult::Failed { .. }
    ));
    match harness.session.query(&crate::protocol::Query::History {
        query: HistoryQuery::Privacy {},
    }) {
        crate::protocol::QueryResult::History {
            result:
                HistoryQueryResult::Privacy {
                    cleared,
                    entry_count,
                    ..
                },
        } => {
            assert!(!cleared);
            assert_eq!(entry_count, 1);
        }
        other => panic!("unexpected privacy reply after failed clear: {other:?}"),
    }
}

#[test]
fn commit_trashed_rejects_url_prunes_queue_unloads_only_matching_playback_and_suppresses_on_save_error()
 {
    let root = unique_temp_dir("okp-session-history-trash");
    let data = root.path().join("data");
    let current = root.path().join("current.mkv");
    let queued = root.path().join("queued.mkv");
    let retained = root.path().join("retained.mkv");
    for path in [&current, &queued, &retained] {
        fs::write(path, b"media").unwrap();
    }
    let current_key = current.to_string_lossy().into_owned();
    let queued_key = queued.to_string_lossy().into_owned();
    let retained_key = retained.to_string_lossy().into_owned();
    let url = "https://example.invalid/stream.mp4".to_owned();
    seed(
        &data,
        &[
            (&current_key, 60.0, 300.0),
            (&queued_key, 45.0, 300.0),
            (&url, 30.0, 300.0),
        ],
    );
    let harness = Harness::new(&data);

    // URL sources are always rejected.
    assert!(matches!(
        harness.act(HistoryAction::CommitTrashed {
            source: MediaSource {
                kind: SourceKind::Url,
                location: url.clone(),
                path_bytes: None
            },
        }),
        HistoryActionResult::Failed { .. }
    ));
    assert!(harness.saved(&url).is_some());

    // Open a 3-item playlist starting at `current`.
    let _ = harness.dispatch(Command::Playlist {
        action: crate::protocol::PlaylistAction::Open {
            sources: vec![
                MediaSource {
                    kind: SourceKind::Local,
                    location: current_key.clone(),
                    path_bytes: None,
                },
                MediaSource {
                    kind: SourceKind::Local,
                    location: queued_key.clone(),
                    path_bytes: None,
                },
                MediaSource {
                    kind: SourceKind::Local,
                    location: retained_key.clone(),
                    path_bytes: None,
                },
            ],
            subtitles: vec![],
        },
    });
    harness.load(300.0, vec![]);

    // Trashing an inactive queued item removes it from history and playlist without unloading current playback.
    assert_eq!(
        harness.act(HistoryAction::CommitTrashed {
            source: MediaSource {
                kind: SourceKind::Local,
                location: queued_key.clone(),
                path_bytes: None
            },
        }),
        HistoryActionResult::Done {}
    );
    assert!(harness.saved(&queued_key).is_none());
    assert_eq!(
        harness
            .session
            .snapshot()
            .source
            .as_ref()
            .map(|source| source.location.as_str()),
        Some(current_key.as_str())
    );
    match harness.session.query(&crate::protocol::Query::Playlist {}) {
        crate::protocol::QueryResult::Playlist { playlist } => {
            assert_eq!(
                playlist
                    .items
                    .iter()
                    .map(|item| item.source.location.as_str())
                    .collect::<Vec<_>>(),
                vec![current_key.as_str(), retained_key.as_str()]
            );
        }
        other => panic!("unexpected playlist reply: {other:?}"),
    }

    // Even if writing history.json fails after native Trash, matching active playback is unloaded,
    // pruned from the playlist, and suppressed so closing cannot resurrect the trashed row.
    fs::remove_dir_all(&data).unwrap();
    fs::write(&data, b"blocking file").unwrap();
    assert!(matches!(
        harness.act(HistoryAction::CommitTrashed {
            source: MediaSource {
                kind: SourceKind::Local,
                location: current_key.clone(), path_bytes: None },
        }),
        HistoryActionResult::Failed { message } if message.contains("Moved to Trash")
    ));
    assert_eq!(harness.session.snapshot().source, None);
    match harness.session.query(&crate::protocol::Query::Playlist {}) {
        crate::protocol::QueryResult::Playlist { playlist } => {
            assert_eq!(
                playlist
                    .items
                    .iter()
                    .map(|item| item.source.location.as_str())
                    .collect::<Vec<_>>(),
                vec![retained_key.as_str()]
            );
            assert_eq!(playlist.current_index, None);
        }
        other => panic!("unexpected playlist reply: {other:?}"),
    }
}

#[test]
fn automatic_repeat_preserves_removal_guard_until_explicit_reopen() {
    let root = unique_temp_dir("okp-session-history-auto-guard");
    let media = root.path().join("loop.mkv");
    fs::write(&media, b"media").unwrap();
    let media_key = media.to_string_lossy().into_owned();
    let data = root.path().join("data");
    let harness = playing(&data, &media_key);
    let _ = harness.dispatch(Command::SetPaused { paused: true });
    assert!(harness.saved(&media_key).is_some());

    // Turn repeat-one on, then remove the active item from history.
    let _ = harness.dispatch(Command::Playlist {
        action: crate::protocol::PlaylistAction::SetRepeat {
            mode: crate::protocol::RepeatMode::One,
        },
    });
    assert_eq!(
        harness.act(HistoryAction::Remove {
            source: MediaSource {
                kind: SourceKind::Local,
                location: media_key.clone(),
                path_bytes: None
            },
        }),
        HistoryActionResult::Done {}
    );
    assert!(harness.saved(&media_key).is_none());

    // Reaching EOF automatically restarts the same item: removal suppression must survive.
    harness.publish(
        |_| {},
        vec![MpvEvent::EndFile {
            reason: EndFileReason::Eof,
            path: None,
            diagnostic_messages: vec![],
            last_duration: None,
        }],
    );
    harness.load(600.0, vec![]);
    harness.play_to(180.0);
    let _ = harness.dispatch(Command::SetPaused { paused: true });
    assert!(
        harness.saved(&media_key).is_none(),
        "automatic repeat must not resurrect a removed item"
    );

    // An explicit user open lifts the suppression guard.
    harness.open(&media_key);
    harness.load(600.0, vec![]);
    harness.play_to(110.0);
    let _ = harness.dispatch(Command::SetPaused { paused: true });
    assert_eq!(
        harness.saved(&media_key).map(|entry| entry.position),
        Some(110.0)
    );
}

#[test]
fn command_registry_tracks_private_session_state() {
    let root = unique_temp_dir("okp-session-history-cmd-private");
    let harness = Harness::new(&root.path().join("data"));
    let query_private_row =
        || match harness
            .session
            .query(&crate::protocol::Query::CommandRegistry {
                fullscreen: false,
                mini_player: false,
            }) {
            crate::protocol::QueryResult::CommandRegistry { commands } => commands
                .into_iter()
                .find(|row| row.id == "private-session")
                .expect("private-session command exists"),
            other => panic!("unexpected command registry reply: {other:?}"),
        };

    let off = query_private_row();
    assert!(!off.checked);
    assert_eq!(off.label, "Private session: Off");

    assert_eq!(
        harness.act(HistoryAction::SetPrivate { enabled: true }),
        HistoryActionResult::Done {}
    );
    let on = query_private_row();
    assert!(on.checked);
    assert_eq!(on.label, "Private session: On");
}

#[test]
fn remembered_file_choices_keep_existing_tracks_and_filter_invalid_values() {
    let preferences = Preferences {
        audio_enabled: Some(false),
        subtitle_enabled: Some(true),
        subtitle_track_id: Some(3),
        secondary_subtitle_enabled: Some(true),
        secondary_subtitle_track_id: Some(3),
        speed: Some(1.5),
        audio_delay: Some(0.25),
        subtitle_delay: Some(f64::NAN),
        volume: Some(80.0),
        ..Preferences::default()
    };
    let plan = FileChoices::for_loaded_file(&preferences, |kind, id| {
        kind == CoreTrackKind::Subtitle && id == 3
    });
    assert_eq!(plan.audio, Some(None));
    assert_eq!(plan.subtitle, Some(Some(3)));
    assert_eq!(plan.secondary_subtitle, None);
    assert_eq!(plan.speed, Some(1.5));
    assert_eq!(plan.audio_delay, Some(0.25));
    assert_eq!(plan.subtitle_delay, None);
    assert_eq!(
        FileChoices::for_loaded_file(&preferences, |_, _| false).subtitle,
        None
    );
}

/// Missing files are listed on their own, moved with their position, and removed
/// together, while an entry on a drive that is not connected stays.
#[cfg(unix)]
#[test]
fn missing_files_can_be_found_or_removed_together_and_offline_ones_stay() {
    let root = unique_temp_dir("okp-session-history-missing");
    let data = root.path().join("data");
    let path = |name: &str| root.path().join(name).to_str().unwrap().to_owned();
    let (here, moved, deleted) = (path("here.mkv"), path("old/moved.mkv"), path("deleted.mkv"));
    let found = path("moved.mkv");
    let offline = "/Volumes/okp-not-connected/film.mkv";
    let stream = "https://example.com/talk.mp4";
    fs::write(&here, b"x").unwrap();
    fs::write(&found, b"x").unwrap();
    seed(
        &data,
        &[
            (&here, 20.0, 100.0),
            (&moved, 57.0, 100.0),
            // Opened once from its new place: the further position must win.
            (&found, 2.0, 100.0),
            (&deleted, 30.0, 100.0),
            (offline, 40.0, 100.0),
            (stream, 50.0, 100.0),
        ],
    );
    let harness = Harness::new(&data);
    let query = |query| match harness
        .session
        .query(&crate::protocol::Query::History { query })
    {
        crate::protocol::QueryResult::History { result } => result,
        answer => panic!("unexpected history answer: {answer:?}"),
    };
    let count = || match query(HistoryQuery::Missing {}) {
        HistoryQueryResult::Missing { count } => count,
        answer => panic!("unexpected missing answer: {answer:?}"),
    };
    let listed = |missing| match query(HistoryQuery::Timeline {
        search: String::new(),
        utc_offset_seconds: 0,
        limit: 20,
        category: None,
        remote: Vec::new(),
        missing,
    }) {
        HistoryQueryResult::Page { sections, .. } => sections
            .into_iter()
            .flat_map(|section| section.entries)
            .collect::<Vec<_>>(),
        answer => panic!("unexpected timeline: {answer:?}"),
    };
    let local = |location: &str| MediaSource {
        kind: SourceKind::Local,
        location: location.to_owned(),
        path_bytes: None,
    };

    // The disk is looked at in the background, never by the question itself.
    let settles_at = |expected| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while count() != expected {
            assert!(Instant::now() < deadline, "still {} missing", count());
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    settles_at(2);
    let missing = listed(true);
    assert_eq!(missing.len(), 2);
    assert!(missing.iter().all(|entry| {
        entry.available == Some(false)
            && entry.offline.is_none()
            && entry.source.location != offline
    }));
    // Its drive has a thread of its own.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let all = listed(false);
        let away = all.iter().find(|e| e.source.location == offline).unwrap();
        if (away.available, away.offline) == (Some(false), Some(true)) {
            break;
        }
        assert!(Instant::now() < deadline, "not offline: {away:?}");
        std::thread::sleep(Duration::from_millis(5));
    }

    assert!(matches!(
        harness.act(HistoryAction::Relocate {
            source: local(&moved),
            to: local(&path("nowhere.mkv")),
        }),
        HistoryActionResult::Failed { .. }
    ));
    assert_eq!(
        harness.act(HistoryAction::Relocate {
            source: local(&moved),
            to: local(&found),
        }),
        HistoryActionResult::Done {}
    );
    assert_eq!(harness.saved(&moved), None);
    assert_eq!(harness.saved(&found).map(|e| e.position), Some(57.0));
    assert_eq!(count(), 1);

    let text = path("notes.txt");
    fs::write(&text, b"x").unwrap();
    assert!(matches!(
        harness.act(HistoryAction::Relocate {
            source: local(&deleted),
            to: local(&text),
        }),
        HistoryActionResult::Failed { .. }
    ));
    assert!(harness.saved(&deleted).is_some() && harness.saved(&text).is_none());

    // While the user reads the question one confirmed file comes back and another,
    // which the question never named, goes away.
    let remove = |locations: &[&str]| {
        harness.act(HistoryAction::RemoveMissing {
            sources: locations.iter().map(|location| local(location)).collect(),
        })
    };
    fs::write(&deleted, b"x").unwrap();
    fs::remove_file(&here).unwrap();
    assert_eq!(remove(&[&deleted]), HistoryActionResult::Unchanged {});
    assert!(harness.saved(&deleted).is_some() && harness.saved(&here).is_some());
    fs::remove_file(&deleted).unwrap();
    assert_eq!(
        remove(&[&deleted, offline, stream, "/never/listed.mkv"]),
        HistoryActionResult::Done {}
    );
    fs::write(&here, b"x").unwrap();
    assert_eq!(harness.saved(&deleted), None);
    for kept in [here.as_str(), found.as_str(), offline, stream] {
        assert!(harness.saved(kept).is_some(), "{kept}");
    }
    settles_at(0);
    assert_eq!(remove(&[&deleted]), HistoryActionResult::Unchanged {});
}

/// A disk that answers only after the clean-up has given up: the late answer removes
/// nothing, neither when it arrives nor with the next save.
#[test]
fn a_late_answer_from_the_disk_removes_nothing() {
    static RELEASED: AtomicBool = AtomicBool::new(false);
    static ANSWERED: AtomicBool = AtomicBool::new(false);
    fn sleeping_disk(_: &str) -> Option<missing::Verdict> {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !RELEASED.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        ANSWERED.store(true, Ordering::Release);
        Some(missing::Verdict::Gone)
    }

    let root = unique_temp_dir("okp-session-history-late-disk");
    let film = "/media/late/film.mkv";
    seed(root.path(), &[(film, 30.0, 100.0)]);
    let mut history = SessionHistory::with_store(HistoryStore::open(root.path()));
    history.missing = MissingFiles::with_check(sleeping_disk);
    let harness = Harness::with_history(history, root.path());

    // Until the disk answers the file is not called missing.
    let crate::protocol::QueryResult::History {
        result: HistoryQueryResult::Page { sections, .. },
    } = harness.session.query(&crate::protocol::Query::History {
        query: HistoryQuery::Timeline {
            search: String::new(),
            utc_offset_seconds: 0,
            limit: 20,
            category: None,
            remote: Vec::new(),
            missing: false,
        },
    })
    else {
        panic!("unexpected timeline")
    };
    let row = &sections[0].entries[0];
    assert_eq!((row.available, row.offline), (None, None));

    let asked = Instant::now();
    let reply = harness.act(HistoryAction::RemoveMissing {
        sources: vec![MediaSource {
            kind: SourceKind::Local,
            location: film.to_owned(),
            path_bytes: None,
        }],
    });
    assert!(
        matches!(reply, HistoryActionResult::Failed { .. }),
        "{reply:?}"
    );
    assert!(
        asked.elapsed() < Duration::from_secs(5),
        "the window waited"
    );

    RELEASED.store(true, Ordering::Release);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ANSWERED.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline, "the disk never answered");
        std::thread::sleep(Duration::from_millis(2));
    }
    std::thread::sleep(Duration::from_millis(100));
    // Something else is saved after the answer has arrived.
    harness.act(HistoryAction::SetContinueHidden {
        source: MediaSource {
            kind: SourceKind::Local,
            location: film.to_owned(),
            path_bytes: None,
        },
        hidden: true,
    });
    assert_eq!(harness.saved(film).map(|entry| entry.position), Some(30.0));
}

/// #1674: Find File looks at the chosen file with the session locked. Its drive may stop to answer
/// just then, or fail, and that is no word about the file.
#[test]
fn find_file_waits_for_a_silent_drive_no_longer_than_a_clean_up() {
    static RELEASED: AtomicBool = AtomicBool::new(false);
    fn disk(file: &Path) -> Option<bool> {
        if file.starts_with("/silent") {
            let deadline = Instant::now() + crate::WAIT_LIMIT;
            while !RELEASED.load(Ordering::Acquire) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        (!file.starts_with("/failing")).then(|| !file.starts_with("/gone"))
    }

    let root = unique_temp_dir("okp-session-history-find-file");
    let film = "/media/old/film.mkv";
    seed(root.path(), &[(film, 30.0, 100.0)]);
    let mut history = SessionHistory::with_store(HistoryStore::open(root.path()));
    history.missing.look_at_chosen = disk;
    let harness = Harness::with_history(history, root.path());
    let find = |to: &str| {
        harness.act(HistoryAction::Relocate {
            source: MediaSource::local(Path::new(film)),
            to: MediaSource::local(Path::new(to)),
        })
    };
    let failed = |message: &str| HistoryActionResult::Failed {
        message: message.to_owned(),
    };
    let silent = failed("The disk of the chosen file did not answer.");
    // Twice: the first look still hangs, and the next one is not refused for that.
    for _ in 0..2 {
        assert_eq!(find("/silent/film.mkv"), silent);
        assert!(!RELEASED.load(Ordering::Acquire));
    }
    assert_eq!(find("/failing/film.mkv"), silent);
    assert_eq!(
        find("/gone/film.mkv"),
        failed("The chosen file is not there.")
    );
    let text = failed("The chosen file is not a video or audio file.");
    assert_eq!(find("/silent/notes.txt"), text, "told by its name alone");
    assert_eq!(harness.saved(film).map(|entry| entry.position), Some(30.0));

    // A file on another drive is found meanwhile.
    assert_eq!(find("/new/film.mkv"), HistoryActionResult::Done {});
    let moved = harness.saved("/new/film.mkv").map(|entry| entry.position);
    assert_eq!((harness.saved(film).is_none(), moved), (true, Some(30.0)));
    RELEASED.store(true, Ordering::Release);
}

/// #1674: the drive went away or failed between the question and the answer. Its files are not back.
#[test]
fn a_clean_up_says_that_the_files_are_back_only_when_they_are() {
    fn disk(key: &str) -> Option<missing::Verdict> {
        match key {
            _ if key.contains("/away/") => Some(missing::Verdict::Offline),
            _ if key.contains("/failing/") => None,
            _ if key.contains("/gone/") => Some(missing::Verdict::Gone),
            _ => Some(missing::Verdict::Present),
        }
    }

    let root = unique_temp_dir("okp-session-history-in-doubt");
    let [away, failing, gone, back] =
        ["/away", "/failing", "/gone", "/back"].map(|folder| format!("/media{folder}/film.mkv"));
    let films = [&away, &failing, &gone, &back].map(|film| (film.as_str(), 30.0, 100.0));
    seed(root.path(), &films);
    let mut history = SessionHistory::with_store(HistoryStore::open(root.path()));
    history.missing = MissingFiles::with_check(disk);
    let harness = Harness::with_history(history, root.path());
    let remove = |films: &[&String]| {
        harness.act(HistoryAction::RemoveMissing {
            sources: films
                .iter()
                .map(|film| MediaSource::local(Path::new(film)))
                .collect(),
        })
    };
    let kept = HistoryActionResult::Failed {
        message: "it is not certain that these files are gone; nothing was removed".to_owned(),
    };
    assert_eq!(remove(&[&back]), HistoryActionResult::Unchanged {});
    for films in [&[&away][..], &[&failing], &[&back, &away]] {
        assert_eq!(remove(films), kept, "{films:?}");
    }
    assert_eq!(remove(&[&away, &gone, &back]), HistoryActionResult::Done {});
    for (film, stays) in [
        (&away, true),
        (&failing, true),
        (&gone, false),
        (&back, true),
    ] {
        assert_eq!(harness.saved(film).is_some(), stays, "{film}");
    }
}

/// The drive of one film does not answer. History opens and is searched all the same, with every
/// row as it was, and what the drive says later changes its row.
#[test]
fn history_does_not_wait_for_a_silent_drive() {
    static RELEASED: AtomicBool = AtomicBool::new(false);
    const SILENT: &str = "/okp-silent/evening.mkv";
    fn disk(key: &str) -> Option<missing::Verdict> {
        let deadline = Instant::now() + Duration::from_secs(20);
        while key == SILENT && !RELEASED.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        Some(missing::Verdict::Gone)
    }

    let root = unique_temp_dir("okp-session-history-silent-drive");
    // Asked about after the silent one, which would hold a common thread up.
    let near = "/private/okp-nobody/morning.mkv";
    seed(root.path(), &[(SILENT, 30.0, 100.0), (near, 40.0, 100.0)]);
    let mut history = SessionHistory::with_store(HistoryStore::open(root.path()));
    history.missing = MissingFiles::with_places(disk, &["/", "/okp-silent"]);
    let harness = Harness::with_history(history, root.path());
    let timeline = |search: &str| HistoryQuery::Timeline {
        search: search.to_owned(),
        utc_offset_seconds: 0,
        limit: 20,
        category: None,
        remote: Vec::new(),
        missing: false,
    };
    let window = |search: &str| HistoryQuery::PageWindow {
        search: search.to_owned(),
        utc_offset_seconds: 0,
        limit: 20,
    };
    // Whether the film can be opened and where, as far as the page says.
    let film = |query: HistoryQuery, location: &str| {
        let asked = Instant::now();
        let answer = harness
            .session
            .query(&crate::protocol::Query::History { query });
        assert!(asked.elapsed() < Duration::from_secs(5), "the page waited");
        let crate::protocol::QueryResult::History {
            result: HistoryQueryResult::Page { sections, .. },
        } = answer
        else {
            panic!("unexpected page: {answer:?}")
        };
        let mut rows = sections.iter().flat_map(|section| &section.entries);
        let row = rows.find(|row| row.source.location == location);
        let row = row.unwrap_or_else(|| panic!("{location} is not listed: {sections:?}"));
        (row.available, row.resume_from)
    };
    for query in [
        timeline(""),
        timeline("evening"),
        window(""),
        window("evening"),
    ] {
        assert_eq!(film(query, SILENT), (None, Some(30.0)));
    }

    let changes = |what: &str| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let _ = harness.session.snapshot();
            if harness.history_events().contains(&HistoryEvent::Changed {}) {
                return;
            }
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    // Another drive answers meanwhile.
    changes("the other drive waits for the silent one");
    for query in [timeline(""), window("")] {
        assert_eq!(film(query.clone(), near), (Some(false), None));
        assert_eq!(film(query, SILENT), (None, Some(30.0)));
    }

    // So soon after the last report this one waits, and nothing but the session itself brings it.
    let (wake, woken) = std::sync::mpsc::channel();
    harness.session.set_wakeup(Some(Box::new(move || {
        let _ = wake.send(());
    })));
    harness.history_events();
    RELEASED.store(true, Ordering::Release);
    loop {
        let heard = woken.recv_timeout(Duration::from_secs(10));
        heard.expect("nobody heard what the drive has said");
        if harness.history_events().contains(&HistoryEvent::Changed {}) {
            break;
        }
    }
    for query in [timeline(""), window("")] {
        assert_eq!(film(query, SILENT), (Some(false), None));
    }
}

/// A film that was gone is back, and plays or was found by the viewer. Its row says so, although its
/// drive has not answered yet.
#[test]
fn a_film_that_plays_or_was_found_is_not_missing_in_history() {
    static SILENT: AtomicBool = AtomicBool::new(false);
    fn disk(_: &str) -> Option<missing::Verdict> {
        let deadline = Instant::now() + Duration::from_secs(5);
        while SILENT.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        Some(missing::Verdict::Gone)
    }

    let root = unique_temp_dir("okp-session-history-back");
    let film = root.path().join("back.mkv");
    let (film, old) = (film.to_str().unwrap(), "/Users/okp-nobody/old.mkv");
    seed(root.path(), &[(film, 30.0, 100.0), (old, 60.0, 100.0)]);
    let mut history = SessionHistory::with_store(HistoryStore::open(root.path()));
    history.missing = MissingFiles::with_check(disk);
    let harness = Harness::with_history(history, root.path());
    // Each of the two asks the disk itself.
    let available = |timeline: bool| {
        let query = if timeline {
            HistoryQuery::Timeline {
                search: String::new(),
                utc_offset_seconds: 0,
                limit: 20,
                category: None,
                remote: Vec::new(),
                missing: false,
            }
        } else {
            HistoryQuery::PageWindow {
                search: String::new(),
                utc_offset_seconds: 0,
                limit: 20,
            }
        };
        match harness
            .session
            .query(&crate::protocol::Query::History { query })
        {
            crate::protocol::QueryResult::History {
                result: HistoryQueryResult::Page { sections, .. },
            } => {
                let mut rows = sections.iter().flat_map(|section| &section.entries);
                let row = rows.find(|row| row.source.location == film);
                row.expect("the film is listed").available
            }
            answer => panic!("unexpected page: {answer:?}"),
        }
    };
    let gone = |timeline| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while available(timeline).is_none() {
            assert!(Instant::now() < deadline, "not marked, timeline {timeline}");
            std::thread::sleep(Duration::from_millis(2));
        }
        SILENT.store(true, Ordering::Release);
    };
    for timeline in [true, false] {
        gone(timeline);
        harness.open(film);
        harness.load(100.0, Vec::new());
        assert_eq!(available(timeline), None, "timeline {timeline}");
        SILENT.store(false, Ordering::Release);
    }
    fs::write(film, b"media").unwrap();
    gone(true);
    let source = |path: &str| local(Path::new(path));
    let found = harness.act(HistoryAction::Relocate {
        source: source(old),
        to: source(film),
    });
    assert_eq!(found, HistoryActionResult::Done {});
    assert_eq!(available(true), None, "Find File");
    SILENT.store(false, Ordering::Release);
}

fn local(path: &Path) -> MediaSource {
    MediaSource {
        kind: SourceKind::Local,
        location: path.to_string_lossy().into_owned(),
        path_bytes: None,
    }
}

/// Episodes 1 to 3. The third one has a place in History, and was watched on in a private session
/// that is over.
fn an_episode_seen_in_private(root: &Path, removed: bool) -> (Harness, [PathBuf; 3]) {
    let episodes = [1, 2, 3].map(|number| root.join(format!("episode-{number}.mkv")));
    for episode in &episodes {
        fs::write(episode, b"media").unwrap();
    }
    let data = root.join("data");
    seed(&data, &[(&episodes[2].to_string_lossy(), 1200.0, 7200.0)]);
    let harness = Harness::new(&data);
    harness.act(HistoryAction::SetPrivate { enabled: true });
    harness.open(&episodes[2].to_string_lossy());
    harness.load(7200.0, vec![]);
    harness.play_to(2400.0);
    if removed {
        let source = local(&episodes[2]);
        assert_eq!(
            harness.act(HistoryAction::Remove { source }),
            HistoryActionResult::Done {}
        );
    }
    harness.act(HistoryAction::SetPrivate { enabled: false });
    (harness, episodes)
}

/// `episodes` as one queue. The first one plays to its end, and the queue moves on.
fn one_follows_the_other(harness: &Harness, episodes: &[PathBuf], after_the_open: impl Fn()) {
    let _ = harness.dispatch(Command::Playlist {
        action: crate::protocol::PlaylistAction::Open {
            sources: episodes.iter().map(|episode| local(episode)).collect(),
            subtitles: vec![],
        },
    });
    harness.load(7200.0, vec![]);
    after_the_open();
    harness.publish(|_| {}, vec![end_of_file(vec![])]);
    assert_eq!(opened(harness), local(&episodes[1]), "the next one opens");
}

fn opened(harness: &Harness) -> MediaSource {
    let Command::Open { source, .. } = harness.last_open() else {
        unreachable!("an open");
    };
    source
}

fn watches_on(harness: &Harness, position: f64) {
    harness.load(7200.0, vec![]);
    harness.play_to(position);
    let _ = harness.dispatch(Command::Close {});
}

#[test]
fn an_ordinary_queue_that_comes_to_a_file_seen_in_private_keeps_it_from_the_place_before() {
    let root = unique_temp_dir("okp-session-history-reached");
    let (harness, episodes) = an_episode_seen_in_private(root.path(), false);
    let key = episodes[2].to_string_lossy();
    one_follows_the_other(&harness, &episodes[1..], || ());
    assert_eq!(resume_of(&harness.last_open()), Some(1200.0));
    watches_on(&harness, 3000.0);
    assert_eq!(harness.saved(&key).unwrap().position, 3000.0);
}

#[test]
fn a_file_removed_from_history_stays_out_when_a_queue_comes_to_it_after_a_private_session() {
    let root = unique_temp_dir("okp-session-history-reached-removed");
    let (harness, episodes) = an_episode_seen_in_private(root.path(), true);
    let key = episodes[2].to_string_lossy();
    one_follows_the_other(&harness, &episodes[1..], || ());
    assert_eq!(resume_of(&harness.last_open()), None);
    watches_on(&harness, 3000.0);
    assert_eq!(harness.saved(&key), None);

    // Nor does an open in a private session bring it back for the next queue.
    harness.act(HistoryAction::SetPrivate { enabled: true });
    harness.open(&key);
    watches_on(&harness, 3000.0);
    harness.act(HistoryAction::SetPrivate { enabled: false });
    one_follows_the_other(&harness, &episodes[1..], || ());
    watches_on(&harness, 3000.0);
    assert_eq!(harness.saved(&key), None);

    harness.open(&key);
    watches_on(&harness, 3000.0);
    assert_eq!(harness.saved(&key).unwrap().position, 3000.0);
}

#[test]
fn a_queue_of_a_private_session_that_plays_on_after_it_keeps_its_files_out() {
    let root = unique_temp_dir("okp-session-history-reached-private");
    let (harness, episodes) = an_episode_seen_in_private(root.path(), false);
    let key = episodes[2].to_string_lossy();
    one_follows_the_other(&harness, &episodes[1..], || {
        for enabled in [true, false] {
            harness.act(HistoryAction::SetPrivate { enabled });
        }
    });
    watches_on(&harness, 3000.0);
    assert_eq!(harness.saved(&key).unwrap().position, 1200.0);
}

#[test]
fn only_a_file_that_another_one_leads_to_and_that_loads_loses_the_mark_of_a_private_session() {
    use HistoryOpenIntent::{Automatic, Explicit, QueueAdvance};
    let film = PlaylistItem::Local("/media/film.mkv".into());
    let before = PlaylistItem::Local("/media/before.mkv".into());
    // What happens after an ordinary film has played, and whether the mark is left.
    type Then = fn(&mut SessionHistory, &PlaylistItem, &mut Coalescer);
    fn loads(history: &mut SessionHistory, queue: &mut Coalescer) {
        let loaded = EngineReport {
            loaded: true,
            status: PlaybackStatus::Playing,
            time_pos: Some(0.0),
            arriving: None,
            duration: Some(7200.0),
            end_reason: None,
            end_failed: false,
            title: None,
        };
        let _ = history.observe(loaded, queue, Instant::now());
    }
    /// A song is played over the film, and the film comes back as the shell brings it back.
    fn a_song_comes_and_goes(
        history: &mut SessionHistory,
        film: &PlaylistItem,
        queue: &mut Coalescer,
        change: impl FnOnce(&mut OpenedAs),
    ) {
        let mut opened = history.opened_as().expect("the film is followed");
        history.open_dispatched(
            PlaylistItem::Local("/media/song.flac".into()),
            true,
            Explicit,
        );
        loads(history, queue);
        let marks = history.store().marks(film);
        history.open_dispatched(film.clone(), true, Explicit);
        history.store.restore_marks(film, marks);
        change(&mut opened);
        history.returned_as(&opened);
    }
    let ways: [(&str, bool, Then); 14] = [
        (
            "the engine refuses another one before the song",
            false,
            |history, film, queue| {
                history.open_dispatched(film.clone(), true, QueueAdvance);
                let gone = PlaylistItem::Local("/media/gone.mkv".into());
                history.open_dispatched(gone, false, Explicit);
                a_song_comes_and_goes(history, film, queue, |_| {});
                loads(history, queue);
            },
        ),
        (
            "a song plays over it before it loads",
            false,
            |history, film, queue| {
                history.open_dispatched(film.clone(), true, QueueAdvance);
                a_song_comes_and_goes(history, film, queue, |_| {});
                assert!(history.store().marks(film).private, "it has not loaded");
                loads(history, queue);
            },
        ),
        (
            "its queue became private under the song",
            true,
            |history, film, queue| {
                history.open_dispatched(film.clone(), true, QueueAdvance);
                a_song_comes_and_goes(history, film, queue, OpenedAs::in_private_queue);
                loads(history, queue);
            },
        ),
        (
            "it comes back in a private session",
            true,
            |history, film, queue| {
                history.open_dispatched(film.clone(), true, QueueAdvance);
                let opened = history.opened_as().unwrap();
                history.act(&HistoryAction::SetPrivate { enabled: true }, queue);
                history.open_dispatched(film.clone(), true, Explicit);
                history.returned_as(&opened);
                history.act(&HistoryAction::SetPrivate { enabled: false }, queue);
                loads(history, queue);
            },
        ),
        (
            "another film comes back in its place",
            true,
            |history, film, queue| {
                history.open_dispatched(PlaylistItem::Local("/a.mkv".into()), true, QueueAdvance);
                let opened = history.opened_as().unwrap();
                history.open_dispatched(film.clone(), true, Automatic);
                history.returned_as(&opened);
                loads(history, queue);
            },
        ),
        ("it follows", false, |history, film, queue| {
            history.open_dispatched(film.clone(), true, QueueAdvance);
            loads(history, queue);
        }),
        ("it has not loaded", true, |history, film, _| {
            history.open_dispatched(film.clone(), true, QueueAdvance);
        }),
        ("it was refused", true, |history, film, queue| {
            history.open_dispatched(film.clone(), false, QueueAdvance);
            loads(history, queue);
        }),
        (
            "its stream was asked for once more",
            false,
            |history, film, queue| {
                history.open_dispatched(film.clone(), true, QueueAdvance);
                history.open_dispatched(film.clone(), true, Automatic);
                loads(history, queue);
            },
        ),
        (
            "it opens on its own, and not in its turn",
            true,
            |history, film, queue| {
                history.open_dispatched(film.clone(), true, Automatic);
                loads(history, queue);
            },
        ),
        ("the same film repeats", true, |history, film, queue| {
            history.open_dispatched(film.clone(), true, Automatic);
            loads(history, queue);
            history.open_dispatched(film.clone(), true, QueueAdvance);
            loads(history, queue);
        }),
        (
            "a private session begins first",
            true,
            |history, film, queue| {
                history.open_dispatched(film.clone(), true, QueueAdvance);
                for enabled in [true, false] {
                    history.act(&HistoryAction::SetPrivate { enabled }, queue);
                }
                loads(history, queue);
            },
        ),
        (
            "its queue turns out to be private",
            true,
            |history, film, queue| {
                history.open_dispatched(film.clone(), true, QueueAdvance);
                history.suppress_guest_item(film);
                loads(history, queue);
            },
        ),
        ("the viewer opens it", false, |history, film, _| {
            history.open_dispatched(film.clone(), true, Explicit);
        }),
    ];
    for (way, marked, then) in ways {
        let mut history = SessionHistory::with_store(HistoryStore::in_memory());
        let mut queue = Coalescer::new();
        history.act(&HistoryAction::SetPrivate { enabled: true }, &mut queue);
        history.open_dispatched(film.clone(), true, Explicit);
        loads(&mut history, &mut queue);
        history.act(&HistoryAction::SetPrivate { enabled: false }, &mut queue);
        history.open_dispatched(before.clone(), true, Explicit);
        loads(&mut history, &mut queue);
        assert!(history.store().marks(&film).private);
        then(&mut history, &film, &mut queue);
        assert_eq!(history.store().marks(&film).private, marked, "{way}");
    }
}

#[test]
fn a_row_with_a_start_time_in_a_queue_of_a_private_session_leaves_no_trace_after_it() {
    let root = unique_temp_dir("okp-session-history-guest-start");
    let film = root.path().join("film.mkv");
    fs::write(&film, b"media").unwrap();
    let page = "https://media.example/talk.mp4";
    for private in [true, false] {
        let harness = Harness::new(&root.path().join(format!("data-{private}")));
        harness.act(HistoryAction::SetPrivate { enabled: private });
        let mut row = local(&film);
        row.kind = SourceKind::Url;
        row.location = format!("{page}#t=90");
        let _ = harness.dispatch(Command::Playlist {
            action: crate::protocol::PlaylistAction::Open {
                sources: vec![local(&film), row],
                subtitles: vec![],
            },
        });
        harness.load(7200.0, vec![]);
        harness.act(HistoryAction::SetPrivate { enabled: false });
        harness.publish(|_| {}, vec![end_of_file(vec![])]);
        assert_eq!(opened(&harness).location, page);
        assert_eq!(resume_of(&harness.last_open()), Some(90.0));
        watches_on(&harness, 3000.0);
        assert_eq!(harness.saved(page).is_none(), private);
    }
}

/// Loaded paused, as the engine reports it, or playing from there.
fn waiting_report(loaded: bool, status: PlaybackStatus) -> EngineReport {
    EngineReport {
        loaded,
        status,
        time_pos: Some(0.0),
        arriving: None,
        duration: Some(300.0),
        end_reason: None,
        end_failed: false,
        title: Some(HistoryTitleUpdate::Set("A clip".to_owned())),
    }
}

#[test]
fn local_waiting_row_appears_on_play_even_before_the_first_sample() {
    use okp_core::history::HistoryOpenIntent::QueueAdvance;
    let file = PlaylistItem::Local("film.mkv".into());
    for private in [false, true] {
        for early in [false, true] {
            let mut history = SessionHistory::with_store(HistoryStore::in_memory());
            let mut queue = Coalescer::new();
            let now = Instant::now();
            history.open_dispatched(file.clone(), true, QueueAdvance);
            history.defer_restored_open();
            if !early {
                history.observe(
                    waiting_report(true, PlaybackStatus::Paused),
                    &mut queue,
                    now,
                );
            }
            assert!(!history.store().knows(&file));
            if private {
                for enabled in [true, false] {
                    history.act(&HistoryAction::SetPrivate { enabled }, &mut queue);
                }
            }
            queue.drain();
            history.play_restored(&mut queue, now);
            if early {
                assert!(!history.store().knows(&file));
                history.observe(
                    waiting_report(true, PlaybackStatus::Playing),
                    &mut queue,
                    now,
                );
            }
            assert_eq!(history.store().knows(&file), !private);
            let changed = queue.drain().into_iter().any(|event| {
                matches!(
                    event,
                    Event::History {
                        event: HistoryEvent::Changed {}
                    }
                )
            });
            assert_eq!(changed, !private);
        }
    }
}

/// A row that nobody has chosen waits for Play. Whatever happens to it before that, nothing is
/// stored, and then it is listed with its title, its length and what the viewer has set.
#[test]
fn what_waits_for_play_is_stored_when_it_plays_and_not_before() {
    use okp_core::history::HistoryOpenIntent::{Explicit, QueueAdvance};
    let clip = PlaylistItem::Url("https://media.example/clip.mp4".to_owned());
    let film = PlaylistItem::Local("/media/film.mkv".into());
    let speed = |speed: f64| Preferences {
        speed: Some(speed),
        ..Preferences::default()
    };
    for way in ["it stays", "set aside", "played early"] {
        for private_before in [false, true] {
            let mut history = SessionHistory::with_store(HistoryStore::in_memory());
            let mut queue = Coalescer::new();
            let now = Instant::now();
            let entry = |history: &SessionHistory| {
                history
                    .store()
                    .document()
                    .files
                    .get(&clip.history_key())
                    .cloned()
            };
            if private_before {
                history.store.suppress_private(&clip);
            }
            history.open_dispatched(clip.clone(), true, QueueAdvance);
            history.defer_restored_open();
            if way != "played early" {
                let loaded = waiting_report(true, PlaybackStatus::Paused);
                history.observe(loaded, &mut queue, now);
            }
            history.record_choice(speed(1.25), now);
            history.record_secondary_subtitle(Some(2), now);
            let turned = okp_core::video_geometry::VideoGeometry::default();
            history.record_video_geometry(turned, now);
            if way == "set aside" {
                let opened = history.opened_as().unwrap();
                history.open_dispatched(film.clone(), true, Explicit);
                let marks = history.store().marks(&clip);
                history.open_dispatched(clip.clone(), true, Explicit);
                history.restore_marks(&clip, marks);
                history.returned_as(&opened);
                let loaded = waiting_report(true, PlaybackStatus::Paused);
                let applied = history.observe(loaded, &mut queue, now).apply;
                let speed = applied.and_then(|choices| choices.speed);
                assert_eq!(speed, Some(1.25), "it is as the viewer left it");
            }
            history.save_progress(&mut queue, now);
            assert!(history.awaiting_play(), "{way}");
            assert_eq!(entry(&history), None, "{way}: nobody has played it");
            assert!(!history.store().is_dirty());
            assert_eq!(history.store().marks(&clip).private, private_before);
            assert!(!history.keeps_pictures_of(&clip), "{way}");
            queue.drain();

            history.play_restored(&mut queue, now);
            if way == "played early" {
                assert_eq!(entry(&history), None, "it has not loaded yet");
                let loaded = waiting_report(true, PlaybackStatus::Playing);
                history.observe(loaded, &mut queue, now);
            }
            let listed = entry(&history).unwrap_or_else(|| panic!("{way} {private_before}"));
            assert_eq!(listed.title.as_deref(), Some("A clip"), "{way}");
            assert_eq!(listed.duration, 300.0, "{way}");
            assert_eq!(listed.preferences.speed, Some(1.25), "{way}");
            assert_eq!(listed.preferences.secondary_subtitle_track_id, Some(2));
            assert_eq!(listed.preferences.video_geometry, Some(turned));
            assert!(history.keeps_pictures_of(&clip), "{way}");
            let told = queue.drain().into_iter().any(|event| {
                matches!(
                    event,
                    Event::History {
                        event: HistoryEvent::Changed {}
                    }
                )
            });
            assert!(told, "{way}: an open History page shows it at once");
        }
    }
}

/// History has it already, so its picture is no trace of what waits.
#[test]
fn a_waiting_row_that_history_lists_keeps_its_pictures() {
    let film = PlaylistItem::Local("/media/film.mkv".into());
    let mut history = SessionHistory::with_store(HistoryStore::in_memory());
    let title = HistoryTitleUpdate::Preserve;
    let store = &mut history.store;
    store.record_source_with_title(&film, 60.0, 300.0, false, false, title);
    history.open_dispatched(film.clone(), true, HistoryOpenIntent::Automatic);
    history.defer_restored_open();
    assert!(history.keeps_pictures_of(&film));
}

/// The viewer clicks the row that waits, in a queue that a private session has passed: the open is
/// not said to be theirs, and still nothing waits any more.
#[test]
fn an_open_of_the_waiting_row_ends_the_wait() {
    let film = PlaylistItem::Local("/media/film.mkv".into());
    let mut history = SessionHistory::with_store(HistoryStore::in_memory());
    history.open_dispatched(film.clone(), true, HistoryOpenIntent::Automatic);
    history.defer_restored_open();
    assert!(history.awaiting_play());
    let mut queue = Coalescer::new();
    let now = Instant::now();
    let loaded = || waiting_report(true, PlaybackStatus::Paused);
    history.observe(loaded(), &mut queue, now);
    let faster = Preferences {
        speed: Some(1.5),
        ..Preferences::default()
    };
    history.record_choice(faster.clone(), now);
    let _ = history.open_dispatched(film.clone(), true, HistoryOpenIntent::Automatic);
    // The second click comes before it has loaded.
    let remembered = history.open_dispatched(film.clone(), true, HistoryOpenIntent::Automatic);
    assert!(!history.awaiting_play());
    assert_eq!(remembered, Some(faster.clone()), "it goes on as chosen");
    assert!(
        history
            .store()
            .playback_preferences_for_source(&film)
            .is_none()
    );
    // The viewer thinks again before it has loaded.
    let slower = Preferences {
        speed: Some(1.25),
        ..Preferences::default()
    };
    history.record_choice(slower.clone(), now);
    let applied = history.observe(loaded(), &mut queue, now).apply;
    assert_eq!(applied, Some(slower.clone()));
    let stored = history.store().playback_preferences_for_source(&film);
    assert_eq!(stored, Some(slower));
}

/// #1655: the viewer turns a private session on and off while a row waits for Play.
#[test]
fn what_a_private_session_chose_for_a_waiting_row_is_told_to_nobody() {
    use okp_core::history::HistoryOpenIntent::{Explicit, QueueAdvance};
    let clip = PlaylistItem::Url("https://media.example/clip.mp4".to_owned());
    let speed = |speed: f64| Preferences {
        speed: Some(speed),
        ..Preferences::default()
    };
    for chosen_before in [false, true] {
        for clicked in [false, true] {
            let mut history = SessionHistory::with_store(HistoryStore::in_memory());
            let mut queue = Coalescer::new();
            let now = Instant::now();
            let loaded = || waiting_report(true, PlaybackStatus::Paused);
            let session = |history: &mut SessionHistory, queue: &mut Coalescer, enabled| {
                history.act(&HistoryAction::SetPrivate { enabled }, queue);
            };
            history.open_dispatched(clip.clone(), true, QueueAdvance);
            history.defer_restored_open();
            history.observe(loaded(), &mut queue, now);
            if chosen_before {
                history.record_choice(speed(1.25), now);
            }
            session(&mut history, &mut queue, true);
            history.record_choice(speed(1.75), now);
            history.record_secondary_subtitle(Some(2), now);
            assert!(!history.waits_with_choices());
            session(&mut history, &mut queue, false);
            assert!(!history.waits_with_choices(), "the engine still shows it");
            history.save_progress(&mut queue, now);
            let of_the_viewer = chosen_before.then(|| speed(1.25));
            if clicked {
                let applied = history.open_dispatched(clip.clone(), true, Explicit);
                assert_eq!(applied, of_the_viewer);
                history.observe(loaded(), &mut queue, now);
            } else {
                history.play_restored(&mut queue, now);
            }
            let stored = history.store().playback_preferences_for_source(&clip);
            assert_eq!(stored, of_the_viewer.filter(|_| clicked), "{chosen_before}");
        }
    }
}

/// The row was clicked, and a private session comes and goes before it has loaded.
#[test]
fn what_a_private_session_chose_for_a_clicked_row_is_not_carried_to_the_next_open() {
    use okp_core::history::HistoryOpenIntent::{Explicit, QueueAdvance};
    let clip = PlaylistItem::Url("https://media.example/clip.mp4".to_owned());
    let speed = |speed: f64| Preferences {
        speed: Some(speed),
        ..Preferences::default()
    };
    let mut history = SessionHistory::with_store(HistoryStore::in_memory());
    let mut queue = Coalescer::new();
    let now = Instant::now();
    history.open_dispatched(clip.clone(), true, QueueAdvance);
    history.defer_restored_open();
    history.record_choice(speed(1.25), now);
    history.open_dispatched(clip.clone(), true, Explicit);
    for enabled in [true, false] {
        history.act(&HistoryAction::SetPrivate { enabled }, &mut queue);
        history.record_choice(speed(1.75), now);
    }
    let applied = history.open_dispatched(clip.clone(), true, Explicit);
    assert_eq!(applied, Some(speed(1.25)));
    let loaded = waiting_report(true, PlaybackStatus::Playing);
    history.observe(loaded, &mut queue, now);
    let stored = history.store().playback_preferences_for_source(&clip);
    assert_eq!(stored, Some(speed(1.25)));
}

/// A song of an album went on in a private session. After it the viewer opens the same file from
/// History, and goes back to the album, where it is at the place of the session.
#[test]
fn a_place_reached_in_private_stays_private_when_the_same_file_was_open_in_public_meanwhile() {
    use okp_core::history::HistoryOpenIntent::Explicit;
    let book = PlaylistItem::Local("/media/book.flac".into());
    for private in [false, true] {
        let mut history = SessionHistory::with_store(HistoryStore::in_memory());
        let mut queue = Coalescer::new();
        let now = Instant::now();
        let loaded = || waiting_report(true, PlaybackStatus::Playing);
        history.open_dispatched(book.clone(), true, Explicit);
        history.observe(loaded(), &mut queue, now);
        if private {
            for enabled in [true, false] {
                history.act(&HistoryAction::SetPrivate { enabled }, &mut queue);
            }
        }
        let opened = history.opened_as().unwrap();
        history.open_dispatched(book.clone(), true, Explicit);
        history.observe(loaded(), &mut queue, now);
        assert!(
            !history.store().marks(&book).private,
            "it is open in public"
        );
        history.open_dispatched(book.clone(), true, Explicit);
        history.returned_as(&opened);
        assert_eq!(history.store().marks(&book).private, private);
    }
}

/// Something else is refused at once, so the engine still has what waits, in the player's own pause.
#[test]
fn what_waits_is_held_also_behind_a_refusal() {
    let song = PlaylistItem::Local("/media/song.flac".into());
    let other = PlaylistItem::Local("/media/other.flac".into());
    let mut history = SessionHistory::with_store(HistoryStore::in_memory());
    history.open_dispatched(song, true, HistoryOpenIntent::QueueAdvance);
    assert!(!history.is_held());
    history.hold_for_play();
    history.open_dispatched(other, false, HistoryOpenIntent::Explicit);
    assert!(history.is_held());
    history.release_hold();
    assert!(!history.is_held(), "the viewer has pressed Pause");
}

/// The queue is of a private session that is over, and a row of it waits.
#[test]
fn a_choice_in_the_queue_of_a_private_session_does_not_reach_a_public_open() {
    use okp_core::history::HistoryOpenIntent::{Automatic, Explicit};
    let film = PlaylistItem::Local("/media/film.mkv".into());
    let off = Preferences {
        subtitle_enabled: Some(false),
        ..Preferences::default()
    };
    let mut history = SessionHistory::with_store(HistoryStore::in_memory());
    let mut queue = Coalescer::new();
    let now = Instant::now();
    let loaded = || waiting_report(true, PlaybackStatus::Paused);
    history.open_dispatched(film.clone(), true, Automatic);
    history.defer_restored_open();
    history.record_choice(off.clone(), now);
    history.suppress_guest_item(&film);
    history.observe(loaded(), &mut queue, now);
    history.record_choice(off.clone(), now);
    // It is set aside under a film, and comes back.
    let opened = history.opened_as().unwrap();
    let marks = history.store().marks(&film);
    let other = PlaylistItem::Local("/media/other.mkv".into());
    history.open_dispatched(other, true, Explicit);
    history.open_dispatched(film.clone(), true, Explicit);
    history.restore_marks(&film, marks);
    history.returned_as(&opened);
    history.observe(loaded(), &mut queue, now);
    history.record_choice(off, now);
    assert_eq!(history.open_dispatched(film.clone(), true, Explicit), None);
    history.observe(loaded(), &mut queue, now);
    let stored = history.store().playback_preferences_for_source(&film);
    assert_eq!(stored, None);
}

/// The viewer clears History, or removes the row, and then plays it.
#[test]
fn play_after_a_removal_is_a_new_choice_of_what_waited() {
    let film = PlaylistItem::Local("/media/film.mkv".into());
    for removed_before in [false, true] {
        for private in [false, true] {
            let mut history = SessionHistory::with_store(HistoryStore::in_memory());
            let mut queue = Coalescer::new();
            let now = Instant::now();
            history.open_dispatched(film.clone(), true, HistoryOpenIntent::Automatic);
            if private {
                history.suppress_guest_item(&film);
            }
            if removed_before {
                history.store.suppress_source(&film);
            }
            history.defer_restored_open();
            let loaded = waiting_report(true, PlaybackStatus::Paused);
            history.observe(loaded, &mut queue, now);
            history.store.suppress_source(&film);
            history.defer_restored_open(); // it goes on waiting
            history.play_restored(&mut queue, now);
            let marks = history.store().marks(&film);
            // What is played in private says nothing about what the viewer removed.
            let removed = removed_before || private;
            assert_eq!((marks.removed, marks.private), (removed, private));
        }
    }
}

/// #1648: what History has for a file was not used, so it is not what the queue goes on with.
#[test]
fn a_file_that_a_private_session_caught_as_it_opened_passes_no_tracks_on() {
    for private in [false, true] {
        let root = unique_temp_dir("okp-session-history-caught");
        let episodes = [1, 2].map(|number| root.path().join(format!("episode-{number}.mkv")));
        for episode in &episodes {
            fs::write(episode, b"media").unwrap();
        }
        let harness = Harness::new(&root.path().join("data"));
        let second_track = Command::SelectTrack {
            kind: TrackKind::Audio,
            id: Some(2),
        };
        harness.open(&episodes[0].to_string_lossy());
        harness.load(7200.0, two_of_each());
        let _ = harness.dispatch(second_track.clone());
        let _ = harness.dispatch(Command::Close {});

        let _ = harness.dispatch(Command::Playlist {
            action: crate::protocol::PlaylistAction::Open {
                sources: episodes.iter().map(|episode| local(episode)).collect(),
                subtitles: vec![],
            },
        });
        if private {
            for enabled in [true, false] {
                harness.act(HistoryAction::SetPrivate { enabled });
            }
        }
        harness.load(7200.0, two_of_each());
        harness.publish(|_| {}, vec![end_of_file(vec![])]);
        assert_eq!(opened(&harness), local(&episodes[1]));
        let before = harness.forwarded().len();
        harness.load(7200.0, two_of_each());
        let given = harness.forwarded()[before..].contains(&second_track);
        assert_eq!(given, !private);
    }
}

/// The viewer clicked the page that waited, its lookup failed, and they press Retry.
#[test]
fn what_was_chosen_for_a_waiting_page_outlives_an_open_that_was_refused() {
    use okp_core::history::HistoryOpenIntent::{Explicit, QueueAdvance};
    let page = PlaylistItem::Url("https://media.example/clip.mp4".to_owned());
    let other = PlaylistItem::Url("https://media.example/other.mp4".to_owned());
    let speed = Preferences {
        speed: Some(1.25),
        ..Preferences::default()
    };
    // Whether a private session was on when it was chosen, is on at Retry, or comes and goes between.
    for (chosen_in_private, retry_in_private, passes) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (false, false, true),
    ] {
        let mut history = SessionHistory::with_store(HistoryStore::in_memory());
        let mut queue = Coalescer::new();
        let now = Instant::now();
        let mut private = |history: &mut SessionHistory, enabled| {
            history.act(&HistoryAction::SetPrivate { enabled }, &mut queue);
        };
        history.open_dispatched(page.clone(), true, QueueAdvance);
        history.defer_restored_open();
        if chosen_in_private {
            private(&mut history, true);
        }
        history.record_choice(speed.clone(), now);
        if chosen_in_private {
            private(&mut history, false);
        }
        history.open_dispatched(page.clone(), true, Explicit);
        if passes {
            // It chooses nothing, so what was chosen before it stays.
            private(&mut history, true);
            private(&mut history, false);
        }
        history.open_dispatched(page.clone(), false, Explicit);
        if retry_in_private {
            private(&mut history, true);
        }
        let applied = history.open_dispatched(page.clone(), true, Explicit);
        let expected = (!chosen_in_private && !retry_in_private).then(|| speed.clone());
        assert_eq!(applied, expected, "{chosen_in_private} {retry_in_private}");
    }

    // It is not given to another one.
    let mut history = SessionHistory::with_store(HistoryStore::in_memory());
    history.open_dispatched(page, true, QueueAdvance);
    history.defer_restored_open();
    history.record_choice(speed, Instant::now());
    history.open_dispatched(other.clone(), false, Explicit);
    assert_eq!(history.open_dispatched(other, true, Explicit), None);
}

/// #1762: the last look at a file that closes. The engine is not seeking any more by then.
#[test]
fn a_file_that_closes_keeps_the_place_that_was_reached() {
    let root = unique_temp_dir("okp-history-closes");
    let film = "/media/film.mkv";
    let opened = |name: &str| {
        let dir = root.path().join(name);
        fs::create_dir(&dir).unwrap();
        let harness = Harness::new(&dir);
        harness.open(film);
        harness.load(7200.0, vec![]);
        harness.play_to(600.0);
        harness
    };
    // Its server should have answered by then.
    let seek = || SeekUnderWay::since(Instant::now() - SeekUnderWay::ANSWERS_WITHIN);
    let seeks = |harness: &Harness, arriving: bool| {
        harness.publish(
            |now| {
                now.playback.time_pos = Some(3600.0);
                now.seeking = arriving;
                now.arriving = arriving.then(seek);
            },
            vec![],
        );
    };
    let place = |harness: &Harness| harness.saved(film).map(|entry| entry.position);

    // It never arrived: `seeking` alone is over.
    let harness = opened("never");
    seeks(&harness, true);
    harness.publish(|now| now.seeking = false, vec![]);
    let _ = harness.dispatch(Command::Close {});
    assert_eq!(place(&harness), Some(600.0));

    // It arrived, and the listener closes at once.
    let harness = opened("arrived");
    seeks(&harness, true);
    seeks(&harness, false);
    let _ = harness.dispatch(Command::Close {});
    assert_eq!(place(&harness), Some(3600.0));

    // The honest end after a seek.
    let harness = opened("ends");
    seeks(&harness, true);
    seeks(&harness, false);
    harness.play_to(7199.5);
    harness.publish(|_| {}, vec![end_of_file(vec![])]);
    assert!(harness.saved(film).is_some_and(|entry| entry.finished));
}

/// The clock is at the target before the picture is there. A viewer who leaves then has the target as
/// their place, but not while the film stays open and not from a server that has gone.
#[test]
fn a_viewer_who_leaves_during_a_seek_has_its_target_as_their_place() {
    let root = unique_temp_dir("okp-history-leaves");
    let film = "https://example.org/film.mp4";
    let other = "https://example.org/other.mp4";
    let limit = SeekUnderWay::ANSWERS_WITHIN;
    let seeks = |harness: &Harness, status_paused: bool, waited: Duration| {
        harness.publish(
            |now| {
                now.playback.time_pos = Some(3600.0);
                now.playback.paused = status_paused;
                now.seeking = true;
                now.arriving = Some(SeekUnderWay::since(Instant::now() - waited));
            },
            vec![],
        );
    };
    for (number, leaves) in ["close", "another", "quit"].into_iter().enumerate() {
        for paused in [false, true] {
            // The room before the limit is for a busy machine.
            for (waited, place) in [
                (Duration::ZERO, 3600.0),
                (limit - Duration::from_secs(1), 3600.0),
                (limit, 600.0),
            ] {
                let what = format!("{number}-{paused}-{}", waited.as_millis());
                let dir = root.path().join(&what);
                fs::create_dir(&dir).unwrap();
                let harness = Harness::new(&dir);
                harness.open(film);
                harness.load(7200.0, vec![]);
                harness.play_to(600.0);
                // An earlier seek has waited for longer. The last one counts.
                seeks(&harness, paused, limit * 2);
                seeks(&harness, paused, waited);
                match leaves {
                    "close" => drop(harness.dispatch(Command::Close {})),
                    "another" => harness.open(other),
                    _ => drop(harness.dispatch(Command::CloseForQuit {
                        queue_incomplete: false,
                    })),
                }
                let saved = harness.saved(film).map(|entry| entry.position);
                assert_eq!(saved, Some(place), "{leaves} {what}");
            }
        }
    }
    // The connection breaks at once: the viewer has not left.
    let dir = root.path().join("breaks");
    fs::create_dir(&dir).unwrap();
    let harness = Harness::new(&dir);
    harness.open(film);
    harness.load(7200.0, vec![]);
    harness.play_to(600.0);
    seeks(&harness, false, Duration::ZERO);
    let failed = okp_mpv::MpvEvent::EndFile {
        reason: okp_mpv::EndFileReason::Error(-13),
        path: None,
        diagnostic_messages: vec![],
        last_duration: None,
    };
    harness.publish(|_| {}, vec![failed]);
    let _ = harness.dispatch(Command::Close {});
    assert_eq!(harness.saved(film).map(|entry| entry.position), Some(600.0));
}

/// #1809: what the viewer chose for a film that waited for Play is stored nowhere, and comes with its
/// open. So it is told before the load, also when the open of another film was refused in between.
#[test]
fn what_was_chosen_while_a_film_waited_is_told_before_its_load() {
    use okp_core::history::HistoryOpenIntent::Explicit;
    let root = unique_temp_dir("okp-history-will-give");
    let mut history = SessionHistory::open(root.path());
    let film = PlaylistItem::Local("/media/film.mkv".into());
    let other = PlaylistItem::Local("/media/other.mkv".into());
    let tracks = [1, 2].map(|id| okp_mpv::Track {
        id,
        kind: okp_mpv::TrackKind::Subtitle,
        selected: false,
        external: false,
        external_filename: None,
        default: id == 1,
        forced: false,
        hearing_impaired: false,
        visual_impaired: false,
        title: None,
        lang: None,
        codec: None,
        audio_channels: None,
    });
    let given = |history: &SessionHistory, of: &PlaylistItem| {
        history.will_give(of, HandPickedTracks::default())(&tracks)
    };
    let both = [Some(Some(1)), Some(Some(2))];
    history.open_dispatched(film.clone(), true, Explicit);
    history.defer_restored_open();
    let chosen = PickedTracks {
        audio: None,
        subtitle: Some(Some(1)),
        secondary_subtitle: Some(Some(2)),
    };
    history.record_choice(chosen.into(), Instant::now());
    assert_eq!(given(&history, &film), both, "it waited");
    assert_eq!(given(&history, &other), [None, None], "another film");
    history.open_dispatched(other.clone(), false, Explicit);
    assert_eq!(given(&history, &film), both, "another one was refused");
    assert_eq!(given(&history, &other), [None, None]);
    // And that is what the open itself finds.
    let found = history.open_dispatched(film, true, Explicit).unwrap();
    let found = (found.subtitle_track_id, found.secondary_subtitle_track_id);
    assert_eq!(found, (Some(1), Some(2)));
}

#[test]
fn an_item_marked_private_after_dispatch_does_not_apply_or_announce_remembered_state_on_load() {
    use okp_core::history::HistoryOpenIntent::{Automatic, Explicit};
    use okp_core::player::PlaybackStatus;

    let mut history = ShellHistory::in_memory();
    let film = PlaylistItem::Local("/media/film.mkv".into());
    assert_eq!(history.prepare(&film, None), None);
    history.dispatched(film.clone(), true, Explicit);
    let _ = history.refresh(EngineReport {
        loaded: true,
        status: PlaybackStatus::Playing,
        duration: Some(600.0),
        ..EngineReport::default()
    });
    history.choose(Preferences {
        subtitle_enabled: Some(true),
        subtitle_track_id: Some(2),
        ..Preferences::default()
    });
    let _ = history.refresh(EngineReport {
        loaded: false,
        status: PlaybackStatus::Paused,
        time_pos: Some(120.0),
        duration: Some(600.0),
        ..EngineReport::default()
    });
    history.close();
    let _ = history.poll();

    let _ = history.prepare(&film, None);
    history.dispatched(film.clone(), true, Automatic);
    history.suppress_private(&film);
    let followed = history.refresh(EngineReport {
        loaded: true,
        status: PlaybackStatus::Playing,
        duration: Some(600.0),
        ..EngineReport::default()
    });
    assert_eq!(followed.apply, None);
    assert!(
        !history
            .poll()
            .iter()
            .any(|event| matches!(event, HistoryEvent::Resumed { .. }))
    );
}
