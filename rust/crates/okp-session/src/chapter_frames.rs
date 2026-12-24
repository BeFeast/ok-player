//! On-demand, memory-only page previews. A worker holds only a weak reference
//! to this source's frames. Changing source or entering Private Session drops
//! the destination and prevents stale results from reaching the next panel.
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicBool, Ordering},
};

use okp_core::youtube_storyboard::{ChapterFrame, Storyboard};

use crate::media_download::Notify;

#[derive(Default)]
struct Results {
    images: Mutex<Vec<ChapterFrame>>,
    changed: AtomicBool,
}

impl Results {
    fn publish(&self, frames: Vec<ChapterFrame>) {
        self.images
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend(frames);
        self.changed.store(true, Ordering::Release);
    }
}

#[derive(Default)]
struct Fetch {
    retained: Vec<ChapterFrame>,
    active: Option<Arc<Results>>,
}

pub(crate) struct ChapterFrames {
    notify: Notify,
    board: Option<Storyboard>,
    fetch: Mutex<Fetch>,
}

impl ChapterFrames {
    pub(crate) fn new(notify: Notify) -> Self {
        Self {
            notify,
            board: None,
            fetch: Mutex::default(),
        }
    }

    pub(crate) fn reset(&mut self, board: Option<Storyboard>) {
        self.discard_images();
        self.board = board;
    }

    /// Whether the page's plan for chapter previews is known.
    pub(crate) fn has_plan(&self) -> bool {
        self.board.is_some()
    }

    /// Move the plan, the images and the running worker out, for an open that goes on
    /// with the same page.
    pub(crate) fn take(&mut self) -> Self {
        let empty = Self::new(Arc::clone(&self.notify));
        std::mem::replace(self, empty)
    }

    /// Detach all workers and drop their images on entry to Private Session.
    /// The public page's plan can be used again after privacy ends. Opening
    /// another source calls reset, which also replaces the plan.
    pub(crate) fn discard_images(&mut self) {
        self.fetch = Mutex::default();
    }

    pub(crate) fn changed(&mut self) -> bool {
        self.fetch
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .active
            .as_ref()
            .is_some_and(|r| r.changed.swap(false, Ordering::AcqRel))
    }

    /// Prefer the full replay when it becomes available. Keep any already
    /// visible storyboard frames while the decoder replaces them one by one.
    pub(crate) fn images(&self, has_replay: bool) -> Vec<ChapterFrame> {
        self.images_with(has_replay, |board, sink| {
            let notify = Arc::clone(&self.notify);
            let _ = std::thread::Builder::new()
                .name("okp-chapter-frames".to_owned())
                .spawn(move || {
                    board.fetch(
                        || sink.upgrade().is_some(),
                        |frames| {
                            if let Some(results) = sink.upgrade() {
                                results.publish(frames);
                                notify();
                            }
                        },
                    );
                });
        })
    }

    #[cfg(test)]
    pub(crate) fn retain_for_test(&mut self, frame: ChapterFrame) {
        let fetch = self.fetch.get_mut().unwrap_or_else(|e| e.into_inner());
        fetch.retained.push(frame);
    }

    fn images_with(
        &self,
        has_replay: bool,
        start: impl FnOnce(Storyboard, Weak<Results>),
    ) -> Vec<ChapterFrame> {
        let Some(board) = self.board.as_ref() else {
            return Vec::new();
        };
        let mut fetch = self.fetch.lock().unwrap_or_else(|e| e.into_inner());
        if has_replay {
            // Detach this worker's destination. Even a late response from
            // the old request cannot reach a subsequent fetch.
            if let Some(active) = fetch.active.take() {
                let mut images = active.images.lock().unwrap_or_else(|e| e.into_inner());
                fetch.retained.append(&mut images);
            }
        } else if fetch.active.is_none()
            && let Some(pending) = board.missing_frames(&fetch.retained)
        {
            let results = Arc::new(Results::default());
            start(pending, Arc::downgrade(&results));
            fetch.active = Some(results);
        }
        let mut visible = fetch.retained.clone();
        if let Some(active) = &fetch.active {
            let images = active.images.lock().unwrap_or_else(|e| e.into_inner());
            visible.extend_from_slice(&images);
        }
        visible
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use okp_core::url_resolver::parse_yt_dlp_json;

    fn storyboard() -> Storyboard {
        parse_yt_dlp_json(
            r#"{"url":"https://example.org/talk.mp4","duration":10,
                "chapters":[{"start_time":0},{"start_time":5}],
                "formats":[{"format_id":"sb0","protocol":"mhtml","width":160,"height":90,
                    "columns":5,"rows":1,"fps":0.5,
                    "fragments":[{"url":"https://i.ytimg.com/sb/0123456789a/L0/M0.jpg"}]}]}"#,
            "https://youtu.be/0123456789a",
        )
        .unwrap()
        .storyboard
        .unwrap()
    }

    #[test]
    fn eviction_resumes_missing_previews_without_replacing_visible_frames() {
        let mut frames = ChapterFrames::new(Arc::new(|| {}));
        frames.reset(Some(storyboard()));
        let mut first = Weak::new();
        frames.images_with(false, |_, sink| first = sink);
        let sample = |time| ChapterFrame {
            time,
            jpeg: "AA==".to_owned(),
        };
        first.upgrade().unwrap().publish(vec![sample(0.0)]);
        assert!(frames.changed());
        let no_fetch = |_, _| panic!("unexpected extra fetch");
        assert_eq!(frames.images_with(true, no_fetch), [sample(0.0)]);
        let mut resumed = Weak::new();
        assert_eq!(
            frames.images_with(false, |_, sink| resumed = sink),
            [sample(0.0)]
        );
        let worker = resumed.upgrade().expect("resume after replay eviction");
        assert!(first.upgrade().is_none());
        worker.publish(vec![sample(5.0)]);
        assert!(frames.changed());
        assert_eq!(
            frames.images_with(false, no_fetch),
            [sample(0.0), sample(5.0)]
        );
        frames.images_with(true, no_fetch);
        worker.publish(vec![sample(9.0)]);
        assert!(!frames.changed(), "a detached worker must stay detached");
        assert_eq!(
            frames.images_with(false, no_fetch),
            [sample(0.0), sample(5.0)]
        );
        frames.reset(None);
        assert!(frames.images(false).is_empty());
    }

    #[test]
    fn leaving_private_session_can_refetch_the_public_page_without_reusing_images() {
        let mut frames = ChapterFrames::new(Arc::new(|| panic!("unexpected worker")));
        let board = storyboard();
        frames.reset(Some(board.clone()));
        let sample = |time| ChapterFrame {
            time,
            jpeg: "AA==".to_owned(),
        };
        frames.images_with(false, |_, sink| {
            sink.upgrade().unwrap().publish(vec![sample(0.0)]);
        });
        // Replay has retained the first image. Another is in flight upon eviction.
        assert_eq!(frames.images(true), [sample(0.0)]);
        let mut pending = None;
        frames.images_with(false, |_, sink| pending = sink.upgrade());
        let stale = pending.unwrap();
        stale.publish(vec![sample(5.0)]);
        frames.discard_images();
        stale.publish(vec![sample(0.0)]);
        assert!(!frames.changed());

        // No network request when a local replay is present. Otherwise request
        // both cells afresh, once, even when the panel is queried repeatedly.
        let no_fetch = |_, _| panic!("unexpected fetch");
        assert!(frames.images_with(true, no_fetch).is_empty());
        let mut resumed = None;
        let visible = frames.images_with(false, |plan, sink| {
            assert_eq!(plan, board);
            resumed = sink.upgrade();
        });
        assert!(visible.is_empty());
        let fresh = resumed.expect("resume storyboard after leaving Private Session");
        assert!(frames.images_with(false, no_fetch).is_empty());
        fresh.publish(vec![sample(5.0)]);
        assert_eq!(frames.images_with(false, no_fetch), [sample(5.0)]);

        frames.discard_images();
        frames.reset(None);
        assert!(frames.images_with(false, no_fetch).is_empty());
    }

    #[test]
    fn resetting_a_source_drops_its_frames_and_ignores_late_notifications() {
        let mut frames = ChapterFrames::new(Arc::new(|| panic!("unexpected worker")));
        frames.reset(Some(storyboard()));
        // A local replay already exists. No network worker is needed.
        assert!(
            frames
                .images_with(true, |_, _| panic!("unexpected fetch"))
                .is_empty()
        );

        // Simulate an earlier worker holding its destination across reset.
        let mut sink = Weak::new();
        frames.images_with(false, |_, results| sink = results);
        let pending = sink.upgrade().unwrap();
        pending.publish(vec![ChapterFrame {
            time: 0.0,
            jpeg: "AA==".to_owned(),
        }]);
        assert_eq!(frames.images(false).len(), 1);
        frames.reset(None);
        pending.changed.store(true, Ordering::Release);
        assert!(!frames.changed());
        assert!(frames.images(false).is_empty());
        drop(pending);
        assert!(sink.upgrade().is_none());
    }
}
