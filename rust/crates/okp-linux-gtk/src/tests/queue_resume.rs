//! Up Next across a stop and a new start (#993): the shell's own start, launch queue, engine and
//! close code over one profile directory.

use super::karaoke::{LocalKaraokeServer, ServerBehavior};
use super::*;
use crate::karaoke::ShellKaraoke;
use crate::queue_resume::{
    begin_queue_resume, forget_source, poll_queue_resume, save_queue_for_next_start,
};
use okp_core::media_lanes::MediaLane;

/// Only a step that never happens uses this up.
const LIMIT: Duration = Duration::from_secs(60);

fn tone(path: &Path, seconds: u32) {
    const RATE: u32 = 8_000;
    let data = vec![0_u8; (RATE * seconds * 2) as usize];
    let mut bytes = Vec::with_capacity(44 + data.len());
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16_u32.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&RATE.to_le_bytes());
    bytes.extend_from_slice(&(RATE * 2).to_le_bytes());
    bytes.extend_from_slice(&2_u16.to_le_bytes());
    bytes.extend_from_slice(&16_u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&data);
    fs::write(path, bytes).expect("a sound file");
}

/// One run of the player.
struct Run {
    state: Rc<RefCell<PlayerState>>,
    delivery: LaunchDeliveryGate,
}

impl Run {
    fn start(root: &Path, args: &[&Path]) -> Self {
        let state = Rc::new(RefCell::new(PlayerState {
            settings: settings::SettingsStore::open_at(root.join("config/settings.json")),
            history: history::HistoryStore::open_test(root.join("history.json")),
            ..PlayerState::default()
        }));
        let args = args.iter().map(|arg| arg.as_os_str().to_owned()).collect();
        let CommandLineLaunch::Args(launch) = command_line_launch(args, None, None) else {
            panic!("not a link");
        };
        begin_queue_resume(&state, launch.explicit);
        let delivery = Rc::new(RefCell::new(launch_args::LaunchDelivery::with_startup(
            LaunchRequest::Args(launch),
        )));
        let run = Self { state, delivery };
        mark_startup_window_mapped(&run.delivery, &run.state);
        let silent = [("ao".to_owned(), "null".to_owned())];
        let mut mpv = Mpv::new_headless_with_options(&silent).expect("libmpv is required");
        mpv.start_event_pump();
        run.state.borrow_mut().mpv = Some(mpv);
        mark_startup_player_ready(&run.delivery, &run.state);
        run
    }

    fn playback(&self) -> PlaybackState {
        let state = self.state.borrow();
        state.mpv.as_ref().unwrap().observed_playback_state()
    }

    fn position(&self) -> f64 {
        self.playback().time_pos.unwrap_or(-1.0)
    }

    /// The part of the window's poll that needs no widgets.
    fn poll(&self) {
        poll_queue_resume(&self.state);
        let loading = {
            let state = self.state.borrow();
            // As the window: until a video is looked up, the engine tells of the source before it.
            state.media_load_state == network_media::MediaLoadState::Loading
                && !state.url_resolver.is_resolving()
        };
        if loading && self.playback().duration.is_some() && self.playback().time_pos.is_some() {
            self.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
            history_media_loaded(&self.state);
        }
        refresh_history(&self.state);
        poll_playlist(&self.state);
        crate::music_lane::sync_loaded(&self.state, has_loaded_media(&self.state));
    }

    fn until(&self, what: &str, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + LIMIT;
        while !done(self) {
            assert!(Instant::now() < deadline, "never happened: {what}");
            self.poll();
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn until_loaded(&self) {
        self.until("the media loads", |run| {
            run.state.borrow().media_load_state == network_media::MediaLoadState::Playing
        });
    }

    /// Long enough for a saved queue to be read and to load, were there one.
    fn stays_empty(&self) {
        let deadline = Instant::now() + Duration::from_millis(700);
        while Instant::now() < deadline {
            self.poll();
            assert!(!has_loaded_media(&self.state));
            thread::sleep(Duration::from_millis(5));
        }
        assert!(self.state.borrow().playlist.list().is_empty());
    }

    fn items(&self) -> Vec<PlaylistItem> {
        self.state.borrow().playlist.list().items().to_vec()
    }

    fn index(&self) -> Option<usize> {
        self.state.borrow().playlist.list().current_index()
    }

    /// What the window does when it closes, without the window.
    fn stop(self) {
        save_current_progress(&self.state);
        if let Some(worker) = save_queue_for_next_start(&self.state, LIMIT) {
            worker.join().unwrap();
        }
        let _ = self.state.borrow_mut().history.finish();
        self.state.borrow_mut().mpv.take();
    }
}

struct Folder {
    root: tempfile::TempDir,
    files: Vec<PathBuf>,
}

impl Folder {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("config")).unwrap();
        fs::create_dir(root.path().join("media")).unwrap();
        let files: Vec<_> = (0..5)
            .map(|n| root.path().join(format!("media/track-{n}.wav")))
            .collect();
        for file in &files {
            tone(file, 120);
        }
        Self { root, files }
    }

    fn item(&self, index: usize) -> PlaylistItem {
        PlaylistItem::Local(self.files[index].clone())
    }

    fn start(&self) -> Run {
        Run::start(self.root.path(), &[])
    }

    /// Plays tracks 0, 1, 2 from the second one.
    fn playing(&self) -> Run {
        let run = self.start();
        assert!(play_list(
            &run.state,
            vec![self.item(0), self.item(1), self.item(2)]
        ));
        assert!(jump_playlist_index(&run.state, 1));
        run.until_loaded();
        run
    }

    fn document(&self) -> PathBuf {
        self.root.path().join("config/queue-resume.json")
    }
}

#[test]
fn private_local_queue_toggle_without_opening_never_interrupts_playback() {
    let folder = Folder::new();
    let run = folder.playing();
    let public = run.items();
    let generation = run.state.borrow().source_generation;
    for private in [true, false] {
        let before = run.position();
        run.private(private);
        assert_eq!(run.state.borrow().source_generation, generation);
        assert_eq!(run.items(), public);
        assert_eq!(run.index(), Some(1));
        run.until("checkpoint follows private switch", |_| {
            folder.document().exists() == private
        });
        run.until("playback continues", |run| {
            assert!(!run.playback().paused);
            assert_eq!(run.state.borrow().source_generation, generation);
            run.position() > before + 0.1
        });
    }
    assert!(run.state.borrow().playlist.for_next_start().is_some());
    assert!(
        run.state
            .borrow()
            .playlist
            .save_m3u(folder.root.path().join("public.m3u"))
            .is_ok()
    );
    run.stop();
    let next = folder.start();
    next.until_loaded();
    assert_eq!(next.items(), public);
}

#[test]
fn private_local_queue_discards_edits_in_place_and_can_be_saved() {
    let folder = Folder::new();
    let run = folder.playing();
    let public = run.items();
    let generation = run.state.borrow().source_generation;
    {
        let mut state = run.state.borrow_mut();
        state
            .playlist
            .set_repeat(okp_core::playlist::RepeatMode::All);
        state.playlist.set_shuffle(true);
    }
    let order = run
        .state
        .borrow()
        .playlist
        .list()
        .shuffled_order()
        .unwrap()
        .to_vec();
    run.private(true);
    assert!(crate::playlist_ops::clear_playlist_queue(&run.state));
    {
        let mut state = run.state.borrow_mut();
        state
            .playlist
            .set_repeat(okp_core::playlist::RepeatMode::Off);
        state.playlist.set_shuffle(false);
        state.playlist.queue(
            vec![folder.item(4)],
            okp_core::playlist::QueueInsertMode::PlayNext,
            Some(&folder.item(1)),
        );
    }
    run.private(false);
    {
        let state = run.state.borrow();
        assert_eq!(state.source_generation, generation);
        assert_eq!(state.playlist.list().items(), public);
        assert_eq!(
            state.playlist.list().repeat(),
            okp_core::playlist::RepeatMode::All
        );
        assert_eq!(
            state.playlist.list().shuffled_order(),
            Some(order.as_slice())
        );
        assert!(!state.playlist.is_private());
        assert!(state.playlist.for_next_start().is_some());
        assert!(
            state
                .playlist
                .save_m3u(folder.root.path().join("public.m3u"))
                .is_ok()
        );
    }
    run.stop();
    let next = folder.start();
    next.until_loaded();
    assert_eq!(next.items(), public);
}

#[test]
fn private_local_queue_keeps_its_public_place_until_playing_again() {
    for plays in [false, true] {
        let folder = Folder::new();
        let run = folder.playing();
        seek_absolute(&run.state, 35.0);
        run.until("the public seek", |run| run.position() >= 35.0);
        run.private(true);
        seek_absolute(&run.state, 65.0);
        run.until("the private seek", |run| run.position() >= 65.0);
        run.state
            .borrow()
            .mpv
            .as_ref()
            .unwrap()
            .set_paused(true)
            .unwrap();
        run.until("paused", |run| run.playback().paused);
        run.private(false);
        if plays {
            run.state
                .borrow()
                .mpv
                .as_ref()
                .unwrap()
                .set_paused(false)
                .unwrap();
            run.until("public playback", |run| {
                !run.playback().paused && run.position() > 66.0
            });
        }
        run.stop();
        let next = folder.start();
        next.until_loaded();
        next.until("resumed paused", |run| {
            run.playback().paused && run.position() > 0.0
        });
        // The decoder can land one audio sample before the requested seek.
        let expected = if plays { 65.5..70.0 } else { 34.5..39.0 };
        assert!(expected.contains(&next.position()), "{}", next.position());
    }
}

#[test]
fn private_local_history_freezes_the_playhead_and_bookmarks_until_public_playback() {
    let folder = Folder::new();
    let run = folder.playing();
    let item = folder.item(1);
    seek_absolute(&run.state, 37.0);
    run.until("the public playhead", |run| run.position() >= 37.0);
    run.state
        .borrow_mut()
        .history
        .add_bookmark_persisted(&item, 30.0, None, false)
        .unwrap();
    run.private(true);
    let saved = run
        .state
        .borrow()
        .history
        .resume_position_for_source(&item)
        .unwrap();
    assert!((36.5..40.0).contains(&saved), "{saved}");
    seek_absolute(&run.state, 65.0);
    run.until("the private playhead", |run| run.position() >= 65.0);
    run.state
        .borrow()
        .mpv
        .as_ref()
        .unwrap()
        .set_paused(true)
        .unwrap();
    run.until("paused inside private mode", |run| run.playback().paused);
    {
        let mut state = run.state.borrow_mut();
        assert_eq!(
            state
                .history
                .add_bookmark_persisted(&item, 65.0, None, true)
                .unwrap(),
            okp_core::history::HistoryWriteResult::Suppressed
        );
        assert!(
            !state
                .history
                .remove_bookmark_persisted(&item, 30.0)
                .unwrap()
        );
    }
    run.private(false);
    save_current_progress(&run.state);
    {
        let mut state = run.state.borrow_mut();
        assert_eq!(state.history.resume_position_for_source(&item), Some(saved));
        assert_eq!(state.history.bookmarks(&item), vec![30.0]);
        assert_eq!(
            state
                .history
                .add_bookmark_persisted(&item, 65.0, None, false)
                .unwrap(),
            okp_core::history::HistoryWriteResult::Changed
        );
        state.mpv.as_ref().unwrap().set_paused(false).unwrap();
    }
    run.until("the public playhead advances", |run| run.position() > 66.0);
    save_current_progress(&run.state);
    assert!(
        run.state
            .borrow()
            .history
            .resume_position_for_source(&item)
            .unwrap()
            > 65.0
    );
}

#[test]
fn private_local_queue_auto_advance_returns_to_the_previous_row_paused() {
    let folder = Folder::new();
    let run = folder.playing();
    seek_absolute(&run.state, 25.0);
    run.until("the public position", |run| run.position() >= 25.0);
    run.private(true);
    assert!(crate::playlist_ops::advance_playlist_on_eof(&run.state));
    assert_eq!(run.index(), Some(2));
    run.private(false);
    run.until_loaded();
    assert_eq!(run.index(), Some(1));
    run.until("paused at the public position", |run| {
        run.playback().paused && (24.5..29.0).contains(&run.position())
    });
}

#[test]
fn private_local_queue_only_loses_the_history_row_that_was_removed() {
    let folder = Folder::new();
    let run = folder.playing();
    run.private(true);
    crate::queue_resume::forget_source(&mut run.state.borrow_mut(), &folder.item(4));
    crate::queue_resume::forget_source(&mut run.state.borrow_mut(), &folder.item(2));
    run.private(false);
    assert_eq!(run.items(), vec![folder.item(0), folder.item(1)]);
    assert_eq!(run.index(), Some(1));
}

#[test]
fn private_local_queue_drops_only_the_album_started_by_the_guest_before_a_remote_tick() {
    for guest_album in [false, true] {
        let folder = Folder::new();
        let run = folder.playing();
        if guest_album {
            run.private(true);
        }
        run.play_a_song(&folder);
        run.until_loaded();
        if !guest_album {
            run.private(true);
        }
        assert!(crate::music_lane::start_lane(
            &run.state,
            MediaLane::Video,
            vec![folder.item(4)],
            0,
            0.0,
        ));
        run.until_loaded();
        assert_eq!(
            run.state.borrow().lanes.parked_lane(),
            Some(MediaLane::Music)
        );
        run.private(false);
        assert_eq!(
            run.state.borrow().lanes.parked_lane(),
            (!guest_album).then_some(MediaLane::Music)
        );
    }
}

#[test]
fn late_private_album_start_is_not_kept_in_the_return_pill() {
    let folder = Folder::new();
    let run = folder.playing();
    run.private(true);
    run.private(false);
    // This is the same delayed-open path used by the Jellyfin album callback.
    assert!(crate::playlist_ops::opens_late_after(
        &run.state,
        true,
        || {
            crate::music_lane::start_lane(
                &run.state,
                MediaLane::Music,
                vec![folder.item(3)],
                0,
                0.0,
            )
        }
    ));
    assert!(run.state.borrow().playlist.opened_private());
    take_file_loaded(&run);
    run.until_loaded();
    run.private(true);
    assert!(crate::music_lane::start_lane(
        &run.state,
        MediaLane::Video,
        vec![folder.item(4)],
        0,
        0.0,
    ));
    assert_eq!(
        run.state.borrow().lanes.parked_lane(),
        Some(MediaLane::Music)
    );
    run.private(false);
    assert_ne!(
        run.state.borrow().lanes.parked_lane(),
        Some(MediaLane::Music)
    );
}

#[test]
fn a_late_private_lane_start_marks_its_waiting_place_private() {
    let folder = Folder::new();
    let run = folder.playing();
    let page = PlaylistItem::Url(PAGE.to_owned());
    run.private(true);
    run.private(false);

    run.state.borrow_mut().queue_resume.wait(page.clone(), 23.0);
    assert!(crate::playlist_ops::opens_late_after(
        &run.state,
        true,
        || {
            crate::music_lane::start_lane(&run.state, MediaLane::Video, vec![page.clone()], 0, 23.0)
        }
    ));
    let state = run.state.borrow();
    assert!(!state.private_session);
    assert_eq!(state.queue_resume.place_of(&page), Some(23.0));
    assert!(state.queue_resume.is_private_place(&page));
}

#[test]
fn private_local_held_eof_does_not_finish_public_history() {
    let folder = Folder::new();
    let run = folder.playing();
    let item = folder.item(1);
    {
        let mut state = run.state.borrow_mut();
        state.playlist.set_auto_advance(false);
        state
            .mpv
            .as_ref()
            .unwrap()
            .command_async_with_userdata(&["set", "keep-open", "always"], 0)
            .unwrap();
    }
    seek_absolute(&run.state, 37.0);
    run.until("the public playhead", |run| run.position() >= 37.0);
    run.private(true);
    let saved = run
        .state
        .borrow()
        .history
        .resume_position_for_source(&item)
        .expect("public History saved at private entry");

    seek_absolute(&run.state, 119.0);
    run.until("libmpv holds the file at EOF", |run| {
        run.state
            .borrow()
            .mpv
            .as_ref()
            .unwrap()
            .observed_end()
            .is_some()
            && run.playback().paused
    });
    // Exercise the history transition even if it has seen the private EOF.
    finish_current_progress(&run.state, None, None, Some(120.0));
    let generation = run.state.borrow().source_generation;
    run.private(false);
    assert_eq!(run.state.borrow().source_generation, generation);

    let deadline = Instant::now() + Duration::from_millis(300);
    while Instant::now() < deadline {
        run.poll();
        let state = run.state.borrow();
        let mpv = state.mpv.as_ref().unwrap();
        assert!(mpv.observed_end().is_some());
        assert!(!mpv.take_lifecycle_events().iter().any(|event| matches!(
            event,
            MpvEvent::EndFile {
                reason: EndFileReason::Eof,
                ..
            }
        )));
        assert_eq!(state.history.resume_position_for_source(&item), Some(saved));
        drop(state);
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn private_local_queue_returns_paused_after_close() {
    let folder = Folder::new();
    let run = folder.playing();
    let public = run.items();
    run.private(true);
    clear_loaded_media_state(&run.state);
    run.private(false);
    run.until_loaded();
    assert_eq!(run.items(), public);
    assert_eq!(run.index(), Some(1));
    run.until("paused", |run| run.playback().paused);
    assert!(!folder.document().exists());
}

#[test]
fn private_local_queue_cleared_in_history_does_not_return() {
    let folder = Folder::new();
    let run = folder.playing();
    run.private(true);
    run.until("public checkpoint", |_| folder.document().exists());
    crate::playback::clear_history_state(&mut run.state.borrow_mut()).unwrap();
    assert!(!folder.document().exists());
    run.private(false);
    assert_eq!(run.index(), Some(1));
    run.stop();
    assert!(!folder.document().exists());
}

#[test]
fn private_local_queue_returns_paused_after_guest_replacement() {
    let folder = Folder::new();
    let run = folder.playing();
    seek_absolute(&run.state, 35.0);
    run.until("public position", |run| run.position() > 35.0);
    let public = run.items();
    run.private(true);
    assert_eq!(run.items(), public);
    run.until("public checkpoint", |_| folder.document().exists());
    assert!(play_list(&run.state, vec![folder.item(3), folder.item(4)]));
    run.until_loaded();
    run.private(false);
    run.until_loaded();
    assert_eq!(run.items(), public);
    assert_eq!(run.index(), Some(1));
    run.until("paused at the public position", |run| {
        run.playback().paused && (34.5..40.0).contains(&run.position())
    });
    assert!(!folder.document().exists());
    assert!(!run.state.borrow().playlist.is_private());
    run.stop();
    let next = folder.start();
    next.until_loaded();
    assert_eq!(next.items(), public);
    assert_eq!(next.index(), Some(1));
}

#[test]
fn a_new_start_brings_back_the_edited_queue_paused_and_play_goes_on_from_there() {
    let folder = Folder::new();
    let run = folder.start();
    // The first track is queued twice: the second occurrence plays.
    let rows = [0, 1, 0, 2].map(|index| folder.item(index)).to_vec();
    assert!(play_list(&run.state, rows));
    assert!(jump_playlist_index(&run.state, 2));
    for index in [4, 3] {
        assert!(matches!(
            queue_playlist_items(
                &run.state,
                vec![folder.item(index)],
                QueueInsertMode::PlayNext
            ),
            QueueOutcome::Queued(1)
        ));
    }
    run.until_loaded();
    seek_absolute(&run.state, 77.0);
    run.until("the track plays past 77 s", |run| run.position() > 77.0);
    let (items, left) = (run.items(), run.position());
    run.stop();
    assert!(folder.document().exists());

    let run = folder.start();
    run.until_loaded();
    assert_eq!(run.items(), items);
    assert_eq!(run.index(), Some(2));
    run.until("the place is back", |run| {
        (left - 0.5..left + 5.0).contains(&run.position())
    });
    let place = run.position();
    let deadline = Instant::now() + Duration::from_millis(400);
    while Instant::now() < deadline {
        run.poll();
        assert!(run.playback().paused, "it played on its own");
        thread::sleep(Duration::from_millis(5));
    }
    // libmpv reports the place it was asked for until the sound is ready.
    assert!((run.position() - place).abs() < 0.05);
    assert!(run.state.borrow().history.awaiting_play());
    assert!(!folder.document().exists(), "one quit, one start");

    set_playback_paused(&run.state, false);
    run.until("it goes on", |run| run.position() > place + 0.2);
    assert!(!run.state.borrow().history.awaiting_play());
    for index in [3, 4] {
        assert!(navigate_playlist(&run.state, 1));
        assert_eq!(
            run.state.borrow().current_file.as_deref(),
            Some(folder.files[index].as_path())
        );
    }
}

#[test]
fn an_album_comes_back_in_the_music_lane() {
    let folder = Folder::new();
    let run = folder.start();
    let songs = vec![folder.item(0), folder.item(1)];
    assert!(crate::music_lane::start_lane(
        &run.state,
        MediaLane::Music,
        songs.clone(),
        1,
        30.0
    ));
    run.until("the song plays", |run| run.position() > 30.0);
    run.until_loaded();
    run.stop();

    let run = folder.start();
    run.until_loaded();
    assert!(crate::music_lane::music_is_loaded(&run.state));
    assert_eq!(
        crate::music_lane::music_queue(&run.state.borrow()),
        (songs, Some(1))
    );
    assert!(run.playback().paused);
}

#[test]
fn a_start_with_something_to_open_never_gets_the_old_queue() {
    let folder = Folder::new();
    folder.playing().stop();
    let run = Run::start(folder.root.path(), &[&folder.files[4]]);
    run.until_loaded();
    assert_eq!(
        run.state.borrow().current_file.as_deref(),
        Some(folder.files[4].as_path())
    );
    run.until("it plays", |run| !run.playback().paused);
    assert!(!folder.document().exists());

    // Naming a file the player cannot open is a start with something to open too.
    run.stop();
    assert!(folder.document().exists());
    let notes = folder.root.path().join("notes.txt");
    let run = Run::start(folder.root.path(), &[&notes]);
    run.stays_empty();
    assert!(!folder.document().exists());
}

#[test]
fn a_file_another_program_sends_during_the_start_wins() {
    let folder = Folder::new();
    folder.playing().stop();
    let run = folder.start();
    deliver_launch_request(
        &run.delivery,
        &run.state,
        LaunchRequest::Open(folder.item(4)),
    );
    run.until_loaded();
    assert_eq!(
        run.state.borrow().current_file.as_deref(),
        Some(folder.files[4].as_path())
    );
    run.until("it plays", |run| !run.playback().paused);
}

#[test]
fn a_request_that_opens_nothing_still_keeps_the_old_queue_away() {
    let folder = Folder::new();
    folder.playing().stop();
    let run = folder.start();
    deliver_launch_request(
        &run.delivery,
        &run.state,
        LaunchRequest::Open(PlaylistItem::Local(folder.root.path().join("notes.txt"))),
    );
    run.stays_empty();
}

#[test]
fn closed_private_and_forgotten_media_do_not_come_back() {
    type Leave = fn(&Run, &Folder);
    let ways: [(&str, Leave); 5] = [
        ("Close Media", |run, _| clear_loaded_media_state(&run.state)),
        ("Private Session", |run, _| {
            set_private_session(&mut run.state.borrow_mut(), true);
        }),
        ("a queue from a Private Session", |run, _| {
            set_private_session(&mut run.state.borrow_mut(), true);
            set_private_session(&mut run.state.borrow_mut(), false);
        }),
        ("Resume playback off", |run, _| {
            run.state.borrow_mut().settings.set_resume_enabled(false);
        }),
        ("a row removed from History", |run, folder| {
            forget_source(&mut run.state.borrow_mut(), &folder.item(2));
        }),
    ];
    for (way, leave) in ways {
        let folder = Folder::new();
        let run = folder.playing();
        leave(&run, &folder);
        run.stop();
        assert!(!folder.document().exists(), "{way}");
        folder.start().stays_empty();
    }
}

/// The window handles the end of the item before it looks at the engine again.
#[test]
fn a_restored_item_that_ends_at_once_leads_to_the_next_one() {
    for played in [true, false] {
        let folder = Folder::new();
        folder.playing().stop();
        let run = folder.start();
        run.until_loaded();
        assert!(run.state.borrow().history.awaiting_play());
        if played {
            set_playback_paused(&run.state, false);
            let deadline = Instant::now() + LIMIT;
            while run.playback().paused {
                assert!(Instant::now() < deadline, "Play never reached the engine");
                thread::sleep(Duration::from_millis(2));
            }
        }
        assert!(current_item_ended(&run.state, None, None, Some(120.0)));
        assert_eq!(
            run.state.borrow().current_file.as_deref(),
            Some(folder.files[2].as_path())
        );
        assert_eq!(run.playback().paused, !played);
        // Nobody has pressed Play, so what follows by itself waits for that too (#1660).
        let state = run.state.borrow();
        assert_eq!(state.history.awaiting_play(), !played);
        assert_eq!(state.history.is_held(), !played);
    }
}

#[test]
fn a_queue_still_coming_back_goes_with_the_history() {
    type Forget = fn(&Run, &Folder);
    let ways: [Forget; 2] = [
        |run, _| {
            clear_history_state(&mut run.state.borrow_mut()).unwrap();
        },
        |run, folder| forget_source(&mut run.state.borrow_mut(), &folder.item(1)),
    ];
    for forget in ways {
        let folder = Folder::new();
        folder.playing().stop();
        let run = folder.start();
        forget(&run, &folder);
        run.stays_empty();
        run.stop();
        assert!(!folder.document().exists());
    }
}

#[test]
fn a_folder_opened_in_a_private_session_over_an_album_does_not_come_back() {
    let folder = Folder::new();
    let films = folder.root.path().join("films");
    fs::create_dir(&films).unwrap();
    tone(&films.join("private.wav"), 120);
    let run = folder.start();
    assert!(crate::music_lane::start_lane(
        &run.state,
        MediaLane::Music,
        vec![folder.item(0)],
        0,
        0.0
    ));
    run.until_loaded();
    set_private_session(&mut run.state.borrow_mut(), true);
    assert!(open_selected_local_paths(
        &run.state,
        vec![films.clone()],
        ""
    ));
    assert!(run.state.borrow().playlist.is_opening());
    set_private_session(&mut run.state.borrow_mut(), false);
    run.until("the folder opens", |run| {
        run.state.borrow().current_file.as_deref() == Some(films.join("private.wav").as_path())
    });
    run.until_loaded();
    assert!(!crate::music_lane::music_is_loaded(&run.state));
    run.stop();
    assert!(!folder.document().exists());
}

/// The file that `arg` opens when the player is started in `folder`.
fn named_on_the_command_line(arg: &str, folder: &Path) -> PathBuf {
    let args = std::iter::once(arg.into());
    let launch = crate::window::parse_launch_args_from_cwd(args, Some(folder));
    match launch.items.as_slice() {
        [PlaylistItem::Local(path)] => path.clone(),
        items => panic!("{items:?}"),
    }
}

#[test]
fn a_file_named_from_the_folder_above_comes_back() {
    let folder = Folder::new();
    let songs = folder.root.path().join("config");
    let named = named_on_the_command_line("../media/track-1.wav", &songs);
    assert_eq!(named, folder.files[1]);
    let run = Run::start(folder.root.path(), &[&named]);
    run.until_loaded();
    run.stop();
    assert!(folder.document().exists());
}

#[test]
fn a_film_left_for_the_next_one_in_a_playlist_file_keeps_its_place_after_a_new_start() {
    let folder = Folder::new();
    let lists = folder.root.path().join("lists");
    fs::create_dir(&lists).unwrap();
    let list = lists.join("films.m3u");
    fs::write(&list, "../media/track-0.wav\n../media/track-1.wav\n").unwrap();
    let run = {
        let _serial = SAVE_SHUTDOWN_CONTEXT_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let context = glib::MainContext::default();
        let _guard = context.acquire().unwrap();
        let run = Run::start(folder.root.path(), &[&list]);
        assert!(!run.delivery.borrow().is_idle());
        run_main_context_until(&context, || run.delivery.borrow().is_idle());
        assert!(run.delivery.borrow().is_idle());
        run
    };
    run.until_loaded();
    seek_absolute(&run.state, 77.0);
    run.until("the first one plays past 77 s", |run| run.position() > 77.0);
    let left = run.position();
    // History saves the place that the last poll saw.
    run.poll();
    assert!(navigate_playlist(&run.state, 1));
    // The engine shows the time of the one before for a moment.
    run.until("the second one plays", |run| {
        run.position() > 0.0 && run.position() < 60.0
    });
    run.until_loaded();
    run.stop();

    let run = folder.start();
    run.until_loaded();
    assert_eq!(run.items(), [folder.item(0), folder.item(1)]);
    assert_eq!(run.index(), Some(1));
    assert!(navigate_playlist(&run.state, -1));
    let start = run
        .state
        .borrow()
        .pending_resume
        .map(|pending| pending.target.seconds);
    assert!(
        start.is_some_and(|start| (left - 0.5..left + 5.0).contains(&start)),
        "it starts at {start:?}, left at {left}"
    );
    assert_eq!(run.state.borrow().history.entry_count(), 2, "one row each");
}

/// The engine loaded the open source, as the window learns it.
fn take_file_loaded(run: &Run) {
    let events = {
        let mut state = run.state.borrow_mut();
        let state = &mut *state;
        let mpv = state.mpv.as_ref().unwrap();
        state
            .resolved_playback
            .take_entry_events(mpv, &mut state.url_resolver)
    };
    for event in events {
        if matches!(event.event, MpvEvent::FileLoaded { .. })
            && !is_stale_engine_entry(&run.state, event.playlist_entry_id)
        {
            run.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
            history_media_loaded(&run.state);
        }
    }
}

/// For a file that is opened over another: until it has loaded, the engine shows the length of the
/// one before, which is enough for [`Run::until_loaded`], and a seek would be lost with that one.
fn until_file_loaded(run: &Run) {
    let deadline = Instant::now() + LIMIT;
    while run.state.borrow().media_load_state != network_media::MediaLoadState::Playing {
        assert!(Instant::now() < deadline, "the file never loaded");
        take_file_loaded(run);
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_file_opened_over_another_starts_from_its_own_place() {
    // The place History remembers, and one that a link or a command line names.
    for named in [None, Some(80.0)] {
        let folder = Folder::new();
        let run = folder.start();
        assert!(play_list(&run.state, vec![folder.item(0), folder.item(1)]));
        run.until_loaded();
        let before = run.playback().duration.expect("the length of the first");
        run.state.borrow_mut().history.record_source_with_title(
            &folder.item(1),
            50.0,
            120.0,
            false,
            false,
            okp_core::nfo_metadata::HistoryTitleUpdate::Preserve,
        );
        assert!(navigate_playlist(&run.state, 1));
        if let Some(seconds) = named {
            seek_current_media_to(&run.state, seconds);
        }
        let place = named.unwrap_or(50.0);
        let pending = || {
            let state = run.state.borrow();
            state.pending_resume.map(|pending| pending.target.seconds)
        };

        // A poll that still sees the length of the first file.
        try_pending_resume(&run.state, before);
        assert_eq!(pending(), Some(place), "the first file took the seek");

        until_file_loaded(&run);
        // Some streams tell their length later than they load.
        try_pending_resume(&run.state, 0.0);
        assert_eq!(pending(), Some(place));

        run.until("the second file goes on from its place", |run| {
            try_pending_resume(&run.state, run.playback().duration.unwrap_or(0.0));
            (place - 0.5..place + 5.0).contains(&run.position())
        });
        assert_eq!(pending(), None);
    }
}

#[test]
fn subtitles_for_a_file_that_is_still_loading_wait_for_it() {
    let folder = Folder::new();
    let run = folder.start();
    assert!(play_list(&run.state, vec![folder.item(0)]));
    run.until_loaded();
    let subtitles = folder.root.path().join("next.srt");
    fs::write(&subtitles, "1\n00:00:01,000 --> 00:00:02,000\nHello\n").unwrap();

    // The next file was asked for and the engine still has this one.
    run.state.borrow_mut().media_load_state = network_media::MediaLoadState::Loading;
    assert!(load_subtitle_path(&run.state, subtitles.clone()));
    try_pending_subtitles(&run.state);
    assert_eq!(run.state.borrow().pending_subtitles, [subtitles]);

    run.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
    try_pending_subtitles(&run.state);
    assert!(run.state.borrow().pending_subtitles.is_empty());
}

#[test]
fn selected_subtitles_go_onto_the_file_that_is_there_once_each() {
    let folder = Folder::new();
    let run = folder.start();
    assert!(play_list(&run.state, vec![folder.item(0)]));
    run.until_loaded();
    let first = folder.root.path().join("film.en.srt");
    let second = folder.root.path().join("film.de.srt");
    for path in [&first, &second] {
        fs::write(path, "1\n00:00:01,000 --> 00:00:02,000\nHello\n").unwrap();
    }
    let current = run.state.borrow().current_file.clone();

    // While the file loads, what the selection adds can be read off the wait list.
    run.state.borrow_mut().media_load_state = network_media::MediaLoadState::Loading;
    let selection = vec![first.clone(), second.clone(), first.clone()];
    assert!(load_selected_local_paths(&run.state, selection));

    let state = run.state.borrow();
    assert_eq!(state.pending_subtitles, [first, second]);
    assert_eq!(state.current_file, current);
}

#[test]
fn nothing_waits_for_a_file_that_failed_to_load() {
    let folder = Folder::new();
    let run = folder.start();
    run.state.borrow_mut().next_launch_directives = Some(LaunchDirectives {
        resume_seconds: Some(30.0),
        ..LaunchDirectives::default()
    });
    let missing = folder.root.path().join("gone.mkv");
    load_media_path(&run.state, missing.clone());
    assert!(run.state.borrow().pending_resume.is_some());
    load_subtitle_path(&run.state, folder.root.path().join("gone.srt"));
    apply_endfile_error(&run.state, 13, None, missing.to_str(), &[]);

    try_pending_resume(&run.state, 0.0);
    try_pending_subtitles(&run.state);
    let state = run.state.borrow();
    assert_eq!(
        state.media_load_state,
        network_media::MediaLoadState::Failed
    );
    assert_eq!(state.pending_resume, None);
    assert!(state.pending_subtitles.is_empty());
}

#[test]
fn a_step_up_from_a_linked_folder_names_the_file_the_system_opens() {
    let folder = Folder::new();
    let root = folder.root.path();
    fs::create_dir_all(root.join("disk/films")).unwrap();
    fs::write(root.join("disk/film.mkv"), b"media").unwrap();
    std::os::unix::fs::symlink(root.join("disk/films"), root.join("link")).unwrap();
    let named = named_on_the_command_line("../film.mkv", &root.join("link"));
    assert_eq!(named, root.canonicalize().unwrap().join("disk/film.mkv"));
    // What cannot be resolved stays as it was typed.
    let missing = named_on_the_command_line("gone/../film.mkv", root);
    assert_eq!(missing, root.join("gone/../film.mkv"));
}

#[test]
fn a_missing_current_file_is_not_replaced_by_another_one() {
    let folder = Folder::new();
    folder.playing().stop();
    assert!(folder.document().exists());
    fs::remove_file(&folder.files[1]).unwrap();
    folder.start().stays_empty();
}

#[test]
fn an_address_with_a_credential_never_reaches_the_disk() {
    for secret in [
        "http://viewer:secret@127.0.0.1:9/film.mp4",
        "http://127.0.0.1:9/film.mp4?token=secret",
    ] {
        let folder = Folder::new();
        let run = folder.start();
        let rows = vec![folder.item(0), PlaylistItem::Url(secret.to_owned())];
        assert!(play_list(&run.state, rows.clone()));
        run.until_loaded();
        assert_eq!(run.items(), rows);
        run.stop();
        assert!(!folder.document().exists(), "{secret}");
    }
}

pub(crate) const PAGE: &str = "https://www.youtube.com/watch?v=SameVideo01";

impl Folder {
    fn page_document(&self) -> PathBuf {
        self.root.path().join("config/queue-resume-youtube.json")
    }

    /// The last start was closed `position` seconds into a YouTube video, with a track after it.
    fn closed_in_a_video(&self, position: f64) {
        let rows = vec![PlaylistItem::Url(PAGE.to_owned()), self.item(1)];
        let list = okp_core::playlist::Playlist::from_items(rows.clone(), Some(&rows[0]), false);
        let queue = okp_core::queue_resume::ResumeQueue::capture(&list, position).unwrap();
        okp_core::queue_resume::prepare_in(&self.root.path().join("config"), queue.slot(), &queue)
            .unwrap()
            .commit()
            .unwrap();
    }
}

impl Run {
    /// The video of the last start is in front and nothing has opened it.
    fn until_the_video_waits(&self) {
        self.until("the queue is shown", |run| {
            crate::queue_resume::page_waits(&run.state.borrow())
        });
        assert_eq!(self.items().len(), 2);
        assert_eq!(self.index(), Some(0));
    }

    fn card(&self) -> String {
        let state = self.state.borrow();
        state.last_load_diagnostic.as_ref().unwrap().message.clone()
    }

    fn place(&self) -> Option<f64> {
        let page = PlaylistItem::Url(PAGE.to_owned());
        self.state.borrow().queue_resume.place_of(&page)
    }
}

#[test]
fn a_video_of_the_last_start_waits_for_play_and_a_failure_keeps_its_queue_and_place() {
    let folder = Folder::new();
    folder.closed_in_a_video(77.0);
    // Nobody pressed Play in this start.
    let run = folder.start();
    run.until_the_video_waits();
    assert!(run.card().contains("01:17"), "{}", run.card());
    run.stop();
    assert!(folder.page_document().exists());

    let run = folder.start();
    run.until_the_video_waits();
    assert_eq!(run.place(), Some(77.0));
    // Without yt-dlp the page cannot open.
    let missing = okp_core::url_resolver::UrlResolverMode::Missing;
    let configured = run
        .state
        .borrow_mut()
        .url_resolver
        .configure(missing, None, None);
    configured.unwrap();
    toggle_play_pause(&run.state);
    run.until("it was tried", |run| {
        let state = run.state.borrow();
        state.media_load_state != network_media::MediaLoadState::Loading
            && !crate::queue_resume::page_waits(&state)
    });
    assert_eq!(run.items().len(), 2);
    assert_eq!((run.index(), run.place()), (Some(0), Some(77.0)));
    assert!(folder.page_document().exists());
    run.stop();

    let run = folder.start();
    run.until_the_video_waits();
    assert_eq!(run.place(), Some(77.0));
    // The next row is the viewer's choice, and the queue is one like any other.
    assert!(jump_playlist_index(&run.state, 1));
    run.until_loaded();
    assert_eq!(run.items().len(), 2);
    assert!(!folder.page_document().exists());
}

#[test]
fn a_song_over_the_waiting_video_and_a_cleared_history_do_what_they_do_for_a_film() {
    let folder = Folder::new();
    folder.closed_in_a_video(77.0);
    let run = folder.start();
    run.until_the_video_waits();
    let song = vec![folder.item(3)];
    assert!(crate::music_lane::start_lane(
        &run.state,
        MediaLane::Music,
        song,
        0,
        0.0
    ));
    run.until_loaded();
    assert!(folder.page_document().exists());
    let _ = crate::music_lane::swap_lanes(&run.state);
    run.until_the_video_waits();
    assert_eq!(run.place(), Some(77.0));

    clear_history_state(&mut run.state.borrow_mut()).unwrap();
    assert!(!folder.page_document().exists());
    assert_eq!(run.place(), Some(0.0));
    run.stop();
    assert!(!folder.page_document().exists());
}

#[test]
fn the_card_of_the_waiting_video_in_history_keeps_its_queue_and_a_cleared_history_its_card_true() {
    let folder = Folder::new();
    folder.closed_in_a_video(77.0);
    let run = folder.start();
    run.until_the_video_waits();
    clear_history_state(&mut run.state.borrow_mut()).unwrap();
    assert!(!run.card().contains("01:17"), "{}", run.card());
    run.stop();

    folder.closed_in_a_video(77.0);
    let run = folder.start();
    run.until_the_video_waits();
    let missing = okp_core::url_resolver::UrlResolverMode::Missing;
    let configured = run
        .state
        .borrow_mut()
        .url_resolver
        .configure(missing, None, None);
    configured.unwrap();
    let page = PlaylistItem::Url(PAGE.to_owned());
    assert!(crate::history_view::load_history_source(&run.state, page));
    assert!(
        !crate::queue_resume::page_waits(&run.state.borrow()),
        "it was tried"
    );
    assert_eq!(run.items().len(), 2);
    assert_eq!(run.place(), Some(77.0));
    assert!(folder.page_document().exists());
}

pub(crate) fn cached_youtube_fixture(root: &Path, format: Option<&str>, video: bool) -> PathBuf {
    use okp_core::media_download::{DownloadJobId, DownloadedMedia};
    use okp_core::replay_handoff::{
        CachedMediaMetadata, TrackDescriptor, compute_content_fingerprint,
    };
    let files = root.join("replay-cache");
    let cache = okp_core::replay_cache::ReplayCache::open(files, 16 * 1024 * 1024).unwrap();
    let staging = cache
        .begin_download_for_format(PAGE, DownloadJobId(1), format)
        .unwrap();
    let directory = &staging.download_target().staging_directory;
    let (media, duration_ms) = if video {
        let media = directory.join("fixture.mkv");
        let generated = std::process::Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=s=64x64:r=10",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440",
                "-t",
                "4",
                "-c:v",
                "mpeg4",
                "-c:a",
                "pcm_s16le",
            ])
            .arg(&media)
            .status()
            .unwrap();
        assert!(generated.success());
        (media, 4000)
    } else {
        let media = directory.join("media.wav");
        tone(&media, 120);
        (media, 120_000)
    };
    let fingerprint = compute_content_fingerprint(&media).unwrap();
    let metadata = CachedMediaMetadata {
        video_id: Some("SameVideo01".to_owned()),
        duration_ms: Some(duration_ms),
        verified_duration_ms: Some(duration_ms),
        has_video: Some(video),
        has_audio: Some(true),
        container_verified: true,
        video_height: video.then_some(64),
        audio_tracks: vec![TrackDescriptor {
            id: 1,
            ..TrackDescriptor::default()
        }],
        availability: Some("public".to_owned()),
        ..CachedMediaMetadata::default()
    };
    let length = fs::metadata(&media).unwrap().len();
    let media = DownloadedMedia::new(media, length).unwrap();
    cache
        .complete_download_with_metadata(staging, media, 1, Some(fingerprint), Some(metadata))
        .unwrap()
        .path
}

impl Run {
    /// A saved copy of the video, two minutes long, and no way to reach YouTube.
    fn save_a_copy(&self, folder: &Folder) -> PathBuf {
        let format = crate::playlist_ops::replay_format(&self.state.borrow(), PAGE);
        self.save_a_copy_with_format(folder, format.as_deref(), false)
    }

    fn save_a_copy_with_format(
        &self,
        folder: &Folder,
        format: Option<&str>,
        video: bool,
    ) -> PathBuf {
        let mut state = self.state.borrow_mut();
        state.settings.set_replay_cache_enabled(true);
        let root = folder.root.path().join("cache");
        let copy = cached_youtube_fixture(&root, format, video);
        state.replay_cache = crate::replay_cache::ReplayCacheRuntime::without_tool_for_tests(root);
        let missing = okp_core::url_resolver::UrlResolverMode::Missing;
        state.url_resolver.configure(missing, None, None).unwrap();
        copy
    }

    fn plays_the_copy(&self, copy: &Path) {
        assert_eq!(
            self.state.borrow().replay_engine_path.as_deref(),
            Some(copy)
        );
        self.until_loaded();
        try_pending_resume(&self.state, 120.0); // as the window does once it knows the length
        self.until("it goes on where it was", |run| run.position() >= 77.5);
        self.poll();
    }
}

#[test]
fn history_plays_a_main_branch_saved_copy_offline_after_upgrade() {
    let folder = Folder::new();
    let run = folder.start();
    let copy = run.save_a_copy_with_format(&folder, None, true);
    assert!(load_history_url(&run.state, PAGE.to_owned()));
    assert_eq!(run.state.borrow().replay_engine_path.as_ref(), Some(&copy));
    run.until_loaded();
    run.until("the offline copy plays", |run| run.position() >= 0.5);
}

#[test]
fn history_plays_a_custom_format_saved_copy_offline_on_first_open() {
    let folder = Folder::new();
    let run = folder.start();
    let copy = run.save_a_copy_with_format(&folder, Some("best[height<=720]"), true);
    run.state
        .borrow_mut()
        .settings
        .set_raw_mpv_config("ytdl-format=best[height<=720]");
    assert!(load_history_url(&run.state, PAGE.to_owned()));
    assert_eq!(run.state.borrow().replay_engine_path.as_ref(), Some(&copy));
    run.until_loaded();
    run.until("the offline copy plays", |run| run.position() >= 0.5);
}

fn prefer_japanese(run: &Run) {
    let mut player = run.state.borrow_mut();
    let action = okp_session::audio_settings::AudioSettingsAction::SetLanguage {
        language: "jpn".to_owned(),
    };
    assert!(matches!(
        okp_session::audio_settings::edit_mpv_audio_settings(&mut player.settings, None, &action,),
        okp_session::protocol::DispatchResult::Applied {}
    ));
    player.url_resolver.set_youtube_audio_language("jpn");
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn first_stream_refusal_plays_the_legacy_copy_after_refresh_fails() {
    super::on_gtk_thread(|| {
        use super::file_choices::page_repeat::{Host, serve};
        use okp_core::url_resolver::DEFAULT_YTDL_FORMAT;

        let folder = Folder::new();
        let run = folder.start();
        let copy = run.save_a_copy_with_format(&folder, Some(DEFAULT_YTDL_FORMAT), true);
        prefer_japanese(&run);
        let requests = Arc::default();
        let port = serve(
            Vec::new(),
            "video/mp4",
            Arc::new(std::sync::Mutex::new(Host::RefusesAfterProbe)),
            Arc::clone(&requests),
        );
        let attempts = folder.root.path().join("resolution-attempts");
        run.answer_with(
            &folder,
            &format!(
                r#"printf 'attempt\n' >> '{attempts}'
[ "$(wc -l < '{attempts}')" -eq 1 ] || exit 1
printf '%s\n' '{{"title":"Refused","duration":60,"url":"http://127.0.0.1:{port}/vod.mp4","vcodec":"mp4v","acodec":"mp4a"}}'"#,
                attempts = attempts.display(),
            ),
        );
        assert!(load_history_url(&run.state, PAGE.to_owned()));
        let later = (0..3).map(|index| folder.item(index)).collect();
        assert!(matches!(
            queue_playlist_items(&run.state, later, QueueInsertMode::Append),
            QueueOutcome::Queued(3)
        ));
        let items = run.items();
        let deadline = Instant::now() + Duration::from_secs(15);
        let engine_url = loop {
            poll_url_resolution(&run.state);
            if requests.load(std::sync::atomic::Ordering::SeqCst) >= 2
                && let Some(engine_url) = run.state.borrow().resolved_engine_url.clone()
            {
                break engine_url;
            }
            assert!(
                Instant::now() < deadline,
                "mpv did not contact the media host"
            );
            thread::sleep(Duration::from_millis(5));
        };

        // Deliver the 403 at the shell boundary before consuming libmpv's
        // events, so the test exercises the HTTP-specific retry.
        assert!(!run.state.borrow().url_history_load_confirmed);
        assert!(retry_refused_stream(
            &run.state,
            Some(&engine_url),
            &["ffmpeg: HTTP error 403 Forbidden".to_owned()],
        ));

        let toast = StatusToast::new();
        let deadline = Instant::now() + Duration::from_secs(15);
        while run.load_state() != network_media::MediaLoadState::Playing {
            poll_url_resolution(&run.state);
            drain_mpv_events(&run.state, &toast);
            assert_ne!(run.load_state(), network_media::MediaLoadState::Failed);
            assert!(Instant::now() < deadline, "the legacy copy did not open");
            thread::sleep(Duration::from_millis(5));
        }
        assert!(fs::read_to_string(attempts).unwrap().lines().count() >= 2);
        assert_eq!(run.state.borrow().replay_engine_path.as_ref(), Some(&copy));
        assert_eq!(run.items(), items);
        assert_eq!(run.index(), Some(0));
    });
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn late_stream_refresh_failure_shows_retry_and_keeps_up_next_and_position() {
    late_stream_refresh_retry(false);
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn public_retry_after_private_session_resumes_history_recording() {
    late_stream_refresh_retry(true);
}

fn late_stream_refresh_retry(passed_through_private: bool) {
    super::on_gtk_thread(move || {
        use super::file_choices::page_repeat::{Host, serve};
        use okp_core::canvas_layers::{CanvasInputs, CanvasOwner, project};

        let folder = Folder::new();
        let run = folder.start();
        run.save_a_copy_with_format(&folder, None, true);
        prefer_japanese(&run);
        let film = folder.root.path().join("long.mp4");
        let made = std::process::Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=s=64x64:r=1",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=8000:cl=mono",
                "-t",
                "2700",
                "-c:v",
                "mpeg4",
                "-c:a",
                "aac",
                "-movflags",
                "+faststart",
            ])
            .arg(&film)
            .status()
            .unwrap();
        assert!(made.success());
        let port = serve(
            fs::read(film).unwrap(),
            "video/mp4",
            Arc::new(std::sync::Mutex::new(Host::Answers)),
            Arc::default(),
        );
        let reply = format!(
            r#"printf '%s\n' '{{"title":"Long video","duration":2700,"url":"http://127.0.0.1:{port}/vod.mp4","vcodec":"mp4v","acodec":"mp4a","height":64}}'"#,
        );
        let unavailable = folder.root.path().join("unavailable");
        let tool = format!("[ ! -f '{}' ] || exit 1\n{reply}", unavailable.display());
        run.answer_with(&folder, &tool);

        let toast = Rc::new(StatusToast::new());
        let tick = || {
            drain_mpv_events(&run.state, &toast);
            poll_url_resolution(&run.state);
            refresh_history(&run.state);
            if let Some(duration) = run.playback().duration {
                try_pending_resume(&run.state, duration);
            }
        };
        let wait = |done: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(15);
            while !done() {
                tick();
                assert!(
                    Instant::now() < deadline,
                    "load state: {:?}",
                    run.load_state()
                );
                thread::sleep(Duration::from_millis(5));
            }
        };
        assert!(load_history_url(&run.state, PAGE.to_owned()));
        wait(&|| run.load_state() == network_media::MediaLoadState::Playing);
        let later: Vec<_> = (0..3).map(|index| folder.item(index)).collect();
        assert!(matches!(
            queue_playlist_items(&run.state, later, QueueInsertMode::Append),
            QueueOutcome::Queued(3)
        ));
        let items = run.items();
        run.state
            .borrow()
            .mpv
            .as_ref()
            .unwrap()
            .seek_absolute(2400.0)
            .unwrap();
        wait(&|| (2399.0..2404.0).contains(&run.position()));

        let source = PlaylistItem::Url(PAGE.to_owned());
        if passed_through_private {
            run.private(true);
            run.private(false);
            assert!(run.state.borrow().history.marks(&source).private);
        }

        // Deliver the media host's expiry diagnostic at the shell boundary. The initial
        // stream, seek, resolver retry and subsequent GTK Retry use their normal paths.
        fs::write(&unavailable, "").unwrap();
        let engine_url = run.state.borrow().resolved_engine_url.clone().unwrap();
        assert!(retry_refused_stream(
            &run.state,
            Some(&engine_url),
            &["ffmpeg: HTTP error 403 Forbidden".to_owned()],
        ));
        wait(&|| !run.state.borrow().url_resolver.is_resolving());
        assert_eq!(run.load_state(), network_media::MediaLoadState::Failed);
        assert!(run.state.borrow().replay_engine_path.is_none());
        assert_eq!(run.items(), items);
        assert_eq!(run.index(), Some(0));

        let window = gtk::ApplicationWindow::builder()
            .application(&super::test_application())
            .build();
        let overlay = MediaStateOverlay::new(&window, Rc::clone(&run.state), toast.clone());
        {
            let state = run.state.borrow();
            overlay.update(
                project(CanvasInputs {
                    owner: CanvasOwner::Player,
                    has_media: true,
                    song: false,
                    load_state: state.media_load_state,
                    paused: false,
                    buffering: false,
                }),
                state.retry_load_source.is_some(),
                None,
                state.last_load_diagnostic.as_ref(),
                None,
                false,
            );
        }
        assert!(overlay.widget().reveals_child());
        assert_eq!(overlay.retry_button.label().as_deref(), Some("Retry"));
        assert!(overlay.retry_button.is_sensitive());
        fs::remove_file(unavailable).unwrap();
        overlay.retry_button.emit_clicked();
        wait(&|| {
            run.load_state() == network_media::MediaLoadState::Playing
                && (passed_through_private || (2399.0..2404.0).contains(&run.position()))
        });
        if passed_through_private {
            assert!(run.state.borrow().history.records(&source));
            run.state
                .borrow()
                .mpv
                .as_ref()
                .unwrap()
                .seek_absolute(2410.0)
                .unwrap();
            wait(&|| {
                run.state.borrow_mut().history.save_progress();
                run.in_history().is_some_and(|place| place >= 2409.0)
            });
        }
        assert_eq!(run.items(), items);
    });
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn legacy_fallback_does_not_restore_removed_history_or_play_private_copy() {
    super::on_gtk_thread(|| {
        for private in [false, true] {
            let folder = Folder::new();
            let run = folder.start();
            run.save_a_copy_with_format(&folder, None, true);
            prefer_japanese(&run);
            run.answer_with(&folder, "exit 1");
            let source = PlaylistItem::Url(PAGE.to_owned());
            {
                let mut state = run.state.borrow_mut();
                set_private_session(&mut state, private);
                if !private {
                    state.history.record_source_opened(
                        &source,
                        Some(0.5),
                        false,
                        okp_core::nfo_metadata::HistoryTitleUpdate::Set("Remove me".into()),
                    );
                }
            }
            assert!(load_history_url(&run.state, PAGE.to_owned()));
            if !private {
                assert!(
                    crate::history_actions::forget_history_source(
                        &mut run.state.borrow_mut(),
                        &source,
                    )
                    .unwrap()
                );
            }

            let toast = StatusToast::new();
            let deadline = Instant::now() + Duration::from_secs(10);
            while !matches!(
                run.load_state(),
                network_media::MediaLoadState::Failed | network_media::MediaLoadState::Playing
            ) {
                poll_url_resolution(&run.state);
                drain_mpv_events(&run.state, &toast);
                assert!(Instant::now() < deadline, "open did not finish");
                thread::sleep(Duration::from_millis(5));
            }
            assert!(run.state.borrow().history.search("").is_empty());
            assert!(run.state.borrow().replay_engine_path.is_none());
        }
    });
}

#[test]
fn history_tries_the_preferred_language_before_playing_a_legacy_copy() {
    let folder = Folder::new();
    let run = folder.start();
    let copy = run.save_a_copy_with_format(&folder, None, true);
    run.answer_with(&folder, "exit 1");
    prefer_japanese(&run);
    assert!(load_history_url(&run.state, PAGE.to_owned()));
    assert!(run.state.borrow().replay_engine_path.is_none());
    run.until("the resolver fails and the offline copy opens", |run| {
        poll_url_resolution(&run.state);
        run.state.borrow().replay_engine_path.as_ref() == Some(&copy)
    });
    run.until_loaded();
    run.until("the offline copy plays", |run| run.position() >= 0.5);
}

#[test]
fn the_waiting_video_plays_its_saved_copy_without_the_network_at_its_place() {
    let folder = Folder::new();
    folder.closed_in_a_video(77.0);
    let run = folder.start();
    run.until_the_video_waits();
    let copy = run.save_a_copy(&folder);
    toggle_play_pause(&run.state);
    run.plays_the_copy(&copy);
    assert_eq!(run.items().len(), 2);
    assert_eq!(run.state.borrow().current_url.as_deref(), Some(PAGE));
    run.until("its queue is one like any other", |_| {
        !folder.page_document().exists()
    });
    let left = run.position();
    run.stop();
    let run = folder.start();
    run.until_the_video_waits();
    assert!(
        run.place().unwrap() >= left,
        "the place in the copy is kept"
    );
}

#[test]
fn a_copy_of_the_waiting_video_that_the_engine_refuses_costs_neither_queue_nor_place() {
    for played in [false, true] {
        let folder = Folder::new();
        folder.closed_in_a_video(77.0);
        let run = folder.start();
        run.until_the_video_waits();
        let copy = run.save_a_copy(&folder);
        toggle_play_pause(&run.state);
        if played {
            run.plays_the_copy(&copy);
        }
        // What the window does when the engine reports the end with an error.
        assert!(fallback_cached_replay_to_url(&run.state, copy.to_str()));
        assert!(run.state.borrow().replay_engine_path.is_none());
        assert_eq!((run.items().len(), run.index()), (2, Some(0)));
        assert!(run.place().unwrap() >= 77.0);
        // Before it has played, the document of the last start is still needed.
        assert_eq!(folder.page_document().exists(), !played);
    }
}

#[test]
fn a_refused_copy_does_not_put_a_removed_video_back_into_history() {
    let folder = Folder::new();
    folder.closed_in_a_video(77.0);
    let run = folder.start();
    run.until_the_video_waits();
    let copy = run.save_a_copy(&folder);
    toggle_play_pause(&run.state);
    run.plays_the_copy(&copy);
    let page = PlaylistItem::Url(PAGE.to_owned());
    let removed = run
        .state
        .borrow_mut()
        .history
        .remove_source_persisted(&page, true);
    removed.unwrap();
    assert!(fallback_cached_replay_to_url(&run.state, copy.to_str()));
    assert_eq!(run.items().len(), 2, "its queue is kept");
    assert!(run.state.borrow().history.is_source_suppressed(&page));
}

impl Run {
    /// What stands in for yt-dlp from now on. No test here contacts YouTube.
    fn answer_with(&self, folder: &Folder, body: &str) {
        let tool = folder.root.path().join("yt-dlp");
        okp_test_fixtures::write_executable(&tool, format!("#!/bin/sh\n{body}\n"));
        let mode = okp_core::url_resolver::UrlResolverMode::Executable;
        let tool = Some(tool.to_string_lossy().into_owned());
        let mut state = self.state.borrow_mut();
        state
            .url_resolver
            .configure(mode, tool, Some(60_000))
            .unwrap();
    }

    fn load_state(&self) -> network_media::MediaLoadState {
        self.state.borrow().media_load_state
    }

    fn until_refused(&self) {
        self.until("the video is refused", |run| {
            poll_url_resolution(&run.state);
            run.load_state() == network_media::MediaLoadState::Failed
        });
    }

    /// A track, the video, a track; the video is the viewer's choice.
    fn choose_the_video_in_a_queue(&self, folder: &Folder) {
        let page = PlaylistItem::Url(PAGE.to_owned());
        let rows = vec![folder.item(0), page, folder.item(1)];
        assert!(play_list(&self.state, rows));
        self.until_loaded();
        assert!(jump_playlist_index(&self.state, 1));
        assert_eq!(self.load_state(), network_media::MediaLoadState::Loading);
    }

    fn until_a_video_waits(&self) {
        self.until("the queue is shown", |run| {
            crate::queue_resume::page_waits(&run.state.borrow())
        });
    }
}

const NEVER: &str = "exec sleep 30";

#[test]
fn a_close_while_a_video_is_looked_up_keeps_the_place_history_has() {
    let folder = Folder::new();
    let run = folder.start();
    run.state.borrow_mut().history.record_source_with_title(
        &PlaylistItem::Url(PAGE.to_owned()),
        1200.0,
        3600.0,
        false,
        false,
        okp_core::nfo_metadata::HistoryTitleUpdate::Set("A long video".into()),
    );
    run.answer_with(&folder, NEVER);
    run.choose_the_video_in_a_queue(&folder);
    run.stop();

    let run = folder.start();
    run.until_a_video_waits();
    assert_eq!((run.items().len(), run.index()), (3, Some(1)));
    assert_eq!(run.place(), Some(1200.0));
}

#[test]
fn a_close_while_a_video_reconnects_keeps_the_place_it_reached() {
    let folder = Folder::new();
    let run = folder.start();
    let copy = run.save_a_copy(&folder);
    assert!(load_history_url(&run.state, PAGE.to_owned()));
    assert_eq!(run.state.borrow().replay_engine_path.as_ref(), Some(&copy));
    run.until_loaded();
    run.until("it plays", |run| run.position() >= 2.0);
    run.poll();
    run.state.borrow_mut().media_load_state = network_media::MediaLoadState::Loading;
    run.stop();

    let run = folder.start();
    run.until_a_video_waits();
    assert!(run.place().unwrap() >= 1.5, "{:?}", run.place());
}

#[test]
fn a_later_video_that_is_refused_keeps_the_queue_for_retry_and_the_next_start() {
    let folder = Folder::new();
    let run = folder.start();
    run.answer_with(&folder, "exit 1");
    run.choose_the_video_in_a_queue(&folder);
    run.until_refused();
    assert!(crate::queue_resume::retry(&run.state, PAGE));
    assert_eq!((run.items().len(), run.index()), (3, Some(1)));
    run.until_refused();
    run.stop();

    let run = folder.start();
    run.until_a_video_waits();
    assert_eq!((run.items().len(), run.index()), (3, Some(1)));
}

#[test]
fn a_later_video_without_yt_dlp_keeps_the_queue_and_a_forgotten_place_is_gone() {
    let folder = Folder::new();
    let run = folder.start();
    let page = PlaylistItem::Url(PAGE.to_owned());
    run.state.borrow_mut().history.record_source_with_title(
        &page,
        1200.0,
        3600.0,
        false,
        false,
        okp_core::nfo_metadata::HistoryTitleUpdate::Set("A long video".into()),
    );
    let missing = okp_core::url_resolver::UrlResolverMode::Missing;
    let configured = run
        .state
        .borrow_mut()
        .url_resolver
        .configure(missing, None, None);
    configured.unwrap();
    let rows = vec![folder.item(0), page.clone(), folder.item(1)];
    assert!(play_list(&run.state, rows));
    run.until_loaded();
    assert!(!jump_playlist_index(&run.state, 1));
    assert_eq!((run.items().len(), run.index()), (3, Some(1)));
    assert_eq!(run.place(), Some(1200.0));
    assert!(crate::queue_resume::retry(&run.state, PAGE));
    assert_eq!((run.items().len(), run.place()), (3, Some(1200.0)));
    forget_source(&mut run.state.borrow_mut(), &page);
    assert_eq!(run.place(), Some(0.0));
}

#[test]
fn a_video_that_comes_back_from_under_a_song_goes_on_where_it_was() {
    let folder = Folder::new();
    folder.closed_in_a_video(77.0);
    let run = folder.start();
    run.until_the_video_waits();
    let copy = run.save_a_copy(&folder);
    toggle_play_pause(&run.state);
    run.plays_the_copy(&copy);
    run.answer_with(&folder, NEVER);
    let song = vec![folder.item(3)];
    assert!(crate::music_lane::start_lane(
        &run.state,
        MediaLane::Music,
        song,
        0,
        0.0
    ));
    run.until_loaded();
    let _ = crate::music_lane::swap_lanes(&run.state);
    assert_eq!(run.load_state(), network_media::MediaLoadState::Loading);
    let asked = run.state.borrow().pending_resume;
    assert!(asked.expect("a place to go to").target.seconds >= 77.0);
}

#[test]
fn a_second_click_while_the_video_is_looked_up_costs_nothing() {
    let folder = Folder::new();
    folder.closed_in_a_video(77.0);
    let run = folder.start();
    run.until_the_video_waits();
    run.answer_with(&folder, NEVER);
    assert!(jump_playlist_index(&run.state, 0));
    assert_eq!(run.load_state(), network_media::MediaLoadState::Loading);
    let opened = run.state.borrow().source_generation;
    set_playback_paused(&run.state, true);
    run.until("it is paused", |run| run.playback().paused);
    assert!(jump_playlist_index(&run.state, 0));
    run.until("it plays on", |run| !run.playback().paused);
    assert!(load_history_url(&run.state, PAGE.to_owned()));
    assert_eq!(run.state.borrow().source_generation, opened);
    assert_eq!((run.items().len(), run.place()), (2, Some(77.0)));
    assert!(folder.page_document().exists());
}

#[test]
fn a_link_to_the_waiting_video_opens_it_with_its_queue_in_front_of_home() {
    for start in [None, Some(30.0)] {
        let folder = Folder::new();
        folder.closed_in_a_video(77.0);
        let run = folder.start();
        run.until_the_video_waits();
        run.answer_with(&folder, NEVER);
        let shown = run.state.borrow().player_open_serial;
        run.state.borrow_mut().next_launch_directives = Some(LaunchDirectives {
            resume_seconds: start,
            ..LaunchDirectives::default()
        });
        load_link_url(&run.state, PAGE.to_owned());
        assert_eq!(run.load_state(), network_media::MediaLoadState::Loading);
        assert_eq!(run.items().len(), 2);
        assert_eq!(run.place(), start.or(Some(77.0)));
        assert_ne!(run.state.borrow().player_open_serial, shown);
    }
}

#[test]
fn the_video_under_a_song_waits_after_a_cleared_history_and_its_card_brings_its_queue() {
    for cleared in [true, false] {
        let folder = Folder::new();
        folder.closed_in_a_video(77.0);
        let run = folder.start();
        run.until_the_video_waits();
        run.answer_with(&folder, NEVER);
        if cleared {
            clear_history_state(&mut run.state.borrow_mut()).unwrap();
        }
        let song = vec![folder.item(3)];
        assert!(crate::music_lane::start_lane(
            &run.state,
            MediaLane::Music,
            song,
            0,
            0.0
        ));
        run.until_loaded();
        if cleared {
            let _ = crate::music_lane::swap_lanes(&run.state);
            run.until_the_video_waits();
            assert!(!run.state.borrow().url_resolver.is_resolving());
        } else {
            assert!(load_history_url(&run.state, PAGE.to_owned()));
            assert_eq!(run.load_state(), network_media::MediaLoadState::Loading);
            assert_eq!((run.items().len(), run.place()), (2, Some(77.0)));
        }
    }
}

#[test]
fn a_video_that_waits_is_not_asked_about_while_the_engine_shows_the_song_before_it() {
    let folder = Folder::new();
    let run = folder.playing();
    run.until("the track plays", |run| run.position() > 0.0);
    let mut state = run.state.borrow_mut();
    state.current_file = None;
    state.current_url = Some(PAGE.to_owned());
    state.media_load_state = network_media::MediaLoadState::Failed;
    assert_eq!(crate::jump_ahead::page_that_plays(&state), None);
    state.media_load_state = network_media::MediaLoadState::Playing;
    assert!(crate::jump_ahead::page_that_plays(&state).is_some());
}

#[test]
fn a_video_watched_to_its_end_does_not_come_back() {
    let folder = Folder::new();
    folder.closed_in_a_video(77.0);
    let run = folder.start();
    run.until_the_video_waits();
    let copy = run.save_a_copy(&folder);
    toggle_play_pause(&run.state);
    run.plays_the_copy(&copy);
    assert!(move_playlist_item(&run.state, 0, 1));
    assert!(!current_item_ended(&run.state, None, None, Some(120.0)));
    run.stop();
    assert!(!folder.page_document().exists());
}

#[test]
fn a_video_that_failed_keeps_its_place_and_queue_under_a_song() {
    let folder = Folder::new();
    let run = folder.start();
    run.state.borrow_mut().history.record_source_with_title(
        &PlaylistItem::Url(PAGE.to_owned()),
        1200.0,
        3600.0,
        false,
        false,
        okp_core::nfo_metadata::HistoryTitleUpdate::Set("A long video".into()),
    );
    run.answer_with(&folder, "exit 1");
    run.choose_the_video_in_a_queue(&folder);
    run.until_refused();
    run.a_song_comes_and_goes(&folder);
    assert_eq!((run.items().len(), run.place()), (3, Some(1200.0)));
}

#[test]
fn a_video_that_cannot_come_back_from_under_a_song_keeps_its_queue() {
    let folder = Folder::new();
    folder.closed_in_a_video(77.0);
    let run = folder.start();
    run.until_the_video_waits();
    let copy = run.save_a_copy(&folder); // and nothing can reach YouTube
    toggle_play_pause(&run.state);
    run.plays_the_copy(&copy);
    run.a_song_comes_and_goes(&folder);
    assert_eq!(run.load_state(), network_media::MediaLoadState::Failed);
    assert_eq!(run.items().len(), 2);
    assert!(run.place().unwrap() >= 77.0);
}

#[test]
fn a_new_queue_whose_first_video_is_refused_is_not_kept_out_for_the_one_before() {
    let folder = Folder::new();
    let run = folder.playing();
    run.state.borrow_mut().playlist.keep_from_next_start();
    let missing = okp_core::url_resolver::UrlResolverMode::Missing;
    let configured = run
        .state
        .borrow_mut()
        .url_resolver
        .configure(missing, None, None);
    configured.unwrap();
    let rows = vec![PlaylistItem::Url(PAGE.to_owned()), folder.item(4)];
    let _ = play_list(&run.state, rows.clone());
    assert_eq!(run.items(), rows);
    assert!(!run.state.borrow().playlist.is_kept_from_next_start());
}

impl Run {
    fn a_song_comes_and_goes(&self, folder: &Folder) {
        self.play_a_song(folder);
        let _ = crate::music_lane::swap_lanes(&self.state);
    }
}

impl Run {
    fn history_has_it_at(&self, position: f64) {
        self.state.borrow_mut().history.record_source_with_title(
            &PlaylistItem::Url(PAGE.to_owned()),
            position,
            3600.0,
            false,
            false,
            okp_core::nfo_metadata::HistoryTitleUpdate::Set("A long video".into()),
        );
    }

    fn in_history(&self) -> Option<f64> {
        let page = PlaylistItem::Url(PAGE.to_owned());
        self.state
            .borrow()
            .history
            .resume_position_for_source(&page)
    }

    /// The menu entry.
    fn private(&self, on: bool) {
        assert_eq!(crate::playback::switch_private_session(&self.state), on);
    }

    fn play_a_song(&self, folder: &Folder) {
        let song = vec![folder.item(3)];
        assert!(crate::music_lane::start_lane(
            &self.state,
            MediaLane::Music,
            song,
            0,
            0.0
        ));
        self.until_loaded();
    }
}

#[test]
fn retry_after_a_private_session_goes_on_at_its_own_place_and_stays_private() {
    // Refused at once, and broken off at a place reached in private.
    for reached in [None, Some(2400.0)] {
        let folder = Folder::new();
        let run = folder.start();
        run.history_has_it_at(1200.0);
        run.answer_with(&folder, "exit 1");
        run.private(true);
        load_media_url(&run.state, PAGE.to_owned());
        run.until_refused();
        assert_eq!(run.place(), Some(0.0));
        if let Some(reached) = reached {
            let page = PlaylistItem::Url(PAGE.to_owned());
            let mut state = run.state.borrow_mut();
            state.queue_resume.plays(&page, reached);
        }
        run.private(false);
        run.answer_with(&folder, NEVER);
        retry_failed_media(&run.state);
        assert_eq!(run.place(), Some(reached.unwrap_or(0.0)));
        {
            let state = run.state.borrow();
            let page = PlaylistItem::Url(PAGE.to_owned());
            assert!(state.history.is_source_suppressed(&page));
            assert!(names_nothing(&state) && state.url_resolver.is_private());
        }
        assert_eq!(run.in_history(), Some(1200.0));
        run.stop();
        assert!(!folder.page_document().exists());
    }
}

#[test]
fn retry_after_a_private_session_does_not_keep_the_rest_of_a_private_queue() {
    let folder = Folder::new();
    let run = folder.start();
    run.answer_with(&folder, "exit 1");
    run.private(true);
    run.choose_the_video_in_a_queue(&folder);
    run.until_refused();
    run.private(false);
    assert!(crate::queue_resume::retry(&run.state, PAGE));
    assert_eq!(run.items().len(), 3);
    run.until_refused();
    run.stop();
    assert!(!folder.page_document().exists());
}

#[test]
fn a_video_watched_in_private_comes_back_from_under_a_song_without_reaching_history() {
    let folder = Folder::new();
    let run = folder.start();
    run.history_has_it_at(20.0);
    let copy = run.save_a_copy(&folder);
    assert!(load_history_url(&run.state, PAGE.to_owned()));
    assert_eq!(run.state.borrow().replay_engine_path.as_ref(), Some(&copy));
    run.until_loaded();
    try_pending_resume(&run.state, 120.0);
    run.private(true);
    let before = run.in_history();
    seek_absolute(&run.state, 77.0);
    run.until("it is watched further", |run| run.position() >= 77.5);
    run.play_a_song(&folder);
    run.private(false);
    run.answer_with(&folder, NEVER);
    let _ = crate::music_lane::swap_lanes(&run.state);
    let page = PlaylistItem::Url(PAGE.to_owned());
    assert_eq!(
        current_history_source(&run.state.borrow()),
        Some(page.clone())
    );
    assert!(run.state.borrow().history.is_source_suppressed(&page));
    assert_eq!(run.in_history(), before);
    // Once the viewer opens it anew it is a video like any other.
    load_media_url(&run.state, PAGE.to_owned());
    assert!(!run.state.borrow().history.is_source_suppressed(&page));
}

#[test]
fn a_cleared_history_forgets_the_video_under_a_song() {
    let folder = Folder::new();
    let run = folder.start();
    run.history_has_it_at(1200.0);
    run.answer_with(&folder, NEVER);
    run.choose_the_video_in_a_queue(&folder);
    run.play_a_song(&folder);
    clear_history_state(&mut run.state.borrow_mut()).unwrap();
    let _ = crate::music_lane::swap_lanes(&run.state);
    let page = PlaylistItem::Url(PAGE.to_owned());
    assert_eq!(run.place(), Some(0.0));
    assert!(run.state.borrow().history.is_source_suppressed(&page));
}

#[test]
fn a_waiting_video_removed_from_history_begins_at_its_start() {
    for under_a_song in [false, true] {
        let folder = Folder::new();
        folder.closed_in_a_video(77.0);
        let run = folder.start();
        run.until_the_video_waits();
        if under_a_song {
            run.play_a_song(&folder);
        }
        // Another address of the same video.
        let page = PlaylistItem::Url("https://youtu.be/SameVideo01".to_owned());
        forget_source(&mut run.state.borrow_mut(), &page);
        if under_a_song {
            let _ = crate::music_lane::swap_lanes(&run.state);
        }
        run.until_the_video_waits();
        assert_eq!(run.place(), Some(0.0));
        assert!(!run.card().contains("01:17"), "{}", run.card());
    }
}

#[test]
fn a_list_opened_in_private_whose_first_video_is_refused_leaves_no_document() {
    let folder = Folder::new();
    let run = folder.start();
    let missing = okp_core::url_resolver::UrlResolverMode::Missing;
    let configured = run
        .state
        .borrow_mut()
        .url_resolver
        .configure(missing, None, None);
    configured.unwrap();
    run.private(true);
    // Something played before it and was closed.
    assert!(play_list(&run.state, vec![folder.item(0)]));
    run.until_loaded();
    clear_loaded_media_state(&run.state);
    let rows = vec![PlaylistItem::Url(PAGE.to_owned()), folder.item(4)];
    let _ = play_list(&run.state, rows.clone());
    assert_eq!(run.items(), rows);
    run.private(false);
    run.stop();
    assert!(!folder.page_document().exists());
    assert!(!folder.document().exists());
}

impl Run {
    /// The saved copy plays from the 20 s that History has. Returns the place there.
    fn watches_the_copy(&self, folder: &Folder) -> f64 {
        self.state.borrow_mut().history.record_source_with_title(
            &PlaylistItem::Url(PAGE.to_owned()),
            20.0,
            120.0,
            false,
            false,
            okp_core::nfo_metadata::HistoryTitleUpdate::Set("A video".into()),
        );
        self.save_a_copy(folder);
        assert!(load_history_url(&self.state, PAGE.to_owned()));
        self.until_loaded();
        try_pending_resume(&self.state, 120.0);
        self.until("it goes on where it was", |run| run.position() >= 20.0);
        self.in_history().expect("a place in History")
    }

    fn goes_to(&self, seconds: f64) {
        seek_absolute(&self.state, seconds);
        self.until("it is watched further", |run| {
            run.position() >= seconds + 0.5
        });
        self.poll();
    }

    /// Nothing moves in the engine any more, and the player has seen it.
    fn pauses(&self) {
        set_playback_paused(&self.state, true);
        self.until("it is paused", |run| run.playback().paused);
        let settled = Instant::now() + Duration::from_millis(300);
        self.until("it stands still", |_| Instant::now() > settled);
    }

    /// What the player shows after the stream has ended with an error for good.
    fn breaks_off(&self) {
        self.state.borrow_mut().media_load_state = network_media::MediaLoadState::Failed;
    }
}

#[test]
fn retry_goes_on_where_the_video_broke_off_after_a_private_session_earlier_in_it() {
    let folder = Folder::new();
    let run = folder.start();
    run.watches_the_copy(&folder);
    run.private(true);
    run.poll();
    run.private(false);
    run.goes_to(77.0);
    run.breaks_off();
    assert!(crate::queue_resume::retry(&run.state, PAGE));
    assert!(run.place().unwrap() >= 77.0, "{:?}", run.place());
}

#[test]
fn retry_does_not_go_on_at_a_place_that_was_only_reached_in_private() {
    for under_a_song in [false, true] {
        let folder = Folder::new();
        let run = folder.start();
        run.watches_the_copy(&folder);
        run.private(true);
        let public = run.in_history();
        run.goes_to(77.0);
        run.pauses();
        run.private(false);
        run.poll();
        if under_a_song {
            run.play_a_song(&folder);
            // The copy is gone, and YouTube does not give the video.
            run.state.borrow_mut().replay_cache.reject(PAGE);
            run.answer_with(&folder, "exit 1");
            let _ = crate::music_lane::swap_lanes(&run.state);
            assert!(run.place().unwrap() >= 77.0, "it is still on screen there");
            run.until_refused();
        } else {
            // Looked at further on, but not played on.
            seek_absolute(&run.state, 90.0);
            run.until("it is there", |run| run.position() >= 89.5);
            run.poll();
            run.breaks_off();
        }
        run.answer_with(&folder, NEVER);
        assert!(crate::queue_resume::retry(&run.state, PAGE));
        assert_eq!(run.place(), public, "under a song: {under_a_song}");
    }
}

#[test]
fn a_cleared_history_leaves_a_paused_video_under_a_song_where_it_was() {
    let folder = Folder::new();
    let run = folder.start();
    run.watches_the_copy(&folder);
    run.goes_to(77.0);
    run.pauses();
    run.play_a_song(&folder);
    clear_history_state(&mut run.state.borrow_mut()).unwrap();
    let _ = crate::music_lane::swap_lanes(&run.state);
    assert!(run.place().unwrap() >= 77.0, "{:?}", run.place());
}

#[test]
fn a_refused_video_comes_back_after_a_private_session_and_a_public_retry() {
    let folder = Folder::new();
    let run = folder.start();
    run.answer_with(&folder, "exit 1");
    load_media_url(&run.state, PAGE.to_owned());
    run.until_refused();
    run.private(true);
    run.private(false);
    run.answer_with(&folder, NEVER);
    assert!(crate::queue_resume::retry(&run.state, PAGE));
    run.stop();
    let run = folder.start();
    run.until_a_video_waits();
    assert_eq!(run.items(), vec![PlaylistItem::Url(PAGE.to_owned())]);
}

#[test]
fn a_video_removed_from_history_under_a_song_begins_at_its_start_when_it_had_not_loaded() {
    let folder = Folder::new();
    let run = folder.start();
    run.history_has_it_at(1200.0);
    run.answer_with(&folder, NEVER);
    run.choose_the_video_in_a_queue(&folder);
    run.play_a_song(&folder);
    let page = PlaylistItem::Url(PAGE.to_owned());
    forget_source(&mut run.state.borrow_mut(), &page);
    let _ = crate::music_lane::swap_lanes(&run.state);
    assert_eq!(current_history_source(&run.state.borrow()), Some(page));
    assert_eq!(run.place(), Some(0.0));
    assert!(run.state.borrow().pending_resume.is_none());
}

#[test]
fn a_waiting_video_removed_from_history_while_it_is_looked_up_begins_at_its_start() {
    let folder = Folder::new();
    folder.closed_in_a_video(77.0);
    let run = folder.start();
    run.until_the_video_waits();
    run.answer_with(&folder, NEVER);
    toggle_play_pause(&run.state);
    assert!(run.state.borrow().pending_resume.is_some());
    // History has it by another address.
    let page = PlaylistItem::Url("https://youtu.be/SameVideo01".to_owned());
    forget_source(&mut run.state.borrow_mut(), &page);
    assert_eq!(run.place(), Some(0.0));
    assert!(run.state.borrow().pending_resume.is_none());
}

#[test]
fn a_public_place_stays_public_when_a_private_session_brings_the_video_back() {
    let folder = Folder::new();
    let run = folder.start();
    run.watches_the_copy(&folder);
    // History has nothing of it from here on.
    clear_history_state(&mut run.state.borrow_mut()).unwrap();
    run.goes_to(77.0);
    run.pauses();
    run.private(true);
    run.play_a_song(&folder);
    run.state.borrow_mut().replay_cache.reject(PAGE);
    run.answer_with(&folder, "exit 1");
    let _ = crate::music_lane::swap_lanes(&run.state);
    run.until_refused();
    assert!(crate::queue_resume::retry(&run.state, PAGE));
    run.until_refused();
    run.private(false);
    run.answer_with(&folder, NEVER);
    assert!(crate::queue_resume::retry(&run.state, PAGE));
    assert!(run.place().unwrap() >= 77.0, "{:?}", run.place());
}

#[test]
fn a_waiting_video_asked_for_at_another_second_in_private_waits_at_its_own_after_it() {
    for under_a_song in [false, true] {
        let folder = Folder::new();
        folder.closed_in_a_video(77.0);
        let run = folder.start();
        run.until_the_video_waits();
        run.answer_with(&folder, "exit 1");
        run.private(true);
        run.state.borrow_mut().next_launch_directives = Some(LaunchDirectives {
            resume_seconds: Some(30.0),
            ..LaunchDirectives::default()
        });
        load_link_url(&run.state, PAGE.to_owned());
        run.until_refused();
        assert_eq!(run.place(), Some(30.0));
        if under_a_song {
            run.play_a_song(&folder);
        }
        run.private(false);
        if under_a_song {
            let _ = crate::music_lane::swap_lanes(&run.state);
        }
        run.until_the_video_waits();
        assert_eq!((run.items().len(), run.place()), (2, Some(77.0)));
        assert!(run.card().contains("01:17"), "{}", run.card());
    }
}

impl Folder {
    /// Closed in the video, which waits now with a file behind it.
    fn waiting(&self) -> Run {
        self.closed_in_a_video(77.0);
        let run = self.start();
        run.until_the_video_waits();
        run
    }

    /// The same without the file.
    fn waiting_alone(&self) -> Run {
        let video = PlaylistItem::Url(PAGE.to_owned());
        let list =
            okp_core::playlist::Playlist::from_items(vec![video.clone()], Some(&video), false);
        let queue = okp_core::queue_resume::ResumeQueue::capture(&list, 77.0).unwrap();
        okp_core::queue_resume::prepare_in(&self.root.path().join("config"), queue.slot(), &queue)
            .unwrap()
            .commit()
            .unwrap();
        let run = self.start();
        run.until_a_video_waits();
        assert_eq!((run.items(), run.place()), (vec![video], Some(77.0)));
        run
    }

    /// The next start has the queue as [`Self::closed_in_a_video`] left it.
    fn comes_back(&self, public: &[PlaylistItem]) {
        let run = self.start();
        run.until_a_video_waits();
        assert_eq!((run.items(), run.place()), (public.to_vec(), Some(77.0)));
    }
}

#[test]
fn what_a_private_session_adds_to_the_waiting_queue_goes_and_the_queue_comes_back() {
    for (under_a_song, played) in [(false, false), (false, true), (true, false)] {
        let folder = Folder::new();
        let run = folder.waiting();
        let public = run.items();
        if under_a_song {
            run.play_a_song(&folder);
        }
        run.private(true);
        let added = QueueInsertMode::Append;
        {
            let mut state = run.state.borrow_mut();
            let state = &mut *state;
            let queue = match state.lanes.parked_mut() {
                Some(parked) => &mut parked.queue,
                None => &mut state.playlist,
            };
            let current = queue.list().current().cloned();
            queue.queue(vec![folder.item(4)], added, current.as_ref());
            assert_eq!(queue.list().len(), public.len() + 1);
        }
        run.private(false);
        if under_a_song {
            let _ = crate::music_lane::swap_lanes(&run.state);
        }
        assert_eq!((run.items(), run.place()), (public.clone(), Some(77.0)));
        run.until_the_video_waits();
        if played {
            let copy = run.save_a_copy(&folder);
            toggle_play_pause(&run.state);
            run.plays_the_copy(&copy);
            run.until("the document is used up", |_| {
                !folder.page_document().exists()
            });
            run.stop();
            let run = folder.start();
            run.until_a_video_waits();
            assert_eq!(run.items(), public);
            assert!(run.place().unwrap() >= 77.0);
        } else {
            run.stop();
            folder.comes_back(&public);
        }
    }
}

#[test]
fn what_was_opened_in_a_private_session_and_is_closed_after_it_costs_no_queue() {
    // Closed, played to its end, and still open at the quit.
    for way in ["closed", "ended", "open"] {
        let folder = Folder::new();
        let run = folder.waiting();
        let public = run.items();
        run.private(true);
        assert!(play_list(&run.state, vec![folder.item(4)]));
        run.until_loaded();
        run.private(false);
        run.poll();
        assert_eq!(run.items(), vec![folder.item(4)], "it plays on");
        if way == "closed" {
            clear_loaded_media_state(&run.state);
        } else if way == "ended" {
            assert!(!current_item_ended(&run.state, None, None, Some(120.0)));
            clear_loaded_media_state(&run.state);
        }
        assert!(folder.page_document().exists(), "{way}");
        if way != "open" {
            run.until_the_video_waits();
            assert_eq!((run.items(), run.place()), (public.clone(), Some(77.0)));
        }
        run.stop();
        assert!(!folder.document().exists(), "{way}");
        folder.comes_back(&public);
    }
}

#[test]
fn the_waiting_video_that_played_in_a_private_session_waits_again_where_it_was() {
    let folder = Folder::new();
    let run = folder.waiting();
    let public = run.items();
    let copy = run.save_a_copy(&folder);
    toggle_play_pause(&run.state); // a saved copy is not looked for in a private session
    run.private(true);
    run.plays_the_copy(&copy);
    run.pauses(); // nothing of it is watched after the session
    run.private(false);
    run.poll();
    clear_loaded_media_state(&run.state);
    run.until_the_video_waits();
    assert_eq!((run.items(), run.place()), (public.clone(), Some(77.0)));
    run.stop();
    folder.comes_back(&public);
}

#[test]
fn something_opened_after_the_private_session_replaces_the_queue_that_was_put_away() {
    let folder = Folder::new();
    let run = folder.waiting();
    run.private(true);
    assert!(play_list(&run.state, vec![folder.item(4)]));
    run.until_loaded();
    run.private(false);
    run.poll();
    assert!(folder.page_document().exists());
    assert!(play_list(&run.state, vec![folder.item(3)]));
    run.until_loaded();
    run.poll();
    assert!(!folder.page_document().exists());
    clear_loaded_media_state(&run.state);
    run.stays_closed();
}

impl Run {
    fn stays_closed(&self) {
        for _ in 0..20 {
            self.poll();
        }
        assert!(!has_loaded_media(&self.state));
    }
}

#[test]
fn what_left_history_while_the_queue_was_put_away_does_not_come_back_at_its_place() {
    let page = PlaylistItem::Url(PAGE.to_owned());
    for (cleared, private) in [(false, false), (true, false), (false, true), (true, true)] {
        let folder = Folder::new();
        let run = folder.waiting();
        run.private(true);
        assert!(play_list(&run.state, vec![folder.item(4)]));
        run.until_loaded();
        if !private {
            run.private(false);
        }
        // Another row costs nothing.
        forget_source(&mut run.state.borrow_mut(), &folder.item(3));
        assert!(folder.page_document().exists());
        if cleared {
            clear_history_state(&mut run.state.borrow_mut()).unwrap();
        } else {
            forget_source(&mut run.state.borrow_mut(), &page);
        }
        assert!(!folder.page_document().exists());
        if private {
            run.private(false);
        }
        clear_loaded_media_state(&run.state);
        run.until_the_video_waits();
        assert_eq!(run.place(), Some(0.0));
        run.stop();
        assert!(!folder.page_document().exists());
    }
}

#[test]
fn a_private_session_during_the_look_up_costs_the_video_no_place() {
    let folder = Folder::new();
    let run = folder.waiting();
    run.answer_with(&folder, NEVER);
    toggle_play_pause(&run.state);
    let asked = |run: &Run| {
        run.state
            .borrow()
            .pending_resume
            .map(|at| at.target.seconds)
    };
    assert_eq!(asked(&run), Some(77.0));
    run.private(true);
    assert_eq!(asked(&run), Some(77.0));
    run.private(false);
    run.poll();
    assert_eq!(run.load_state(), network_media::MediaLoadState::Loading);
    assert_eq!((asked(&run), run.place()), (Some(77.0), Some(77.0)));
    assert!(!run.state.borrow().playlist.is_kept_from_next_start());
}

#[test]
fn a_single_waiting_video_that_is_played_after_a_cleared_history_comes_back() {
    let folder = Folder::new();
    let run = folder.start();
    run.answer_with(&folder, "exit 1");
    load_media_url(&run.state, PAGE.to_owned());
    run.until_refused();
    run.stop();
    let run = folder.start();
    run.until_a_video_waits();
    assert_eq!(run.items().len(), 1);
    clear_history_state(&mut run.state.borrow_mut()).unwrap();
    let copy = run.save_a_copy(&folder);
    toggle_play_pause(&run.state);
    assert_eq!(run.state.borrow().replay_engine_path.as_ref(), Some(&copy));
    run.until_loaded();
    run.until("it plays", |run| run.position() >= 1.0);
    run.stop();
    let run = folder.start();
    run.until_a_video_waits();
    assert_eq!(run.items().len(), 1);
}

#[test]
fn a_jellyfin_title_behind_the_waiting_video_does_not_make_its_queue_another_one() {
    let folder = Folder::new();
    let run = folder.waiting();
    let reference = okp_core::queue_resume::JellyfinRef {
        profile: "a".repeat(64),
        item: "00000000-0000-0000-0000-000000000001".parse().unwrap(),
        edition: "e1".into(),
    };
    let waits = PlaylistItem::Url(reference.unavailable_row());
    let video = PlaylistItem::Url(PAGE.to_owned());
    let list = okp_core::playlist::Playlist::from_items(
        vec![video.clone(), waits.clone()],
        Some(&video),
        false,
    );
    let live = PlaylistItem::Url("okpjellyfin://later/Unavailable".to_owned());
    {
        let mut state = run.state.borrow_mut();
        let state = &mut *state;
        state.playlist = SessionPlaylist::from(list);
        let asked = state
            .queue_resume
            .jellyfin_rows(state.playlist.list(), Some(reference.profile.as_str()));
        let PlaylistItem::Url(stream) = live.clone() else {
            unreachable!()
        };
        let answered = state
            .queue_resume
            .answered(&asked, vec![stream], state.playlist.list());
        assert_eq!(answered.unwrap().rows, [(waits, live.clone())]);
        let row = state.playlist.list().items()[1].clone();
        state.playlist.authorized_row(&row, live.clone());
    }
    for _ in 0..2 {
        run.private(true);
        run.private(false);
        assert_eq!(run.items(), [video.clone(), live.clone()]);
        assert!(!run.state.borrow().playlist.is_kept_from_next_start());
        assert!(run.state.borrow().put_away.is_none());
    }
}

#[test]
fn an_address_refused_at_once_in_a_private_session_costs_no_queue() {
    let folder = Folder::new();
    let run = folder.waiting();
    let public = run.items();
    let missing = okp_core::url_resolver::UrlResolverMode::Missing;
    let configured = run
        .state
        .borrow_mut()
        .url_resolver
        .configure(missing, None, None);
    configured.unwrap();
    run.private(true);
    clear_loaded_media_state(&run.state);
    load_media_url(
        &run.state,
        "https://www.youtube.com/watch?v=OtherVid_-2".to_owned(),
    );
    run.private(false);
    run.poll();
    assert!(folder.page_document().exists());
    clear_loaded_media_state(&run.state);
    run.until_the_video_waits();
    assert_eq!((run.items(), run.place()), (public, Some(77.0)));
}

#[test]
fn play_of_the_video_that_waits_wins_over_a_folder_that_a_private_session_chose() {
    let folder = Folder::new();
    let empty = folder.root.path().join("empty");
    let films = folder.root.path().join("films");
    fs::create_dir(&empty).unwrap();
    fs::create_dir(&films).unwrap();
    tone(&films.join("private.wav"), 120);
    // Play of a video that is alone in its queue makes that queue a public one.
    for (chosen, plays, alone) in [
        (&films, true, false),
        (&films, true, true),
        (&empty, false, false),
    ] {
        let run = if alone {
            folder.waiting_alone()
        } else {
            folder.waiting()
        };
        let public = run.items();
        run.answer_with(&folder, NEVER);
        run.private(true);
        assert!(open_selected_local_paths(
            &run.state,
            vec![chosen.clone()],
            ""
        ));
        assert!(run.state.borrow().playlist.is_opening());
        run.private(false);
        if plays {
            toggle_play_pause(&run.state);
            assert!(!run.state.borrow().playlist.is_opening());
            run.poll();
            let state = run.state.borrow();
            assert!(state.current_file.is_none(), "the folder opened");
            assert!(state.current_url.is_some());
            assert!(!names_nothing(&state), "the video is of no private session");
        } else {
            run.until("it was read", |run| {
                !run.state.borrow().playlist.is_opening()
            });
            run.poll();
            run.until_the_video_waits();
            assert!(!run.state.borrow().playlist.is_kept_from_next_start());
        }
        run.stop();
        folder.comes_back(&public);
        assert!(!folder.document().exists());
    }
}

/// #1664: Play makes a queue of one video ordinary again, also when a folder gives way to it.
#[test]
fn play_of_a_removed_video_brings_it_back_at_the_next_start_also_over_a_folder() {
    for reads in [false, true] {
        let folder = Folder::new();
        let films = folder.root.path().join("films");
        fs::create_dir(&films).unwrap();
        tone(&films.join("film.wav"), 120);
        let run = folder.waiting_alone();
        run.answer_with(&folder, NEVER);
        forget_source(
            &mut run.state.borrow_mut(),
            &PlaylistItem::Url(PAGE.to_owned()),
        );
        assert!(run.state.borrow().playlist.is_kept_from_next_start());
        if reads {
            assert!(open_selected_local_paths(&run.state, vec![films], ""));
            assert!(run.state.borrow().playlist.is_opening());
        }
        toggle_play_pause(&run.state);
        let kept = run.state.borrow().playlist.is_kept_from_next_start();
        assert!(!kept, "a folder is read: {reads}");
    }
}

#[test]
fn a_video_started_in_a_private_session_and_watched_on_after_it_waits_where_it_was_left() {
    for (seconds, closed) in [(100.0, true), (100.0, false), (119.5, true)] {
        let folder = Folder::new();
        let run = folder.waiting();
        let public = run.items();
        let copy = run.save_a_copy(&folder);
        toggle_play_pause(&run.state);
        run.private(true);
        run.plays_the_copy(&copy);
        run.private(false);
        run.goes_on_from(90.0);
        run.pauses();
        seek_absolute(&run.state, seconds);
        run.until("it is there", |run| run.position() >= seconds - 0.5);
        run.poll();
        let back = |place: Option<f64>| {
            let place = place.unwrap();
            if seconds > 119.0 {
                place == 0.0
            } else {
                (seconds - 1.0..seconds + 1.0).contains(&place)
            }
        };
        if closed {
            clear_loaded_media_state(&run.state);
            run.until_the_video_waits();
            assert!(back(run.place()), "{seconds}: {:?}", run.place());
        }
        run.stop();
        let run = folder.start();
        run.until_a_video_waits();
        assert_eq!(run.items(), public);
        assert!(back(run.place()), "{seconds}: {:?}", run.place());
    }
}

impl Run {
    fn goes_on_from(&self, seconds: f64) {
        self.goes_to(seconds);
        let page = PlaylistItem::Url(PAGE.to_owned());
        assert!(!self.state.borrow().queue_resume.is_private_place(&page));
    }

    /// Something was opened in a private session that is over, and it is still open.
    fn after_a_private_session(&self, folder: &Folder) {
        self.private(true);
        assert!(play_list(&self.state, vec![folder.item(4)]));
        self.until_loaded();
        self.private(false);
        self.poll();
        assert_eq!(self.items(), vec![folder.item(4)]);
    }
}

#[test]
fn the_card_of_the_video_brings_its_queue_while_the_private_file_is_still_open() {
    for link in [false, true] {
        let folder = Folder::new();
        let run = folder.waiting();
        let public = run.items();
        run.after_a_private_session(&folder);
        run.answer_with(&folder, NEVER);
        if link {
            run.state.borrow_mut().next_launch_directives = Some(LaunchDirectives {
                resume_seconds: Some(30.0),
                ..LaunchDirectives::default()
            });
            load_link_url(&run.state, PAGE.to_owned());
        } else {
            assert!(load_history_url(&run.state, PAGE.to_owned()));
        }
        let place = if link { 30.0 } else { 77.0 };
        assert_eq!(run.load_state(), network_media::MediaLoadState::Loading);
        for _ in 0..5 {
            run.poll();
        }
        assert_eq!((run.items(), run.place()), (public, Some(place)));
        assert!(folder.page_document().exists(), "it has not played yet");
        assert!(!run.state.borrow().playlist.is_kept_from_next_start());
    }
}

#[test]
fn a_quit_in_a_private_session_keeps_what_was_queued_before_it() {
    let folder = Folder::new();
    let run = folder.waiting();
    let queued = queue_playlist_items(&run.state, vec![folder.item(2)], QueueInsertMode::Append);
    assert!(matches!(queued, QueueOutcome::Queued(1)));
    let public = run.items();
    assert_eq!(public.len(), 3);
    run.private(true);
    assert!(play_list(&run.state, vec![folder.item(4)]));
    run.until_loaded();
    run.stop();
    assert!(!folder.document().exists());
    folder.comes_back(&public);
}

#[test]
fn play_modes_chosen_in_a_private_session_stay_and_a_film_opened_in_it_changes_none() {
    let modes = |run: &Run| {
        let state = run.state.borrow();
        let list = state.playlist.list();
        (list.auto_advance(), list.repeat(), list.shuffle())
    };
    let choose = |run: &Run| {
        let mut state = run.state.borrow_mut();
        crate::queue_resume::change_play_mode(&mut state, |queue| {
            queue.set_auto_advance(false);
            queue.set_repeat(RepeatMode::All);
            queue.set_shuffle(true);
        });
    };
    let chosen = (false, RepeatMode::All, true);
    for (before, then) in [
        (false, "close"),
        (false, "song"),
        (false, "quit"),
        (true, "close"),
        (true, "quit"),
    ] {
        let folder = Folder::new();
        let run = folder.waiting();
        assert_ne!(modes(&run), chosen);
        if before {
            choose(&run);
        }
        run.private(true);
        // As a film of the library opens: its queue is a new one with modes of its own.
        let film = vec![folder.item(4)];
        assert!(crate::music_lane::start_lane(
            &run.state,
            MediaLane::Video,
            film,
            0,
            0.0
        ));
        run.until_loaded();
        if !before {
            choose(&run);
        }
        run.private(false);
        if then == "song" {
            run.play_a_song(&folder);
            run.poll();
            let _ = crate::music_lane::swap_lanes(&run.state);
        } else if then == "close" {
            clear_loaded_media_state(&run.state);
        }
        if then != "quit" {
            run.until_the_video_waits();
            assert_eq!(modes(&run), chosen, "{before} {then}");
        }
        run.stop();
        let run = folder.start();
        run.until_a_video_waits();
        assert_eq!(modes(&run), chosen, "{before} {then}");
    }
}

#[test]
fn a_file_moved_to_trash_in_a_private_session_does_not_come_back_with_the_queue() {
    let folder = Folder::new();
    let run = folder.waiting();
    run.private(true);
    // What the shell does once the file is in the Trash.
    let gone = folder.item(1);
    forget_source(&mut run.state.borrow_mut(), &gone);
    crate::history_actions::reconcile_player_after_trash(&run.state, &gone, false);
    run.private(false);
    run.poll();
    assert_eq!(run.items(), vec![PlaylistItem::Url(PAGE.to_owned())]);
}

#[test]
fn a_song_after_a_private_session_plays_over_the_queue_that_was_put_away() {
    let folder = Folder::new();
    let run = folder.waiting();
    let public = run.items();
    run.after_a_private_session(&folder);
    run.play_a_song(&folder);
    run.poll();
    assert!(folder.page_document().exists());
    let _ = crate::music_lane::swap_lanes(&run.state);
    run.until_the_video_waits();
    assert_eq!((run.items(), run.place()), (public.clone(), Some(77.0)));

    run.after_a_private_session(&folder);
    run.play_a_song(&folder);
    run.stop();
    folder.comes_back(&public);
}

impl Run {
    fn session(&self, private: bool) {
        if self.state.borrow().private_session != private {
            self.private(private);
        }
    }

    /// Neither History nor a paired phone is told of it.
    fn is_told_to_nobody(&self) {
        save_current_progress(&self.state);
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        let source = current_history_source(state).expect("something is open");
        state.history.record_source_opened(
            &source,
            Some(30.0),
            false,
            okp_core::nfo_metadata::HistoryTitleUpdate::Preserve,
        );
        assert!(!self.lists(state, &source), "{source:?}");
        assert!(state.remote.is_unnamed(state.source_generation));
        assert!(state.playlist.is_kept_from_next_start());
    }

    /// It is kept and named like any other media.
    fn is_public(&self) {
        self.until("it plays", |run| run.position() > 0.2);
        save_current_progress(&self.state);
        let state = self.state.borrow();
        let source = current_history_source(&state).expect("something is open");
        assert!(self.lists(&state, &source), "{source:?}");
        assert!(!state.remote.is_unnamed(state.source_generation));
    }

    fn lists(&self, state: &PlayerState, source: &PlaylistItem) -> bool {
        let rows = state.history.search_including_missing("");
        rows.iter().any(|row| row.path == source.history_key())
    }
}

#[test]
fn a_folder_or_a_playlist_file_chosen_in_a_private_session_is_told_to_nobody_when_it_opens_later() {
    let folder = Folder::new();
    let films = folder.root.path().join("films");
    fs::create_dir(&films).unwrap();
    for name in ["1.wav", "2.wav"] {
        tone(&films.join(name), 120);
    }
    // History knows an address without the start time that the row names.
    let list = folder.root.path().join("list.m3u");
    fs::write(&list, "http://127.0.0.1:9/film.mp4#t=30\n").unwrap();
    for (chosen, plays) in [(&films, true), (&list, false)] {
        let run = folder.start();
        run.private(true);
        assert!(open_selected_local_paths(
            &run.state,
            vec![chosen.clone()],
            ""
        ));
        assert!(run.state.borrow().playlist.is_opening());
        run.private(false);
        run.until("it opens", |run| {
            current_history_source(&run.state.borrow()).is_some()
        });
        if plays {
            run.until_loaded();
        } else {
            let state = run.state.borrow();
            assert_eq!(
                state.current_url.as_deref(),
                Some("http://127.0.0.1:9/film.mp4")
            );
        }
        run.is_told_to_nobody();
        if plays {
            // Chosen again without the session, it is a file like any other.
            load_media_path(&run.state, films.join("1.wav"));
            run.until_loaded();
            run.is_public();
        }
        run.stop();
    }
}

#[test]
fn what_follows_a_private_queue_stays_private_and_a_returned_public_queue_plays_publicly() {
    for chosen_in_private in [true, false] {
        let folder = Folder::new();
        let run = folder.start();
        run.session(chosen_in_private);
        let rows = [0, 1, 2, 3].map(|index| folder.item(index)).to_vec();
        assert!(play_list(&run.state, rows));
        run.until_loaded();
        run.session(!chosen_in_private);
        run.session(false);
        if chosen_in_private {
            run.is_told_to_nobody();
        } else {
            let state = run.state.borrow();
            assert!(!state.history.is_source_suppressed(&folder.item(0)));
            assert!(!state.playlist.is_private());
        }
        let check: fn(&Run) = if chosen_in_private {
            Run::is_told_to_nobody
        } else {
            Run::is_public
        };
        assert!(navigate_playlist(&run.state, 1));
        run.until_loaded();
        check(&run);
        assert!(advance_playlist_on_eof(&run.state));
        run.until_loaded();
        check(&run);
        assert!(jump_playlist_index(&run.state, 3));
        run.until_loaded();
        check(&run);

        assert!(play_list(&run.state, vec![folder.item(1), folder.item(2)]));
        run.until_loaded();
        run.is_public();
        assert!(navigate_playlist(&run.state, 1));
        run.until_loaded();
        run.is_public();
    }
}

#[test]
fn the_rest_of_a_queue_stays_public_when_one_of_its_files_was_removed_from_history() {
    let folder = Folder::new();
    let run = folder.playing();
    run.is_public();
    let mut state = run.state.borrow_mut();
    forget_source(&mut state, &folder.item(1));
    assert!(state.playlist.is_kept_from_next_start());
    drop(state);
    assert!(navigate_playlist(&run.state, 1));
    run.until_loaded();
    run.is_public();
}

#[test]
fn a_private_film_that_comes_back_from_under_a_song_is_told_to_nobody() {
    for private in [true, false] {
        let folder = Folder::new();
        let run = folder.start();
        run.session(private);
        assert!(play_list(&run.state, vec![folder.item(0)]));
        run.until_loaded();
        run.play_a_song(&folder);
        run.session(!private);
        run.session(false);
        assert_eq!(
            crate::music_lane::swap_lanes(&run.state),
            crate::music_lane::LaneReturn::Swapped
        );
        run.until_loaded();
        assert_eq!(
            current_history_source(&run.state.borrow()),
            Some(folder.item(0))
        );
        if private {
            run.is_told_to_nobody();
        } else {
            // It was open and named before the session, which has shown nothing of it.
            run.is_public();
            assert!(!names_nothing(&run.state.borrow()));
        }
    }
}

/// #1629: what of a queue that is set aside the private session has shown.
#[test]
fn the_episodes_of_a_series_under_a_song_are_kept_after_a_session_that_did_not_show_it() {
    for shown in [false, true] {
        let folder = Folder::new();
        let run = folder.start();
        assert!(play_list(
            &run.state,
            vec![folder.item(0), folder.item(1), folder.item(2)]
        ));
        run.until_loaded();
        run.play_a_song(&folder);
        run.session(true);
        if shown {
            assert_eq!(
                crate::music_lane::swap_lanes(&run.state),
                crate::music_lane::LaneReturn::Swapped
            );
            run.until_loaded();
            run.play_a_song(&folder);
        }
        run.session(false);
        assert_eq!(
            crate::music_lane::swap_lanes(&run.state),
            crate::music_lane::LaneReturn::Swapped
        );
        run.until_loaded();
        for index in [1, 2] {
            assert!(advance_playlist_on_eof(&run.state));
            run.until_loaded();
            let source = current_history_source(&run.state.borrow());
            assert_eq!(source, Some(folder.item(index)));
            if shown {
                run.is_told_to_nobody();
            } else {
                run.is_public();
            }
        }
    }
}

/// #1629: the songs that a private session adds to an album under a film are told to nobody.
#[test]
fn an_album_under_a_film_is_private_once_a_private_session_has_added_to_it() {
    for adds in [false, true] {
        let folder = Folder::new();
        let run = folder.start();
        assert!(crate::music_lane::start_lane(
            &run.state,
            MediaLane::Music,
            vec![folder.item(0), folder.item(1)],
            0,
            0.0
        ));
        run.until_loaded();
        assert!(crate::music_lane::start_lane(
            &run.state,
            MediaLane::Video,
            vec![folder.item(3)],
            0,
            0.0
        ));
        run.until_loaded();
        run.session(true);
        if adds {
            assert!(matches!(
                crate::music_lane::append_album(&run.state, vec![folder.item(2)]),
                QueueOutcome::Queued(1)
            ));
        }
        run.session(false);
        assert_eq!(
            crate::music_lane::swap_lanes(&run.state),
            crate::music_lane::LaneReturn::Swapped
        );
        run.until_loaded();
        assert!(advance_playlist_on_eof(&run.state));
        run.until_loaded();
        if adds {
            run.is_told_to_nobody();
            assert!(advance_playlist_on_eof(&run.state));
            run.until_loaded();
            run.is_told_to_nobody();
        } else {
            run.is_public();
        }
    }
}

/// #1629: the last thing that the viewer tried to open is not what they set aside.
#[test]
fn a_film_behind_a_refused_video_keeps_its_name_when_a_private_session_brings_it_back() {
    let folder = Folder::new();
    let run = folder.start();
    let missing = okp_core::url_resolver::UrlResolverMode::Missing;
    let mut state = run.state.borrow_mut();
    let configured = state.url_resolver.configure(missing, None, None);
    configured.unwrap();
    drop(state);
    assert!(play_list(&run.state, vec![folder.item(0)]));
    run.until_loaded();
    load_media_url(&run.state, PAGE.to_owned());
    run.until_refused();
    assert_eq!(run.items(), [folder.item(0)], "it opened no queue");
    run.play_a_song(&folder);
    run.session(true);
    assert_eq!(
        crate::music_lane::swap_lanes(&run.state),
        crate::music_lane::LaneReturn::Swapped
    );
    run.until_loaded();
    run.session(false);
    let state = run.state.borrow();
    assert_eq!(current_history_source(&state), Some(folder.item(0)));
    assert!(!state.remote.is_unnamed(state.source_generation));
}

/// #1629: the film that was set aside leaves its queue in the session, so that the video behind it
/// is there first.
#[test]
fn a_video_that_a_private_session_is_the_first_to_bring_in_front_stays_private() {
    // It plays, or it is refused and tried again after the session.
    for refused in [false, true] {
        // In front in the session, in front only after it, and without one.
        for (shown, session) in [(true, true), (false, true), (false, false)] {
            let case = format!("refused: {refused}, shown: {shown}, session: {session}");
            let folder = Folder::new();
            let run = folder.start();
            run.answer_with(&folder, if refused { "exit 1" } else { NEVER });
            let video = PlaylistItem::Url(PAGE.to_owned());
            let rows = vec![folder.item(0), video.clone(), folder.item(1)];
            assert!(play_list(&run.state, rows));
            run.until_loaded();
            run.play_a_song(&folder);
            run.session(session);
            // It goes to the Trash.
            let film = folder.item(0);
            forget_source(&mut run.state.borrow_mut(), &film);
            crate::history_actions::reconcile_player_after_trash(&run.state, &film, false);
            {
                let mut state = run.state.borrow_mut();
                crate::music_lane::drop_parked_file(&mut state, &film);
                let parked = &state.lanes.parked().unwrap().queue;
                assert_eq!(parked.list().current(), Some(&video));
            }
            let come_back = || {
                let _ = crate::music_lane::swap_lanes(&run.state);
                let front = current_history_source(&run.state.borrow());
                assert_eq!(front, Some(video.clone()), "{case}");
                if refused {
                    run.until_refused();
                }
            };
            if shown {
                come_back();
            }
            run.session(false);
            if !shown {
                come_back();
            }
            let is_private = || {
                let state = run.state.borrow();
                let told = state.remote.is_unnamed(state.source_generation);
                assert_eq!(told, shown, "{case}: the phone");
                assert_eq!(names_nothing(&state), shown, "{case}: the desktop");
                let marks = state.history.is_source_suppressed(&video);
                assert_eq!(marks, shown, "{case}: History");
            };
            is_private();
            if refused {
                retry_failed_media(&run.state);
                is_private();
            }
            // From under a song too, and what follows is as private.
            run.play_a_song(&folder);
            let _ = crate::music_lane::swap_lanes(&run.state);
            is_private();
            assert!(navigate_playlist(&run.state, 1));
            run.until_loaded();
            if shown {
                run.is_told_to_nobody();
            } else {
                run.is_public();
            }
        }
    }
}

#[test]
fn a_video_that_a_private_session_played_stays_private_when_its_copy_is_refused_after_it() {
    let folder = Folder::new();
    let run = folder.start();
    let copy = run.save_a_copy(&folder);
    assert!(load_history_url(&run.state, PAGE.to_owned()));
    run.until_loaded();
    run.private(true);
    run.private(false);
    assert!(fallback_cached_replay_to_url(&run.state, copy.to_str()));
    let state = run.state.borrow();
    assert_eq!(state.current_url.as_deref(), Some(PAGE));
    let page = PlaylistItem::Url(PAGE.to_owned());
    assert!(state.history.is_source_suppressed(&page));
    assert!(state.playlist.is_kept_from_next_start());
}

#[test]
fn a_page_of_another_site_stays_private_when_its_copy_is_refused_after_the_session() {
    let root = tempfile::tempdir().unwrap();
    let url = "https://example.com/episode";
    let copy = root.path().join("cached.mp4");
    let page = PlaylistItem::Url(url.to_owned());
    let state = Rc::new(RefCell::new(PlayerState {
        history: history::HistoryStore::open_test(root.path().join("history.json")),
        current_url: Some(url.to_owned()),
        replay_engine_path: Some(copy.clone()),
        playlist: test_playlist(vec![page.clone()], Some(&page), false),
        replay_cache: crate::replay_cache::ReplayCacheRuntime::without_tool_for_tests(
            root.path().join("cache"),
        ),
        ..PlayerState::default()
    }));
    set_private_session(&mut state.borrow_mut(), true);
    set_private_session(&mut state.borrow_mut(), false);
    assert!(fallback_cached_replay_to_url(&state, copy.to_str()));
    let state = state.borrow();
    assert_eq!(state.current_url.as_deref(), Some(url));
    assert!(state.replay_engine_path.is_none());
    assert!(state.playlist.is_kept_from_next_start());
}

#[test]
fn a_page_of_a_private_queue_that_cannot_open_after_the_session_is_not_named_to_the_phone() {
    let folder = Folder::new();
    let run = folder.start();
    let missing = okp_core::url_resolver::UrlResolverMode::Missing;
    let configured = run
        .state
        .borrow_mut()
        .url_resolver
        .configure(missing, None, None);
    configured.unwrap();
    let page = "https://x.com/someone/status/1234567890";
    let rows = vec![folder.item(0), PlaylistItem::Url(page.to_owned())];
    run.private(true);
    assert!(play_list(&run.state, rows));
    run.until_loaded();
    run.private(false);
    assert!(!navigate_playlist(&run.state, 1));
    let state = run.state.borrow();
    assert_eq!(state.current_url.as_deref(), Some(page));
    assert!(state.remote.is_unnamed(state.source_generation));
}

#[test]
fn a_public_film_that_repeats_after_a_private_session_is_still_named_to_the_phone() {
    let folder = Folder::new();
    let run = folder.start();
    assert!(play_list(&run.state, vec![folder.item(0)]));
    run.until_loaded();
    run.state.borrow_mut().playlist.set_repeat(RepeatMode::One);
    run.private(true);
    run.private(false);
    assert!(advance_playlist_on_eof(&run.state));
    let state = run.state.borrow();
    assert!(!state.remote.is_unnamed(state.source_generation));
}

#[test]
fn a_video_that_waits_again_after_a_private_session_is_named_to_the_phone() {
    let unnamed = |run: &Run| {
        let state = run.state.borrow();
        state.remote.is_unnamed(state.source_generation)
    };
    for (song, closed_in_it) in [(false, false), (false, true), (true, false)] {
        let folder = Folder::new();
        let run = folder.waiting();
        run.private(true);
        assert!(play_list(&run.state, vec![folder.item(4)]));
        run.until_loaded();
        if closed_in_it {
            clear_loaded_media_state(&run.state);
        }
        run.private(false);
        assert!(closed_in_it || unnamed(&run));
        if song {
            run.play_a_song(&folder);
            run.until("the queue is back under the song", |run| {
                run.state.borrow().put_away.is_none()
            });
            let _ = crate::music_lane::swap_lanes(&run.state);
        } else if !closed_in_it {
            clear_loaded_media_state(&run.state);
        }
        run.until_the_video_waits();
        assert!(!unnamed(&run));
    }
}

#[test]
fn a_file_opened_and_left_playing_between_two_looks_of_the_phone_stays_unnamed() {
    let folder = Folder::new();
    let run = folder.start();
    // Only the timer of the remote control looks at the session, and it has not run here.
    run.private(true);
    load_media_path(&run.state, folder.files[0].clone());
    run.private(false);
    let state = run.state.borrow();
    assert!(state.remote.is_unnamed(state.source_generation));
}

#[test]
fn what_a_private_session_chose_opens_after_it_without_costing_the_waiting_queue() {
    for opens in [true, false] {
        let folder = Folder::new();
        let run = folder.waiting();
        let public = run.items();
        run.private(true);
        run.private(false);
        run.poll();
        crate::queue_resume::opens_late_from_private(&mut run.state.borrow_mut());
        if opens {
            assert!(crate::music_lane::start_lane(
                &run.state,
                MediaLane::Video,
                vec![folder.item(4)],
                0,
                0.0
            ));
            chosen_in_private(&mut run.state.borrow_mut());
            run.until_loaded();
            run.is_told_to_nobody();
            clear_loaded_media_state(&run.state);
            run.until_the_video_waits();
        } else {
            // An address of the library that is gone is refused at once.
            let gone = "okpjellyfin://later/film.mkv".to_owned();
            assert!(!crate::music_lane::start_lane(
                &run.state,
                MediaLane::Video,
                vec![PlaylistItem::Url(gone)],
                0,
                0.0
            ));
        }
        run.poll();
        assert!(folder.page_document().exists(), "a crash loses nothing");
        assert_eq!((run.items(), run.place()), (public.clone(), Some(77.0)));
        assert!(!run.state.borrow().playlist.is_kept_from_next_start());
        run.stop();
        folder.comes_back(&public);
    }
}

#[test]
fn a_folder_that_a_private_session_chose_and_the_viewer_gave_up_leaves_no_mark_behind() {
    type Instead = fn(&Run, &Folder, &Path);
    let choose = |run: &Run, path: &Path| {
        assert!(open_selected_local_paths(
            &run.state,
            vec![path.to_path_buf()],
            ""
        ));
    };
    let ways: [(&str, Instead); 5] = [
        ("Open File", |run, folder, _| {
            assert!(open_selected_local_paths(
                &run.state,
                vec![folder.files[4].clone()],
                ""
            ));
        }),
        ("several files", |run, folder, _| {
            assert!(play_list(&run.state, vec![folder.item(3), folder.item(4)]));
        }),
        ("a card of the history", |run, folder, _| {
            load_media_path(&run.state, folder.files[3].clone());
            settle_playlist(&run.state);
        }),
        ("the same folder again", |run, _, films| {
            assert!(open_selected_local_paths(
                &run.state,
                vec![films.to_path_buf()],
                ""
            ));
            run.until("it opens", |run| !run.state.borrow().playlist.is_opening());
        }),
        ("an empty folder, and a file after it", |run, folder, _| {
            let empty = folder.root.path().join("empty");
            fs::create_dir(&empty).unwrap();
            run.private(true);
            assert!(open_selected_local_paths(&run.state, vec![empty], ""));
            run.private(false);
            run.until("it was read", |run| {
                !run.state.borrow().playlist.is_opening()
            });
            assert!(play_list(&run.state, vec![folder.item(3), folder.item(4)]));
        }),
    ];
    for (how, instead) in ways {
        let folder = Folder::new();
        let films = folder.root.path().join("films");
        fs::create_dir(&films).unwrap();
        for name in ["1.wav", "2.wav"] {
            tone(&films.join(name), 120);
        }
        let run = folder.start();
        assert!(play_list(&run.state, vec![folder.item(0)]));
        run.until_loaded();
        run.private(true);
        // Replace the public video before the folder read starts.
        assert!(play_list(&run.state, vec![folder.item(1)]));
        run.until_loaded();
        choose(&run, &films);
        // Behind the folder, as it is still being read.
        assert_eq!(
            queue_playlist_items(&run.state, vec![folder.item(2)], QueueInsertMode::PlayNext),
            QueueOutcome::Queued(1)
        );
        assert!(run.state.borrow().playlist.is_opening());
        run.private(false);
        assert!(!run.state.borrow().playlist.is_opening());
        assert_eq!(run.items(), vec![folder.item(0)]);

        instead(&run, &folder, &films);
        run.until_loaded();
        assert!(!run.state.borrow().playlist.is_private(), "{how}");
        if how == "the same folder again" {
            assert!(!run.items().contains(&folder.item(2)), "it was private");
        }
        run.is_public();
        if run.items().len() > 1 {
            assert!(navigate_playlist(&run.state, 1), "{how}");
            run.until_loaded();
            run.is_public();
        }
    }
}

#[test]
fn the_desktop_is_told_nothing_of_a_private_queue_that_plays_on() {
    let folder = Folder::new();
    let run = folder.start();
    let shown = |run: &Run| {
        let mut state = run.state.borrow_mut();
        state.now_playing.details.artist = Some("Someone".to_owned());
        let playback = PlaybackState {
            duration: Some(120.0),
            ..PlaybackState::default()
        };
        mpris_snapshot_from_state(&state, Some(playback))
    };
    run.private(true);
    let rows = [0, 1, 2].map(|index| folder.item(index)).to_vec();
    assert!(play_list(&run.state, rows.clone()));
    run.until_loaded();
    run.private(false);
    for _ in 0..2 {
        let desktop = shown(&run);
        assert_eq!(desktop.title, "OK Player");
        assert_eq!((desktop.uri.clone(), desktop.artist.clone()), (None, None));
        assert!(desktop.tracklist.is_empty());
        assert!(desktop.can_go_next && desktop.can_go_previous && desktop.duration_us.is_some());
        crate::now_playing::refresh(&run.state, true, None, Some("/covers/private.jpg"));
        assert_eq!(run.state.borrow().now_playing.details, Default::default());
        assert!(navigate_playlist(&run.state, 1));
        run.until_loaded();
    }
    // Opened anew, it has its name again.
    assert!(play_list(&run.state, rows));
    run.until_loaded();
    let desktop = shown(&run);
    assert_ne!(desktop.title, "OK Player");
    assert_eq!(desktop.tracklist.len(), 3);
    assert!(desktop.uri.is_some() && desktop.artist.is_some());
}

#[test]
fn retry_repeats_the_choice_of_the_viewer_as_private_as_it_was() {
    let site = "https://example.com/episode";
    for what in ["a file", "a page", "a video", "a video in a queue"] {
        for (private, session_after) in [(true, false), (false, false), (false, true)] {
            let case = format!("{what}, private: {private}, a session after it: {session_after}");
            let folder = Folder::new();
            let run = folder.start();
            run.answer_with(&folder, NEVER);
            {
                let mut state = run.state.borrow_mut();
                state.settings.set_replay_cache_enabled(true);
                state.replay_cache = crate::replay_cache::ReplayCacheRuntime::with_tool_for_tests(
                    folder.root.path().join("replay"),
                );
            }
            run.session(private);
            match what {
                "a file" => load_media_path(&run.state, folder.files[0].clone()),
                "a page" => load_media_url(&run.state, site.to_owned()),
                "a video" => load_media_url(&run.state, PAGE.to_owned()),
                _ => {
                    let rows = vec![PlaylistItem::Url(PAGE.to_owned()), folder.item(1)];
                    assert!(play_list(&run.state, rows));
                }
            }
            run.session(session_after);
            run.session(false);
            let before = run.state.borrow().source_generation;
            retry_failed_media(&run.state);

            let state = run.state.borrow();
            assert_ne!(state.source_generation, before, "{case}");
            let source = current_history_source(&state).unwrap();
            assert_eq!(
                state.history.is_source_suppressed(&source),
                private,
                "{case}"
            );
            // The rest of a queue that a session went through is private.
            let rest = session_after && what == "a video in a queue";
            let listed = mpris_snapshot_from_state(&state, None).tracklist;
            assert_eq!(listed.is_empty(), private || rest, "{case}");
            assert_eq!(
                state.playlist.is_kept_from_next_start(),
                private || rest,
                "{case}"
            );
            assert_eq!(names_nothing(&state), private, "{case}");
            assert_eq!(
                state.remote.is_unnamed(state.source_generation),
                private,
                "{case}"
            );
            if what != "a file" {
                assert_eq!(state.replay_cache.armed_url().is_some(), !private, "{case}");
                assert_eq!(state.url_resolver.is_private(), private, "{case}");
            }
        }
    }
}

#[test]
fn a_file_that_waited_in_a_private_session_opens_after_it_as_a_private_one() {
    for (private, url) in [(true, false), (true, true), (false, false)] {
        let folder = Folder::new();
        let run = folder.waiting();
        run.answer_with(&folder, NEVER);
        let public = run.items();
        let site = "https://example.com/episode".to_owned();
        let item = if url {
            PlaylistItem::Url(site)
        } else {
            folder.item(4)
        };
        let request = LaunchRequest::Open(item.clone());
        // As the launch queue kept it while a link before it was checked.
        let request = if private {
            LaunchRequest::Private(Box::new(request))
        } else {
            request
        };
        deliver_launch_request(&run.delivery, &run.state, request);
        assert_eq!(current_history_source(&run.state.borrow()), Some(item));
        if url {
            assert!(run.state.borrow().url_resolver.is_private());
        } else {
            run.until_loaded();
        }
        if !private {
            run.is_public();
            run.poll();
            assert!(!folder.page_document().exists());
            continue;
        }
        run.is_told_to_nobody();
        run.stop();
        folder.comes_back(&public);
    }
}

#[derive(Clone, Default)]
struct Told(Rc<Cell<usize>>);

impl okp_core::progress_report::ProgressSink for Told {
    fn report(&mut self, _event: okp_core::progress_report::ProgressEvent) {
        self.0.set(self.0.get() + 1);
    }
}

#[test]
fn a_companion_hears_nothing_of_a_private_queue_that_plays_on() {
    for private in [true, false] {
        let folder = Folder::new();
        let run = folder.start();
        let told = Told::default();
        run.state.borrow_mut().progress_reporter =
            okp_core::progress_report::ProgressReporter::new(told.clone());
        run.session(private);
        let rows = [0, 1].map(|index| folder.item(index)).to_vec();
        assert!(play_list(&run.state, rows));
        run.until_loaded();
        run.session(false);
        run.until("it plays", |run| run.position() > 0.2);
        let was = |what: &str| assert_eq!(told.0.take() > 0, !private, "{what}");
        save_current_progress(&run.state);
        was("while it plays");
        let playback = run.playback();
        record_progress_sample(
            &mut run.state.borrow_mut(),
            &folder.item(0),
            &playback,
            history::PlaybackPreferences::default(),
            false,
            okp_core::nfo_metadata::HistoryTitleUpdate::Preserve,
        );
        was("a sample");
        let entry = run.state.borrow().current_engine_entry;
        assert!(current_item_ended(
            &run.state,
            entry,
            folder.files[0].to_str(),
            Some(120.0)
        ));
        was("at its end");
    }
}

#[test]
fn the_waiting_video_that_a_private_session_plays_stays_private_until_it_waits_again() {
    for alone in [true, false] {
        for late in [true, false] {
            let folder = Folder::new();
            let run = if alone {
                folder.waiting_alone()
            } else {
                folder.waiting()
            };
            let public = run.items();
            run.answer_with(&folder, NEVER);
            run.private(true);
            if late {
                // Its address waited behind a link that was checked.
                run.private(false);
                let request = LaunchRequest::Open(PlaylistItem::Url(PAGE.to_owned()));
                let request = LaunchRequest::Private(Box::new(request));
                deliver_launch_request(&run.delivery, &run.state, request);
            } else {
                toggle_play_pause(&run.state);
                run.private(false);
            }
            assert!(run.state.borrow().url_resolver.is_resolving());
            for _ in 0..3 {
                run.poll();
                let state = run.state.borrow();
                assert!(state.url_resolver.is_private(), "{alone} {late}");
                assert!(names_nothing(&state), "{alone} {late}");
                assert!(state.remote.is_unnamed(state.source_generation));
            }
            // Closed, it waits as it did, with its name.
            clear_loaded_media_state(&run.state);
            run.until_a_video_waits();
            assert_eq!((run.items(), run.place()), (public.clone(), Some(77.0)));
            assert!(!names_nothing(&run.state.borrow()));
            run.stop();
            folder.comes_back(&public);
        }
    }
}

#[test]
fn a_late_private_page_that_is_refused_leaves_the_queue_of_the_viewer_public() {
    for song in [false, true] {
        let folder = Folder::new();
        let run = folder.playing();
        let missing = okp_core::url_resolver::UrlResolverMode::Missing;
        let configured = run
            .state
            .borrow_mut()
            .url_resolver
            .configure(missing, None, None);
        configured.unwrap();
        let page = "https://x.com/someone/status/1234567890".to_owned();
        let request = LaunchRequest::Open(PlaylistItem::Url(page.clone()));
        let request = LaunchRequest::Private(Box::new(request));
        deliver_launch_request(&run.delivery, &run.state, request);
        {
            let state = run.state.borrow();
            assert_eq!(state.current_url, Some(page));
            assert!(state.remote.is_unnamed(state.source_generation));
            assert!(!state.playlist.is_private());
        }
        if song {
            // Over the card of the page. The pill brings back the row of the queue.
            run.a_song_comes_and_goes(&folder);
            run.until_loaded();
            let state = run.state.borrow();
            let row = current_history_source(&state).unwrap();
            assert_eq!(row, folder.item(1));
            assert!(!state.playlist.is_private());
            assert!(!state.playlist.is_kept_from_next_start());
            assert!(!state.history.is_source_suppressed(&row));
        }
        assert!(navigate_playlist(&run.state, 1));
        run.until_loaded();
        run.is_public();
    }
}

#[test]
fn the_waiting_video_that_a_session_tried_under_a_song_comes_back_with_its_public_queue() {
    let folder = Folder::new();
    let run = folder.waiting();
    let public = run.items();
    run.answer_with(&folder, "exit 1");
    run.private(true);
    toggle_play_pause(&run.state);
    {
        // As the timer of the remote control sees it.
        let mut state = run.state.borrow_mut();
        let source = state.source_generation;
        state.remote.keep_unnamed(source);
    }
    run.until_refused();
    run.play_a_song(&folder);
    run.private(false);
    let _ = crate::music_lane::swap_lanes(&run.state);
    run.until_the_video_waits();
    assert_eq!((run.items(), run.place()), (public.clone(), Some(77.0)));
    {
        let state = run.state.borrow();
        assert!(!state.playlist.is_private());
        assert!(!names_nothing(&state));
        assert!(!state.remote.is_unnamed(state.source_generation));
    }
    // Play opens it like any other, and History has it again.
    run.answer_with(&folder, NEVER);
    toggle_play_pause(&run.state);
    {
        let state = run.state.borrow();
        assert!(state.url_resolver.is_resolving() && !state.url_resolver.is_private());
        let page = PlaylistItem::Url(PAGE.to_owned());
        assert!(!state.history.is_source_suppressed(&page));
        assert!(!state.playlist.is_private());
    }
    assert_eq!(run.place(), Some(77.0));
    run.stop();
    folder.comes_back(&public);
}

#[test]
fn history_reopens_the_same_private_page_with_its_public_av1_choice() {
    for av1 in [true, false] {
        let folder = Folder::new();
        let run = folder.start();
        let page = PlaylistItem::Url(PAGE.to_owned());
        run.history_has_it_at(60.0);
        run.state.borrow_mut().history.record_source_preferences(
            &page,
            okp_core::history::Preferences {
                av1: Some(av1),
                ..Default::default()
            },
            false,
        );
        let copy = run.save_a_copy(&folder);
        run.answer_with(&folder, "exit 1");
        run.private(true);
        load_media_url(&run.state, PAGE.to_owned());
        run.until_refused();
        run.private(false);
        {
            let state = run.state.borrow();
            assert_eq!(state.current_url.as_deref(), Some(PAGE));
            assert!(names_nothing(&state));
            assert!(!crate::av1_choice::is_chosen(&state, PAGE));
        }

        run.answer_with(&folder, NEVER);
        assert!(crate::history_view::load_history_source(&run.state, page));
        let state = run.state.borrow();
        assert!(!names_nothing(&state));
        assert_eq!(state.replay_engine_path.as_ref(), (!av1).then_some(&copy));
        assert_eq!(state.url_resolver.is_resolving(), av1);
        assert_eq!(crate::av1_choice::is_chosen(&state, PAGE), av1);
    }
}

#[test]
fn a_private_video_that_is_tried_again_after_the_session_plays_no_saved_copy() {
    for private in [true, false] {
        let folder = Folder::new();
        let run = folder.start();
        run.save_a_copy(&folder);
        run.session(private);
        let rows = vec![PlaylistItem::Url(PAGE.to_owned()), folder.item(1)];
        let _ = play_list(&run.state, rows);
        run.session(false);
        run.until_refused();
        retry_failed_media(&run.state);
        assert_eq!(run.state.borrow().replay_engine_path.is_some(), !private);
    }
}

#[test]
fn a_video_that_comes_back_from_under_a_song_after_a_session_is_looked_up_as_it_was() {
    for private in [true, false] {
        let folder = Folder::new();
        let run = folder.start();
        run.answer_with(&folder, NEVER);
        run.session(private);
        let rows = vec![PlaylistItem::Url(PAGE.to_owned()), folder.item(1)];
        assert!(play_list(&run.state, rows));
        run.poll(); // only what is open is set aside
        run.play_a_song(&folder);
        run.session(!private);
        run.session(false);
        let _ = crate::music_lane::swap_lanes(&run.state);
        for _ in 0..2 {
            let state = run.state.borrow();
            assert_eq!(state.current_url.as_deref(), Some(PAGE));
            assert_eq!(state.url_resolver.is_private(), private);
            assert_eq!(names_nothing(&state), private);
            let desktop = mpris_snapshot_from_state(&state, None);
            assert_eq!(desktop.title == "OK Player", private, "{}", desktop.title);
            // The rows after it are as private as it is: the session has shown none of them.
            assert_eq!(desktop.tracklist.is_empty(), private);
            assert!(desktop.can_go_next);
            drop(state);
            sync_queue_prefetch(&run.state);
        }
        assert!(navigate_playlist(&run.state, 1));
        run.until_loaded();
        assert_eq!(names_nothing(&run.state.borrow()), private);
        if private {
            run.is_told_to_nobody();
        } else {
            run.is_public();
        }
    }
}

#[test]
fn the_video_under_a_song_that_a_private_session_asked_for_is_looked_up_without_the_sign_in() {
    let folder = Folder::new();
    let run = folder.waiting();
    run.play_a_song(&folder);
    run.answer_with(&folder, NEVER);
    {
        let mut state = run.state.borrow_mut();
        state.settings.set_replay_cache_enabled(true);
        state.replay_cache = crate::replay_cache::ReplayCacheRuntime::with_tool_for_tests(
            folder.root.path().join("replay"),
        );
    }
    let request = LaunchRequest::Open(PlaylistItem::Url(PAGE.to_owned()));
    let request = LaunchRequest::Private(Box::new(request));
    deliver_launch_request(&run.delivery, &run.state, request);
    let state = run.state.borrow();
    assert_eq!(state.current_url.as_deref(), Some(PAGE));
    assert!(state.url_resolver.is_resolving() && state.url_resolver.is_private());
    assert_eq!(state.replay_cache.armed_url(), None);
    assert!(names_nothing(&state) && !state.opening_from_private);
}

#[test]
fn a_private_film_under_a_song_stays_unnamed_when_another_film_does_not_start() {
    let folder = Folder::new();
    let run = folder.start();
    run.private(true);
    assert!(play_list(&run.state, vec![folder.item(0)]));
    run.until_loaded();
    run.private(false);
    run.play_a_song(&folder);
    let gone = "okpjellyfin://later/film.mkv".to_owned();
    assert!(!crate::music_lane::start_lane(
        &run.state,
        MediaLane::Video,
        vec![PlaylistItem::Url(gone)],
        0,
        0.0
    ));
    let _ = crate::music_lane::swap_lanes(&run.state);
    assert_eq!(
        current_history_source(&run.state.borrow()),
        Some(folder.item(0))
    );
    run.is_told_to_nobody();
}

#[test]
fn a_private_row_that_takes_the_place_of_a_parked_title_that_is_gone_is_told_to_nobody() {
    // The queue is of a private session, or one has only passed while it was set aside.
    for (private, session) in [(true, false), (false, true), (false, false)] {
        let folder = Folder::new();
        let run = folder.start();
        assert!(play_list(&run.state, vec![folder.item(0)]));
        run.until_loaded();
        run.play_a_song(&folder);
        {
            // A title of the library, with a file behind it.
            let gone = PlaylistItem::Url("okpjellyfin://later/film.mkv".to_owned());
            let rows = vec![gone.clone(), folder.item(1)];
            let list = okp_core::playlist::Playlist::from_items(rows, Some(&gone), false);
            let mut state = run.state.borrow_mut();
            let mut queue = SessionPlaylist::from(list);
            if private {
                queue.keep_private();
            }
            state.lanes.parked_mut().unwrap().queue = queue;
        }
        run.session(session);
        run.session(false);
        crate::music_lane::retire_jellyfin(&run.state);
        let _ = crate::music_lane::swap_lanes(&run.state);
        run.until_loaded();
        assert_eq!(
            current_history_source(&run.state.borrow()),
            Some(folder.item(1))
        );
        if private {
            run.is_told_to_nobody();
            assert!(names_nothing(&run.state.borrow()));
        } else {
            run.is_public();
        }
    }
}

#[test]
fn a_late_private_request_for_the_video_that_is_put_away_leaves_its_queue_to_the_viewer() {
    for private in [true, false] {
        let folder = Folder::new();
        let run = folder.waiting();
        let public = run.items();
        run.answer_with(&folder, NEVER);
        run.private(true);
        assert!(play_list(&run.state, vec![folder.item(4)]));
        run.until_loaded();
        run.private(false);
        assert!(run.state.borrow().put_away.is_some());
        let request = LaunchRequest::Open(PlaylistItem::Url(PAGE.to_owned()));
        let request = if private {
            LaunchRequest::Private(Box::new(request))
        } else {
            request
        };
        deliver_launch_request(&run.delivery, &run.state, request);
        assert_eq!(run.state.borrow().current_url.as_deref(), Some(PAGE));
        assert_eq!(names_nothing(&run.state.borrow()), private);
        assert_eq!(run.state.borrow().put_away.is_some(), private);
        assert_eq!(run.items() == public, !private);
        run.poll();
        run.stop();
        folder.comes_back(&public);
    }
}

#[test]
fn the_performer_of_a_private_song_does_not_stand_beside_the_next_title() {
    type Next = fn(&Run, &Folder);
    let ways: [(&str, Next); 3] = [
        ("a page that is looked up", |run, _| {
            load_media_url(&run.state, PAGE.to_owned());
        }),
        ("a file that loads", |run, folder| {
            load_media_path(&run.state, folder.files[1].clone());
        }),
        ("the video that waited", |run, folder| {
            // The song has played to its end by itself.
            seek_absolute(&run.state, 119.8);
            run.until("it ends", |run| run.playback().time_pos.is_none());
            clear_loaded_media_state(&run.state);
            run.until_the_video_waits();
            assert!(folder.page_document().exists());
        }),
    ];
    for (how, next) in ways {
        let folder = Folder::new();
        tag(&folder.files[4]);
        let run = folder.waiting();
        run.answer_with(&folder, NEVER);
        run.private(true);
        assert!(play_list(&run.state, vec![folder.item(4)]));
        run.until_loaded();
        run.until("its tags are read", |run| {
            let state = run.state.borrow();
            let tags = state.mpv.as_ref().unwrap().observed_audio_metadata();
            tags.is_some_and(|tags| tags.artist.as_deref() == Some("Private Artist"))
        });
        run.private(false);
        next(&run, &folder);
        crate::now_playing::refresh(&run.state, true, None, None);
        let state = run.state.borrow();
        assert!(!names_nothing(&state), "{how}");
        let desktop = mpris_snapshot_from_state(&state, None);
        assert_ne!(desktop.title, "OK Player", "{how}");
        assert_eq!((desktop.artist, desktop.album), (None, None), "{how}");
    }
}

/// Give a file of [`tone`] a performer and an album.
fn tag(path: &Path) {
    let mut list = b"INFO".to_vec();
    for (id, text) in [(b"IART", "Private Artist"), (b"IPRD", "Private Album")] {
        let mut text = text.as_bytes().to_vec();
        text.resize((text.len() + 2) & !1, 0);
        list.extend_from_slice(id);
        list.extend_from_slice(&(text.len() as u32).to_le_bytes());
        list.extend_from_slice(&text);
    }
    let mut wav = fs::read(path).unwrap();
    let mut chunk = b"LIST".to_vec();
    chunk.extend_from_slice(&(list.len() as u32).to_le_bytes());
    chunk.extend_from_slice(&list);
    let size = (wav.len() - 8 + chunk.len()) as u32;
    wav.splice(36..36, chunk); // between the format and the sound
    wav[4..8].copy_from_slice(&size.to_le_bytes());
    fs::write(path, wav).unwrap();
}

#[test]
fn a_private_page_under_a_song_that_cannot_come_back_is_not_named() {
    let page = "https://x.com/someone/status/1234567890";
    for private in [true, false] {
        let folder = Folder::new();
        let run = folder.start();
        run.answer_with(&folder, NEVER);
        run.session(private);
        let rows = vec![PlaylistItem::Url(page.to_owned()), folder.item(1)];
        assert!(play_list(&run.state, rows));
        run.poll();
        run.session(false);
        run.play_a_song(&folder);
        assert!(!names_nothing(&run.state.borrow()));
        let missing = okp_core::url_resolver::UrlResolverMode::Missing;
        let configured = run
            .state
            .borrow_mut()
            .url_resolver
            .configure(missing, None, None);
        configured.unwrap();
        assert_eq!(
            crate::music_lane::swap_lanes(&run.state),
            crate::music_lane::LaneReturn::Nothing
        );
        let state = run.state.borrow();
        assert_eq!(state.current_url.as_deref(), Some(page));
        assert_eq!(state.remote.is_unnamed(state.source_generation), private);
        assert_eq!(names_nothing(&state), private);
    }
}

#[test]
fn only_a_public_queue_resumes_the_next_track_after_a_private_session() {
    for private in [true, false] {
        let folder = Folder::new();
        let run = folder.start();
        let next = folder.item(2);
        run.state.borrow_mut().history.record_source_with_title(
            &next,
            60.0,
            120.0,
            false,
            false,
            okp_core::nfo_metadata::HistoryTitleUpdate::Preserve,
        );
        run.session(true);
        if !private {
            run.session(false);
        }
        assert!(play_list(&run.state, vec![folder.item(1), next.clone()]));
        run.until_loaded();
        run.session(false);
        assert_eq!(run.state.borrow().playlist.is_private(), private);
        assert!(advance_playlist_on_eof(&run.state));
        let state = run.state.borrow();
        assert_eq!(current_history_source(&state), Some(next));
        assert_eq!(
            state.pending_resume.map(|p| p.target.seconds),
            (!private).then_some(60.0)
        );
    }
}

/// Track 2 has a place in History, and a private session that is over played it from another one.
fn track_two_seen_in_private(folder: &Folder) -> Run {
    let run = folder.start();
    run.state.borrow_mut().history.record_source_with_title(
        &folder.item(2),
        60.0,
        120.0,
        false,
        false,
        okp_core::nfo_metadata::HistoryTitleUpdate::Preserve,
    );
    run.session(true);
    assert!(play_list(&run.state, vec![folder.item(2)]));
    run.until_loaded();
    seek_absolute(&run.state, 90.0);
    run.until("it plays on", |run| run.position() > 90.0);
    run
}

fn marks(run: &Run, source: &PlaylistItem) -> (bool, bool) {
    let marks = run.state.borrow().history.marks(source);
    (marks.removed, marks.private)
}

#[test]
fn an_ordinary_queue_that_comes_to_a_track_seen_in_private_tells_of_it_again() {
    for repeats in [false, true] {
        let folder = Folder::new();
        let run = track_two_seen_in_private(&folder);
        run.session(false);
        if repeats {
            // Its folder, from the track behind it to the end and round to it.
            load_media_path(&run.state, folder.files[3].clone());
            settle_playlist(&run.state);
            let mut state = run.state.borrow_mut();
            state.playlist.set_repeat(RepeatMode::All);
            drop(state);
            for _ in 0..3 {
                run.until_loaded();
                assert!(advance_playlist_on_eof(&run.state));
            }
        } else {
            assert!(play_list(&run.state, vec![folder.item(1), folder.item(2)]));
            run.until_loaded();
        }
        assert_eq!(marks(&run, &folder.item(2)), (false, true));
        assert!(advance_playlist_on_eof(&run.state));
        let source = current_history_source(&run.state.borrow());
        assert_eq!(source, Some(folder.item(2)));
        assert_eq!(marks(&run, &folder.item(2)), (false, true), "it loads");
        until_file_loaded(&run);
        // The place before the session.
        let place = run.state.borrow().pending_resume;
        assert_eq!(place.map(|place| place.target.seconds), Some(60.0));
        let asked = Instant::now();
        try_pending_resume(&run.state, 120.0); // as the window does once it knows the length
        run.until("it goes on there", |run| run.position() >= 59.5);
        assert!(asked.elapsed().as_secs() < 45, "it played there by itself");
        run.is_public();
        assert_eq!(marks(&run, &folder.item(2)), (false, false));
    }
}

/// #1641: the song is chosen before the player has looked whether the track is there.
#[test]
fn a_track_that_a_queue_came_to_is_told_of_when_a_song_plays_over_it_first() {
    for removed in [false, true] {
        let folder = Folder::new();
        let run = track_two_seen_in_private(&folder);
        run.session(false);
        let two = folder.item(2);
        assert!(play_list(&run.state, vec![folder.item(1), two.clone()]));
        run.until_loaded();
        if removed {
            let mut state = run.state.borrow_mut();
            assert!(state.history.remove_source_persisted(&two, true).unwrap());
        }
        assert!(advance_playlist_on_eof(&run.state));
        assert_eq!(marks(&run, &two), (removed, true), "it loads");
        // Twice: it has not loaded when it comes back either.
        for _ in 0..2 {
            run.play_a_song(&folder);
            assert_eq!(
                crate::music_lane::swap_lanes(&run.state),
                crate::music_lane::LaneReturn::Swapped
            );
            assert_eq!(
                current_history_source(&run.state.borrow()),
                Some(two.clone())
            );
            assert_eq!(marks(&run, &two), (removed, true), "it loads");
        }
        until_file_loaded(&run);
        run.until("the history knows it", |run| {
            run.poll();
            marks(run, &two) == (removed, false)
        });
        run.until("it plays", |run| run.position() > 0.2);
        if removed {
            save_current_progress(&run.state);
            assert!(!run.lists(&run.state.borrow(), &two));
        } else {
            run.is_public();
        }
    }
}

#[test]
fn a_track_removed_from_history_stays_out_whatever_queue_comes_to_it() {
    let folder = Folder::new();
    let run = track_two_seen_in_private(&folder);
    let two = folder.item(2);
    let removed = run
        .state
        .borrow_mut()
        .history
        .remove_source_persisted(&two, true);
    assert!(removed.unwrap());
    // Chosen in the queue of a private session, during it and after it.
    assert!(play_list(&run.state, vec![folder.item(1), two.clone()]));
    assert!(jump_playlist_index(&run.state, 1));
    run.until_loaded();
    run.session(false);
    assert!(jump_playlist_index(&run.state, 0));
    run.until_loaded();
    assert!(jump_playlist_index(&run.state, 1));
    run.until_loaded();
    assert_eq!(marks(&run, &two), (true, true));

    assert!(play_list(&run.state, vec![folder.item(1), two.clone()]));
    run.until_loaded();
    assert!(advance_playlist_on_eof(&run.state));
    run.until_loaded();
    run.until("it plays", |run| run.position() > 0.2);
    save_current_progress(&run.state);
    assert_eq!(marks(&run, &two), (true, false));
    assert!(!run.lists(&run.state.borrow(), &two));

    // Its return from under a song is no open of the viewer's, and no turn of its own.
    run.play_a_song(&folder);
    assert_eq!(
        crate::music_lane::swap_lanes(&run.state),
        crate::music_lane::LaneReturn::Swapped
    );
    run.until_loaded();
    assert_eq!(marks(&run, &two), (true, false));

    assert!(jump_playlist_index(&run.state, 0));
    run.until_loaded();
    assert!(navigate_playlist(&run.state, 1));
    run.until_loaded();
    run.is_public();
}

#[test]
fn pictures_stay_on_the_disk_only_for_a_file_that_history_may_name() {
    let folder = Folder::new();
    let run = folder.start();
    let kept = || {
        run.poll();
        thumbnails::keeps_pictures(&folder.files[0])
    };
    assert!(!kept());
    run.session(true);
    assert!(play_list(&run.state, vec![folder.item(0)]));
    assert!(!kept());
    run.until_loaded();
    run.session(false);
    assert!(!kept(), "it was chosen in the session");

    assert!(play_list(&run.state, vec![folder.item(0)]));
    assert!(kept());
    // At once, and not at the next look: a picture may be under way.
    run.session(true);
    assert!(!thumbnails::keeps_pictures(&folder.files[0]));
    run.session(false);
    assert!(play_list(&run.state, vec![folder.item(0)]));
    run.until_loaded();
    save_current_progress(&run.state);
    assert!(kept());
    clear_history_state(&mut run.state.borrow_mut()).unwrap();
    assert!(!thumbnails::keeps_pictures(&folder.files[0]));

    assert!(play_list(&run.state, vec![folder.item(0)]));
    assert!(kept());
    assert!(play_list(&run.state, vec![folder.item(1)]));
    assert!(!kept(), "it has closed");
}

/// #1641
#[test]
fn a_file_removed_from_history_under_a_song_stays_out_when_it_comes_back() {
    type Forget = fn(&mut PlayerState, &PlaylistItem);
    let ways: [Option<Forget>; 3] = [
        Some(|state, film| {
            assert!(state.history.remove_source_persisted(film, false).unwrap());
            forget_source(state, film);
        }),
        Some(|state, _| {
            clear_history_state(state).unwrap();
        }),
        None,
    ];
    for forget in ways {
        let folder = Folder::new();
        let run = folder.start();
        let film = folder.item(0);
        assert!(play_list(&run.state, vec![film.clone()]));
        run.until_loaded();
        seek_absolute(&run.state, 60.0);
        run.until("it plays on", |run| run.position() > 60.0);
        run.play_a_song(&folder);
        assert!(run.lists(&run.state.borrow(), &film));
        if let Some(forget) = forget {
            forget(&mut run.state.borrow_mut(), &film);
        }
        assert_eq!(
            crate::music_lane::swap_lanes(&run.state),
            crate::music_lane::LaneReturn::Swapped
        );
        run.until_loaded();
        run.until("it goes on where it was", |run| run.position() > 60.0);
        save_current_progress(&run.state);
        assert_eq!(run.lists(&run.state.borrow(), &film), forget.is_none());

        assert!(play_list(&run.state, vec![film]));
        run.until_loaded();
        run.is_public();
    }
}

/// #1650: the disk of the last film took its time, and the viewer has not waited.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_queue_that_comes_late_leaves_the_viewer_on_the_page_they_went_to() {
    on_gtk_thread(|| {
        type Goes = fn(&EmptySurface, &gtk::ApplicationWindow, &Run, &Rc<StatusToast>);
        let ways: [(Goes, bool); 3] = [
            (|_, _, _, _| {}, false),
            (
                |surface, window, run, toast| {
                    surface.show_history(window, Rc::clone(&run.state), Rc::clone(toast));
                },
                true,
            ),
            (|surface, _, _, _| surface.top_bar.command.focus(), true),
        ];
        for (goes, stays) in ways {
            let folder = Folder::new();
            folder.playing().stop();
            let run = folder.start();
            let toast = Rc::new(StatusToast::new());
            let window = gtk::ApplicationWindow::builder().build();
            let surface = build_empty_surface(&window, Rc::clone(&run.state), Rc::clone(&toast));
            window.set_child(Some(surface.widget()));
            window.present();
            settle_main_loop(20);
            goes(&surface, &window, &run, &toast);
            settle_main_loop(5);
            let deadline = Instant::now() + LIMIT;
            while !has_loaded_media(&run.state) {
                assert!(Instant::now() < deadline, "the queue never came");
                crate::queue_resume::poll_queue_resume_beside(&run.state, &surface);
                thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(surface.is_browsing_overlay(), stays, "already in this poll");
            surface.set_has_media(true);
            assert_eq!(surface.is_browsing_overlay(), stays);
            assert_eq!(surface.widget().reveals_child(), stays);
            window.destroy();
            run.stop();
        }
    });
}

/// The same for an album. Its own page comes when the viewer chooses it.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn an_album_that_comes_late_leaves_the_viewer_on_the_page_they_went_to() {
    on_gtk_thread(|| {
        for stays in [false, true] {
            let folder = Folder::new();
            let run = folder.start();
            let songs = vec![folder.item(0), folder.item(1)];
            let music = MediaLane::Music;
            assert!(crate::music_lane::start_lane(
                &run.state, music, songs, 1, 0.0
            ));
            run.until_loaded();
            run.stop();

            let run = folder.start();
            let toast = Rc::new(StatusToast::new());
            let window = gtk::ApplicationWindow::builder().build();
            let surface = build_empty_surface(&window, Rc::clone(&run.state), Rc::clone(&toast));
            window.set_child(Some(surface.widget()));
            window.present();
            settle_main_loop(20);
            if stays {
                surface.show_history(&window, Rc::clone(&run.state), toast);
            }
            let deadline = Instant::now() + LIMIT;
            while !has_loaded_media(&run.state) {
                assert!(Instant::now() < deadline, "the queue never came");
                crate::queue_resume::poll_queue_resume_beside(&run.state, &surface);
                thread::sleep(Duration::from_millis(5));
            }
            // The rest of the poll.
            surface.sync_music_lanes(true, false, None);
            let page = if stays {
                IdlePage::History
            } else {
                IdlePage::Music
            };
            assert!(surface.page.get() == page, "{stays}");
            assert!(surface.music_owns.get());
            window.destroy();
            run.stop();
        }
    });
}

/// #1663: the click came before the queue of the last start, and the film may be gone.
#[test]
fn a_film_that_is_looked_for_does_not_cost_the_saved_queue() {
    use crate::history_actions::tests::SilentDisk;
    use crate::history_view::open_history_source;

    for there in [false, true] {
        let folder = Folder::new();
        folder.playing().stop();
        let run = folder.start();
        let (disk, answers) = std::sync::mpsc::channel();
        let reader = SilentDisk(std::sync::Mutex::new(answers));
        let reader = std::sync::Arc::new(reader);
        run.state.borrow_mut().playlist =
            SessionPlaylist::with_reader(std::sync::Arc::new(|| {}), reader);
        open_history_source(&run.state, folder.item(4));
        let deadline = Instant::now() + Duration::from_millis(700);
        while Instant::now() < deadline {
            run.poll();
            assert!(!has_loaded_media(&run.state));
            thread::sleep(Duration::from_millis(5));
        }
        assert!(folder.document().exists(), "a crash now");
        disk.send(Some(there)).unwrap();
        run.until("something loads", |run| {
            crate::playlist_ops::poll_playlist(&run.state);
            has_loaded_media(&run.state)
        });
        let plays = folder.item(if there { 4 } else { 1 });
        assert_eq!(current_history_source(&run.state.borrow()), Some(plays));
        assert_eq!(run.items().len(), if there { 1 } else { 3 });
        assert!(!folder.document().exists());
        run.stop();
    }
}

/// #1663: the viewer plays the page that waits while the film they chose before is looked for.
#[test]
fn play_of_the_page_that_waits_wins_over_a_film_chosen_before_it() {
    use crate::history_actions::tests::SilentDisk;

    let folder = Folder::new();
    folder.closed_in_a_video(77.0);
    let run = folder.start();
    run.until_the_video_waits();
    let (_disk, answers) = std::sync::mpsc::channel();
    let reader = std::sync::Arc::new(SilentDisk(std::sync::Mutex::new(answers)));
    {
        let mut state = run.state.borrow_mut();
        let list = state.playlist.list().clone();
        state.playlist = SessionPlaylist::with_reader(std::sync::Arc::new(|| {}), reader);
        state.playlist.followed_open(
            list.current().unwrap().clone(),
            okp_session::playlist::OpenOutcome::Opened,
        );
    }
    crate::history_view::open_history_source(&run.state, folder.item(4));
    assert!(run.state.borrow().playlist.looks_for().is_some());
    crate::queue_resume::play_page(&run.state, None);
    assert!(run.state.borrow().playlist.looks_for().is_none());
}

impl Run {
    /// The viewer clicks `film` in History, and its disk does not answer while the result lives.
    fn looks_for(&self, film: PlaylistItem) -> std::sync::mpsc::Sender<Option<bool>> {
        use crate::history_actions::tests::SilentDisk;

        let (disk, answers) = std::sync::mpsc::channel();
        let reader = std::sync::Arc::new(SilentDisk(std::sync::Mutex::new(answers)));
        {
            let mut state = self.state.borrow_mut();
            let row = state.playlist.list().current().cloned().unwrap();
            state.playlist = SessionPlaylist::with_reader(std::sync::Arc::new(|| {}), reader);
            let opened = okp_session::playlist::OpenOutcome::Opened;
            state.playlist.followed_open(row, opened);
        }
        crate::history_view::open_history_source(&self.state, film);
        assert!(self.state.borrow().playlist.looks_for().is_some());
        disk
    }
}

/// #1663: what waits for Play and the film that was chosen after it, whose disk is silent. Play
/// that starts something is the last choice. A pause is not, and neither is a press over a failure.
#[test]
fn only_play_that_starts_something_gives_up_a_film_whose_disk_is_silent() {
    type Press = fn(&Rc<RefCell<PlayerState>>);
    let key: Press = crate::playback::toggle_play_pause;
    let play: Press = |state| set_playback_paused(state, false);
    let pause: Press = |state| set_playback_paused(state, true);
    for (what, press, plays_already, failed, given_up) in [
        ("Play", key, false, false, true),
        ("Play of the phone", play, false, false, true),
        ("a pause while it loads", key, true, false, false),
        ("a pause of the phone", pause, true, false, false),
        ("Play over a failure", key, false, true, false),
    ] {
        let folder = Folder::new();
        folder.playing().stop();
        let run = folder.start();
        run.until("the row is back", |run| has_loaded_media(&run.state));
        // From here on nobody polls: History has not heard that it is loaded.
        let paused_is = |paused: bool| {
            let deadline = Instant::now() + LIMIT;
            while run.playback().paused != paused {
                assert!(Instant::now() < deadline, "{what}: paused is not {paused}");
                thread::sleep(Duration::from_millis(5));
            }
        };
        paused_is(true);
        if plays_already {
            crate::playback::toggle_play_pause(&run.state);
            paused_is(false);
        }
        if failed {
            run.state.borrow_mut().media_load_state = network_media::MediaLoadState::Failed;
        }
        let _disk = run.looks_for(folder.item(4));
        assert!(run.state.borrow().history.awaiting_play(), "{what}");
        press(&run.state);
        let looks = run.state.borrow().playlist.looks_for().is_some();
        assert_eq!(looks, !given_up, "{what}");
    }
}

impl Run {
    /// The engine plays on, or is paused where it is.
    fn plays_on(&self, plays: bool) {
        self.until("the engine says so", |run| run.playback().paused != plays);
        let from = self.position();
        if plays {
            self.until("it moves", |run| run.position() > from + 0.1);
        }
    }
}

/// #1660: the queue of the last start comes back paused, and the viewer has paused nothing.
#[test]
fn next_from_a_restored_queue_plays_unless_the_viewer_has_paused() {
    for viewer_pauses in [false, true] {
        let folder = Folder::new();
        folder.playing().stop();
        let run = folder.start();
        run.until_loaded();
        run.plays_on(false);
        if viewer_pauses {
            for plays in [true, false] {
                toggle_play_pause(&run.state);
                run.plays_on(plays);
            }
        }
        assert!(navigate_playlist(&run.state, 1));
        run.until_loaded();
        assert_eq!(run.index(), Some(2));
        run.plays_on(!viewer_pauses);
        run.stop();
    }
}

/// #1660: the song that waited in the player's own pause goes with the account.
#[test]
fn a_sign_out_ends_the_pause_of_the_player_and_not_that_of_the_viewer() {
    for of_the_viewer in [false, true] {
        let folder = Folder::new();
        let run = folder.playing();
        toggle_play_pause(&run.state);
        run.plays_on(false);
        {
            let mut state = run.state.borrow_mut();
            if of_the_viewer {
                state.history.restored_item_loads();
            } else {
                state.history.holds_for_play();
            }
            // As far as the player knows, it is of the library.
            state.current_file = None;
            state.current_url = Some("okpjellyfin://fixture/Song.audio".to_owned());
        }
        crate::music_lane::retire_jellyfin(&run.state);
        assert!(!has_loaded_media(&run.state));
        assert!(navigate_playlist(&run.state, 1)); // the key asks for nothing but a queue
        run.until_loaded();
        run.plays_on(!of_the_viewer);
        run.stop();
    }
}

/// #1655: the song that took the place of a removed one has never played when History is cleared.
#[test]
fn a_song_that_moved_up_under_a_film_is_in_history_once_it_plays() {
    use crate::music_lane::{LaneReturn, drop_parked_file, start_lane, swap_lanes};

    // Taken out of History by the viewer before that, it stays out, as ever.
    for (removed_before, paused) in [(false, true), (true, true), (false, false), (true, false)] {
        let folder = Folder::new();
        let run = folder.start();
        let songs = vec![folder.item(0), folder.item(1)];
        let next = folder.item(1);
        if removed_before {
            run.state.borrow_mut().history.suppress_source(&next);
        }
        assert!(start_lane(&run.state, MediaLane::Music, songs, 0, 0.0));
        run.until_loaded();
        if paused {
            toggle_play_pause(&run.state);
            run.plays_on(false);
        }
        let film = vec![folder.item(3)];
        assert!(start_lane(&run.state, MediaLane::Video, film, 0, 0.0));
        run.until_loaded();
        drop_parked_file(&mut run.state.borrow_mut(), &folder.item(0));
        clear_history_state(&mut run.state.borrow_mut()).unwrap();
        assert_eq!(swap_lanes(&run.state), LaneReturn::Swapped);
        // Until the engine has the pause, it still tells of the film, which plays.
        let deadline = Instant::now() + LIMIT;
        while paused && !run.playback().paused {
            assert!(
                Instant::now() < deadline,
                "the pause never reached the engine"
            );
            thread::sleep(Duration::from_millis(2));
        }
        run.until_loaded();
        assert_eq!(
            run.state.borrow().current_file,
            Some(folder.files[1].clone())
        );
        if paused {
            run.plays_on(false);
            assert!(run.state.borrow().history.is_source_suppressed(&next));
            toggle_play_pause(&run.state);
        }
        run.plays_on(true);
        run.poll();
        let out = run.state.borrow().history.is_source_suppressed(&next);
        assert_eq!(out, removed_before, "{paused}");
        run.stop();
    }
}

/// #1685: the window closes while a service works on a song and says nothing about the cancel.
#[test]
fn a_silent_karaoke_service_takes_nothing_from_what_a_close_saves() {
    use okp_session::karaoke::{KaraokeAction, KaraokeState};
    const GRACE: Duration = crate::save_video::SHUTDOWN_GRACE;
    let folder = Folder::new();
    let service = LocalKaraokeServer::start(ServerBehavior::HoldAndTakeCancelsSilently(
        Duration::from_secs(12),
    ));
    let run = folder.playing();
    seek_absolute(&run.state, 60.0);
    run.until("the track plays past 60 s", |run| run.position() > 60.0);
    let song = MediaSource::local(&folder.files[4]);
    {
        let mut state = run.state.borrow_mut();
        let cache = folder.root.path().join("cache");
        state.karaoke = ShellKaraoke::new(Some(cache), Some(service.base_url.clone()), None, 0);
        state.karaoke.observe(Some(&song), true, None, false);
        let _ = state.karaoke.dispatch(&KaraokeAction::Start {});
    }
    run.until("the service has the song", |run| {
        let mut state = run.state.borrow_mut();
        state.karaoke.poll();
        state.karaoke.view().state == KaraokeState::Processing
    });
    let items = run.items();

    // In the order of the window.
    // Only the farewell has the time that a close has: a busy disk may need longer for the rest.
    save_current_progress(&run.state);
    let queue = save_queue_for_next_start(&run.state, LIMIT).expect("a queue to write");
    let _ = run.state.borrow_mut().history.finish();
    let start = Instant::now();
    let farewell = run.state.borrow_mut().karaoke.shutdown_detached(GRACE);
    farewell.expect("a service to tell").join().unwrap();
    let took = start.elapsed();
    queue.join().unwrap();

    assert!(took >= GRACE && took < Duration::from_secs(10), "{took:?}");
    run.until("the service has heard of it", |_| {
        service.cancel_count() == 1
    });
    assert!(folder.document().exists());
    run.state.borrow_mut().mpv.take();
    let run = folder.start();
    run.until_loaded();
    assert_eq!(run.items(), items);
    run.until("the place is back", |run| {
        (59.0..70.0).contains(&run.position())
    });
    // Nobody works on a song now.
    let nobody = run.state.borrow_mut().karaoke.shutdown_detached(GRACE);
    assert!(nobody.is_none());
    run.stop();
}

/// #1663: a double click for the full screen on the queue of the last start. The window tells History
/// that it plays between the two clicks, and what is paused again still waits for Play, also when the
/// window looks before the engine has told of that pause. A pause of the player stays its own.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_restored_row_waits_for_play_again_after_a_double_click() {
    on_gtk_thread(|| {
        for held in [false, true] {
            let folder = Folder::new();
            folder.playing().stop();
            let run = folder.start();
            run.until_loaded();
            run.plays_on(false);
            let waits = || run.state.borrow().history.awaiting_play();
            assert!(waits());
            // The queue of the last start waits in a pause of the player. Other rows wait in one that
            // is not.
            assert!(run.state.borrow().history.is_held());
            if !held {
                run.state.borrow_mut().history.release_hold();
            }
            assert!(waits());

            let window = gtk::ApplicationWindow::builder().build();
            let picture = gtk::DrawingArea::new();
            window.set_child(Some(&picture));
            crate::mpv_bridge::connect_video_clicks(
                picture.upcast_ref(),
                &window,
                Rc::clone(&run.state),
                Rc::new(Cell::new(false)),
            );
            let click = picture
                .observe_controllers()
                .iter::<glib::Object>()
                .filter_map(Result::ok)
                .find_map(|controller| controller.downcast::<gtk::GestureClick>().ok())
                .expect("the picture takes clicks");
            for count in [1, 2] {
                click.emit_by_name::<()>("pressed", &[&count, &0.0, &0.0]);
                click.emit_by_name::<()>("released", &[&count, &0.0, &0.0]);
                run.plays_on(count == 1);
                if count == 1 {
                    run.until("History hears that it plays", |_| !waits());
                }
            }
            for _ in 0..5 {
                run.poll();
            }
            click.emit_by_name::<()>("stopped", &[]);
            assert!(waits(), "the viewer has only asked for the full screen");
            assert_eq!(run.state.borrow().history.is_held(), held);
            window.destroy();

            let _disk = run.looks_for(folder.item(4));
            crate::playback::toggle_play_pause(&run.state);
            assert!(
                run.state.borrow().playlist.looks_for().is_none(),
                "Play is the last choice"
            );
        }
    });
}

/// The rule of `okp_core::queue_resume::Unshown`: the queue of the last start was never on screen, and
/// what a private session opens does not cost it, whatever becomes of that after the session.
#[test]
fn a_film_of_a_private_session_leaves_the_queue_that_nobody_has_seen() {
    type Then = fn(&Run, &Folder);
    let ways: [(&str, Then, bool); 5] = [
        (
            "closed",
            |run, _| clear_loaded_media_state(&run.state),
            true,
        ),
        (
            "ended",
            |run, _| {
                assert!(!advance_playlist_on_eof(&run.state));
                assert!(!has_loaded_media(&run.state));
            },
            true,
        ),
        (
            "the next one follows",
            |run, _| {
                assert!(navigate_playlist(&run.state, 1));
                run.until_loaded();
            },
            true,
        ),
        ("it plays on", |_, _| {}, true),
        (
            "a film is opened in public",
            |run, folder| {
                load_media_path(&run.state, folder.files[4].clone());
                run.until_loaded();
            },
            false,
        ),
    ];
    for (way, then, stays) in ways {
        let folder = Folder::new();
        folder.playing().stop();
        let run = folder.start();
        run.private(true); // before the queue could be shown
        let mut films = vec![folder.item(3)];
        if way == "the next one follows" {
            films.push(folder.item(0));
        }
        assert!(play_list(&run.state, films));
        run.until_loaded();
        assert!(folder.document().exists(), "{way}");
        run.private(false);
        run.poll();
        then(&run, &folder);
        run.poll();
        assert_eq!(folder.document().exists(), stays, "{way}: a crash now");
    }
}

/// Answers for a folder when the test says so, with the files that it holds.
struct SlowFolder {
    answers: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    holds: Vec<PathBuf>,
}

impl okp_session::playlist::FolderReader for SlowFolder {
    fn read_dir(&self, _: &Path) -> std::io::Result<Box<dyn Iterator<Item = PathBuf> + '_>> {
        let answers = self.answers.lock().unwrap();
        let _ = answers.recv_timeout(LIMIT);
        Ok(Box::new(self.holds.iter().cloned()))
    }

    fn is_dir(&self, _: &Path) -> bool {
        true
    }

    fn read_to_string(&self, _: &Path) -> std::io::Result<String> {
        Err(std::io::ErrorKind::NotFound.into())
    }
}

/// The folder was chosen while the window was still empty, and takes longer than the saved queue.
#[test]
fn a_folder_that_holds_nothing_to_play_does_not_cost_the_saved_queue() {
    for plays in [false, true] {
        let folder = Folder::new();
        folder.playing().stop();
        let run = folder.start();
        let (disk, answers) = std::sync::mpsc::channel();
        let holds = if plays {
            vec![folder.files[4].clone()]
        } else {
            vec![folder.root.path().join("notes.txt")]
        };
        let reader = SlowFolder {
            answers: std::sync::Mutex::new(answers),
            holds,
        };
        run.state.borrow_mut().playlist =
            SessionPlaylist::with_reader(std::sync::Arc::new(|| {}), std::sync::Arc::new(reader));
        let chosen = folder.root.path().join("pictures");
        assert!(open_selected_local_paths(&run.state, vec![chosen], ""));
        let deadline = Instant::now() + Duration::from_millis(700);
        while Instant::now() < deadline {
            run.poll();
            assert!(!has_loaded_media(&run.state));
            thread::sleep(Duration::from_millis(5));
        }
        assert!(folder.document().exists(), "a crash now");
        disk.send(()).unwrap();
        run.until("something loads", |run| has_loaded_media(&run.state));
        let current = folder.item(if plays { 4 } else { 1 });
        assert_eq!(current_history_source(&run.state.borrow()), Some(current));
        assert_eq!(run.items().len(), if plays { 1 } else { 3 });
        assert!(!folder.document().exists());
        drop(disk);
    }
}

/// #1660: a song plays over the card of the video that waits, and the viewer goes back to it.
#[test]
fn next_from_a_card_that_was_under_a_song_plays() {
    use crate::music_lane::{LaneReturn, swap_lanes};

    let folder = Folder::new();
    folder.closed_in_a_video(77.0);
    let run = folder.start();
    run.until_the_video_waits();
    run.play_a_song(&folder);
    run.until_loaded();
    assert_eq!(swap_lanes(&run.state), LaneReturn::Swapped);
    run.until_the_video_waits();
    assert!(navigate_playlist(&run.state, 1));
    run.until_loaded();
    run.plays_on(true);
    run.stop();
}

/// History knows the link without its start time, and so does what the viewer has removed there.
#[test]
fn a_removed_link_with_a_start_time_stays_out_when_it_moves_up_under_a_song() {
    use crate::music_lane::{LaneReturn, drop_parked_file, start_lane, swap_lanes};

    // A closed port on the loopback address: nothing is fetched.
    let known = PlaylistItem::Url("http://127.0.0.1:9/clips/A001.MP4".to_owned());
    for removed in [true, false] {
        let folder = Folder::new();
        let run = folder.start();
        if removed {
            run.state.borrow_mut().history.suppress_source(&known);
        }
        let link = PlaylistItem::Url("http://127.0.0.1:9/clips/A001.MP4#t=60".to_owned());
        let rows = vec![folder.item(0), link];
        assert!(start_lane(&run.state, MediaLane::Video, rows, 0, 0.0));
        run.until_loaded();
        run.plays_on(true);
        run.play_a_song(&folder);
        drop_parked_file(&mut run.state.borrow_mut(), &folder.item(0));
        assert_eq!(swap_lanes(&run.state), LaneReturn::Swapped);
        let state = run.state.borrow();
        assert_eq!(current_history_source(&state), Some(known.clone()));
        assert_eq!(state.history.is_source_suppressed(&known), removed);
        drop(state);
        run.stop();
    }
}

/// #1660: nothing on the screen would tell of a pause behind a failure card, and the next film would
/// open in it.
#[test]
fn a_press_over_a_failure_pauses_nothing_that_follows() {
    type Press = fn(&Rc<RefCell<PlayerState>>);
    let ways: [(&str, Press); 4] = [
        ("Space", crate::playback::toggle_play_pause),
        ("the pause of the phone", |state| {
            set_playback_paused(state, true);
        }),
        ("Play of the phone", |state| {
            set_playback_paused(state, false);
        }),
        ("a click on the picture", |state| {
            crate::playback::click_on_the_picture(state);
        }),
    ];
    for (way, press) in ways {
        for viewer_paused in [false, true] {
            let folder = Folder::new();
            fs::write(&folder.files[1], b"no sound at all").unwrap();
            let run = folder.start();
            let rows = [0, 1, 2].map(|index| folder.item(index)).to_vec();
            run.state.borrow_mut().playlist.set_auto_advance(false);
            assert!(play_list(&run.state, rows));
            run.until_loaded();
            run.plays_on(true);
            if viewer_paused {
                toggle_play_pause(&run.state);
                run.plays_on(false);
            }
            assert!(navigate_playlist(&run.state, 1));
            // The window hears of it from the engine.
            apply_endfile_error(&run.state, 13, None, folder.files[1].to_str(), &[]);
            assert_eq!(run.load_state(), network_media::MediaLoadState::Failed);
            assert_eq!(run.playback().paused, viewer_paused, "{way}");

            press(&run.state);
            assert_eq!(run.load_state(), network_media::MediaLoadState::Failed);
            assert!(navigate_playlist(&run.state, 1), "{way}");
            run.until_loaded();
            assert_eq!(run.index(), Some(2), "{way}");
            run.plays_on(!viewer_paused);
            run.stop();
        }
    }
}

/// An address of the library that no client knows any more.
const OLD_LINK: &str = "okpjellyfin://old/Film.mkv";

/// Plays the row `at` of `rows`, as they stand. A list from outside would lose the old link.
fn play_as_they_stand(run: &Run, rows: Vec<PlaylistItem>, at: usize) {
    let list = okp_core::playlist::Playlist::from_items(rows.clone(), Some(&rows[at]), false);
    let mut playlist = SessionPlaylist::from(list);
    playlist.set_auto_advance(false);
    run.state.borrow_mut().playlist = playlist;
    assert!(jump_playlist_index(&run.state, at));
    run.until_loaded();
    assert_eq!(run.items(), rows);
}

/// The film before it is still open, and plays on behind the card.
#[test]
fn what_plays_on_behind_a_refused_link_can_be_paused() {
    let folder = Folder::new();
    let run = folder.start();
    let link = PlaylistItem::Url(OLD_LINK.to_owned());
    play_as_they_stand(&run, vec![folder.item(0), link], 0);
    run.plays_on(true);
    assert!(!navigate_playlist(&run.state, 1));
    assert_eq!(run.load_state(), network_media::MediaLoadState::Failed);
    run.plays_on(true);
    toggle_play_pause(&run.state);
    run.plays_on(false);
    toggle_play_pause(&run.state);
    run.plays_on(true);
    set_playback_paused(&run.state, true);
    run.plays_on(false);
    assert!(crate::playback::click_on_the_picture(&run.state));
    run.plays_on(true);
    run.stop();
}

/// The film before it has ended, so there is nothing to pause.
#[test]
fn a_press_over_a_refused_link_after_the_end_pauses_nothing_that_follows() {
    let folder = Folder::new();
    tone(&folder.files[0], 1);
    let run = folder.start();
    let link = PlaylistItem::Url(OLD_LINK.to_owned());
    play_as_they_stand(&run, vec![folder.item(2), folder.item(0), link], 1);
    run.until("it has ended", |run| run.playback().time_pos.is_none());
    assert!(!navigate_playlist(&run.state, 1));
    assert_eq!(run.load_state(), network_media::MediaLoadState::Failed);
    toggle_play_pause(&run.state);
    assert!(navigate_playlist(&run.state, -1));
    run.until_loaded();
    run.plays_on(true);
    run.stop();
}

#[test]
fn a_forgotten_video_in_an_unseen_queue_does_not_come_back_after_an_empty_launch() {
    let folder = Folder::new();
    folder.closed_in_a_video(77.0);
    let run = folder.start();
    deliver_launch_request(
        &run.delivery,
        &run.state,
        LaunchRequest::Open(PlaylistItem::Local(folder.root.path().join("notes.txt"))),
    );
    assert!(folder.page_document().exists());
    forget_source(
        &mut run.state.borrow_mut(),
        &PlaylistItem::Url(PAGE.to_owned()),
    );
    run.stop();
    assert!(!folder.page_document().exists());
    folder.start().stays_empty();
}

#[test]
fn an_unseen_queue_outlives_two_immediate_refusals_in_private() {
    let folder = Folder::new();
    folder.playing().stop();
    let run = folder.start();
    run.state
        .borrow_mut()
        .url_resolver
        .configure(okp_core::url_resolver::UrlResolverMode::Missing, None, None)
        .unwrap();
    run.private(true);
    load_media_url(&run.state, PAGE.to_owned());
    assert_eq!(run.load_state(), network_media::MediaLoadState::Failed);
    clear_loaded_media_state(&run.state); // dismiss the first failure card
    load_media_url(&run.state, PAGE.to_owned());
    assert_eq!(run.load_state(), network_media::MediaLoadState::Failed);
    run.private(false);
    assert_eq!(run.load_state(), network_media::MediaLoadState::Failed);
    run.stop();
    assert!(folder.document().exists());
    let next = folder.start();
    next.until_loaded();
    assert_eq!(
        next.items(),
        [folder.item(0), folder.item(1), folder.item(2)]
    );
}
