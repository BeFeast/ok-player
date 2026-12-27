//! One replay-cache download that an explicit Save waits for too (#812).
//!
//! The replay cache starts and owns the download. A Save of the same page and selection
//! joins it through [`SharedReplayDownload`] and no second download starts. Each side
//! leaves on its own: a Save that is cancelled gives up its place and the cache does not
//! notice; a cache that stops wanting the download hands it over, with its worker, its
//! events and its files, and the Save alone decides then when it ends.
//!
//! Until the viewer has confirmed a destination the download is the cache's alone: it makes
//! way for playback and stops with the cache, and the Save downloads by itself later. It
//! also does so after any failure that may be the shared download's own.
//!
//! While the cache owns the download only the cache drains its events, and it passes the
//! outcome on once the file has its final place: the Save gets a pinned cache entry, never
//! a path the cache is about to move.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};

use okp_core::media_download::{
    DownloadJobId, DownloadRejection, DownloadedMedia, MediaDownloadEvent, MediaDownloadOutcome,
    MediaDownloadProgress,
};
use okp_core::replay_cache::{PinnedReplayCandidate, ReplayCacheStaging};

use crate::media_download::{DownloadControl, is_certain_to_fail_again};

/// What keeps the bytes of a finished shared download in place while they are exported.
pub(crate) enum SharedSource {
    /// An entry of the replay cache, safe from eviction and Clear while it is pinned.
    Pinned(Box<PinnedReplayCandidate>),
    /// The files of a download the cache gave up. They go when this does.
    Staged { _staging: ReplayCacheStaging },
}

/// How the download ended for the Save.
pub(crate) enum SharedOutcome {
    Completed {
        media: DownloadedMedia,
        source: SharedSource,
    },
    Cancelled,
    Rejected(DownloadRejection),
    Failed {
        message: String,
    },
    /// There is no file, but the Save may get one by itself: the cache has rules, a disk
    /// and pauses of its own.
    DownloadAlone,
}

impl SharedOutcome {
    pub(crate) fn failed(message: String) -> Self {
        if is_certain_to_fail_again(&message) {
            Self::Failed { message }
        } else {
            Self::DownloadAlone
        }
    }
}

/// A download the cache no longer wants. Dropping it ends the download, waits for the
/// worker and removes the files.
pub(crate) struct HandedDownload {
    pub(crate) job_id: DownloadJobId,
    pub(crate) control: Arc<DownloadControl>,
    pub(crate) events: Arc<Mutex<VecDeque<MediaDownloadEvent>>>,
    pub(crate) worker: Option<JoinHandle<()>>,
    /// `None` once the files belong to the outcome.
    pub(crate) staging: Option<ReplayCacheStaging>,
}

impl HandedDownload {
    fn join(&mut self) {
        if let Some(worker) = self.worker.take()
            && worker.thread().id() != thread::current().id()
        {
            let _ = worker.join();
        }
    }

    fn poll(&mut self) -> (Option<MediaDownloadProgress>, Option<SharedOutcome>) {
        let events: Vec<_> = self
            .events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
            .collect();
        let mut latest = None;
        for event in events {
            match event {
                MediaDownloadEvent::Progress(progress) if progress.job_id == self.job_id => {
                    latest = Some(progress);
                }
                MediaDownloadEvent::Terminal { job_id, outcome } if job_id == self.job_id => {
                    self.join();
                    return (latest, Some(self.finish(outcome)));
                }
                _ => {}
            }
        }
        (latest, None)
    }

    fn finish(&mut self, outcome: MediaDownloadOutcome) -> SharedOutcome {
        match outcome {
            // The worker may have finished before it saw the cancellation.
            _ if self.control.is_cancelled() => SharedOutcome::Cancelled,
            MediaDownloadOutcome::Completed(media) => match self.staging.take() {
                Some(staging) => SharedOutcome::Completed {
                    media,
                    source: SharedSource::Staged { _staging: staging },
                },
                None => SharedOutcome::DownloadAlone,
            },
            MediaDownloadOutcome::Cancelled => SharedOutcome::Cancelled,
            MediaDownloadOutcome::Rejected(reason) => SharedOutcome::Rejected(reason),
            MediaDownloadOutcome::Failed { message } => SharedOutcome::failed(message),
        }
    }
}

impl Drop for HandedDownload {
    fn drop(&mut self) {
        self.control.cancel();
        self.join();
    }
}

enum Share {
    /// The cache owns the download and drains its events.
    WithCache {
        progress: Option<MediaDownloadProgress>,
        /// The viewer has chosen where to save.
        confirmed: bool,
    },
    /// The cache gave the download up; the Save drives it.
    Handed(HandedDownload),
    /// The outcome waits for the Save to take it.
    Settled(SharedOutcome),
    /// The Save took the outcome or left.
    Over,
}

fn lock(share: &Mutex<Share>) -> MutexGuard<'_, Share> {
    share.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The Save's place in a download the replay cache started
/// ([`crate::save_video::SessionSaveVideo::prepare_sharing`]). Dropping it gives the place
/// up: the cache keeps its download, and one the cache had given up already ends.
pub struct SharedReplayDownload(Arc<Mutex<Share>>);

impl SharedReplayDownload {
    /// A place in a download, and the cache's end of it.
    pub(crate) fn join() -> (Self, CacheSeat) {
        let share = Arc::new(Mutex::new(Share::WithCache {
            progress: None,
            confirmed: false,
        }));
        (Self(Arc::clone(&share)), CacheSeat(share))
    }

    /// The viewer has chosen where to save: from now on the download goes on for the Save.
    pub(crate) fn confirm(&self) {
        if let Share::WithCache { confirmed, .. } = &mut *lock(&self.0) {
            *confirmed = true;
        }
    }

    /// The latest progress since the last call, and the outcome, given once.
    pub(crate) fn poll(&self) -> (Option<MediaDownloadProgress>, Option<SharedOutcome>) {
        let mut share = lock(&self.0);
        match &mut *share {
            Share::WithCache { progress, .. } => (progress.take(), None),
            Share::Handed(download) => {
                let (progress, outcome) = download.poll();
                if outcome.is_some() {
                    *share = Share::Over;
                }
                (progress, outcome)
            }
            Share::Settled(_) => match std::mem::replace(&mut *share, Share::Over) {
                Share::Settled(outcome) => (None, Some(outcome)),
                _ => (None, None),
            },
            Share::Over => (None, None),
        }
    }

    /// The Save does not want the file any more. A download the cache still wants goes on.
    /// The outcome of [`Self::poll`] is then a cancellation.
    pub(crate) fn cancel(&self) {
        let mut share = lock(&self.0);
        match &*share {
            Share::Handed(download) => {
                download.control.cancel();
            }
            Share::WithCache { .. } | Share::Settled(_) => {
                *share = Share::Settled(SharedOutcome::Cancelled);
            }
            Share::Over => {}
        }
    }
}

impl Drop for SharedReplayDownload {
    fn drop(&mut self) {
        let left = std::mem::replace(&mut *lock(&self.0), Share::Over);
        // Ends a handed-over download, which waits for its worker: not under the lock.
        drop(left);
    }
}

/// The cache's end of a [`SharedReplayDownload`]. Dropping it without an outcome tells the
/// Save to download by itself, so that no path of the cache can leave a Save waiting.
pub(crate) struct CacheSeat(Arc<Mutex<Share>>);

// Without the engine there is no replay cache, only the Save's end.
#[cfg_attr(not(feature = "engine"), allow(dead_code))]
impl CacheSeat {
    /// Whether the Save still waits for this download.
    pub(crate) fn is_wanted(&self) -> bool {
        matches!(&*lock(&self.0), Share::WithCache { .. })
    }

    /// Whether the Save waits for this download and has its destination.
    pub(crate) fn is_confirmed(&self) -> bool {
        matches!(
            &*lock(&self.0),
            Share::WithCache {
                confirmed: true,
                ..
            }
        )
    }

    pub(crate) fn progress(&self, latest: &MediaDownloadProgress) {
        if let Share::WithCache { progress, .. } = &mut *lock(&self.0) {
            *progress = Some(latest.clone());
        }
    }

    pub(crate) fn settle(&self, outcome: SharedOutcome) {
        let mut share = lock(&self.0);
        if matches!(&*share, Share::WithCache { .. }) {
            *share = Share::Settled(outcome);
        }
    }

    /// Leave the download to the Save. If the Save left meanwhile, the download ends.
    pub(crate) fn hand_over(self, download: HandedDownload) {
        let mut share = lock(&self.0);
        if matches!(&*share, Share::WithCache { .. }) {
            *share = Share::Handed(download);
        }
    }
}

impl Drop for CacheSeat {
    fn drop(&mut self) {
        self.settle(SharedOutcome::DownloadAlone);
    }
}

#[cfg(all(test, unix, feature = "engine"))]
mod tests;
