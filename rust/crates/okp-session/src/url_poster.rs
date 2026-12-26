//! Playback-time URL poster recovery. History lookup never starts a job.
//! One worker per shared cache key, at most [`MAX_IN_FLIGHT`] per session.
//!
//! A source without a usable page thumbnail gets a frame of its own playback. The
//! shell only says what plays and passes the frames on; which frames are asked for
//! and kept is decided here, for the full session and the GTK shell alike.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use okp_core::playlist::PlaylistItem;
use okp_core::poster_frame::PlaybackPosterSampler;
use okp_core::url_poster;
use okp_mpv::RawScreenshot;

use crate::history::HistoryStore;

/// Thumbnail downloads that may run at once.
const MAX_IN_FLIGHT: usize = 2;

/// Reply ids of poster captures: below the screenshots' own range, above every
/// command id.
const FRAME_REQUEST_ID_BASE: u64 = 1_u64 << 61;

pub struct SessionUrlPosters {
    cache_dir: Option<PathBuf>,
    frame_size: (u32, u32),
    next_frame: AtomicU64,
    state: Arc<Mutex<State>>,
}

/// The online source that shows its own picture now.
pub struct PlayingUrl<'a> {
    /// The address History keeps, not the resolved stream.
    pub url: &'a str,
    /// Changes with every open.
    pub source_generation: u64,
    pub position: Option<f64>,
    pub duration: Option<f64>,
}

#[derive(Default)]
struct State {
    private: bool,
    changed: bool,
    generation: u64,
    in_flight: HashSet<String>,
    /// Downloads whose entry left History meanwhile.
    dropped: HashSet<String>,
    playback: Option<Playback>,
    /// The address and the picture of a page that waits for Play.
    held: Option<(String, Option<String>)>,
}

/// One playback and the frames asked of it.
struct Playback {
    url: String,
    source_generation: u64,
    key: String,
    sampler: PlaybackPosterSampler,
    step: Step,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    /// The cache has not been looked at yet.
    New,
    /// The next frame may be asked for.
    Waiting,
    Capturing(u64),
    /// A worker reads or writes the cache.
    Working(u64),
    Done,
}

impl State {
    fn begin(&mut self, key: &str) -> Option<u64> {
        if self.private
            || self.in_flight.len() >= MAX_IN_FLIGHT
            || !self.in_flight.insert(key.to_owned())
        {
            return None;
        }
        Some(self.generation)
    }

    fn complete(&mut self, key: &str, generation: u64, pending: Option<url_poster::PendingPoster>) {
        let dropped = self.dropped.remove(key);
        // Only the atomic rename needs to be serialized with set_private.
        if self.generation == generation
            && !dropped
            && let Some(poster) = pending
            && poster.publish().is_ok()
        {
            self.changed = true;
            // A frame must not replace the picture the page chose. If that one is
            // black, the cache check of the next playback finds out.
            if let Some(playback) = self.playback.as_mut().filter(|now| now.key == key) {
                playback.step = Step::Done;
            }
        }
        self.in_flight.remove(key);
    }

    /// The playback a worker started for, unless it was replaced, made private or
    /// removed from History since.
    fn working(&mut self, job: u64) -> Option<&mut Playback> {
        self.playback
            .as_mut()
            .filter(|playback| playback.step == Step::Working(job))
    }
}

impl SessionUrlPosters {
    pub fn new(cache_dir: Option<PathBuf>) -> Self {
        Self {
            cache_dir,
            frame_size: url_poster::POSTER_MAX_SIZE,
            next_frame: AtomicU64::new(1),
            state: Arc::default(),
        }
    }

    /// Store captured frames up to this size, for a shell that shows them larger
    /// than page thumbnails.
    #[must_use]
    pub fn with_frame_size(mut self, width: u32, height: u32) -> Self {
        self.frame_size = (width, height);
        self
    }

    /// The application cache directory the posters live under.
    pub fn cache_dir(&self) -> Option<&Path> {
        self.cache_dir.as_deref()
    }

    pub fn set_private(&self, private: bool) {
        let mut state = lock(&self.state);
        if state.private != private {
            state.private = private;
            // A download interrupted by Private stays cancelled after leaving it.
            state.generation = state.generation.wrapping_add(1);
            state.playback = None;
            state.held = None;
        }
    }

    pub fn take_changed(&self) -> bool {
        std::mem::take(&mut lock(&self.state).changed)
    }

    /// [`Self::fetch`] once `original_url` plays: it waits for Play, and may leave no picture
    /// before that. See [`Self::fetch_held`].
    pub fn hold(&self, original_url: &str, thumbnail_url: Option<&str>) {
        let held = (original_url.to_owned(), thumbnail_url.map(str::to_owned));
        lock(&self.state).held = Some(held);
    }

    /// `url` plays now. What was held for another page is over. Returns as [`Self::fetch`].
    pub fn fetch_held(&self, url: &str) -> bool {
        let held = lock(&self.state).held.take();
        held.filter(|(page, _)| page == url)
            .is_some_and(|(_, thumbnail)| self.fetch(url, thumbnail.as_deref()))
    }

    /// Returns whether a cache check or download started.
    pub fn fetch(&self, original_url: &str, thumbnail_url: Option<&str>) -> bool {
        let Some(cache_dir) = self.cache_dir.clone() else {
            return false;
        };
        let Some(request) = url_poster::UrlPosterRequest::new(original_url, thumbnail_url) else {
            return false;
        };
        let key = request.relative_path().to_owned();
        let Some(generation) = lock(&self.state).begin(&key) else {
            return false;
        };
        let state = Arc::clone(&self.state);
        let spawned = thread::Builder::new()
            .name("okp-url-poster".to_owned())
            .spawn(move || {
                let pending = request.prepare(&cache_dir, || lock(&state).generation == generation);
                lock(&state).complete(request.relative_path(), generation, pending);
            });
        if spawned.is_err() {
            lock(&self.state).in_flight.remove(&key);
            return false;
        }
        true
    }
    /// Ask for a frame of `playing` when one is due. Call it on every poll while the
    /// source shows its own picture (`None` otherwise): the page thumbnail goes
    /// first, a usable poster ends it, and the number of frames per open is bounded.
    /// `capture` sends libmpv's `screenshot-raw` without subtitles under the given
    /// reply id. Returns whether it was sent.
    pub fn poll_frame(
        &self,
        playing: Option<PlayingUrl<'_>>,
        capture: impl FnOnce(u64) -> Result<(), String>,
    ) -> bool {
        let (Some(cache_dir), Some(playing)) = (&self.cache_dir, playing) else {
            return false;
        };
        let mut state = lock(&self.state);
        if state.private {
            return false;
        }
        let State {
            in_flight,
            playback,
            ..
        } = &mut *state;
        let same = playback.as_ref().is_some_and(|now| {
            now.source_generation == playing.source_generation && now.url == playing.url
        });
        if !same {
            *playback = None;
        }
        let playback = playback.get_or_insert_with(|| Playback {
            url: playing.url.to_owned(),
            source_generation: playing.source_generation,
            key: url_poster::url_poster_relative_path(playing.url),
            sampler: PlaybackPosterSampler::default(),
            step: Step::New,
        });
        if in_flight.contains(&playback.key) {
            return false;
        }
        let id = FRAME_REQUEST_ID_BASE + self.next_frame.fetch_add(1, Ordering::Relaxed);
        match playback.step {
            Step::New => {
                playback.step = Step::Working(id);
                let (url, cache_dir) = (playback.url.clone(), cache_dir.clone());
                drop(state);
                self.work(id, move |state| {
                    let usable = url_poster::has_usable_poster(&cache_dir, &url);
                    if let Some(playback) = lock(state).working(id) {
                        playback.step = if usable { Step::Done } else { Step::Waiting };
                    }
                });
                false
            }
            Step::Waiting
                if playback
                    .sampler
                    .begin_attempt(playing.position, playing.duration) =>
            {
                playback.step = Step::Capturing(id);
                drop(state);
                if let Err(error) = capture(id) {
                    eprintln!("Failed to start History poster capture: {error}");
                    self.fail_frame(id);
                    return false;
                }
                true
            }
            _ => false,
        }
    }

    /// Take the reply to a poster capture; any other frame comes back.
    pub fn take_frame(&self, request_id: u64, frame: RawScreenshot) -> Option<RawScreenshot> {
        if !is_frame_request(request_id) {
            return Some(frame);
        }
        let mut state = lock(&self.state);
        let Some(playback) = state
            .playback
            .as_mut()
            .filter(|playback| playback.step == Step::Capturing(request_id))
        else {
            return None; // of a source that is gone
        };
        playback.step = Step::Working(request_id);
        let url = playback.url.clone();
        drop(state);
        let (cache_dir, frame_size) = (self.cache_dir.clone()?, self.frame_size);
        self.work(request_id, move |state| {
            if let Err(error) = store_frame(state, request_id, &frame, frame_size, &cache_dir, &url)
            {
                eprintln!("Failed to cache History poster: {error}");
            }
            if let Some(playback) = lock(state).working(request_id) {
                playback.step = Step::Waiting;
            }
        });
        None
    }

    /// A capture failed: the next one is asked for later, within the same bound.
    /// False when the request is not a poster capture.
    pub fn fail_frame(&self, request_id: u64) -> bool {
        if let Some(playback) = lock(&self.state)
            .playback
            .as_mut()
            .filter(|playback| playback.step == Step::Capturing(request_id))
        {
            playback.step = Step::Waiting;
        }
        is_frame_request(request_id)
    }

    /// `source` was removed from `history`: its poster goes too, unless another
    /// entry shows the same picture. Work under way does not bring it back.
    pub fn source_removed(&self, source: &PlaylistItem, history: &HistoryStore) {
        let PlaylistItem::Url(url) = source else {
            return;
        };
        let key = url_poster::url_poster_relative_path(url);
        let shared = history
            .urls()
            .any(|other| url_poster::url_poster_relative_path(&other) == key);
        if shared {
            return;
        }
        let mut state = lock(&self.state);
        if state.in_flight.contains(&key) {
            state.dropped.insert(key.clone());
        }
        if let Some(playback) = state.playback.as_mut().filter(|now| now.key == key) {
            playback.step = Step::Done;
        }
        if let Some(cache_dir) = &self.cache_dir {
            url_poster::remove_url_poster(cache_dir, url);
        }
    }

    /// History was cleared: every URL poster goes.
    pub fn history_cleared(&self) {
        let mut state = lock(&self.state);
        state.dropped = state.in_flight.clone();
        if let Some(playback) = &mut state.playback {
            playback.step = Step::Done;
        }
        if let Some(cache_dir) = &self.cache_dir {
            url_poster::clear_url_posters(cache_dir);
        }
    }

    fn work(&self, job: u64, work: impl FnOnce(&Mutex<State>) + Send + 'static) {
        let state = Arc::clone(&self.state);
        let spawned = thread::Builder::new()
            .name("okp-url-poster".to_owned())
            .spawn(move || work(&state));
        if spawned.is_err()
            && let Some(playback) = lock(&self.state).working(job)
        {
            playback.step = Step::Done;
        }
    }
}

fn is_frame_request(request_id: u64) -> bool {
    (FRAME_REQUEST_ID_BASE..FRAME_REQUEST_ID_BASE << 1).contains(&request_id)
}

/// Keep the frame if it is the best so far. Nothing is written for a frame that is not,
/// nor once the playback is private, replaced or removed from History.
fn store_frame(
    state: &Mutex<State>,
    job: u64,
    frame: &RawScreenshot,
    size: (u32, u32),
    cache_dir: &Path,
    url: &str,
) -> std::io::Result<()> {
    let frame = url_poster::PosterFrame::from_bgr0(
        &frame.bgr0,
        (frame.width, frame.height),
        frame.stride,
        size,
    )?;
    let better = lock(state)
        .working(job)
        .is_some_and(|playback| playback.sampler.is_better(frame.luma));
    if !better {
        return Ok(());
    }
    let staged = frame.stage(cache_dir, url)?;
    let mut state = lock(state);
    if let Some(playback) = state.working(job) {
        let luma = frame.luma;
        staged.publish()?;
        playback.sampler.keep(luma);
        state.changed = true;
    }
    Ok(())
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{Duration, Instant};

    const SHARED: &str = "https://youtu.be/fixture0001?si=old#fragment";
    const WATCH: &str = "https://www.youtube.com/watch?v=fixture0001";

    fn jpeg() -> Vec<u8> {
        let image = image::RgbImage::from_pixel(16, 9, image::Rgb([130, 40, 80]));
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut bytes)
            .encode_image(&image)
            .unwrap();
        bytes
    }

    fn finish(posters: &SessionUrlPosters) {
        let deadline = Instant::now() + crate::WAIT_LIMIT;
        while !lock(&posters.state).in_flight.is_empty() {
            assert!(Instant::now() < deadline, "poster job did not finish");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn playback_reuses_a_legacy_shared_link_offline() {
        let cache = tempfile::tempdir().unwrap();
        let dir = cache.path().join(url_poster::URL_POSTER_DIR);
        fs::create_dir(&dir).unwrap();
        // v2 hash of SHARED, including the original query and fragment.
        let legacy =
            dir.join("url-aaf7cc7848cf77dcb13b82c1d91eaf54d9744d706d6d253774cef84dbdbd08dc.jpg");
        let bytes = jpeg();
        fs::write(&legacy, &bytes).unwrap();
        let posters = SessionUrlPosters::new(Some(cache.path().to_owned()));
        assert!(posters.fetch(SHARED, None));
        finish(&posters);
        let path = url_poster::url_poster_path(cache.path(), WATCH);
        assert_eq!(fs::read(path).unwrap(), bytes);
        assert_eq!(fs::read(legacy).unwrap(), bytes);
    }

    #[test]
    fn concurrent_aliases_share_a_slot_and_private_invalidates_pending_work() {
        let cache = tempfile::tempdir().unwrap();
        let posters = SessionUrlPosters::new(Some(cache.path().to_owned()));
        let request = url_poster::UrlPosterRequest::new(SHARED, None).unwrap();
        let key = request.relative_path();
        let generation = lock(&posters.state).begin(key).unwrap();
        assert!(!posters.fetch(WATCH, None));
        let other = url_poster::url_poster_relative_path("https://youtu.be/fixture0002");
        assert!(lock(&posters.state).begin(&other).is_some());
        assert!(!posters.fetch("https://youtu.be/fixture0003", None));
        lock(&posters.state).complete(&other, generation, None);

        let legacy = url_poster::url_poster_relative_path_at(SHARED, 1).unwrap();
        let dir = cache.path().join(url_poster::URL_POSTER_DIR);
        fs::create_dir(&dir).unwrap();
        fs::write(cache.path().join(legacy), jpeg()).unwrap();
        let pending = request.prepare(cache.path(), || true).unwrap();
        posters.set_private(true);
        assert!(!posters.fetch("https://youtu.be/fixture0003", None));
        posters.set_private(false);
        lock(&posters.state).complete(key, generation, Some(pending));
        assert!(!cache.path().join(key).exists());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        assert!(posters.fetch(SHARED, None));
        finish(&posters);
        assert!(cache.path().join(key).is_file());
    }

    const CLIP: &str = "https://example.com/clip.mp4";

    fn frame(luma: u8) -> RawScreenshot {
        RawScreenshot {
            width: 32,
            height: 18,
            stride: 128,
            bgr0: vec![luma; 128 * 18],
        }
    }

    fn at(url: &str, source_generation: u64, position: f64) -> Option<PlayingUrl<'_>> {
        Some(PlayingUrl {
            url,
            source_generation,
            position: Some(position),
            duration: Some(3600.0),
        })
    }

    /// Wait for the worker of the current playback, if one runs.
    fn settle(posters: &SessionUrlPosters) {
        let deadline = Instant::now() + crate::WAIT_LIMIT;
        while matches!(
            lock(&posters.state).playback.as_ref().map(|now| now.step),
            Some(Step::Working(_))
        ) {
            assert!(Instant::now() < deadline, "poster worker did not finish");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Poll like a shell and return the id of the frame asked for.
    fn ask(posters: &SessionUrlPosters, playing: Option<PlayingUrl<'_>>) -> Option<u64> {
        let mut asked = None;
        posters.poll_frame(playing, |id| {
            asked = Some(id);
            Ok(())
        });
        settle(posters);
        asked
    }

    /// Open `url` and pass the cache check.
    fn open(posters: &SessionUrlPosters, url: &str, source_generation: u64) {
        assert_eq!(ask(posters, at(url, source_generation, 0.0)), None);
    }

    fn answer(posters: &SessionUrlPosters, id: u64, luma: u8) {
        assert!(posters.take_frame(id, frame(luma)).is_none());
        settle(posters);
    }

    fn stored_luma(cache: &Path, url: &str) -> Option<u8> {
        let bytes = fs::read(url_poster::url_poster_path(cache, url)).ok()?;
        Some(image::load_from_memory(&bytes).unwrap().to_luma8()[(8, 8)][0])
    }

    fn files(root: &Path) -> usize {
        fs::read_dir(root).map_or(0, |entries| {
            entries
                .flatten()
                .map(|entry| match entry.file_type().unwrap().is_dir() {
                    true => 1 + files(&entry.path()),
                    false => 1,
                })
                .sum()
        })
    }

    #[test]
    fn a_black_opening_waits_for_a_lit_frame_of_the_same_playback() {
        let cache = tempfile::tempdir().unwrap();
        let posters = SessionUrlPosters::new(Some(cache.path().to_owned()));
        open(&posters, CLIP, 1);
        let first = ask(&posters, at(CLIP, 1, 0.0)).unwrap();
        assert_eq!(ask(&posters, at(CLIP, 1, 9.0)), None, "one at a time");
        answer(&posters, first, 0);
        assert_eq!(stored_luma(cache.path(), CLIP), None, "black is no poster");
        assert!(!posters.take_changed());
        assert_eq!(ask(&posters, at(CLIP, 1, 1.0)), None, "too early");

        let dim = ask(&posters, at(CLIP, 1, 3.0)).unwrap();
        answer(&posters, dim, 30);
        assert!(stored_luma(cache.path(), CLIP).unwrap().abs_diff(30) < 4);
        assert!(posters.take_changed());
        let lit = ask(&posters, at(CLIP, 1, 10.0)).unwrap();
        answer(&posters, lit, 180);
        assert!(stored_luma(cache.path(), CLIP).unwrap().abs_diff(180) < 4);
        assert_eq!(ask(&posters, at(CLIP, 1, 900.0)), None, "lit: done");

        // The next open finds the poster and asks for nothing.
        open(&posters, CLIP, 2);
        assert_eq!(ask(&posters, at(CLIP, 2, 0.0)), None);
    }

    #[test]
    fn a_black_poster_of_an_earlier_version_is_replaced() {
        let cache = tempfile::tempdir().unwrap();
        let black = url_poster::PosterFrame::from_bgr0(&frame(0).bgr0, (32, 18), 128, (640, 360));
        black
            .unwrap()
            .stage(cache.path(), CLIP)
            .unwrap()
            .publish()
            .unwrap();
        let posters = SessionUrlPosters::new(Some(cache.path().to_owned()));
        open(&posters, CLIP, 1);
        let id = ask(&posters, at(CLIP, 1, 0.0)).unwrap();
        answer(&posters, id, 180);
        assert!(stored_luma(cache.path(), CLIP).unwrap() > 170);
    }

    #[test]
    fn a_failed_capture_or_write_is_tried_again_later() {
        let cache = tempfile::tempdir().unwrap();
        let posters = SessionUrlPosters::new(Some(cache.path().to_owned()));
        open(&posters, CLIP, 1);
        // The command is refused, then its reply is an error, then the cache is not writable.
        assert!(!posters.poll_frame(at(CLIP, 1, 0.0), |_| Err("busy".to_owned())));
        assert_eq!(ask(&posters, at(CLIP, 1, 0.5)), None, "no hot loop");
        let id = ask(&posters, at(CLIP, 1, 3.0)).unwrap();
        assert!(posters.fail_frame(id));
        let blocker = cache.path().join(url_poster::URL_POSTER_DIR);
        fs::write(&blocker, b"a file, not a directory").unwrap();
        let id = ask(&posters, at(CLIP, 1, 10.0)).unwrap();
        answer(&posters, id, 180);
        fs::remove_file(&blocker).unwrap();
        // The lost frame did not count as stored.
        let id = ask(&posters, at(CLIP, 1, 30.0)).unwrap();
        answer(&posters, id, 180);
        assert!(stored_luma(cache.path(), CLIP).is_some());
    }

    #[test]
    fn attempts_run_out_until_the_address_is_opened_again() {
        let cache = tempfile::tempdir().unwrap();
        let posters = SessionUrlPosters::new(Some(cache.path().to_owned()));
        open(&posters, CLIP, 1);
        let mut asked = 0;
        for second in 0..3600 {
            if let Some(id) = ask(&posters, at(CLIP, 1, f64::from(second))) {
                asked += 1;
                assert!(posters.fail_frame(id));
                // A moment without a picture does not start the count again.
                assert_eq!(ask(&posters, None), None);
            }
        }
        assert_eq!(asked, PlaybackPosterSampler::MAX_ATTEMPTS);
        assert_eq!(files(cache.path()), 0);
        open(&posters, CLIP, 2);
        assert!(ask(&posters, at(CLIP, 2, 0.0)).is_some());
    }

    #[test]
    fn a_private_session_asks_for_no_frame_and_writes_no_file() {
        let cache = tempfile::tempdir().unwrap();
        let posters = SessionUrlPosters::new(Some(cache.path().to_owned()));
        posters.set_private(true);
        open(&posters, CLIP, 1);
        assert_eq!(ask(&posters, at(CLIP, 1, 0.0)), None);
        // Private turned on while a frame was on its way.
        posters.set_private(false);
        open(&posters, CLIP, 1);
        let id = ask(&posters, at(CLIP, 1, 0.0)).unwrap();
        posters.set_private(true);
        answer(&posters, id, 180);
        posters.set_private(false);
        assert_eq!(files(cache.path()), 0);
    }

    #[test]
    fn a_late_frame_never_becomes_the_poster_of_the_next_source() {
        let cache = tempfile::tempdir().unwrap();
        let posters = SessionUrlPosters::new(Some(cache.path().to_owned()));
        let next = "https://example.com/next.mp4";
        open(&posters, CLIP, 1);
        let late = ask(&posters, at(CLIP, 1, 0.0)).unwrap();
        open(&posters, next, 2);
        answer(&posters, late, 180);
        assert_eq!(files(cache.path()), 0);
        assert!(ask(&posters, at(next, 2, 0.0)).is_some());
        // Replies to other commands are not touched.
        assert!(posters.take_frame(7, frame(1)).is_some());
        assert!(!posters.fail_frame(7) && !posters.fail_frame(1 << 62));
    }

    fn listed(urls: &[&str]) -> HistoryStore {
        let mut history = HistoryStore::in_memory();
        for url in urls {
            history.record_source_opened(
                &PlaylistItem::Url((*url).to_owned()),
                Some(100.0),
                false,
                okp_core::nfo_metadata::HistoryTitleUpdate::Preserve,
            );
        }
        history
    }

    #[test]
    fn a_poster_leaves_with_the_last_entry_that_shows_it() {
        let cache = tempfile::tempdir().unwrap();
        let posters = SessionUrlPosters::new(Some(cache.path().to_owned()));
        let store = |url| url_poster::store_url_poster(&jpeg(), cache.path(), url).unwrap();
        let (video, clip) = (store(WATCH), store(CLIP));
        let item = |url: &str| PlaylistItem::Url(url.to_owned());
        posters.source_removed(&item(SHARED), &listed(&[WATCH, CLIP]));
        assert!(video.is_file(), "another link of the same video is listed");
        posters.source_removed(&item(WATCH), &listed(&[CLIP]));
        assert!(!video.exists() && clip.is_file());
        store(WATCH);
        posters.history_cleared();
        assert!(!video.exists() && !clip.exists());
    }

    #[test]
    fn work_under_way_does_not_bring_a_removed_poster_back() {
        let cache = tempfile::tempdir().unwrap();
        let posters = SessionUrlPosters::new(Some(cache.path().to_owned()));
        for clear in [false, true] {
            let generation = 1 + u64::from(clear);
            let remove = || match clear {
                true => posters.history_cleared(),
                false => posters.source_removed(&PlaylistItem::Url(CLIP.to_owned()), &listed(&[])),
            };
            open(&posters, CLIP, generation);
            let id = ask(&posters, at(CLIP, generation, 0.0)).unwrap();
            remove();
            answer(&posters, id, 180);
            assert_eq!(ask(&posters, at(CLIP, generation, 60.0)), None);

            let key = url_poster::url_poster_relative_path(CLIP);
            let download = lock(&posters.state).begin(&key).unwrap();
            let staged =
                url_poster::PosterFrame::from_bgr0(&frame(180).bgr0, (32, 18), 128, (640, 360));
            let staged = staged.unwrap().stage(cache.path(), CLIP).unwrap();
            remove();
            lock(&posters.state).complete(&key, download, Some(staged));
            assert_eq!(stored_luma(cache.path(), CLIP), None);
        }
    }

    #[test]
    fn a_page_thumbnail_goes_before_a_frame_and_is_not_replaced_by_one() {
        let cache = tempfile::tempdir().unwrap();
        let posters = SessionUrlPosters::new(Some(cache.path().to_owned()));
        let key = url_poster::url_poster_relative_path(CLIP);
        open(&posters, CLIP, 1);
        let download = lock(&posters.state).begin(&key).unwrap();
        assert_eq!(ask(&posters, at(CLIP, 1, 0.0)), None);
        let staged = url_poster::PosterFrame::from_bgr0(&frame(90).bgr0, (32, 18), 128, (640, 360));
        let staged = staged.unwrap().stage(cache.path(), CLIP).unwrap();
        lock(&posters.state).complete(&key, download, Some(staged));
        assert_eq!(ask(&posters, at(CLIP, 1, 60.0)), None);
        assert!(stored_luma(cache.path(), CLIP).unwrap().abs_diff(90) < 4);
    }

    #[test]
    fn the_thumbnail_of_a_waiting_page_is_fetched_when_that_page_plays() {
        let cache = tempfile::tempdir().unwrap();
        let posters = SessionUrlPosters::new(Some(cache.path().to_owned()));
        let dir = cache.path().join(url_poster::URL_POSTER_DIR);
        fs::create_dir(&dir).unwrap();
        // What a fetch of SHARED finds and stores for WATCH.
        let legacy =
            dir.join("url-aaf7cc7848cf77dcb13b82c1d91eaf54d9744d706d6d253774cef84dbdbd08dc.jpg");
        fs::write(&legacy, jpeg()).unwrap();
        let stored = || url_poster::url_poster_path(cache.path(), WATCH).exists();
        posters.hold(SHARED, None);
        finish(&posters);
        assert!(!stored(), "it waits");
        posters.hold(SHARED, Some("https://127.0.0.1:9/picture.jpg")); // nobody is there
        assert!(!posters.fetch_held(CLIP), "another page plays instead");
        posters.fetch_held(SHARED);
        finish(&posters);
        assert!(!stored());
        posters.hold(SHARED, None);
        posters.set_private(true);
        posters.set_private(false);
        posters.fetch_held(SHARED);
        finish(&posters);
        assert!(!stored());

        posters.hold(SHARED, None);
        posters.fetch_held(SHARED);
        finish(&posters);
        assert!(stored());
    }
}
