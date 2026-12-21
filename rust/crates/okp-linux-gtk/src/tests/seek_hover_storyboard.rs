//! #1441: hovering the timeline of a YouTube stream shows the storyboard cell
//! of that time, not only the timecode and chapter title.

use super::*;
use okp_core::seek_preview::{PreviewCapability, PreviewSource};
use okp_core::youtube_storyboard::{Storyboard, StoryboardPreview};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const PAGE: &str = "https://www.youtube.com/watch?v=0e1CVWymBj0";

/// Two 2×1 sheets of 160×90 cells, one cell per 2 s.
fn storyboard() -> Storyboard {
    Storyboard::parse_innertube_spec(
        PAGE,
        "https://i.ytimg.com/sb/0e1CVWymBj0/storyboard3_L$L/$N.jpg?sqp=x|160#90#4#2#1#2000#M$M#rs$s",
        Some(8.0),
    )
    .expect("a valid hover storyboard")
}

fn sheet(left: [u8; 3], right: [u8; 3]) -> Vec<u8> {
    let image = image::RgbImage::from_fn(320, 90, |x, _| {
        image::Rgb(if x < 160 { left } else { right })
    });
    let mut data = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut data, 95)
        .encode_image(&image)
        .unwrap();
    data
}

fn hover_until_ready(worker: &SessionPreviewWorker<HoverFrame>, fraction: f64) -> SeekPreviewView {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let view = SeekPreviewView::project_hover(true, true, Some(8.0), &[], fraction, worker);
        if view.thumbnail_ready || Instant::now() > deadline {
            return view;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn centre_rgb(frame: &HoverFrame) -> [u8; 3] {
    let HoverFrame::Rgb(rgb) = frame else {
        panic!("a storyboard cell stays in memory, got {frame:?}");
    };
    assert_eq!(rgb.len(), 160 * 90 * 3);
    let offset = (45 * 160 + 80) * 3;
    [rgb[offset], rgb[offset + 1], rgb[offset + 2]]
}

fn near(actual: [u8; 3], expected: [u8; 3]) -> bool {
    actual.iter().zip(expected).all(|(a, e)| a.abs_diff(e) < 24)
}

/// A YouTube page without a local file previews from its storyboard; a local
/// file still wins, and nothing previews without a storyboard grid.
#[test]
fn a_youtube_stream_hover_uses_the_storyboard_of_its_page() {
    let board = storyboard();
    let mut cached = None;
    let Some(PreviewSource::Storyboard(first)) =
        seek_hover_source(None, Some(PAGE), Some(&board), &mut cached)
    else {
        panic!("a YouTube stream with a storyboard previews from it");
    };
    assert_eq!(first.page(), PAGE);
    assert_eq!(first.tile_time(2.5), Some(2.0));
    // The same page keeps one preview, and with it the downloaded sheets.
    let Some(PreviewSource::Storyboard(again)) =
        seek_hover_source(None, Some(PAGE), Some(&board), &mut cached)
    else {
        panic!("still the storyboard");
    };
    assert!(Arc::ptr_eq(&first, &again));

    let local = Path::new("/media/talk.mkv");
    assert_eq!(
        seek_hover_source(Some(local), Some(PAGE), Some(&board), &mut cached),
        Some(PreviewSource::Local(local.to_owned()))
    );
    assert_eq!(seek_hover_source(None, Some(PAGE), None, &mut cached), None);
    assert!(cached.is_none(), "a source without a storyboard drops it");
    assert_eq!(
        seek_hover_source(None, None, Some(&board), &mut cached),
        None
    );
}

/// The GTK hover worker crops the cell into an in-memory RGB frame for the
/// popover, keyed per cell, and downloads each sheet once.
#[test]
fn the_gtk_hover_worker_renders_the_storyboard_cell_for_the_pointer_time() {
    let fetches = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&fetches);
    let hover = storyboard().hover().cloned().unwrap();
    let preview = StoryboardPreview::with_fetcher(PAGE, hover, move |url| {
        counter.fetch_add(1, Ordering::SeqCst);
        Some(if url.contains("/M0.jpg") {
            sheet([255, 0, 0], [0, 255, 0])
        } else {
            sheet([0, 0, 255], [255, 255, 255])
        })
    });
    let worker = SessionPreviewWorker::with_source_decoder(
        Arc::new(|| {}),
        decode_hover_frame,
        okp_core::seek_preview::DEFAULT_CACHE_CAPACITY,
    );
    worker.set_preview_source(Some(PreviewSource::Storyboard(Arc::new(preview))));

    // 0.3 × 8 s = 2.4 s: the cell starting at 2 s, green.
    let green = hover_until_ready(&worker, 0.3);
    assert_eq!(green.capability, PreviewCapability::LocalThumbnail);
    assert_eq!(green.time_label, "00:02");
    assert_eq!(green.thumbnail_time, Some(2.0));
    let key = green.thumbnail_key.clone().unwrap();
    assert!(near(centre_rgb(&worker.frame(&key).unwrap()), [0, 255, 0]));
    // Another position in the same cell shares the frame.
    let same = SeekPreviewView::project_hover(true, true, Some(8.0), &[], 0.36, &worker);
    assert_eq!(same.thumbnail_key.as_deref(), Some(key.as_str()));
    assert!(same.thumbnail_ready);

    let white = hover_until_ready(&worker, 0.99);
    assert_eq!(white.thumbnail_time, Some(6.0));
    let frame = worker
        .frame(white.thumbnail_key.as_deref().unwrap())
        .unwrap();
    assert!(near(centre_rgb(&frame), [255, 255, 255]));
    assert_eq!(fetches.load(Ordering::SeqCst), 2);
}
