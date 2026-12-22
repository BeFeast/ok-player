//! #1441: hovering the timeline of a YouTube stream shows its storyboard frame,
//! not only the timecode and chapter.

use super::*;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use okp_core::seek_preview::PreviewSource;
use okp_core::youtube_storyboard_timeline::StoryboardTimeline;
use okp_session::storyboard_hover::StoryboardCells;

use crate::controls::{seek_hover_projection, seek_hover_source};

const PAGE: &str = "https://www.youtube.com/watch?v=0e1CVWymBj0";
const DURATION: f64 = 7200.0;

fn plan() -> Arc<StoryboardTimeline> {
    let reply = serde_json::json!({
        "videoDetails": { "videoId": "0e1CVWymBj0", "lengthSeconds": "7200" },
        "storyboards": { "playerStoryboardSpecRenderer": { "spec":
            "https://i.ytimg.com/sb/0e1CVWymBj0/storyboard3_L$L/$N.jpg?sqp=x|160#90#720#5#5#10000#M$M#sig"
        } }
    });
    Arc::new(StoryboardTimeline::from_player_reply(PAGE, &reply, Some(DURATION)).unwrap())
}

/// A YouTube stream as the GTK shell holds it: a page URL, no local file, and
/// the chapter the reporter hovered (`Вое…` from 27:00).
fn youtube_stream(timeline: Option<Arc<StoryboardTimeline>>) -> PlayerState {
    PlayerState {
        current_url: Some(PAGE.to_owned()),
        storyboard_timeline: timeline,
        chapters_snapshot: vec![
            Chapter {
                index: 0,
                time: 0.0,
                title: Some("Начало".to_owned()),
            },
            Chapter {
                index: 1,
                time: 1620.0,
                title: Some("Вое…".to_owned()),
            },
        ],
        ..PlayerState::default()
    }
}

fn worker(fetches: &Arc<AtomicUsize>) -> SessionPreviewWorker<HoverFrame> {
    let fetches = Arc::clone(fetches);
    let cells = StoryboardCells::with_fetcher(
        move |_, _| {
            fetches.fetch_add(1, Ordering::SeqCst);
            Some(image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
                800,
                450,
                image::Rgb([20, 200, 40]),
            )))
        },
        4,
        Duration::from_secs(20),
    );
    SessionPreviewWorker::with_hover_decoders(
        Arc::new(|| {}),
        |path, time| thumbnails::decode_hover_thumbnail(path, time).map(HoverFrame::File),
        move |timeline, time| storyboard_hover_frame(&cells, timeline, time),
        8,
    )
}

fn frame_within(worker: &SessionPreviewWorker<HoverFrame>, key: &str) -> Option<HoverFrame> {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if worker.drain_ready().iter().any(|(ready, _)| ready == key) {
            return worker.frame(key);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    None
}

#[test]
fn hovering_a_youtube_stream_at_27_37_shows_the_storyboard_frame_with_the_chapter() {
    let fetches = Arc::new(AtomicUsize::new(0));
    let worker = worker(&fetches);
    let state = youtube_stream(Some(plan()));
    worker.set_hover_source(seek_hover_source(&state));

    let view = seek_hover_projection(&state, Some(DURATION), 1657.0 / DURATION, &worker);
    assert!(view.visible);
    assert_eq!(view.time_label, "27:37");
    assert_eq!(view.chapter_title.as_deref(), Some("Вое…"));
    let key = view
        .thumbnail_key
        .expect("a YouTube stream with a storyboard requests a preview frame");

    let Some(HoverFrame::Jpeg(bytes)) = frame_within(&worker, &key) else {
        panic!("the storyboard cell must arrive as an in-memory JPEG");
    };
    let cell = image::load_from_memory(&bytes).unwrap().to_rgb8();
    assert_eq!(cell.dimensions(), (160, 90));
    assert!(cell.get_pixel(80, 45)[1] > 150);
    assert_eq!(fetches.load(Ordering::SeqCst), 1);

    // The next hover in the same cell is served from memory at once.
    let again = seek_hover_projection(&state, Some(DURATION), 1657.0 / DURATION, &worker);
    assert!(again.thumbnail_ready);
    assert_eq!(fetches.load(Ordering::SeqCst), 1);
}

#[test]
fn without_a_storyboard_a_stream_hover_stays_timecode_and_chapter_only() {
    let fetches = Arc::new(AtomicUsize::new(0));
    let worker = worker(&fetches);
    let state = youtube_stream(None);
    assert_eq!(seek_hover_source(&state), None);
    worker.set_hover_source(seek_hover_source(&state));

    let view = seek_hover_projection(&state, Some(DURATION), 1657.0 / DURATION, &worker);
    assert!(view.visible);
    assert_eq!(view.time_label, "27:37");
    assert_eq!(view.chapter_title.as_deref(), Some("Вое…"));
    assert_eq!(view.thumbnail_key, None);
    assert_eq!(fetches.load(Ordering::SeqCst), 0);
}

#[test]
fn a_replay_from_the_cache_takes_its_frames_from_the_saved_file() {
    let saved = PathBuf::from("/cache/job-1.webm");
    let state = PlayerState {
        replay_engine_path: Some(saved.clone()),
        ..youtube_stream(None)
    };
    assert_eq!(seek_hover_source(&state), Some(PreviewSource::Local(saved)));
}

#[test]
fn a_local_file_keeps_its_own_frames_and_private_session_is_a_new_storyboard_source() {
    let timeline = plan();
    let mut state = youtube_stream(Some(Arc::clone(&timeline)));
    assert_eq!(
        seek_hover_source(&state),
        Some(PreviewSource::Storyboard {
            timeline: Arc::clone(&timeline),
            private: false,
        })
    );

    let fetches = Arc::new(AtomicUsize::new(0));
    let worker = worker(&fetches);
    worker.set_hover_source(seek_hover_source(&state));
    let view = seek_hover_projection(&state, Some(DURATION), 0.5, &worker);
    let key = view.thumbnail_key.unwrap();
    assert!(frame_within(&worker, &key).is_some());

    // Entering Private Session changes the source, so every cached cell goes.
    crate::playback::set_private_session(&mut state, true);
    let (_, changed) = worker.set_hover_source(seek_hover_source(&state));
    assert!(changed);
    assert!(worker.frame(&key).is_none());
    let private = seek_hover_projection(&state, Some(DURATION), 0.5, &worker);
    let private_key = private.thumbnail_key.unwrap();
    // The private frame is memory-only: a JPEG, never a cache file path.
    assert!(matches!(
        frame_within(&worker, &private_key),
        Some(HoverFrame::Jpeg(_))
    ));
    // Leaving Private Session drops what it showed.
    crate::playback::set_private_session(&mut state, false);
    assert!(worker.set_hover_source(seek_hover_source(&state)).1);
    assert!(worker.frame(&private_key).is_none());

    // A new source forgets the plan; a playing file always wins over a storyboard.
    crate::playlist_ops::reset_storyboard_state(&mut state);
    assert!(state.storyboard_timeline.is_none());
    assert_eq!(seek_hover_source(&state), None);
    state.storyboard_timeline = Some(timeline);
    state.current_file = Some(PathBuf::from("/media/clip.mkv"));
    assert_eq!(
        seek_hover_source(&state),
        Some(PreviewSource::Local(PathBuf::from("/media/clip.mkv")))
    );
}
