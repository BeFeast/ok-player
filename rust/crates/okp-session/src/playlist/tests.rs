//! The playlist's decisions without a session. The queue tests are the GTK
//! shell's `playlist_ops::queue_tests`, lifted onto the session playlist.

use super::*;
use crate::protocol::SourceKind;
use std::sync::Mutex;

const CLIP: &str = "https://clips.example/cam/C0001.MP4?token=abc";

fn local(path: &str) -> PlaylistItem {
    PlaylistItem::Local(PathBuf::from(path))
}

/// `path` as an M3U entry resolves: on Windows it gains the current drive.
fn absolute(path: &str) -> PlaylistItem {
    PlaylistItem::Local(std::path::absolute(path).expect("an absolute path"))
}

fn clip() -> PlaylistItem {
    PlaylistItem::Url(CLIP.to_owned())
}

fn source(item: &PlaylistItem) -> MediaSource {
    MediaSource::from_item(item)
}

fn accepted() -> DispatchResult {
    DispatchResult::Accepted { request_id: 1 }
}

fn quiet() -> SessionPlaylist {
    SessionPlaylist::new(Arc::new(|| {}))
}

/// A playlist playing `/media/current.mkv` within `items`.
fn playing_local(items: Vec<PlaylistItem>) -> (SessionPlaylist, PlaylistItem) {
    let current = local("/media/current.mkv");
    let mut playlist = quiet();
    playlist.list = Playlist::from_items(items, Some(&current), false);
    (playlist, current)
}

fn queue(
    playlist: &mut SessionPlaylist,
    current: Option<&PlaylistItem>,
    items: Vec<PlaylistItem>,
    mode: QueueMode,
) -> Step {
    playlist.dispatch(
        &PlaylistAction::Queue {
            sources: items.iter().map(source).collect(),
            mode,
        },
        current,
    )
}

fn applied() -> Step {
    Step::Reply(DispatchResult::Applied {})
}

fn no_op() -> Step {
    Step::Reply(DispatchResult::NoOp {})
}

/// Carry out what the playlist planned, the way the session does, and return
/// what was opened.
fn carry_out(playlist: &mut SessionPlaylist, step: Step) -> Option<PlaylistItem> {
    let Step::Open(open) = step else { return None };
    let item = open.item().clone();
    playlist.opened_with(open, &accepted());
    Some(item)
}

#[test]
fn save_m3u_writes_the_live_playlist_in_display_order() {
    let folder = tempfile::tempdir().expect("save directory");
    let destination = folder.path().join("Queue");
    let (mut playlist, current) = playing_local(vec![local("/media/current.mkv")]);
    assert_eq!(
        queue(
            &mut playlist,
            Some(&current),
            vec![clip()],
            QueueMode::Append
        ),
        applied()
    );

    let saved = playlist
        .save_m3u(destination)
        .expect("save the current playlist");
    assert_eq!(saved.path, folder.path().join("Queue.m3u"));
    assert_eq!(saved.count, 2);
    assert_eq!(
        read_m3u(&saved.path).expect("read the saved playlist"),
        vec![absolute("/media/current.mkv"), clip()]
    );
}

#[test]
fn appended_url_is_reached_by_auto_advance() {
    let (mut playlist, current) = playing_local(vec![local("/media/current.mkv")]);

    assert_eq!(
        queue(
            &mut playlist,
            Some(&current),
            vec![clip()],
            QueueMode::Append
        ),
        applied()
    );
    assert_eq!(playlist.list.items(), [local("/media/current.mkv"), clip()]);
    let state = playlist.state();
    assert_eq!(
        state.items[1].title, "C0001.MP4",
        "Up Next labels a queued clip by its file name"
    );
    assert_eq!(state.items[1].source.kind, SourceKind::Url);

    // The current file ends: auto-advance reaches the queued URL.
    playlist.end_of_file();
    let steps = playlist.poll(Some(&current));
    let [Background::Open(open)] = steps.as_slice() else {
        panic!("expected one open, got {steps:?}")
    };
    assert_eq!(open.item(), &clip());
    assert_eq!(
        open.command(),
        Command::Open {
            source: source(&clip()),
            resume_from: None,
            audio_track: None,
            subtitle_track: None,
        }
    );
    playlist.opened_with(open.clone(), &accepted());
    assert_eq!(playlist.list.current(), Some(&clip()));
    assert_eq!(playlist.list.items(), [local("/media/current.mkv"), clip()]);
}

#[test]
fn play_next_url_is_next_and_opens_when_chosen_in_up_next() {
    let (mut playlist, current) =
        playing_local(vec![local("/media/current.mkv"), local("/media/later.mkv")]);

    assert_eq!(
        queue(
            &mut playlist,
            Some(&current),
            vec![clip()],
            QueueMode::PlayNext
        ),
        applied()
    );
    assert_eq!(
        playlist.list.items(),
        [
            local("/media/current.mkv"),
            clip(),
            local("/media/later.mkv")
        ]
    );
    assert_eq!(playlist.list.peek_next(), Some(&clip()));

    let step = playlist.dispatch(&PlaylistAction::Jump { index: 1 }, Some(&current));
    assert_eq!(carry_out(&mut playlist, step), Some(clip()));
    assert_eq!(playlist.list.current_index(), Some(1));
}

#[test]
fn queue_request_reports_why_nothing_was_queued() {
    let mut idle = quiet();
    assert!(matches!(
        queue(&mut idle, None, vec![clip()], QueueMode::Append),
        Step::Reply(DispatchResult::Rejected {
            reason: RejectReason::NoActiveMedia,
            ..
        })
    ));
    assert!(idle.list.items().is_empty());

    let (mut playlist, current) = playing_local(vec![local("/media/current.mkv")]);
    assert_eq!(
        queue(
            &mut playlist,
            Some(&current),
            vec![
                local("/media/readme.txt"),
                PlaylistItem::Url("not a url".to_owned()),
            ],
            QueueMode::Append,
        ),
        no_op(),
        "nothing queueable"
    );
    // Repeats inside one request count once.
    assert_eq!(
        queue(
            &mut playlist,
            Some(&current),
            vec![clip(), clip()],
            QueueMode::Append
        ),
        applied()
    );
    for mode in [QueueMode::Append, QueueMode::PlayNext] {
        assert_eq!(
            queue(
                &mut playlist,
                Some(&current),
                vec![local("/media/current.mkv")],
                mode
            ),
            no_op(),
            "already playing"
        );
    }
    assert_eq!(
        queue(
            &mut playlist,
            Some(&current),
            vec![clip()],
            QueueMode::Append
        ),
        no_op(),
        "already queued"
    );
    assert_eq!(playlist.list.items(), [local("/media/current.mkv"), clip()]);
}

#[test]
fn only_http_urls_join_the_queue_never_engine_protocols_or_nested_requests() {
    let (mut playlist, current) = playing_local(vec![local("/media/current.mkv")]);
    let hostile = [
        "edl://clip.mp4,0,10;clip.mp4,20,10",
        "lavfi://testsrc",
        "memory://data",
        "smb://nas/share/clip.mp4",
        "rtsp://camera.example/stream",
        "ok-player://open?url=https%3A%2F%2Fclips.example%2Fa.mp4",
        "https://user@clips.example/clip.mp4",
    ];

    for mode in [QueueMode::Append, QueueMode::PlayNext] {
        for url in hostile {
            assert_eq!(
                queue(
                    &mut playlist,
                    Some(&current),
                    vec![PlaylistItem::Url(url.to_owned())],
                    mode
                ),
                no_op(),
                "{url} must not be queued ({mode:?})"
            );
        }
    }
    assert_eq!(playlist.list.items(), [local("/media/current.mkv")]);

    // A mixed request keeps the http(s) clip and drops the rest, so advancing can
    // only ever reach the clip.
    let mut request = hostile
        .map(|url| PlaylistItem::Url(url.to_owned()))
        .to_vec();
    request.insert(3, clip());
    assert_eq!(
        queue(&mut playlist, Some(&current), request, QueueMode::Append),
        applied()
    );
    assert_eq!(playlist.list.items(), [local("/media/current.mkv"), clip()]);
}

#[test]
fn local_file_requests_keep_the_menu_action_semantics() {
    let (mut playlist, current) = playing_local(vec![
        local("/media/current.mkv"),
        local("/media/queued.mkv"),
    ]);

    // Non-media entries and repeats are dropped before the queue sees them.
    assert_eq!(
        queue(
            &mut playlist,
            Some(&current),
            vec![
                local("/media/notes.txt"),
                local("/media/new.mp4"),
                local("/media/new.mp4"),
                local("/media/queued.mkv"),
                local("/media/album.flac"),
            ],
            QueueMode::Append,
        ),
        applied()
    );
    assert_eq!(
        playlist.list.items(),
        [
            local("/media/current.mkv"),
            local("/media/queued.mkv"),
            local("/media/new.mp4"),
            local("/media/album.flac"),
        ]
    );

    assert_eq!(
        queue(
            &mut playlist,
            Some(&current),
            vec![local("/media/album.flac")],
            QueueMode::PlayNext
        ),
        applied()
    );
    assert_eq!(
        playlist.list.items(),
        [
            local("/media/current.mkv"),
            local("/media/album.flac"),
            local("/media/queued.mkv"),
            local("/media/new.mp4"),
        ]
    );
    assert_eq!(playlist.list.current_index(), Some(0));
}

#[test]
fn an_end_without_an_auto_advance_target_plays_nothing() {
    let (mut playlist, current) = playing_local(vec![local("/media/current.mkv")]);
    playlist.list.set_auto_advance(false);
    playlist.end_of_file();
    assert_eq!(playlist.poll(Some(&current)), [Background::NothingNext]);

    let (mut playlist, current) =
        playing_local(vec![local("/media/first.mkv"), local("/media/current.mkv")]);
    playlist.end_of_file();
    assert_eq!(
        playlist.poll(Some(&current)),
        [Background::NothingNext],
        "the last item with repeat off"
    );
    // The flag is spent: a later poll does not advance either.
    playlist.list.set_repeat(CoreRepeatMode::All);
    assert!(playlist.poll(Some(&current)).is_empty());
}

/// #1652: the viewer went on to a file from elsewhere, and the first one went to the Trash.
#[test]
fn the_file_whose_folder_is_read_does_not_come_back_after_it_has_left() {
    let gone = local("/media/current.mkv");
    let (mut playlist, _) = playing_local(vec![gone.clone(), local("/other/next.mkv")]);
    playlist.next_job = 4;
    playlist.active = Some(ActiveJob {
        subtitles: Vec::new(),
        id: 4,
        cancel: Arc::new(AtomicBool::new(false)),
        kind: JobKind::Folder {
            file: PathBuf::from("/media/current.mkv"),
        },
        gone: Vec::new(),
        check: None,
    });
    playlist.list.set_current_index(1);
    assert!(playlist.file_left(&gone));
    let siblings = ["/media/a.mkv", "/media/current.mkv"];
    playlist.inbox.lock().unwrap().push(Finished {
        job: 4,
        outcome: Outcome::Folder {
            file: PathBuf::from("/media/current.mkv"),
            siblings: Some(siblings.iter().map(PathBuf::from).collect()),
        },
    });
    assert!(playlist.poll(None).is_empty());
    let left = [local("/media/a.mkv"), local("/other/next.mkv")];
    assert_eq!(playlist.list.items(), left);
    assert_eq!(playlist.list.current(), Some(&left[1]));
}

#[test]
fn a_finished_job_that_is_no_longer_in_flight_is_ignored() {
    let (mut playlist, _) = playing_local(vec![local("/media/current.mkv")]);
    playlist.next_job = 4;
    playlist.active = Some(ActiveJob {
        subtitles: Vec::new(),
        id: 4,
        cancel: Arc::new(AtomicBool::new(false)),
        kind: JobKind::Folder {
            file: PathBuf::from("/media/current.mkv"),
        },
        gone: Vec::new(),
        check: None,
    });
    let folder = |file: &str, siblings: &[&str]| Outcome::Folder {
        file: PathBuf::from(file),
        siblings: Some(siblings.iter().map(PathBuf::from).collect()),
    };
    playlist.inbox.lock().unwrap().push(Finished {
        job: 3,
        outcome: folder("/old/x.mkv", &["/old/w.mkv", "/old/x.mkv"]),
    });
    assert!(playlist.poll(None).is_empty());
    assert_eq!(playlist.list.items(), [local("/media/current.mkv")]);
    assert!(
        playlist.state().scanning,
        "the newer job is still in flight"
    );

    playlist.inbox.lock().unwrap().push(Finished {
        job: 4,
        outcome: folder(
            "/media/current.mkv",
            &["/media/a.mkv", "/media/current.mkv"],
        ),
    });
    assert!(playlist.poll(None).is_empty());
    assert_eq!(
        playlist.list.items(),
        [local("/media/a.mkv"), local("/media/current.mkv")]
    );
    assert_eq!(playlist.list.current_index(), Some(1));
    assert!(!playlist.state().scanning);
}

#[test]
fn a_folder_merge_keeps_what_was_queued_while_it_was_listed() {
    let (mut playlist, current) = playing_local(vec![local("/media/current.mkv")]);
    assert_eq!(
        queue(
            &mut playlist,
            Some(&current),
            vec![clip()],
            QueueMode::Append
        ),
        applied()
    );
    playlist.merge_folder(
        Path::new("/media/current.mkv"),
        vec![
            PathBuf::from("/media/a.mkv"),
            PathBuf::from("/media/current.mkv"),
            PathBuf::from("/media/z.mkv"),
        ],
        &[],
    );
    assert_eq!(
        playlist.list.items(),
        [
            local("/media/a.mkv"),
            local("/media/current.mkv"),
            local("/media/z.mkv"),
            clip(),
        ]
    );
    assert_eq!(playlist.list.current(), Some(&current));
}

#[test]
fn every_change_a_shell_can_see_is_reported_once() {
    let (mut playlist, current) =
        playing_local(vec![local("/media/current.mkv"), local("/media/b.mkv")]);
    assert!(playlist.take_changed().is_none(), "nothing changed yet");

    assert_eq!(
        playlist.dispatch(
            &PlaylistAction::SetRepeat {
                mode: RepeatMode::One
            },
            Some(&current)
        ),
        applied()
    );
    assert_eq!(
        playlist.dispatch(
            &PlaylistAction::SetRepeat {
                mode: RepeatMode::One
            },
            Some(&current)
        ),
        no_op()
    );
    let reported = playlist.take_changed().expect("the repeat mode changed");
    assert_eq!(reported.repeat, RepeatMode::One);
    assert!(playlist.take_changed().is_none());

    assert_eq!(
        playlist.dispatch(&PlaylistAction::Move { from: 5, to: 0 }, Some(&current)),
        no_op()
    );
    assert!(
        playlist.take_changed().is_none(),
        "a refused edit is silent"
    );
}

/// Folders in memory: each lists its file names, read at once.
struct MemoryFolders(Vec<(&'static str, Vec<&'static str>)>);

impl Filesystem for MemoryFolders {
    fn read_dir(&self, dir: &Path) -> std::io::Result<Box<dyn Iterator<Item = PathBuf> + '_>> {
        let (_, names) = self
            .0
            .iter()
            .find(|(folder, _)| Path::new(folder) == dir)
            .ok_or(std::io::ErrorKind::NotFound)?;
        let dir = dir.to_path_buf();
        Ok(Box::new(names.iter().map(move |name| dir.join(name))))
    }

    fn is_dir(&self, path: &Path) -> bool {
        self.0.iter().any(|(folder, _)| Path::new(folder) == path)
    }

    fn read_to_string(&self, _: &Path) -> std::io::Result<String> {
        Err(std::io::ErrorKind::NotFound.into())
    }
}

fn reading(folders: Vec<(&'static str, Vec<&'static str>)>) -> SessionPlaylist {
    SessionPlaylist::with_reader(Arc::new(|| {}), Arc::new(MemoryFolders(folders)))
}

/// Poll until no read is in flight, collecting what the reads hand back.
fn settle(playlist: &mut SessionPlaylist) -> Vec<Background> {
    let deadline = std::time::Instant::now() + crate::WAIT_LIMIT;
    let mut steps = Vec::new();
    while playlist.is_reading() && std::time::Instant::now() < deadline {
        steps.extend(playlist.poll(None));
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    steps.extend(playlist.poll(None));
    steps
}

#[test]
fn a_listing_in_flight_is_retargeted_by_an_open_in_the_same_folder() {
    let mut playlist = reading(vec![
        ("/m", vec!["c.mkv", "a.mkv", "b.mkv"]),
        ("/n", vec!["x.mkv"]),
    ]);
    playlist.followed_open(local("/m/a.mkv"), OpenOutcome::Opened);
    playlist.followed_open(local("/m/b.mkv"), OpenOutcome::Opened);
    assert_eq!(playlist.next_job, 1, "one listing for both opens");
    assert!(settle(&mut playlist).is_empty());
    assert_eq!(
        playlist.list.items(),
        [local("/m/a.mkv"), local("/m/b.mkv"), local("/m/c.mkv")]
    );
    assert_eq!(playlist.list.current(), Some(&local("/m/b.mkv")));

    // Another folder lists anew.
    playlist.followed_open(local("/m/c.mkv"), OpenOutcome::Opened);
    playlist.followed_open(local("/n/x.mkv"), OpenOutcome::Opened);
    assert_eq!(playlist.next_job, 3);
    assert!(settle(&mut playlist).is_empty());
    assert_eq!(playlist.list.items(), [local("/n/x.mkv")]);
}

#[test]
fn the_same_sources_opened_again_reuse_the_read_with_the_newer_subtitles() {
    let mut playlist = reading(vec![("/season", vec!["2.mkv", "1.mkv"])]);
    let sources = [local("/season")];
    let first = vec![PathBuf::from("/subs/first.srt")];
    let second = vec![PathBuf::from("/subs/second.srt")];
    assert_eq!(playlist.open(&sources, first), Opening::Reading);
    assert_eq!(playlist.open(&sources, second.clone()), Opening::Reading);
    assert_eq!(playlist.next_job, 1, "one read for both opens");
    assert!(playlist.is_opening());

    let steps = settle(&mut playlist);
    let [Background::Open(open)] = steps.as_slice() else {
        panic!("expected one open, got {steps:?}")
    };
    assert_eq!(open.item(), &local("/season/1.mkv"));
    assert_eq!(open.subtitles(), second.as_slice());
    assert!(!open.is_automatic());
}

#[test]
fn a_read_of_nothing_playable_hands_back_its_subtitles() {
    let mut playlist = reading(vec![("/empty", vec!["notes.txt"])]);
    let subtitles = vec![PathBuf::from("/subs/a.srt")];
    assert_eq!(
        playlist.open(&[local("/empty")], subtitles.clone()),
        Opening::Reading
    );
    assert_eq!(
        settle(&mut playlist),
        [Background::NothingPlayable { subtitles }]
    );
}

#[test]
fn a_list_plays_in_its_order_with_repeats_and_without_what_cannot_play() {
    let playlist = quiet();
    let open = playlist
        .open_list(vec![
            local("/m/readme.txt"),
            local("/m/b.mkv"),
            clip(),
            local("/m/b.mkv"),
        ])
        .expect("something plays");
    assert_eq!(open.item(), &local("/m/b.mkv"));
    let mut playlist = quiet();
    playlist.opened(open, OpenOutcome::Opened);
    assert_eq!(
        playlist.list.items(),
        [local("/m/b.mkv"), clip(), local("/m/b.mkv")]
    );
    assert!(!playlist.is_reading(), "a list is not listed");
    assert!(quiet().open_list(vec![local("/m/readme.txt")]).is_none());
}

#[test]
fn a_refused_open_keeps_the_cursor_and_a_failed_one_moves_it_without_a_listing() {
    let (mut playlist, _) =
        playing_local(vec![local("/media/current.mkv"), local("/media/next.mkv")]);
    let next = playlist.step(1).expect("a next item");
    assert_eq!(next.item(), &local("/media/next.mkv"));
    playlist.opened(next, OpenOutcome::Refused);
    assert_eq!(playlist.list.current_index(), Some(0));

    let previous = playlist.step(-1).expect("wraps to the last item");
    assert_eq!(previous.item(), &local("/media/next.mkv"));
    playlist.opened(previous, OpenOutcome::Opened);
    assert_eq!(playlist.list.current_index(), Some(1));

    let mut playlist = reading(vec![("/m", vec!["a.mkv", "b.mkv"])]);
    playlist.followed_open(local("/m/a.mkv"), OpenOutcome::Failed);
    assert_eq!(playlist.list.items(), [local("/m/a.mkv")]);
    assert!(!playlist.is_reading(), "a failed open lists no folder");
}

#[test]
fn repeat_one_replays_the_current_item_and_says_so() {
    let (mut playlist, current) =
        playing_local(vec![local("/media/current.mkv"), local("/media/next.mkv")]);
    assert!(playlist.set_repeat(CoreRepeatMode::One));
    playlist.end_of_file();
    let steps = playlist.poll(Some(&current));
    let [Background::Open(open)] = steps.as_slice() else {
        panic!("expected a replay, got {steps:?}")
    };
    assert!(open.replays_current());
    assert_eq!(open.item(), &current);

    assert!(playlist.set_repeat(CoreRepeatMode::Off));
    playlist.end_of_file();
    let steps = playlist.poll(Some(&current));
    let [Background::Open(next)] = steps.as_slice() else {
        panic!("expected an advance, got {steps:?}")
    };
    assert!(next.is_automatic() && !next.replays_current());
    assert_eq!(next.item(), &local("/media/next.mkv"));
}

#[test]
fn an_end_while_an_open_is_read_waits_for_what_it_plays() {
    let mut playlist = reading(vec![("/season", vec!["1.mkv"])]);
    playlist.followed_open(local("/media/current.mkv"), OpenOutcome::Opened);
    let _ = settle(&mut playlist);
    assert_eq!(
        playlist.open(&[local("/season")], Vec::new()),
        Opening::Reading
    );
    playlist.end_of_file();
    let steps = settle(&mut playlist);
    let [Background::Open(open)] = steps.as_slice() else {
        panic!("expected the opened folder, got {steps:?}")
    };
    assert_eq!(open.item(), &local("/season/1.mkv"));
    assert!(!open.is_automatic(), "the user's open, not an advance");
}

#[test]
fn play_next_after_a_repeated_current_plays_the_new_item_next() {
    let (mut playlist, current) = playing_local(vec![
        local("/media/current.mkv"),
        local("/media/other.mkv"),
        local("/media/current.mkv"),
        local("/media/last.mkv"),
    ]);
    let repeat = playlist.jump(2).expect("the repeated row");
    playlist.opened(repeat, OpenOutcome::Opened);
    assert_eq!(playlist.list.current_index(), Some(2));

    let added = local("/media/added.mkv");
    assert_eq!(
        queue(
            &mut playlist,
            Some(&current),
            vec![added.clone()],
            QueueMode::PlayNext
        ),
        applied()
    );
    assert_eq!(playlist.list.current_index(), Some(2));

    playlist.end_of_file();
    let steps = playlist.poll(Some(&current));
    let [Background::Open(next)] = steps.as_slice() else {
        panic!("expected an advance, got {steps:?}")
    };
    assert_eq!(next.item(), &added);
}

#[test]
fn queue_outcomes_say_why_nothing_was_queued() {
    let (mut playlist, current) = playing_local(vec![local("/media/current.mkv")]);
    assert_eq!(
        quiet().queue(vec![clip()], QueueInsertMode::Append, None),
        QueueOutcome::NothingLoaded
    );
    assert_eq!(
        playlist.queue(
            vec![local("/media/readme.txt")],
            QueueInsertMode::Append,
            Some(&current)
        ),
        QueueOutcome::NothingQueueable
    );
    assert_eq!(
        playlist.queue(
            vec![clip(), clip()],
            QueueInsertMode::Append,
            Some(&current)
        ),
        QueueOutcome::Queued(1)
    );
    assert_eq!(
        playlist.queue(vec![clip()], QueueInsertMode::Append, Some(&current)),
        QueueOutcome::AlreadyQueued
    );
}

#[test]
fn an_m3u_file_is_read_with_its_errors_told_apart() {
    let root = okp_test_fixtures::unique_temp_dir("okp-session-read-m3u");
    let list = root.path().join("list.m3u8");
    std::fs::write(&list, "#EXTM3U\nb.mkv\nnotes.txt\na.mkv\n").unwrap();
    let empty = root.path().join("empty.m3u");
    std::fs::write(&empty, "#EXTM3U\nnotes.txt\n").unwrap();
    let entry =
        |name: &str| PlaylistItem::Local(std::path::absolute(root.path().join(name)).unwrap());
    assert_eq!(read_m3u(&list), Ok(vec![entry("b.mkv"), entry("a.mkv")]));
    assert_eq!(read_m3u(&empty), Err(M3uReadError::Empty));
    assert_eq!(
        read_m3u(&root.path().join("missing.m3u")),
        Err(M3uReadError::ReadFailed)
    );
    assert_eq!(
        read_m3u(&root.path().join("movie.mkv")),
        Err(M3uReadError::NotPlaylist)
    );
}

#[test]
fn a_newer_open_drops_an_open_being_read_before_it_is_carried_out() {
    let mut playlist = reading(vec![("/season", vec!["1.mkv"])]);
    assert_eq!(
        playlist.open(&[local("/season")], Vec::new()),
        Opening::Reading
    );
    let Opening::Play(newer) = playlist.open(&[local("/m/film.mkv")], Vec::new()) else {
        panic!("a media file plays at once")
    };
    assert!(
        !playlist.is_reading(),
        "the read is dropped when the open is asked for"
    );
    // Even if the newer open is refused, the dropped read never comes back.
    playlist.opened(newer, OpenOutcome::Refused);
    assert!(settle(&mut playlist).is_empty());

    assert_eq!(
        playlist.open(&[local("/season")], Vec::new()),
        Opening::Reading
    );
    // Only subtitles: nothing to play, and the read is dropped too.
    assert_eq!(
        playlist.open(&[local("/m/film.srt")], Vec::new()),
        Opening::Nothing
    );
    assert!(!playlist.is_reading());
    assert!(settle(&mut playlist).is_empty());
}

#[test]
fn saved_queue_skips_a_missing_edition_but_keeps_its_exact_retry_row() {
    check_saved_queue(false, false);
}

#[test]
fn closed_hours_stop_auto_advance_on_the_saved_row() {
    check_saved_queue(true, false);
}

#[test]
fn guard_1667_closed_hours_stop_a_restored_row() {
    check_saved_queue(true, true);
}

fn check_saved_queue(closed: bool, restored: bool) {
    use serde_json::json;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    // Produce a real scoped ticket. A made-up URI must never be enough to
    // grant playback or mark a row unavailable.
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let worker = std::thread::spawn(move || {
        let mut responses = vec![(
            200,
            json!({"User":{"Id":"00000000000000000000000000000001","Name":"Viewer"},
                "ServerId":"00000000000000000000000000000002","AccessToken":"test-token"}),
        )];
        if restored {
            responses.push((200, json!({"Items":[]})));
            let source =
                json!({"Id":"cut","Protocol":"File","Container":"mkv","SupportsDirectPlay":true});
            responses.push((200, json!({"Items":[{"Id":"00000000000000000000000000000003","Name":"Film","Type":"Movie","MediaSources":[source]}]})));
            responses.push((200, json!({"MediaSources":[source]})));
            responses.push((206, json!(1)));
            responses.push((403, json!({})));
        } else if closed {
            responses.push((200,json!({"Items":[{"Id":"00000000000000000000000000000003","Name":"Film","Type":"Movie","MediaSources":[{"Id":"cut","Protocol":"File","Container":"mkv"}]}]})));
            responses.push((
                200,
                json!({"Id":"00000000000000000000000000000001","Policy":{"EnableAllFolders":true}}),
            ));
            responses.push((403, json!({})));
        } else {
            responses.push((200, json!({"Items":[]})));
        }
        for (status, payload) in responses {
            let (mut socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&socket);
            let mut size = 0;
            for line in (&mut reader).lines().map(Result::unwrap) {
                if line.is_empty() {
                    break;
                }
                if let Some(length) = line.to_lowercase().strip_prefix("content-length:") {
                    size = length.trim().parse().unwrap();
                }
            }
            reader.read_exact(&mut vec![0; size]).unwrap();
            if status == 206 {
                socket.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/2097155\r\nETag: \"one\"\r\nContent-Length: 1\r\nConnection: close\r\n\r\n1").unwrap();
                continue;
            }
            let body = payload.to_string();
            write!(
                socket,
                "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let mut library = okp_core::jellyfin::Jellyfin::default();
    let mut request = |data: serde_json::Value| library.request(data.to_string().as_bytes());
    assert_eq!(
        request(json!({"action":"login","server":address,"username":"Viewer","password":"test"}))["user"],
        "Viewer"
    );
    let profile = request(
        json!({"action":"visibility", "show_adult":true,"private_libraries":[],
        "viewing":{"directory":dir.path()},"private_session":false}),
    )["playlistProfile"]
        .clone();
    let pin = json!({"kind":"jellyfin","profile":profile,"item":"00000000000000000000000000000003","edition":"cut"});
    let prepared = request(json!({"action":"prepareplaylist","sources":[pin,pin]}));
    let ticket =
        |i: usize| PlaylistItem::Url(prepared["playlistStreams"][i].as_str().unwrap().to_owned());
    if restored {
        let PlaylistItem::Url(url) = ticket(0) else {
            unreachable!()
        };
        assert!(okp_core::jellyfin::is_unavailable_playlist_stream(&url));
        assert!(okp_core::jellyfin::DirectStream::open(&url).is_some());
        assert!(!okp_core::jellyfin::is_unavailable_playlist_stream(&url));
    }
    let first = absolute("/media/current.mkv");
    let items = [first.clone(), ticket(0), ticket(1), first.clone()];
    let mut playlist = quiet();
    let command = PlaylistAction::OpenSaved {
        sources: items.iter().map(source).collect(),
        index: 0,
        youtube_titles: Vec::new(),
    };
    let Step::Open(open) = playlist.dispatch(&command, None) else {
        panic!("local start failed")
    };
    playlist.opened_with(open, &accepted());
    if closed {
        playlist.end_of_file();
        let steps = playlist.poll(Some(&first));
        let [Background::Open(next)] = steps.as_slice() else {
            panic!("expected first saved row")
        };
        playlist.opened_with(next.clone(), &accepted());
        let PlaylistItem::Url(url) = ticket(0) else {
            unreachable!()
        };
        assert!(okp_core::jellyfin::DirectStream::open(&url).is_none());
        assert_eq!(
            okp_core::jellyfin::is_unavailable_playlist_stream(&url),
            restored
        );
        assert!(!playlist.skips_failed_load(&ticket(0)));
        assert_eq!(playlist.list.current_index(), Some(1));
        worker.join().unwrap();
        return;
    }
    worker.join().unwrap();
    let view = playlist.queue_view(None);
    assert_eq!(view.rows[3].state, crate::queue::QueueRowState::Next);
    let state = playlist.state();
    assert_eq!((state.next_index, state.previous_index), (Some(3), Some(3)));
    let Step::Open(next) = playlist.dispatch(&PlaylistAction::Next {}, None) else {
        panic!("the row with the Next badge should open");
    };
    assert_eq!(next.item(), &items[3]);
    let mut stepped = SessionPlaylist::from(playlist.list.clone());
    stepped.opened_with(next, &accepted());
    assert_eq!(stepped.list.current_index(), Some(3));
    let row = serde_json::to_value(&view.rows[1]).unwrap();
    assert_eq!(row["unavailable_reason"], "Jellyfin item unavailable");
    assert_eq!(row["title"], row["unavailable_reason"]);
    assert_eq!(playlist.state().items[2].title, "Jellyfin item unavailable");
    playlist.end_of_file();
    let steps = playlist.poll(Some(&first));
    let [Background::Open(next)] = steps.as_slice() else {
        panic!("expected advance")
    };
    playlist.opened_with(next.clone(), &accepted());
    assert_eq!(playlist.list.current_index(), Some(3));
    assert_eq!(playlist.list.items(), items);
    assert_eq!(playlist.jump(2).unwrap().item(), &ticket(1));
    assert_eq!(playlist.jump(1).unwrap().item(), &ticket(0));

    let mut unavailable = SessionPlaylist::from(Playlist::from_items(
        items[1..3].to_vec(),
        Some(&ticket(0)),
        false,
    ));
    unavailable.list.set_repeat(CoreRepeatMode::All);
    unavailable.end_of_file();
    assert_eq!(
        unavailable.poll(Some(&ticket(0))),
        vec![Background::NothingNext]
    );
    assert!(unavailable.poll(Some(&ticket(0))).is_empty());
}

const NAMED_VIDEO: &str = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
const EXTRACTOR_TITLED: &str = "https://www.youtube.com/watch?v=aaaaaaaaaaa";
const PRIVATE_TITLED: &str = "https://youtu.be/bbbbbbbbbbb";
const VIDEO_NAME: &str = "Mountain Sunrise Timelapse";

/// A saved copy: a local track, then a named YouTube video, then two videos
/// whose `#EXTINF` "names" are an extractor stream and a private address.
fn write_saved_copy(path: &Path) {
    std::fs::write(
        path,
        format!(
            "#EXTM3U\n/media/intro.mkv\n#EXTINF:212,{VIDEO_NAME}\n{NAMED_VIDEO}\n\
             #EXTINF:-1,https://rr3---sn-abc.googlevideo.com/videoplayback?sig=SECRET\n\
             {EXTRACTOR_TITLED}\n#EXTINF:-1,http://127.0.0.1:8080/private/feed\n{PRIVATE_TITLED}\n"
        ),
    )
    .unwrap();
}

fn assert_labels_are_clean(view: &crate::queue::QueueView) {
    for row in &view.rows {
        for leak in ["googlevideo", "127.0.0.1", "SECRET", "private/feed", "://"] {
            assert!(
                !row.title.contains(leak),
                "row {} label {:?} leaks {leak}",
                row.index,
                row.title
            );
        }
    }
}

/// Open `path` the way an open from a file picker or drop does and carry out
/// the read's result.
fn open_saved_copy(playlist: &mut SessionPlaylist, path: &Path) {
    assert_eq!(
        playlist.open(&[PlaylistItem::Local(path.to_path_buf())], Vec::new()),
        Opening::Reading
    );
    let steps = settle(playlist);
    let [Background::Open(open)] = steps.as_slice() else {
        panic!("expected one open, got {steps:?}")
    };
    playlist.opened_with(open.clone(), &accepted());
}

#[test]
fn a_saved_copy_keeps_its_youtube_name_through_open_and_replace() {
    let root = okp_test_fixtures::unique_temp_dir("okp-session-saved-copy-titles");
    let path = root.path().join("saved.m3u");
    write_saved_copy(&path);

    let mut playlist = quiet();
    open_saved_copy(&mut playlist, &path);
    assert_eq!(
        playlist.list.items(),
        [
            absolute("/media/intro.mkv"),
            PlaylistItem::Url(NAMED_VIDEO.to_owned()),
            PlaylistItem::Url(EXTRACTOR_TITLED.to_owned()),
            PlaylistItem::Url(PRIVATE_TITLED.to_owned()),
        ]
    );
    // The local track plays; Up Next shows the video by its saved name.
    let view = playlist.queue_view(Some("intro"));
    assert_eq!(view.rows[1].title, VIDEO_NAME);
    assert_eq!(playlist.state().items[1].title, VIDEO_NAME);
    assert_labels_are_clean(&view);

    // Edit the queue (drop the last row, move the named video to the end)
    // and save it over the copy it came from.
    assert!(playlist.remove(3));
    assert!(playlist.reorder(1, 2));
    let saved = playlist.save_m3u(path.clone()).expect("replace the copy");
    assert_eq!(saved.path, path);
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains(&format!("#EXTINF:-1,{VIDEO_NAME}\n{NAMED_VIDEO}\n")),
        "{text}"
    );
    for leak in ["googlevideo", "127.0.0.1", "SECRET"] {
        assert!(!text.contains(leak), "replacement keeps {leak}: {text}");
    }

    // The replacement opens again with the name still on the video.
    let mut reopened = quiet();
    open_saved_copy(&mut reopened, &path);
    assert_eq!(
        reopened.list.items(),
        [
            absolute("/media/intro.mkv"),
            PlaylistItem::Url(EXTRACTOR_TITLED.to_owned()),
            PlaylistItem::Url(NAMED_VIDEO.to_owned()),
        ]
    );
    let view = reopened.queue_view(Some("intro"));
    assert_eq!(view.rows[2].title, VIDEO_NAME);
    assert_labels_are_clean(&view);
}

#[test]
fn a_saved_copy_read_by_a_shell_keeps_its_youtube_name() {
    let root = okp_test_fixtures::unique_temp_dir("okp-session-saved-copy-shell");
    let path = root.path().join("saved.m3u8");
    write_saved_copy(&path);

    let saved = read_titled_m3u(&path).expect("read the saved copy");
    assert_eq!(
        saved.titles,
        HashMap::from([(NAMED_VIDEO.to_owned(), VIDEO_NAME.to_owned())]),
        "extractor and private addresses are not names"
    );
    let mut playlist = quiet();
    let open = playlist.open_saved(saved).expect("something to play");
    playlist.opened_with(open, &accepted());
    let view = playlist.queue_view(None);
    assert_eq!(view.rows[1].title, VIDEO_NAME);
    assert_labels_are_clean(&view);
}

/// Says that a file is there, or not, or fails, when the test sends that. Its folders are listed
/// when the test drops `folders`.
struct SilentDisk {
    answers: Mutex<std::sync::mpsc::Receiver<Option<bool>>>,
    folders: Mutex<std::sync::mpsc::Receiver<()>>,
    asked: Arc<std::sync::atomic::AtomicUsize>,
}

impl Filesystem for SilentDisk {
    fn read_dir(&self, dir: &Path) -> std::io::Result<Box<dyn Iterator<Item = PathBuf> + '_>> {
        let _ = self.folders.lock().unwrap().recv_timeout(crate::WAIT_LIMIT);
        let files = ["1.mkv", "2.mkv"].map(|name| dir.join(name));
        Ok(Box::new(files.into_iter()))
    }

    fn is_dir(&self, _: &Path) -> bool {
        false
    }

    fn read_to_string(&self, _: &Path) -> std::io::Result<String> {
        Err(std::io::ErrorKind::NotFound.into())
    }

    fn file_is_there(&self, _: &Path) -> Option<bool> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        let answers = self.answers.lock().unwrap();
        answers.recv_timeout(crate::WAIT_LIMIT).unwrap_or(None)
    }
}

struct Remembering {
    playlist: SessionPlaylist,
    disk: std::sync::mpsc::Sender<Option<bool>>,
    folders: std::sync::mpsc::Sender<()>,
    asked: Arc<std::sync::atomic::AtomicUsize>,
}

const NO_WAIT: Duration = Duration::ZERO;

/// `/m/1.mkv` plays, and its folder is being listed.
fn remembering() -> Remembering {
    let (disk, answers) = std::sync::mpsc::channel();
    let (folders, listed) = std::sync::mpsc::channel();
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let reader = SilentDisk {
        answers: Mutex::new(answers),
        folders: Mutex::new(listed),
        asked: Arc::clone(&asked),
    };
    let mut playlist = SessionPlaylist::with_reader(Arc::new(|| {}), Arc::new(reader));
    playlist.followed_open(local("/m/1.mkv"), OpenOutcome::Opened);
    Remembering {
        playlist,
        disk,
        folders,
        asked,
    }
}

fn poll_until(playlist: &mut SessionPlaylist, done: impl Fn(&[Background]) -> bool) -> bool {
    let deadline = Instant::now() + crate::WAIT_LIMIT;
    let mut steps = Vec::new();
    while Instant::now() < deadline {
        steps.extend(playlist.poll(Some(&local("/m/1.mkv"))));
        if done(&steps) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    false
}

fn opens(steps: &[Background], path: &str) -> bool {
    matches!(steps, [Background::Open(open)] if *open.item() == local(path) && open.opens_new_queue())
}

#[test]
fn a_remembered_file_opens_when_its_disk_answers_and_the_queue_stays_until_then() {
    let mut on = remembering();
    on.playlist.open_remembered("/nas/a.mkv".into(), NO_WAIT);
    assert!(on.playlist.poll(None).is_empty(), "the disk is silent");
    assert!(on.playlist.is_opening());
    assert_eq!(on.playlist.looks_for(), Some(&local("/nas/a.mkv")));
    let kept = on.playlist.for_next_start().expect("the queue in front");
    assert_eq!(kept.items(), [local("/m/1.mkv")]);

    // The viewer is told once, and again when they ask again. The disk is not.
    assert!(!on.playlist.waits_for_disk(crate::WAIT_LIMIT));
    assert!(on.playlist.waits_for_disk(NO_WAIT));
    assert!(!on.playlist.waits_for_disk(NO_WAIT));
    on.playlist.open_remembered("/nas/a.mkv".into(), NO_WAIT);
    assert!(on.playlist.waits_for_disk(NO_WAIT));

    on.disk.send(Some(true)).unwrap();
    assert!(poll_until(&mut on.playlist, |steps| opens(
        steps,
        "/nas/a.mkv"
    )));
    assert_eq!(on.playlist.looks_for(), None);
    // It was asked for again, so it is looked at again: the share may be another one by now.
    let deadline = Instant::now() + crate::WAIT_LIMIT;
    while on.asked.load(Ordering::SeqCst) < 2 {
        assert!(Instant::now() < deadline, "only the old share was asked");
        std::thread::sleep(Duration::from_millis(2));
    }
    on.disk.send(Some(true)).unwrap();
    on.playlist.checks.settle(crate::WAIT_LIMIT);
    assert_eq!(on.playlist.poll(None), [], "it opens once");

    // One that is awake has answered when the open returns.
    let mut on = remembering();
    on.disk.send(Some(true)).unwrap();
    on.playlist
        .open_remembered("/nas/a.mkv".into(), crate::WAIT_LIMIT);
    assert!(opens(&on.playlist.poll(None), "/nas/a.mkv"));
}

#[test]
fn a_remembered_file_is_gone_only_when_its_disk_says_so_and_then_nothing_changes() {
    let mut on = remembering();
    on.playlist.open_remembered("/nas/a.mkv".into(), NO_WAIT);
    on.disk.send(None).unwrap();
    assert!(
        poll_until(&mut on.playlist, |steps| opens(steps, "/nas/a.mkv")),
        "an error is for the engine to explain"
    );

    let mut on = remembering();
    on.playlist.open_remembered("/nas/a.mkv".into(), NO_WAIT);
    on.disk.send(Some(false)).unwrap();
    assert!(poll_until(&mut on.playlist, |steps| {
        matches!(steps, [Background::NothingPlayable { .. }])
    }));
    // The folder of what plays was still being listed, and is.
    assert!(on.playlist.is_reading() && !on.playlist.is_opening());
    drop(on.folders);
    assert!(settle(&mut on.playlist).is_empty());
    assert_eq!(
        on.playlist.list().items(),
        [local("/m/1.mkv"), local("/m/2.mkv")]
    );
}

#[test]
fn whatever_is_chosen_after_a_remembered_file_wins() {
    let late = |choose: &dyn Fn(&mut SessionPlaylist)| {
        let mut on = remembering();
        on.playlist.open_remembered("/nas/a.mkv".into(), NO_WAIT);
        choose(&mut on.playlist);
        on.disk.send(Some(true)).unwrap();
        on.disk.send(Some(true)).unwrap();
        on.playlist.checks.settle(crate::WAIT_LIMIT);
        let steps = on.playlist.poll(None);
        (on, steps)
    };
    let (mut on, steps) = late(&|playlist| playlist.stop_opening());
    assert_eq!(steps, []);
    assert!(
        on.playlist.is_reading(),
        "the listing of what plays goes on"
    );
    drop(on.folders);
    settle(&mut on.playlist);
    assert_eq!(on.playlist.list().len(), 2);

    let (_, steps) = late(&|playlist| {
        playlist.followed_open(local("/x/other.mkv"), OpenOutcome::Opened);
    });
    assert_eq!(steps, []);
    let (_, steps) = late(&|playlist| playlist.closed());
    assert_eq!(steps, []);
    let (_, steps) = late(&|playlist| playlist.open_remembered("/nas/b.mkv".into(), NO_WAIT));
    assert!(opens(&steps, "/nas/b.mkv"));
}

/// `/m/1.mkv` plays, its folder is being listed, and `/nas/a.mkv` is looked for meanwhile.
#[test]
fn the_folder_of_what_plays_is_listed_to_its_end_whatever_is_chosen_meanwhile() {
    let mut on = remembering();
    let both = [local("/m/1.mkv"), local("/m/0.mkv")];
    on.playlist.queue(
        vec![both[1].clone()],
        QueueInsertMode::Append,
        Some(&both[0]),
    );
    on.playlist.open_remembered("/nas/a.mkv".into(), NO_WAIT);
    assert!(on.playlist.may_gain_rows());
    // Subtitles open nothing, so the film still comes.
    let subtitles = [local("/m/1.srt")];
    assert!(matches!(
        on.playlist.open(&subtitles, Vec::new()),
        Opening::Nothing
    ));
    assert!(on.playlist.looks_for().is_some());
    // A row of Up Next is the later choice.
    let step = on.playlist.jump(1).unwrap();
    on.playlist.opened(step, OpenOutcome::Opened);
    assert!(on.playlist.looks_for().is_none() && on.playlist.is_reading());
    drop(on.folders);
    settle(&mut on.playlist);
    assert!(on.playlist.list().items().contains(&local("/m/2.mkv")));

    on.playlist.open_remembered("/nas/a.mkv".into(), NO_WAIT);
    assert!(on.playlist.is_reading() && !on.playlist.may_gain_rows());
}

#[test]
fn a_silent_disk_does_not_hold_up_what_is_next() {
    let mut on = remembering();
    drop(on.folders);
    settle(&mut on.playlist);
    on.playlist.open_remembered("/nas/a.mkv".into(), NO_WAIT);
    on.playlist.end_of_file();
    let next = |steps: &[Background]| {
        matches!(steps, [Background::Open(open)]
            if open.is_automatic() && *open.item() == local("/m/2.mkv"))
    };
    assert!(next(&on.playlist.poll(Some(&local("/m/1.mkv")))));

    // It ended with nothing behind it: the film that was chosen may still come.
    let (disk, answers) = std::sync::mpsc::channel();
    let (_folders, listed) = std::sync::mpsc::channel();
    let reader = SilentDisk {
        answers: Mutex::new(answers),
        folders: Mutex::new(listed),
        asked: Arc::default(),
    };
    let only = local("/m/1.mkv");
    let list = Playlist::from_items(vec![only.clone()], Some(&only), false);
    let mut playlist = SessionPlaylist::with_reader(Arc::new(|| {}), Arc::new(reader));
    playlist.list = list;
    playlist.open_remembered("/nas/a.mkv".into(), NO_WAIT);
    playlist.end_of_file();
    assert_eq!(playlist.poll(Some(&only)), []);
    disk.send(Some(false)).unwrap();
    assert!(poll_until(&mut playlist, |steps| {
        matches!(
            steps,
            [Background::NothingPlayable { .. }, Background::NothingNext]
        )
    }));
}

#[test]
fn a_remembered_file_belongs_to_the_session_it_was_chosen_in() {
    let mut on = remembering();
    on.playlist.private_session_changed(true);
    on.playlist.open_remembered("/nas/a.mkv".into(), NO_WAIT);
    on.playlist.private_session_changed(false);
    on.disk.send(Some(true)).unwrap();
    assert!(poll_until(&mut on.playlist, |steps| opens(
        steps,
        "/nas/a.mkv"
    )));
    assert!(on.playlist.take_open_across_private());
}

pub(crate) const FILM: &str = "00000000000000000000000000000003";
pub(crate) const SECOND: &str = "00000000000000000000000000000004";

/// A Jellyfin server with one film, and with [`SECOND`] for whoever asks for that. It gives an empty answer with the status `fails` to everything
/// while that is not 0.
fn server_of_one_film(fails: Arc<std::sync::atomic::AtomicU16>) -> String {
    server_of_films(fails, Arc::default(), VIEWER, Arc::default())
}

/// `hidden`: the film that the account may not see.
const VIEWER: &str = "00000000000000000000000000000001";

fn server_of_films(
    fails: Arc<std::sync::atomic::AtomicU16>,
    hidden: Arc<std::sync::Mutex<String>>,
    viewer: &'static str,
    asked_for: Arc<std::sync::atomic::AtomicUsize>,
) -> String {
    use serde_json::json;
    use std::io::{BufRead, BufReader, Read, Write};

    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for socket in listener.incoming() {
            let mut socket = socket.unwrap();
            let mut reader = BufReader::new(&socket);
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            let mut size = 0;
            for line in (&mut reader).lines().map(Result::unwrap) {
                if line.is_empty() {
                    break;
                }
                if let Some(length) = line.to_lowercase().strip_prefix("content-length:") {
                    size = length.trim().parse().unwrap();
                }
            }
            reader.read_exact(&mut vec![0; size]).unwrap();
            let status = fails.load(std::sync::atomic::Ordering::SeqCst);
            if status != 0 {
                write!(
                    socket,
                    "HTTP/1.1 {status} Test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
                continue;
            }
            if first.contains("/Videos/") {
                socket.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/2097155\r\nETag: \"one\"\r\nContent-Length: 1\r\nConnection: close\r\n\r\n1").unwrap();
                continue;
            }
            let hidden = hidden.lock().unwrap().clone();
            let sources = |film: &str| {
                json!([{"Id":film,"Protocol":"File","Container":"mkv","Size":2_097_155,
                    "SupportsDirectPlay":true,"RunTimeTicks":72_000_000_000_u64,"MediaStreams":[]}])
            };
            // Whoever asks for none by its number gets the first.
            let mut asked: Vec<(String, &str)> =
                [(FILM, "Film"), (SECOND, "Second"), (LABELLED, "Labelled")]
                    .map(|(film, name)| (film.to_owned(), name))
                    .into();
            asked.extend((0..1000).map(|number| (labelled(number), "Labelled")));
            if first.contains("ids=") {
                asked_for.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            asked.retain(|(film, _)| first.contains(film.as_str()));
            if asked.is_empty() {
                asked.push((FILM.to_owned(), "Film"));
            }
            let body = if first.contains("AuthenticateByName") {
                json!({"User":{"Id":viewer,"Name":"Viewer"},
                    "ServerId":"00000000000000000000000000000002","AccessToken":"test-token"})
            } else if first.contains("/PlaybackInfo") {
                json!({"MediaSources":sources(&asked[0].0)})
            } else if first.contains("/Ancestors") {
                json!([{"Id":"0000000000000000000000000000f00d","Name":"Library",
                    "Type":"CollectionFolder"}])
            } else {
                let items: Vec<_> = asked
                    .iter()
                    .filter(|(film, _)| *film != hidden)
                    .map(|(film, name)| {
                        let genres = if *name == "Labelled" {
                            &["Adult"][..]
                        } else {
                            &[]
                        };
                        json!({"Id":film,"Name":name,"Type":"Movie","Genres":genres,
                            "MediaSources":sources(film)})
                    })
                    .collect();
                json!({"TotalRecordCount":items.len(),"Items":items})
            }
            .to_string();
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    address
}

/// #1792: the viewer goes back to a film of the library that was left at 40:00.
#[test]
fn a_film_that_the_viewer_goes_back_to_goes_on_where_it_was_left() {
    use serde_json::{Value, json};

    let address = server_of_one_film(Arc::default());
    let dir = tempfile::tempdir().unwrap();
    let mut library = okp_core::jellyfin::Jellyfin::default();
    let mut request = |ask: Value| -> Value {
        let reply = library.request(ask.to_string().as_bytes());
        assert!(reply["error"].is_null(), "{ask}: {reply}");
        reply
    };
    request(json!({"action":"login","server":address,"username":"Viewer","password":"test"}));
    request(
        json!({"action":"visibility","show_adult":true,"private_libraries":[],
        "viewing":{"directory":dir.path()},"private_session":false}),
    );
    request(json!({"action":"resume"}));
    let reply = request(json!({"action":"play","id":FILM,"version":FILM,"lookup":true}));
    let stream = reply["stream"].as_str().unwrap().to_owned();
    for (position, stopped) in [(2399.0, false), (2400.0, true)] {
        request(
            json!({"action":"observe","stream":stream,"position":position,"duration":7200.0,
            "playing":!stopped,"stopped":stopped,"finished":false}),
        );
    }

    let film = PlaylistItem::Url(stream);
    let next = absolute("/media/next.mkv");
    let mut playlist = SessionPlaylist::from(Playlist::from_items(
        vec![film.clone(), next.clone()],
        Some(&next),
        false,
    ));
    let starts = |playlist: &mut SessionPlaylist, action: PlaylistAction| {
        let Step::Open(open) = playlist.dispatch(&action, None) else {
            panic!("{action:?} opens nothing")
        };
        assert_eq!(open.item(), &film);
        let Command::Open { resume_from, .. } = open.command() else {
            panic!("no open")
        };
        resume_from
    };
    let place = Some(2400.0);
    assert_eq!(starts(&mut playlist, PlaylistAction::Previous {}), place);
    assert_eq!(starts(&mut playlist, PlaylistAction::Next {}), place);
    let click = PlaylistAction::Jump { index: 0 };
    assert_eq!(starts(&mut playlist, click.clone()), place);
    // The queue comes round to it by itself.
    playlist.list.set_repeat(CoreRepeatMode::All);
    playlist.end_of_file();
    let steps = playlist.poll(Some(&next));
    let [Background::Open(round)] = steps.as_slice() else {
        panic!("expected the first row")
    };
    assert_eq!((round.item(), round.resume_from()), (&film, None));
    playlist.opened_with(round.clone(), &accepted());
    assert_eq!(
        starts(&mut playlist, click.clone()),
        None,
        "it is the one that plays"
    );

    // A row that was not opened since the player started (#1801).
    let ask = json!({"action":"visibility","show_adult":true,"private_libraries":[],
        "viewing":{"directory":dir.path()},"private_session":false});
    let profile = request(ask)["playlistProfile"].clone();
    let pin = json!({"kind":"jellyfin","profile":profile,"item":FILM,"edition":FILM});
    let reply = request(json!({"action":"prepareplaylist","sources":[pin]}));
    let row = PlaylistItem::Url(reply["playlistStreams"][0].as_str().unwrap().to_owned());
    let mut playlist = SessionPlaylist::from(Playlist::from_items(
        vec![row.clone(), next.clone()],
        Some(&next),
        false,
    ));
    let mut starts = |action: PlaylistAction| {
        let Step::Open(open) = playlist.dispatch(&action, None) else {
            panic!("{action:?} opens nothing")
        };
        assert_eq!(open.item(), &row);
        open.resume_from()
    };
    assert_eq!(starts(PlaylistAction::Previous {}), place);
    assert_eq!(starts(click), place);
    assert_eq!(starts(PlaylistAction::Next {}), None);
}

/// #1793: the decoder learns that the server is away, and the title of the row stays as it was.
#[test]
fn a_row_that_fails_and_one_that_opens_again_are_reported_with_the_same_title() {
    use serde_json::{Value, json};
    use std::sync::atomic::{AtomicU16, Ordering};

    let fails = Arc::new(AtomicU16::new(0));
    let address = server_of_one_film(Arc::clone(&fails));
    let dir = tempfile::tempdir().unwrap();
    let mut library = okp_core::jellyfin::Jellyfin::default();
    let mut request = |ask: Value| -> Value {
        let reply = library.request(ask.to_string().as_bytes());
        assert!(reply["error"].is_null(), "{ask}: {reply}");
        reply
    };
    request(json!({"action":"login","server":address,"username":"Viewer","password":"test"}));
    let profile = request(
        json!({"action":"visibility","show_adult":true,"private_libraries":[],
        "viewing":{"directory":dir.path()},"private_session":false}),
    )["playlistProfile"]
        .clone();
    let row = json!({"kind":"jellyfin","profile":profile,"item":FILM,"edition":FILM});
    let reply = request(json!({"action":"prepareplaylist","sources":[row]}));
    let stream = reply["playlistStreams"][0].as_str().unwrap().to_owned();

    let mut playlist = quiet();
    let command = PlaylistAction::OpenSaved {
        sources: vec![source(&PlaylistItem::Url(stream.clone()))],
        index: 0,
        youtube_titles: Vec::new(),
    };
    let Step::Open(open) = playlist.dispatch(&command, None) else {
        panic!("the film does not start")
    };
    playlist.opened_with(open, &accepted());
    let before = playlist.take_changed().expect("a new list");
    assert_eq!(before.items[0].title, "Film");
    assert_eq!(playlist.take_changed(), None);

    let opens = || okp_core::jellyfin::DirectStream::open(&stream).is_some();
    fails.store(503, Ordering::SeqCst);
    assert!(!opens());
    assert_eq!(playlist.take_changed().as_ref(), Some(&before));
    let row = playlist.queue_view(Some("Film")).rows[0].clone();
    assert_eq!(row.title, "Film");
    assert_eq!(
        row.reason_beside_title(),
        Some("Jellyfin server unavailable")
    );
    assert!(!opens(), "a Retry that fails as well");
    assert_eq!(playlist.take_changed(), None, "it looks the same");

    // An answer that is none. The title stays again, and only the reason is another one.
    fails.store(200, Ordering::SeqCst);
    assert!(!opens());
    assert_eq!(playlist.take_changed().as_ref(), Some(&before));
    let row = playlist.queue_view(Some("Film")).rows[0].clone();
    assert_eq!(row.title, "Film");
    assert_eq!(row.reason_beside_title(), Some("Jellyfin item unavailable"));

    fails.store(0, Ordering::SeqCst);
    assert!(opens());
    assert_eq!(playlist.take_changed().as_ref(), Some(&before));
    let row = playlist.queue_view(Some("Film")).rows[0].clone();
    assert_eq!(row.unavailable_reason, None);
    assert_eq!(playlist.take_changed(), None);
}

/// The library that gives out the rows of Play Next. It has to live as long as they do.
pub(crate) struct Library {
    pub(crate) client: okp_core::jellyfin::Jellyfin,
    directory: tempfile::TempDir,
    fails: Arc<std::sync::atomic::AtomicU16>,
    hidden: Arc<std::sync::Mutex<String>>,
    /// How often the server was asked for titles by their numbers.
    listings: Arc<std::sync::atomic::AtomicUsize>,
    /// Whether adult content is shown.
    pub(crate) adult: bool,
}

/// One of a thousand more films that the server labels as adult content.
fn labelled(number: usize) -> String {
    format!("000000000000000000000000000af{number:03}")
}

/// The server labels this film as adult content.
pub(crate) const LABELLED: &str = "00000000000000000000000000000005";

impl Library {
    pub(crate) fn new() -> Self {
        Self::of(VIEWER)
    }

    /// The library of the viewer who has this number at the server.
    pub(crate) fn of(viewer: &'static str) -> Self {
        let mut library = Self {
            client: okp_core::jellyfin::Jellyfin::default(),
            directory: tempfile::tempdir().unwrap(),
            fails: Arc::default(),
            hidden: Arc::default(),
            listings: Arc::default(),
            adult: true,
        };
        let address = server_of_films(
            Arc::clone(&library.fails),
            Arc::clone(&library.hidden),
            viewer,
            Arc::clone(&library.listings),
        );
        library.request(serde_json::json!({"action":"login","server":address,
            "username":"Viewer","password":"test"}));
        library.policy(false);
        library
    }

    /// The answer to everything, with a new policy on its way. 0: the server is as before. Whether the
    /// policy gets through differs: one that is away has nothing to say against it.
    pub(crate) fn fails(&mut self, status: u16) {
        self.fails.store(status, Ordering::SeqCst);
        let ask = self.ask_policy(false);
        self.client.request(ask.to_string().as_bytes());
    }

    /// The server is away, or back, and the library has not heard of it.
    pub(crate) fn is_away(&self, away: bool) {
        let status = if away { 503 } else { 0 };
        self.fails.store(status, Ordering::SeqCst);
    }

    /// A new policy, which does not allow this film.
    pub(crate) fn hides(&mut self, film: &str) {
        film.clone_into(&mut self.hidden.lock().unwrap());
        self.policy(false);
    }

    /// The server says nothing for as long as somebody holds this.
    pub(crate) fn answers(&self) -> Arc<std::sync::Mutex<String>> {
        Arc::clone(&self.hidden)
    }

    pub(crate) fn signs_out(&mut self) {
        self.request(serde_json::json!({"action":"logout"}));
    }

    /// A saved playlist of one film: its batch, and the row.
    pub(crate) fn prepares(&mut self, film: &str) -> (String, PlaylistItem) {
        let row = self.play_next(film);
        let (profile, item, edition) = okp_core::jellyfin::resume_pin(row.url().unwrap()).unwrap();
        let source = okp_core::playlist_library::PlaylistSource::Jellyfin {
            profile,
            item,
            edition,
        };
        let ask = serde_json::json!({"action":"prepareplaylist","sources":[source]});
        let reply = self.request(ask);
        let text = |value: &serde_json::Value| value.as_str().unwrap().to_owned();
        let stream = text(&reply["playlistStreams"][0]);
        (text(&reply["playlistBatch"]), PlaylistItem::Url(stream))
    }

    pub(crate) fn activates(&mut self, batch: &str) {
        self.request(serde_json::json!({"action":"activateplaylist","batch":batch}));
    }

    fn request(&mut self, ask: serde_json::Value) -> serde_json::Value {
        let reply = self.client.request(ask.to_string().as_bytes());
        assert!(reply["error"].is_null(), "{ask}: {reply}");
        reply
    }

    pub(crate) fn policy(&mut self, private: bool) {
        let ask = self.ask_policy(private);
        self.request(ask);
    }

    fn ask_policy(&self, private: bool) -> serde_json::Value {
        let directory = self.directory.path().to_owned();
        serde_json::json!({"action":"visibility","show_adult":self.adult,
            "private_libraries":[],"viewing":{"directory":directory},"private_session":private})
    }

    /// The viewer has switched the subtitles off on the page of the film.
    pub(crate) fn play_next_without_subtitles(&mut self, film: &str) -> PlaylistItem {
        self.request(serde_json::json!({"action":"lookup","query":film}));
        let page = self.request(serde_json::json!({"action":"details","id":film}));
        let version = &page["versions"][0];
        let selection = serde_json::json!({"revision":version["revision"],"subtitle":-1});
        let row = self.request(serde_json::json!({"action":"queuerow","id":film,
            "version":version["id"],"selection":selection}));
        PlaylistItem::Url(row["queueStream"].as_str().unwrap().to_owned())
    }

    pub(crate) fn play_next(&mut self, film: &str) -> PlaylistItem {
        // The search finds the one whose number it has.
        self.request(serde_json::json!({"action":"lookup","query":film}));
        let row = self.request(serde_json::json!({"action":"queuerow","id":film}));
        PlaylistItem::Url(row["queueStream"].as_str().unwrap().to_owned())
    }
}

/// #1827: a film of the library stands in Up Next right after the one that plays, the last one that
/// was added first, and the same film stands there once.
#[test]
fn a_film_of_play_next_is_the_next_row_of_the_queue() {
    let mut library = Library::new();
    let rest = local("/media/rest.mkv");
    for shuffle in [false, true] {
        let (mut playlist, current) =
            playing_local(vec![local("/media/current.mkv"), rest.clone()]);
        playlist.list.set_shuffle(shuffle);
        let mut add = |film: &str| {
            let row = library.play_next(film);
            let rows = vec![row.clone()];
            let step = queue(&mut playlist, Some(&current), rows, QueueMode::PlayNext);
            assert_eq!(step, applied());
            let upcoming: Vec<_> = playlist.list.upcoming().into_iter().cloned().collect();
            (row, upcoming)
        };
        let (first, rows) = add(FILM);
        assert_eq!(rows, [first.clone(), rest.clone()], "shuffle: {shuffle}");
        let (second, rows) = add(SECOND);
        assert_eq!(
            rows,
            [second.clone(), first, rest.clone()],
            "shuffle: {shuffle}"
        );
        let (again, rows) = add(FILM);
        assert_eq!(rows, [again, second, rest.clone()], "shuffle: {shuffle}");
    }
    // Only the client in this process gives out such an address.
    let (mut playlist, current) = playing_local(vec![local("/media/current.mkv")]);
    let made_up = PlaylistItem::Url(format!("okpjellyfin://{FILM}/Jellyfin.mkv"));
    let step = queue(
        &mut playlist,
        Some(&current),
        vec![made_up],
        QueueMode::PlayNext,
    );
    assert_eq!(step, no_op());
}

/// #1827: a long queue of adult content comes back while that is not shown. The library is not kept busy
/// with a question for each of the titles, and the one that may be shown opens.
#[test]
fn a_queue_of_refused_films_is_asked_for_in_a_few_requests() {
    let mut library = Library::new();
    library.adult = false;
    let ask = library.ask_policy(false);
    let answer = library.request(ask);
    let profile = answer["playlistProfile"].as_str().unwrap().to_owned();
    let mut films: Vec<_> = (0..300).map(labelled).collect();
    films.insert(170, FILM.to_owned());
    let refs: Vec<_> = films
        .iter()
        .map(|film| JellyfinRef {
            profile: profile.clone(),
            item: film.parse().unwrap(),
            edition: film.clone(),
        })
        .collect();
    library.listings.store(0, Ordering::SeqCst);
    let streams = library.client.authorize_resume_pins(&refs).unwrap();
    // 301 titles in pages of 64, and one look at the title that is there.
    let asked = library.listings.load(Ordering::SeqCst);
    assert!((5..=8).contains(&asked), "{asked} requests");
    for (at, stream) in streams.iter().enumerate() {
        let refused = okp_core::jellyfin::is_unavailable_playlist_stream(stream);
        assert_eq!(refused, at != 170, "{at}");
    }
}

/// #1827: the viewer presses Next, and the folder of the file before is still being read. The film that
/// is being opened stays in front, and the other one behind it.
#[test]
fn a_folder_that_arrives_while_a_film_is_being_opened_costs_no_film() {
    let mut library = Library::new();
    let (mut playlist, current) = playing_local(vec![local("/media/current.mkv")]);
    let [first, second] = [FILM, SECOND].map(|film| library.play_next(film));
    for row in [&second, &first] {
        let rows = vec![row.clone()];
        queue(&mut playlist, Some(&current), rows, QueueMode::PlayNext);
    }
    let Step::Open(open) = playlist.dispatch(&PlaylistAction::Next {}, Some(&current)) else {
        panic!("no film")
    };
    playlist.opened_with(open, &accepted());
    let siblings = ["/media/a.mkv", "/media/current.mkv"].map(PathBuf::from);
    playlist.merge_folder(Path::new("/media/current.mkv"), siblings.to_vec(), &[]);
    assert_eq!(playlist.list.current(), Some(&first));
    let upcoming = playlist.list.upcoming();
    assert_eq!(upcoming.first(), Some(&&second));
    playlist.take_changed();
    for row in [&first, &second] {
        assert!(okp_core::jellyfin::added_row_lives(row.url().unwrap()));
    }
}

/// #1827: with Shuffle a row is moved while a film of Play Next is still being opened. The files that
/// were not heard yet are all still to come.
#[test]
fn a_drag_while_a_film_is_being_opened_deals_no_order() {
    let mut library = Library::new();
    let files: Vec<_> = (0..20).map(|n| local(&format!("/media/{n}.mkv"))).collect();
    let mut playlist = quiet();
    playlist.list = Playlist::from_items(files.clone(), Some(&files[10]), false);
    playlist.list.set_shuffle(true);
    let film = library.play_next(FILM);
    let rows = vec![film.clone()];
    queue(&mut playlist, Some(&files[10]), rows, QueueMode::PlayNext);
    let Step::Open(open) = playlist.dispatch(&PlaylistAction::Next {}, Some(&files[10])) else {
        panic!("no film")
    };
    playlist.opened_with(open, &accepted());
    let turns = |list: &Playlist| list.upcoming().into_iter().cloned().collect::<Vec<_>>();
    let before = turns(&playlist.list);
    assert_eq!(before.len(), 19);
    assert!(playlist.reorder(2, 15));
    assert_eq!(turns(&playlist.list), before);
}

/// #1827: Play Next while a folder is still being read. The film stands right behind what opens, and
/// before one that was added earlier.
#[test]
fn a_film_that_is_added_during_a_read_is_the_next_one() {
    let mut library = Library::new();
    let (mut playlist, current) = playing_local(vec![local("/media/current.mkv")]);
    let [first, second] = [FILM, SECOND].map(|film| library.play_next(film));
    for row in [&second, &first] {
        queue(
            &mut playlist,
            Some(&current),
            vec![row.clone()],
            QueueMode::PlayNext,
        );
    }
    let read = vec![local("/new/1.mkv"), local("/new/2.mkv")];
    let list = scan::Resolution::List(read.clone());
    let queued = std::slice::from_ref(&first);
    let step = playlist.resolved(&playlist.list, list, queued, Vec::new());
    let Background::Open(open) = step else {
        panic!("{step:?}")
    };
    playlist.opened_with(open, &accepted());
    assert_eq!(
        playlist.list.items(),
        [read[0].clone(), first, second, read[1].clone()]
    );
}

/// #1827: the viewer opens something else while films of Play Next wait. The rest of the queue is
/// replaced, and they follow the new film in their order.
#[test]
fn films_of_play_next_follow_whatever_is_opened_instead() {
    let mut library = Library::new();
    let page = clip();
    type Way = (&'static str, fn(&mut SessionPlaylist, &PlaylistItem));
    let ways: [Way; 3] = [
        ("opened", |playlist, page| {
            playlist.followed_open(page.clone(), OpenOutcome::Opened);
        }),
        ("the engine did not take it", |playlist, page| {
            playlist.followed_open(page.clone(), OpenOutcome::Failed);
        }),
        ("closed first", |playlist, page| {
            playlist.closed();
            assert_eq!(playlist.list.items(), []);
            playlist.followed_open(page.clone(), OpenOutcome::Opened);
        }),
    ];
    for (way, open) in ways {
        let (mut playlist, current) =
            playing_local(vec![local("/media/current.mkv"), local("/media/rest.mkv")]);
        let [first, second] = [FILM, SECOND].map(|film| library.play_next(film));
        for row in [&second, &first] {
            queue(
                &mut playlist,
                Some(&current),
                vec![row.clone()],
                QueueMode::PlayNext,
            );
        }
        open(&mut playlist, &page);
        let expected = [page.clone(), first.clone(), second.clone()];
        assert_eq!(playlist.list.items(), expected, "{way}");
        assert_eq!(playlist.list.current(), Some(&page), "{way}");
        // The first of them has its turn. What is opened after that has only the other one behind it.
        let step = playlist.dispatch(&PlaylistAction::Next {}, Some(&page));
        assert_eq!(carry_out(&mut playlist, step), Some(first.clone()), "{way}");
        playlist.played(&first);
        playlist.followed_open(page.clone(), OpenOutcome::Opened);
        assert_eq!(playlist.list.items(), [page.clone(), second], "{way}");
    }
}

/// The viewer opens the waiting film itself, or its folder is listed while it waits.
#[test]
fn a_film_of_play_next_does_not_come_twice_and_goes_before_the_folder() {
    let mut library = Library::new();
    let (mut playlist, current) = playing_local(vec![local("/media/current.mkv")]);
    let row = library.play_next(FILM);
    queue(
        &mut playlist,
        Some(&current),
        vec![row.clone()],
        QueueMode::PlayNext,
    );
    let siblings = ["a", "current", "z"].map(|name| PathBuf::from(format!("/media/{name}.mkv")));
    playlist.merge_folder(Path::new("/media/current.mkv"), siblings.to_vec(), &[]);
    let [a, z] = [local("/media/a.mkv"), local("/media/z.mkv")];
    assert_eq!(playlist.list.items(), [a, current, row, z]);

    library.request(serde_json::json!({"action":"resume"}));
    let ask = serde_json::json!({"action":"play","id":FILM,"version":FILM,"lookup":true});
    let stream = library.request(ask)["stream"].as_str().unwrap().to_owned();
    let film = PlaylistItem::Url(stream);
    playlist.followed_open(film.clone(), OpenOutcome::Opened);
    assert_eq!(playlist.list.items(), [film]);
}

/// The private session begins or ends: its films and those of before do not meet.
#[test]
fn a_film_of_play_next_does_not_cross_a_private_session() {
    let mut library = Library::new();
    for private in [true, false] {
        library.policy(!private);
        let (mut playlist, current) = playing_local(vec![local("/media/current.mkv")]);
        let row = library.play_next(FILM);
        queue(
            &mut playlist,
            Some(&current),
            vec![row],
            QueueMode::PlayNext,
        );
        assert_eq!(playlist.list.items().len(), 2);
        library.policy(private);
        playlist.followed_open(clip(), OpenOutcome::Opened);
        assert_eq!(playlist.list.items(), [clip()], "private: {private}");
    }
}
