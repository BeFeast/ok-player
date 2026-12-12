//! On-demand, memory-only page previews. A worker holds only a weak reference
//! to this source's frames. Changing source or entering Private Session drops
//! the destination and prevents stale results from reaching the next panel.
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicBool, Ordering},
};

use okp_core::youtube_storyboard::{ChapterFrame, Storyboard};

use crate::media_download::Notify;

#[derive(Default)]
struct Results {
    images: Mutex<Vec<ChapterFrame>>,
    changed: AtomicBool,
    stop: AtomicBool,
}

pub(crate) struct ChapterFrames {
    notify: Notify,
    board: Option<Storyboard>,
    results: OnceLock<Arc<Results>>,
}

impl ChapterFrames {
    pub(crate) fn new(notify: Notify) -> Self {
        Self {
            notify,
            board: None,
            results: OnceLock::new(),
        }
    }

    pub(crate) fn reset(&mut self, board: Option<Storyboard>) {
        self.results.take();
        self.board = board;
    }

    pub(crate) fn changed(&self) -> bool {
        self.results
            .get()
            .is_some_and(|r| r.changed.swap(false, Ordering::AcqRel))
    }

    /// Prefer the full replay when it becomes available. Keep any already
    /// visible storyboard frames while the decoder replaces them one by one.
    pub(crate) fn images(&self, has_replay: bool) -> Vec<ChapterFrame> {
        let Some(board) = self.board.as_ref() else {
            return Vec::new();
        };
        if has_replay {
            let Some(results) = self.results.get() else {
                return Vec::new();
            };
            results.stop.store(true, Ordering::Release);
        }
        let results = self.results.get_or_init(|| {
            let results = Arc::new(Results::default());
            let sink = Arc::downgrade(&results);
            let notify = Arc::clone(&self.notify);
            let board = board.clone();
            let _ = std::thread::Builder::new()
                .name("okp-chapter-frames".to_owned())
                .spawn(move || {
                    board.fetch(
                        || {
                            sink.upgrade()
                                .is_some_and(|r| !r.stop.load(Ordering::Acquire))
                        },
                        |frames| {
                            if let Some(results) = sink.upgrade() {
                                results
                                    .images
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .extend(frames);
                                results.changed.store(true, Ordering::Release);
                                notify();
                            }
                        },
                    );
                });
            results
        });
        results
            .images
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use okp_core::url_resolver::parse_yt_dlp_json;

    #[test]
    fn resetting_a_source_drops_its_frames_and_ignores_late_notifications() {
        let board = parse_yt_dlp_json(
            r#"{"url":"https://example.org/talk.mp4","duration":10,
                "chapters":[{"start_time":0}],
                "formats":[{"format_id":"sb0","protocol":"mhtml","width":160,"height":90,
                    "columns":5,"rows":1,"fps":0.5,
                    "fragments":[{"url":"https://i.ytimg.com/sb/0123456789a/L0/M0.jpg"}]}]}"#,
            "https://youtu.be/0123456789a",
        )
        .unwrap()
        .storyboard
        .unwrap();
        let mut frames = ChapterFrames::new(Arc::new(|| panic!("unexpected worker")));
        frames.reset(Some(board));
        // A local replay already exists. No network worker is needed.
        assert!(frames.images(true).is_empty());
        assert!(frames.results.get().is_none());

        // Simulate an earlier worker holding its destination across reset.
        let pending = Arc::new(Results::default());
        pending.images.lock().unwrap().push(ChapterFrame {
            time: 0.0,
            jpeg: "AA==".to_owned(),
        });
        assert!(frames.results.set(Arc::clone(&pending)).is_ok());
        assert_eq!(frames.images(false).len(), 1);
        frames.reset(None);
        pending.changed.store(true, Ordering::Release);
        assert!(!frames.changed());
        assert!(frames.images(false).is_empty());
        assert!(frames.results.get().is_none());
    }
}
