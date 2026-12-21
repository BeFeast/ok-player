//! In-memory storyboard cells for the seek hover preview on YouTube streams (#1441).
//!
//! The seek preview worker calls [`StoryboardCells::decode`] on its own thread
//! with the active [`StoryboardTimeline`] and a quantized hover time. Each
//! contact sheet is downloaded at most once while it stays in a small bounded
//! cache, so scrubbing across one sheet costs a single request. A sheet that
//! failed is not requested again for a while, so a hover over a dead sheet does
//! not turn into a request per pointer move. Nothing here writes to disk: the
//! cache lives and dies with the worker, which drops it on every source change
//! (including entering or leaving Private Session).

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use image::DynamicImage;
use okp_core::seek_preview::bgrx_thumbnail;
use okp_core::youtube_storyboard_timeline::{StoryboardTimeline, TimelineCell};

/// Decoded sheets kept per video. One 160 px sheet is about 1 MB of pixels.
pub const DEFAULT_SHEET_CAPACITY: usize = 6;
/// How long a failed sheet waits before the next attempt.
pub const DEFAULT_RETRY_AFTER: Duration = Duration::from_secs(20);

type SheetFetcher = dyn Fn(&StoryboardTimeline, usize) -> Option<DynamicImage> + Send + Sync;

struct Cells {
    timeline: Option<StoryboardTimeline>,
    sheets: VecDeque<(usize, Arc<DynamicImage>)>,
    failed: HashMap<usize, Instant>,
}

/// Bounded sheet cache + cell cropper shared by every native shell.
pub struct StoryboardCells {
    state: Mutex<Cells>,
    fetch: Box<SheetFetcher>,
    capacity: usize,
    retry_after: Duration,
}

impl Default for StoryboardCells {
    fn default() -> Self {
        Self::new()
    }
}

impl StoryboardCells {
    /// Fetch sheets from YouTube's image host.
    #[must_use]
    pub fn new() -> Self {
        Self::with_fetcher(
            |timeline, sheet| timeline.fetch_sheet(sheet),
            DEFAULT_SHEET_CAPACITY,
            DEFAULT_RETRY_AFTER,
        )
    }

    /// Use another sheet source (tests, or a shell with its own HTTP stack).
    pub fn with_fetcher(
        fetch: impl Fn(&StoryboardTimeline, usize) -> Option<DynamicImage> + Send + Sync + 'static,
        capacity: usize,
        retry_after: Duration,
    ) -> Self {
        Self {
            state: Mutex::new(Cells {
                timeline: None,
                sheets: VecDeque::new(),
                failed: HashMap::new(),
            }),
            fetch: Box::new(fetch),
            capacity: capacity.max(1),
            retry_after,
        }
    }

    /// JPEG bytes of the storyboard cell covering `time`, or `None` when the
    /// plan has no cell there or its sheet is unavailable right now.
    pub fn decode(&self, timeline: &StoryboardTimeline, time: f64) -> Option<Vec<u8>> {
        let (sheet, cell) = self.sheet_for(timeline, time)?;
        timeline.cell_jpeg(&sheet, cell)
    }

    /// The same cell as [`Self::decode`], scaled into the canonical 160×90
    /// BGRx preview surface the session ABI hands to shells (#1357).
    pub fn frame(&self, timeline: &StoryboardTimeline, time: f64) -> Option<Vec<u8>> {
        let (sheet, cell) = self.sheet_for(timeline, time)?;
        Some(bgrx_thumbnail(&timeline.cell_image(&sheet, cell)?))
    }

    fn sheet_for(
        &self,
        timeline: &StoryboardTimeline,
        time: f64,
    ) -> Option<(Arc<DynamicImage>, TimelineCell)> {
        let cell = timeline.cell_at(time)?;
        let cached = {
            let mut state = lock(&self.state);
            if state.timeline.as_ref() != Some(timeline) {
                state.timeline = Some(timeline.clone());
                state.sheets.clear();
                state.failed.clear();
            }
            if let Some(index) = state
                .sheets
                .iter()
                .position(|(sheet, _)| *sheet == cell.sheet)
            {
                // Most recently used sheets stay at the back.
                let entry = state.sheets.remove(index)?;
                let image = Arc::clone(&entry.1);
                state.sheets.push_back(entry);
                Some(image)
            } else {
                if state
                    .failed
                    .get(&cell.sheet)
                    .is_some_and(|at| at.elapsed() < self.retry_after)
                {
                    return None;
                }
                None
            }
        };
        let image = match cached {
            Some(image) => image,
            None => {
                // Only the single preview worker thread calls this, so the
                // network request runs without holding the cache lock.
                let fetched = (self.fetch)(timeline, cell.sheet).map(Arc::new);
                let mut state = lock(&self.state);
                if state.timeline.as_ref() != Some(timeline) {
                    return None;
                }
                let Some(image) = fetched else {
                    state.failed.insert(cell.sheet, Instant::now());
                    return None;
                };
                state.failed.remove(&cell.sheet);
                state.sheets.push_back((cell.sheet, Arc::clone(&image)));
                while state.sheets.len() > self.capacity {
                    state.sheets.pop_front();
                }
                image
            }
        };
        Some((image, cell))
    }

    /// Forget every sheet and failure. A fetch still running for the old plan
    /// is discarded when it finishes.
    pub fn clear(&self) {
        let mut state = lock(&self.state);
        state.timeline = None;
        state.sheets.clear();
        state.failed.clear();
    }

    /// Number of decoded sheets held right now.
    #[must_use]
    pub fn cached_sheets(&self) -> usize {
        lock(&self.state).sheets.len()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    use okp_core::seek_preview::PreviewSource;
    use serde_json::json;

    use super::*;
    use crate::seek_details::SessionPreviewWorker;

    const PAGE: &str = "https://www.youtube.com/watch?v=0e1CVWymBj0";

    /// A 2 h video sampled every 10 s on 5×5 sheets of 160×90 cells.
    fn timeline(sigh: &str) -> StoryboardTimeline {
        let reply = json!({
            "videoDetails": { "videoId": "0e1CVWymBj0", "lengthSeconds": "7200" },
            "storyboards": { "playerStoryboardSpecRenderer": { "spec": format!(
                "https://i.ytimg.com/sb/0e1CVWymBj0/storyboard3_L$L/$N.jpg?sqp=x|160#90#720#5#5#10000#M$M#{sigh}"
            ) } }
        });
        StoryboardTimeline::from_player_reply(PAGE, &reply, Some(7200.0)).unwrap()
    }

    /// Each cell of a fake sheet is painted with its own index in the red channel.
    fn fake_sheet() -> DynamicImage {
        DynamicImage::ImageRgb8(image::RgbImage::from_fn(800, 450, |x, y| {
            let cell = (y / 90) * 5 + x / 160;
            image::Rgb([(cell * 10) as u8, 0, 0])
        }))
    }

    fn red_of(jpeg: &[u8]) -> u8 {
        image::load_from_memory(jpeg)
            .unwrap()
            .to_rgb8()
            .get_pixel(80, 45)[0]
    }

    fn counting(
        fetches: &Arc<AtomicUsize>,
        succeed: bool,
        retry_after: Duration,
    ) -> StoryboardCells {
        let fetches = Arc::clone(fetches);
        StoryboardCells::with_fetcher(
            move |_, _| {
                fetches.fetch_add(1, Ordering::SeqCst);
                succeed.then(fake_sheet)
            },
            2,
            retry_after,
        )
    }

    #[test]
    fn scrubbing_one_sheet_downloads_it_once_and_returns_the_hovered_cell() {
        let fetches = Arc::new(AtomicUsize::new(0));
        let cells = counting(&fetches, true, DEFAULT_RETRY_AFTER);
        let plan = timeline("a");
        // 27:37 = 1657 s → frame 165 → sheet 6, cell 15 (column 0, row 3).
        let at_repro = cells.decode(&plan, 1657.0).expect("a frame for 27:37");
        assert_eq!(red_of(&at_repro), 150);
        let next = cells.decode(&plan, 1667.0).unwrap();
        assert_eq!(red_of(&next), 160);
        assert_eq!(fetches.load(Ordering::SeqCst), 1, "one request per sheet");
        // A second and third sheet evict the least recently used one (capacity 2).
        cells.decode(&plan, 0.0).unwrap();
        cells.decode(&plan, 300.0).unwrap();
        assert_eq!(cells.cached_sheets(), 2);
        assert_eq!(fetches.load(Ordering::SeqCst), 3);
        cells.decode(&plan, 1657.0).unwrap();
        assert_eq!(
            fetches.load(Ordering::SeqCst),
            4,
            "the evicted sheet is fetched again"
        );
    }

    #[test]
    fn a_failed_sheet_backs_off_and_a_new_video_starts_clean() {
        let fetches = Arc::new(AtomicUsize::new(0));
        let cells = counting(&fetches, false, Duration::from_secs(3600));
        let plan = timeline("a");
        assert!(cells.decode(&plan, 1657.0).is_none());
        assert!(cells.decode(&plan, 1660.0).is_none());
        assert_eq!(
            fetches.load(Ordering::SeqCst),
            1,
            "no request per pointer move"
        );
        // Another video (different signed plan) forgets the failure and the sheets.
        assert!(cells.decode(&timeline("b"), 1657.0).is_none());
        assert_eq!(fetches.load(Ordering::SeqCst), 2);

        let retrying = counting(&fetches, false, Duration::ZERO);
        retrying.decode(&plan, 10.0);
        retrying.decode(&plan, 10.0);
        assert_eq!(
            fetches.load(Ordering::SeqCst),
            4,
            "retries once the backoff passed"
        );
    }

    fn ready_within<F: Send + 'static>(worker: &SessionPreviewWorker<F>, key: &str) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if worker.drain_ready().iter().any(|(ready, _)| ready == key) {
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        false
    }

    fn storyboard_worker(local_calls: &Arc<AtomicUsize>) -> SessionPreviewWorker<Vec<u8>> {
        let cells = counting(&Arc::new(AtomicUsize::new(0)), true, DEFAULT_RETRY_AFTER);
        let local_calls = Arc::clone(local_calls);
        SessionPreviewWorker::with_hover_decoders(
            Arc::new(|| {}),
            move |_: &Path, _| {
                local_calls.fetch_add(1, Ordering::SeqCst);
                None
            },
            move |timeline, time| cells.decode(timeline, time),
            8,
        )
    }

    #[test]
    fn a_youtube_stream_hover_gets_a_storyboard_frame_and_private_session_drops_it() {
        let local_calls = Arc::new(AtomicUsize::new(0));
        let worker = storyboard_worker(&local_calls);
        let plan = Arc::new(timeline("a"));
        let (_, changed) = worker.set_hover_source(Some(PreviewSource::Storyboard {
            timeline: Arc::clone(&plan),
            private: false,
        }));
        assert!(changed);
        let (key, ready) = worker.request_frame(1660.0);
        let key = key.expect("a storyboard source has preview keys");
        assert!(!ready);
        assert!(ready_within(&worker, &key), "the storyboard cell arrives");
        let frame = worker.frame(&key).expect("cached in memory");
        assert_eq!(red_of(&frame), 160);
        assert_eq!(worker.request_frame(1660.0), (Some(key.clone()), true));
        assert_eq!(
            local_calls.load(Ordering::SeqCst),
            0,
            "never decoded as a file"
        );

        // Entering Private Session is a new source: every cell is dropped.
        let (_, changed) = worker.set_hover_source(Some(PreviewSource::Storyboard {
            timeline: Arc::clone(&plan),
            private: true,
        }));
        assert!(changed);
        assert!(worker.frame(&key).is_none());
        let (private_key, _) = worker.request_frame(1660.0);
        let private_key = private_key.unwrap();
        assert_ne!(private_key, key);
        assert!(ready_within(&worker, &private_key));
        // Leaving Private Session drops what it showed, too.
        worker.set_hover_source(Some(PreviewSource::Storyboard {
            timeline: plan,
            private: false,
        }));
        assert!(worker.frame(&private_key).is_none());
    }

    #[test]
    fn without_a_storyboard_the_hover_stays_timecode_only() {
        let local_calls = Arc::new(AtomicUsize::new(0));
        let worker = storyboard_worker(&local_calls);
        worker.set_hover_source(None);
        assert_eq!(worker.request_frame(1657.0), (None, false));
        let view = crate::seek_details::SeekPreviewView::project_hover(
            true,
            false,
            Some(7200.0),
            &[],
            1657.0 / 7200.0,
            &worker,
        );
        assert!(view.visible);
        assert_eq!(view.time_label, "27:37");
        assert_eq!(view.thumbnail_key, None);
        assert!(!view.thumbnail_ready);
    }
}
