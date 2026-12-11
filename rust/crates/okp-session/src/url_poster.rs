//! Background download of the page thumbnail `yt-dlp` reported, into the URL
//! poster cache History looks up ([`okp_core::url_poster`]).
//!
//! One download per original URL at a time and at most [`MAX_IN_FLIGHT`]
//! overall, each bounded in size and time by
//! [`okp_core::url_poster::fetch_thumbnail`]. Nothing is fetched or written in
//! a private session: the flag is checked before the download starts, before
//! the poster is stored, and after, removing a poster written as it flipped.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use okp_core::url_poster;

/// Thumbnail downloads that may run at once.
const MAX_IN_FLIGHT: usize = 2;

pub struct SessionUrlPosters {
    cache_dir: Option<PathBuf>,
    private: Arc<AtomicBool>,
    in_flight: Arc<Mutex<HashSet<String>>>,
    changed: Arc<AtomicBool>,
}

impl SessionUrlPosters {
    pub fn new(cache_dir: Option<PathBuf>) -> Self {
        Self {
            cache_dir,
            private: Arc::new(AtomicBool::new(false)),
            in_flight: Arc::new(Mutex::new(HashSet::new())),
            changed: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn set_private(&self, private: bool) {
        self.private.store(private, Ordering::Release);
    }

    /// Whether a shell should wait for the page thumbnail before trying a fallback.
    pub fn is_fetching(&self, original_url: &str) -> bool {
        lock(&self.in_flight).contains(original_url)
    }

    /// Tell the shell that a cache lookup can now find a newly stored poster.
    pub fn take_changed(&self) -> bool {
        self.changed.swap(false, Ordering::AcqRel)
    }

    /// Store `thumbnail_url` as the poster of `original_url` unless a poster
    /// is already cached. Returns whether a download started.
    pub fn fetch(&self, original_url: &str, thumbnail_url: Option<&str>) -> bool {
        let Some(cache_dir) = self.cache_dir.clone() else {
            return false;
        };
        let Some(thumbnail) = thumbnail_url.and_then(url_poster::fetchable_thumbnail_url) else {
            return false;
        };
        if self.private.load(Ordering::Acquire)
            || url_poster::url_poster_path(&cache_dir, original_url).is_file()
        {
            return false;
        }
        {
            let mut in_flight = lock(&self.in_flight);
            if in_flight.len() >= MAX_IN_FLIGHT || !in_flight.insert(original_url.to_owned()) {
                return false;
            }
        }
        let original = original_url.to_owned();
        let thumbnail = thumbnail.to_owned();
        let private = Arc::clone(&self.private);
        let in_flight = Arc::clone(&self.in_flight);
        let changed = Arc::clone(&self.changed);
        let spawned = thread::Builder::new()
            .name("okp-url-poster".to_owned())
            .spawn({
                let original = original.clone();
                move || {
                    if let Ok(bytes) = url_poster::fetch_thumbnail(&thumbnail)
                        && !private.load(Ordering::Acquire)
                        && let Ok(stored) =
                            url_poster::store_url_poster(&bytes, &cache_dir, &original)
                    {
                        if private.load(Ordering::Acquire) {
                            // The session turned private while the poster was written.
                            let _ = std::fs::remove_file(stored);
                        } else {
                            changed.store(true, Ordering::Release);
                        }
                    }
                    lock(&in_flight).remove(&original);
                }
            });
        if spawned.is_err() {
            lock(&self.in_flight).remove(&original);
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
