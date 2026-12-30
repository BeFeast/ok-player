use super::*;
use crate::protocol::UrlResolverMode;
use crate::seek_details::PREVIEW_FRAME_BYTES;
use okp_core::queue_resume::{self, ResumeQueue};
use okp_core::seek_preview::{PreviewCapability, PreviewSource};
use okp_core::url_resolver::parse_yt_dlp_json;

const PAGE: &str = "https://www.youtube.com/watch?v=fixture0001";
/// The same video as [`PAGE`].
const PAGE_SHORT: &str = "https://youtu.be/fixture0001";
const DIRECT: &str = "http://127.0.0.1:9/long.mp4";
const OTHER: &str = "http://127.0.0.1:9/other.mp4";

/// Twenty seconds, two chapters, and a storyboard with a cell for every two seconds.
const PAGE_REPLY: &str = r#"{"title":"Fixture YouTube","duration":20,"is_live":false,"chapters":[{"start_time":0,"title":"Intro"},{"start_time":12,"title":"Main"}],"requested_formats":[{"url":"http://127.0.0.1:9001/video.mp4","vcodec":"avc1","acodec":"none"},{"url":"http://127.0.0.1:9001/audio.m4a","vcodec":"none","acodec":"mp4a"}],"formats":[{"format_id":"sb0","protocol":"mhtml","width":160,"height":90,"columns":5,"rows":5,"fps":0.5,"fragments":[{"url":"https://i.ytimg.com/sb/fixture0001/storyboard3_L2/M0.jpg?sigh=x"}]}]}"#;

/// The same video from a page that names no chapters and no storyboard, as a direct
/// stream does at its start.
const BARE_REPLY: &str = r#"{"title":"Fixture YouTube","duration":20,"is_live":false,"requested_formats":[{"url":"http://127.0.0.1:9001/video.mp4","vcodec":"avc1","acodec":"none"},{"url":"http://127.0.0.1:9001/audio.m4a","vcodec":"none","acodec":"mp4a"}]}"#;

type Decoded = Arc<Mutex<Vec<f64>>>;

fn session_in(root: &TestDir) -> (Session, Arc<FakeState>, Decoded) {
    let (engine, handle) = make_fake_engine();
    handle.supports_partial_replay.store(true, Ordering::SeqCst);
    let session = Session::start_with_cache(
        engine,
        SessionHistory::open(&root.path().join("data")),
        Some(SettingsStore::open_at(root.path().join("settings.json"))),
        Some(root.path().join("cache")),
    );
    session.set_quit_save_timeout(WAIT_LIMIT);
    let decoded = Decoded::default();
    let log = Arc::clone(&decoded);
    session.set_preview_source_decoder(move |source, time| {
        let PreviewSource::Storyboard { .. } = source else {
            return None;
        };
        lock(&log).push(time);
        Some(vec![9; PREVIEW_FRAME_BYTES])
    });
    (session, handle, decoded)
}

fn use_fake_extractor(session: &Session, root: &TestDir, reply: &str) {
    let path = root.path().join("fake-yt-dlp");
    okp_test_fixtures::write_executable(&path, format!("#!/bin/sh\nprintf '%s' '{reply}'\n"));
    assert_eq!(
        session.dispatch(&Command::ConfigureUrlResolver {
            mode: UrlResolverMode::Executable,
            executable: Some(path.to_string_lossy().into_owned()),
            timeout_ms: Some(UNHURRIED_RESOLVE_MS),
        }),
        DispatchResult::Applied {}
    );
}

/// A copy of `url` in the middle of its download: ten of its twenty seconds are on disk.
struct HalfCopy {
    growing: PathBuf,
    video: Vec<u8>,
}

fn half_a_copy(session: &Session, url: &str) -> HalfCopy {
    let (video, first_fragment) = crate::replay_cache::partial_fixtures::fragmented_video_of(4);
    let mut state = lock(&session.shared.state);
    let selector = state.url_resolver.replay_format_for(url);
    let directory = state
        .replay_cache
        .begin_test_download(url, selector.as_deref(), Some(20.0));
    fs::write(directory.join("media.f251.webm"), b"finished audio").unwrap();
    let growing = directory.join("media.f401.mp4.part");
    fs::write(&growing, &video[..first_fragment + 2500]).unwrap();
    HalfCopy { growing, video }
}

/// The fixture's page, as if `url` were its address. Only a YouTube address gets a
/// storyboard, so it is parsed as one.
fn page_at(url: &str, reply: &str) -> okp_core::url_resolver::ResolvedUrlStream {
    let mut page = parse_yt_dlp_json(reply, PAGE).unwrap();
    page.original_url = url.to_owned();
    page
}

/// The page of `url` was read earlier in this run.
fn page_was_read(session: &Session, url: &str) {
    let page = page_at(url, PAGE_REPLY);
    lock(&session.shared.state).page_details.record(url, &page);
}

/// The full reply of the page arrives while its stream plays.
fn page_reply_arrives(session: &Session, handle: &FakeState, url: &str) {
    let page = page_at(url, PAGE_REPLY);
    let applied = lock(&handle.applied_chapters).len();
    lock(&session.shared.state)
        .url_resolver
        .set_guest_metadata(page, false);
    handle.publish(|_| {}, vec![]);
    assert!(wait_for(|| lock(&handle.applied_chapters).len() > applied));
}

fn open(session: &Session, url: &str) {
    let result = session.dispatch(&open_url_cmd(url));
    assert!(
        matches!(result, DispatchResult::Accepted { .. }),
        "{result:?}"
    );
}

/// The engine loaded its newest entry. It reports no chapters of its own.
fn load(session: &Session, handle: &FakeState, position: f64) {
    let entry = handle.loads.load(Ordering::SeqCst);
    handle.publish_for_loads(
        |obs| {
            obs.playback.duration = Some(20.0);
            obs.playback.time_pos = Some(position);
            obs.playback.paused = false;
            obs.playback.speed = Some(1.0);
            obs.chapters.clear();
        },
        vec![(
            MpvEvent::FileLoaded {
                video_dimensions: None,
            },
            Some(entry),
        )],
    );
    assert!(wait_for(|| {
        let snapshot = session.snapshot();
        snapshot.status == Status::Playing && snapshot.time_pos == Some(position)
    }));
}

fn play_copy(session: &Session, handle: &FakeState, url: &str) -> HalfCopy {
    let copy = half_a_copy(session, url);
    let before = lock(&handle.partial_loads).len();
    open(session, url);
    assert_eq!(
        lock(&handle.partial_loads).len(),
        before + 1,
        "played from disk"
    );
    load(session, handle, 1.0);
    copy
}

/// The engine empties its report, as it does while it unloads a file.
fn unload(session: &Session, handle: &FakeState) {
    handle.publish(
        |obs| {
            obs.playback.time_pos = None;
            obs.playback.duration = None;
            obs.chapters.clear();
        },
        vec![],
    );
    assert!(wait_for(|| session.snapshot().time_pos.is_none()));
}

fn end_file(handle: &FakeState, copy: &HalfCopy, reason: EndFileReason) {
    let entry = handle.loads.load(Ordering::SeqCst);
    handle.publish_for_loads(
        |_| {},
        vec![(
            MpvEvent::EndFile {
                reason,
                diagnostic_messages: Vec::new(),
                path: Some(copy.growing.to_string_lossy().into_owned()),
                last_duration: Some(20.0),
            },
            Some(entry),
        )],
    );
}

/// The copy runs out at its tenth second, and its page is opened again.
fn run_out(session: &Session, handle: &FakeState, copy: &HalfCopy) {
    handle.publish(|obs| obs.playback.time_pos = Some(10.0), vec![]);
    assert!(wait_for(|| session.snapshot().time_pos == Some(10.0)));
    unload(session, handle);
    end_file(handle, copy, EndFileReason::Eof);
    assert!(wait_for(|| session.snapshot().status == Status::Opening));
}

fn chapters(session: &Session) -> Vec<(f64, String)> {
    session
        .snapshot()
        .chapters
        .into_iter()
        .map(|chapter| (chapter.time, chapter.title.unwrap_or_default()))
        .collect()
}

fn page_chapters() -> Vec<(f64, String)> {
    vec![(0.0, "Intro".to_owned()), (12.0, "Main".to_owned())]
}

fn hover(session: &Session) -> crate::seek_details::SeekPreviewView {
    match session.query(&Query::SeekPreview { fraction: 0.52 }) {
        QueryResult::SeekPreview { preview } => preview,
        other => panic!("expected SeekPreview, got {other:?}"),
    }
}

/// Every chapter list the session announced.
fn announced(events: &[Event]) -> Vec<usize> {
    changes(events)
        .into_iter()
        .filter_map(|change| match change {
            SnapshotChange::Chapters { value } => Some(value.len()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_video_opened_again_shows_the_chapters_and_frames_its_page_had() {
    let root = TestDir::new();
    let (session, handle, _) = session_in(&root);
    use_fake_extractor(&session, &root, PAGE_REPLY);
    open(&session, PAGE);
    assert!(wait_for(|| lock(&handle.resolved_opens).len() == 1));
    load(&session, &handle, 1.0);

    // Another video in between has none of them, also from disk.
    let _other = play_copy(&session, &handle, OTHER);
    assert!(chapters(&session).is_empty());
    assert_eq!(hover(&session).capability, PreviewCapability::TimeOnly);
    assert!(!lock(&session.shared.state).chapter_frames.has_plan());
    assert!(lock(&handle.applied_chapters).is_empty());

    let _copy = play_copy(&session, &handle, PAGE_SHORT);
    assert_eq!(chapters(&session), page_chapters());
    let engine_chapters = lock(&handle.applied_chapters).clone();
    assert_eq!(engine_chapters.len(), 1);
    assert_eq!(engine_chapters[0].len(), 2);
    assert!(wait_for(|| hover(&session).thumbnail_ready));
    let frame = hover(&session);
    assert_eq!(frame.thumbnail_time, Some(10.0));
    assert_eq!(frame.chapter_title.as_deref(), Some("Intro"));
    assert!(lock(&session.shared.state).chapter_frames.has_plan());
    assert_eq!(
        lock(&handle.resolved_opens).len(),
        1,
        "the page was not read again"
    );
}

#[test]
fn a_page_reply_that_came_during_playback_counts_as_read() {
    let root = TestDir::new();
    let (session, handle, _) = session_in(&root);
    open(&session, DIRECT);
    load(&session, &handle, 1.0);
    page_reply_arrives(&session, &handle, DIRECT);
    let _copy = play_copy(&session, &handle, DIRECT);
    assert_eq!(chapters(&session), page_chapters());
    assert!(wait_for(|| hover(&session).thumbnail_ready));
}

#[test]
fn chapters_and_frames_stay_while_a_partial_copy_goes_on_from_the_network() {
    let root = TestDir::new();
    let (session, handle, decoded) = session_in(&root);
    use_fake_extractor(&session, &root, BARE_REPLY);
    page_was_read(&session, PAGE);
    let copy = play_copy(&session, &handle, PAGE);
    assert!(wait_for(|| hover(&session).thumbnail_ready));
    let frame = hover(&session);
    session.drain_events();

    run_out(&session, &handle, &copy);
    assert_eq!(chapters(&session), page_chapters(), "while it opens");
    assert!(wait_for(|| lock(&handle.resolved_opens).len() == 1));
    load(&session, &handle, 10.0);
    assert_eq!(chapters(&session), page_chapters());
    assert!(
        announced(&session.drain_events()).is_empty(),
        "the list never changed on the way"
    );
    let after = hover(&session);
    assert!(after.thumbnail_ready, "the frame did not load anew");
    assert_eq!(after.thumbnail_key, frame.thumbnail_key);
    assert_eq!(lock(&decoded).len(), 1);
}

#[test]
fn chapter_images_already_shown_stay_when_the_page_is_read_again() {
    let root = TestDir::new();
    let (session, handle, _) = session_in(&root);
    use_fake_extractor(&session, &root, PAGE_REPLY);
    page_was_read(&session, PAGE);
    let copy = play_copy(&session, &handle, PAGE);
    let image = okp_core::youtube_storyboard::ChapterFrame {
        time: 0.0,
        jpeg: "AA==".to_owned(),
    };
    lock(&session.shared.state)
        .chapter_frames
        .retain_for_test(image.clone());
    run_out(&session, &handle, &copy);
    assert!(wait_for(|| lock(&handle.resolved_opens).len() == 1));
    load(&session, &handle, 10.0);
    // As if a finished copy were there, so the query starts no request.
    let shown = || lock(&session.shared.state).chapter_frames.images(true);
    assert_eq!(shown(), std::slice::from_ref(&image));
    page_reply_arrives(&session, &handle, PAGE);
    assert_eq!(shown(), [image]);
}

#[test]
fn chapters_stay_when_a_partial_copy_goes_on_from_disk() {
    let root = TestDir::new();
    let (session, handle, _) = session_in(&root);
    page_was_read(&session, DIRECT);
    let copy = play_copy(&session, &handle, DIRECT);
    session.drain_events();
    fs::write(&copy.growing, &copy.video).unwrap();
    fs::rename(&copy.growing, copy.growing.with_file_name("media.f401.mp4")).unwrap();
    run_out(&session, &handle, &copy);
    assert_eq!(lock(&handle.partial_loads).len(), 2);
    load(&session, &handle, 10.0);
    assert_eq!(chapters(&session), page_chapters());
    assert!(announced(&session.drain_events()).is_empty());
}

#[test]
fn chapters_read_while_a_page_continues_show_when_it_goes_back_to_disk() {
    let root = TestDir::new();
    let (session, handle, _) = session_in(&root);
    let mut page = page_at(DIRECT, PAGE_REPLY);
    page.chapters.clear();
    lock(&session.shared.state)
        .page_details
        .record(DIRECT, &page);
    let copy = play_copy(&session, &handle, DIRECT);
    assert!(chapters(&session).is_empty());
    assert!(wait_for(|| hover(&session).thumbnail_ready));
    run_out(&session, &handle, &copy);

    // The page is read again and names its chapters. Before it loads, the viewer seeks
    // and the copy is whole by then.
    page_was_read(&session, DIRECT);
    fs::write(&copy.growing, &copy.video).unwrap();
    fs::rename(&copy.growing, copy.growing.with_file_name("media.f401.mp4")).unwrap();
    session.dispatch(&Command::Seek {
        seconds: 12.0,
        mode: SeekMode::Absolute,
        precision: SeekPrecision::Exact,
    });
    assert_eq!(lock(&handle.partial_loads).len(), 2);
    load(&session, &handle, 12.0);
    assert_eq!(chapters(&session), page_chapters());
}

#[test]
fn chapters_of_a_continued_page_end_with_the_next_open() {
    let root = TestDir::new();
    let (session, handle, _) = session_in(&root);
    page_was_read(&session, DIRECT);
    let copy = play_copy(&session, &handle, DIRECT);
    run_out(&session, &handle, &copy);
    open(&session, OTHER);
    assert!(chapters(&session).is_empty());
    load(&session, &handle, 1.0);
    assert!(chapters(&session).is_empty());
    // The viewer opens the first page again, now from the network: as it always was.
    {
        let mut state = lock(&session.shared.state);
        let selector = state.url_resolver.replay_format_for(DIRECT);
        state
            .replay_cache
            .mark_rejected(DIRECT, selector.as_deref());
    }
    open(&session, DIRECT);
    load(&session, &handle, 1.0);
    assert_eq!(lock(&handle.partial_loads).len(), 1);
    assert!(chapters(&session).is_empty());
}

#[test]
fn a_partial_copy_whose_page_was_not_read_in_this_run_plays_without_chapters() {
    let root = TestDir::new();
    let (session, handle, _) = session_in(&root);
    let copy = play_copy(&session, &handle, DIRECT);
    assert!(chapters(&session).is_empty());
    run_out(&session, &handle, &copy);
    load(&session, &handle, 10.0);
    assert!(chapters(&session).is_empty());
    assert!(lock(&handle.applied_chapters).is_empty());
}

#[test]
fn late_signed_in_details_leave_the_local_copy_and_page_details_available() {
    let root = TestDir::new();
    let (session, handle, _) = session_in(&root);
    use_fake_extractor(&session, &root, BARE_REPLY);
    let copy = play_copy(&session, &handle, PAGE);
    assert!(copy.growing.is_file());
    let applied = lock(&handle.applied_chapters).len();
    lock(&session.shared.state)
        .url_resolver
        .set_guest_metadata(page_at(PAGE, PAGE_REPLY), true);
    handle.publish(|_| {}, vec![]);
    assert!(wait_for(|| lock(&handle.applied_chapters).len() > applied));

    let mut state = lock(&session.shared.state);
    assert!(state.page_details.get(PAGE).is_some());
    assert_eq!(
        state.replay_authenticated_generation,
        Some(state.source_generation)
    );
    assert!(!state.is_replay_policy_isolated(Some(PAGE)));
    assert!(copy.growing.is_file());
}

#[test]
fn a_private_session_keeps_nothing_of_the_pages_it_reads() {
    let root = TestDir::new();
    let (session, handle, _) = session_in(&root);
    use_fake_extractor(&session, &root, PAGE_REPLY);
    let private = |enabled| {
        session.dispatch(&Command::History {
            action: HistoryAction::SetPrivate { enabled },
        });
    };
    private(true);
    open(&session, PAGE);
    assert!(wait_for(|| lock(&handle.resolved_opens).len() == 1));
    load(&session, &handle, 1.0);
    private(false);
    assert!(lock(&session.shared.state).page_details.get(PAGE).is_none());
    // The same page read in public is kept.
    open(&session, PAGE);
    assert!(wait_for(|| lock(&handle.resolved_opens).len() == 2));
    load(&session, &handle, 1.0);
    assert!(lock(&session.shared.state).page_details.get(PAGE).is_some());
}

/// Add a file to Up Next behind what plays.
fn queue_a_file(session: &Session, root: &TestDir) {
    let next = root.path().join("next.wav");
    fs::write(&next, b"media").unwrap();
    assert_eq!(
        session.dispatch(&Command::Playlist {
            action: PlaylistAction::Queue {
                sources: vec![MediaSource::local(&next)],
                mode: crate::protocol::QueueMode::Append,
            },
        }),
        DispatchResult::Applied {}
    );
}

/// Quit, and read what the next start would restore.
fn quit(session: &Session, root: &TestDir) -> Option<ResumeQueue> {
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    queue_resume::take(root.path()).unwrap()
}

fn assert_saved_at(saved: Option<ResumeQueue>, position: f64) {
    let saved = saved.expect("Up Next is saved");
    assert_eq!(saved.entries.len(), 2);
    assert_eq!(saved.index, 0);
    assert_eq!(saved.position, position);
}

#[test]
fn a_quit_while_a_partial_copy_opens_its_page_again_keeps_up_next() {
    let root = TestDir::new();
    let (session, handle, _) = session_in(&root);
    let copy = play_copy(&session, &handle, DIRECT);
    queue_a_file(&session, &root);
    run_out(&session, &handle, &copy);
    assert_saved_at(quit(&session, &root), 10.0);
}

#[test]
fn a_quit_after_a_seek_past_a_partial_copy_keeps_up_next_at_the_place_asked_for() {
    let root = TestDir::new();
    let (session, handle, _) = session_in(&root);
    let _copy = play_copy(&session, &handle, DIRECT);
    queue_a_file(&session, &root);
    for seconds in [17.0, 15.0] {
        // The second one moves the open that is already on its way.
        session.dispatch(&Command::Seek {
            seconds,
            mode: SeekMode::Absolute,
            precision: SeekPrecision::Exact,
        });
        assert!(wait_for(|| {
            let snapshot = session.snapshot();
            snapshot.status == Status::Opening && snapshot.time_pos == Some(seconds)
        }));
    }
    assert_saved_at(quit(&session, &root), 15.0);
}

#[test]
fn a_quit_between_the_last_position_and_the_end_of_a_partial_copy_keeps_up_next() {
    let root = TestDir::new();
    let (session, handle, _) = session_in(&root);
    let _copy = play_copy(&session, &handle, DIRECT);
    queue_a_file(&session, &root);
    handle.publish(|obs| obs.playback.time_pos = Some(10.0), vec![]);
    assert!(wait_for(|| session.snapshot().time_pos == Some(10.0)));
    unload(&session, &handle);
    assert_eq!(session.snapshot().status, Status::Playing);
    assert_saved_at(quit(&session, &root), 10.0);
}

#[test]
fn a_continued_page_that_is_opened_once_more_still_keeps_up_next() {
    for copy_failed in [false, true] {
        let root = TestDir::new();
        let (session, handle, _) = session_in(&root);
        let _copy = play_copy(&session, &handle, DIRECT);
        queue_a_file(&session, &root);
        // So near the end that History alone would start the video from the beginning.
        session.dispatch(&Command::Seek {
            seconds: 19.2,
            mode: SeekMode::Absolute,
            precision: SeekPrecision::Exact,
        });
        assert!(wait_for(|| session.snapshot().status == Status::Opening));
        // The engine's report of the plain speed is taken in while the page opens.
        assert!(wait_for(|| {
            let _ = session.snapshot();
            lock(&session.shared.state).pending_speed.is_none()
        }));
        {
            let engine = &*session.shared.engine;
            let mut state = lock(&session.shared.state);
            if copy_failed {
                state.fallback_cached_replay_to_stream(engine, DIRECT.to_owned(), Some(19.2));
            } else {
                state.reopen_with_fresh_stream(engine, DIRECT.to_owned());
            }
        }
        assert_eq!(session.snapshot().status, Status::Opening);
        assert_saved_at(quit(&session, &root), 19.2);
    }
}

#[test]
fn a_quit_during_the_first_open_of_a_page_saves_nothing_as_before() {
    for load_fails in [false, true] {
        let root = TestDir::new();
        let (session, handle, _) = session_in(&root);
        let copy = half_a_copy(&session, DIRECT);
        open(&session, DIRECT);
        queue_a_file(&session, &root);
        if load_fails {
            // The copy never played, so the network open in its place is a first one too.
            end_file(&handle, &copy, EndFileReason::Error(-17));
            assert!(wait_for(|| network_open_at(&handle, DIRECT).is_some()));
        }
        assert_eq!(session.snapshot().status, Status::Opening);
        assert_eq!(quit(&session, &root), None);
    }
}

#[test]
fn a_quit_while_a_network_stream_opens_again_saves_nothing_as_before() {
    let root = TestDir::new();
    let (session, handle, _) = session_in(&root);
    open(&session, DIRECT);
    load(&session, &handle, 5.0);
    queue_a_file(&session, &root);
    lock(&session.shared.state)
        .reopen_with_fresh_stream(&*session.shared.engine, DIRECT.to_owned());
    assert_eq!(session.snapshot().status, Status::Opening);
    assert_eq!(quit(&session, &root), None);
}

/// The last launch was closed four seconds into [`PAGE`], with a file after it. This one shows it.
fn waits_for_play(root: &TestDir) -> (Session, Arc<FakeState>) {
    use okp_core::playlist::{Playlist, PlaylistItem};
    use queue_resume::Slot;
    let next = root.path().join("next.wav");
    fs::write(&next, b"media").unwrap();
    let rows = vec![
        PlaylistItem::Url(PAGE.to_owned()),
        PlaylistItem::Local(next),
    ];
    let list = Playlist::from_items(rows.clone(), Some(&rows[0]), false);
    let queue = ResumeQueue::capture(&list, 4.0).unwrap();
    let prepared = queue_resume::prepare_in(root.path(), Slot::YouTube, &queue).unwrap();
    prepared.commit().unwrap();

    let (session, handle, _) = session_in(root);
    assert_eq!(
        session.dispatch(&Command::RestoreQueue {}),
        DispatchResult::Applied {}
    );
    assert!(wait_for(|| lock(&session.shared.state)
        .command_context()
        .page_waits));
    (session, handle)
}

/// The queue is still there, and no address was looked up.
fn played_from_disk(session: &Session) {
    let state = lock(&session.shared.state);
    assert_eq!(state.playlist.list().len(), 2);
    assert_eq!(state.playlist.list().current_index(), Some(0));
    assert!(!state.url_resolver.is_resolving());
}

#[test]
fn a_video_that_waited_for_play_starts_from_its_half_copy_like_any_open() {
    let root = TestDir::new();
    let (session, handle) = waits_for_play(&root);
    let copy = half_a_copy(&session, PAGE);
    // From the fourth second on, a copy plays only if it goes on for ten more.
    fs::write(&copy.growing, &copy.video[..copy.video.len() - 500]).unwrap();
    let result = session.dispatch(&Command::TogglePause {});
    assert!(matches!(result, DispatchResult::Accepted { .. }));
    let loads = lock(&handle.partial_loads).clone();
    assert_eq!(loads.len(), 1, "played from disk");
    assert_eq!(loads[0].2, Some(4.0), "at its place");
    played_from_disk(&session);
}

#[test]
fn a_video_that_waited_for_play_starts_from_its_saved_copy_like_any_open() {
    use okp_core::media_download::{DownloadJobId, DownloadedMedia};
    use okp_core::replay_handoff::{
        CachedMediaMetadata, TrackDescriptor, compute_content_fingerprint,
    };
    let root = TestDir::new();
    let (session, handle) = waits_for_play(&root);
    {
        let state = lock(&session.shared.state);
        let selector = state.url_resolver.replay_format_for(PAGE);
        let folder = root.path().join("cache/replay-cache");
        let cache = okp_core::replay_cache::ReplayCache::open(folder, 1024 * 1024).unwrap();
        let staging = cache
            .begin_download_for_format(PAGE, DownloadJobId(1), selector.as_deref())
            .unwrap();
        let media = staging
            .download_target()
            .staging_directory
            .join("media.wav");
        // Twenty seconds of silence, 8000 samples of 16 bits in each.
        let mut wav = b"RIFF".to_vec();
        wav.extend(320_036u32.to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        for word in [1u16, 1, 8000, 0, 16000, 0, 2, 16] {
            wav.extend(word.to_le_bytes());
        }
        wav.extend(b"data");
        wav.extend(320_000u32.to_le_bytes());
        wav.resize(44 + 320_000, 0);
        fs::write(&media, &wav).unwrap();
        let fingerprint = compute_content_fingerprint(&media).unwrap();
        let metadata = CachedMediaMetadata {
            video_id: Some("fixture0001".to_owned()),
            duration_ms: Some(20_000),
            verified_duration_ms: Some(20_000),
            has_video: Some(false),
            has_audio: Some(true),
            container_verified: true,
            audio_tracks: vec![TrackDescriptor {
                id: 1,
                ..TrackDescriptor::default()
            }],
            availability: Some("public".to_owned()),
            ..CachedMediaMetadata::default()
        };
        let media = DownloadedMedia::new(media, wav.len() as u64).unwrap();
        cache
            .complete_download_with_metadata(staging, media, 1, Some(fingerprint), Some(metadata))
            .unwrap();
    }
    let before = handle.loads.load(Ordering::SeqCst);
    let result = session.dispatch(&Command::SetPaused { paused: false });
    assert!(matches!(result, DispatchResult::Accepted { .. }));
    // A copy that is refused after its check would be looked up instead, and nothing loads.
    assert!(wait_for(|| handle.loads.load(Ordering::SeqCst) > before));
    assert!(lock(&handle.partial_loads).is_empty());
    // The engine counts the load a moment before it notes the command.
    assert!(wait_for(|| handle.forwarded().iter().any(|command| {
        matches!(command, Command::Open { resume_from: Some(at), .. } if *at == 4.0)
    })));
    played_from_disk(&session);
}

#[test]
fn a_quit_while_a_half_copied_video_opens_its_page_again_keeps_its_place() {
    let root = TestDir::new();
    let (session, handle, _) = session_in(&root);
    use_fake_extractor(&session, &root, PAGE_REPLY);
    let copy = play_copy(&session, &handle, PAGE);
    queue_a_file(&session, &root);
    run_out(&session, &handle, &copy);
    assert_saved_at(quit_in_a_video(&session, &root), 10.0);
}

#[test]
fn a_quit_while_the_engine_unloads_a_half_copied_video_keeps_its_place() {
    let root = TestDir::new();
    let (session, handle, _) = session_in(&root);
    let _copy = play_copy(&session, &handle, PAGE);
    queue_a_file(&session, &root);
    handle.publish(|obs| obs.playback.time_pos = Some(10.0), vec![]);
    assert!(wait_for(|| session.snapshot().time_pos == Some(10.0)));
    unload(&session, &handle);
    assert_saved_at(quit_in_a_video(&session, &root), 10.0);
}

#[test]
fn a_video_that_turns_out_to_be_a_live_broadcast_keeps_no_place() {
    let root = TestDir::new();
    let (session, handle, _) = session_in(&root);
    use_fake_extractor(&session, &root, PAGE_REPLY);
    open(&session, PAGE);
    assert!(wait_for(|| lock(&handle.resolved_opens).len() == 1));
    load(&session, &handle, 10.0);
    queue_a_file(&session, &root);
    // Its details came later than its stream.
    lock(&session.shared.state).resolved_is_live = true;
    assert_saved_at(quit_in_a_video(&session, &root), 0.0);
}

/// [`quit`] while a YouTube video is in front.
fn quit_in_a_video(session: &Session, root: &TestDir) -> Option<ResumeQueue> {
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    let stored = queue_resume::waiting(root.path(), queue_resume::Slot::YouTube).unwrap();
    stored.unwrap().read().unwrap()
}
