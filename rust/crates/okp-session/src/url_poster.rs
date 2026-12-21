//! Playback-time URL poster recovery. History lookup never starts a job.
//! One worker per shared cache key, at most [`MAX_IN_FLIGHT`] per session.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;

use okp_core::url_poster;

/// Thumbnail downloads that may run at once.
const MAX_IN_FLIGHT: usize = 2;

pub struct SessionUrlPosters {
    cache_dir: Option<PathBuf>,
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    private: bool,
    changed: bool,
    generation: u64,
    in_flight: HashSet<String>,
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
        // Only the atomic rename needs to be serialized with set_private.
        if self.generation == generation
            && let Some(poster) = pending
        {
            self.changed |= poster.publish().is_ok();
        }
        self.in_flight.remove(key);
    }
}

impl SessionUrlPosters {
    pub fn new(cache_dir: Option<PathBuf>) -> Self {
        Self {
            cache_dir,
            state: Arc::default(),
        }
    }

    pub fn set_private(&self, private: bool) {
        let mut state = lock(&self.state);
        if state.private != private {
            state.private = private;
            // A download interrupted by Private stays cancelled after leaving it.
            state.generation = state.generation.wrapping_add(1);
        }
    }

    /// A shell can wait for a matching page thumbnail before trying a fallback.
    pub fn is_fetching(&self, original_url: &str) -> bool {
        lock(&self.state)
            .in_flight
            .contains(&url_poster::url_poster_relative_path(original_url))
    }

    pub fn take_changed(&self) -> bool {
        std::mem::take(&mut lock(&self.state).changed)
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
        // The job syncs the poster to disk, which took over 5 s on a busy host.
        let deadline = Instant::now() + Duration::from_secs(60);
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
}
