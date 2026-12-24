//! The queue handoff between two starts for a shell that drives its own engine
//! (the GTK shell, #993, and the Windows shell through `okp-ffi`, #1476): what a
//! normal quit leaves of Up Next, and what the next start without a file brings back.
//!
//! A shell over `okp_session::Session` gets this from the session. Here the shell says
//! how it was started ([`ShellQueueResume::launch`]), when its player can take
//! media ([`ShellQueueResume::player_ready`]) and that something else was opened
//! ([`ShellQueueResume::cancel`]); it loads what [`ShellQueueResume::take`] returns
//! paused, and reports its front queue when it closes
//! ([`ShellQueueResume::quit`]). The document and its rules are
//! [`crate::queue_resume`]'s. Reads and writes of the queue run on threads of
//! their own: the media may be on a sleeping or disconnected volume.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::media_lanes::MediaLane;
use crate::playlist::{Playlist, PlaylistItem};
use crate::queue_resume::{self, ResumeQueue};

/// The queue in front when the shell closes.
pub struct FrontQueue<'a> {
    /// `None` when the next start must not bring this queue back: it was played in
    /// a private session, something in it was forgotten, or another open replaces it.
    pub playlist: Option<&'a Playlist>,
    pub lane: MediaLane,
    /// What the engine is opening or playing; `None` when idle or failed.
    pub source: Option<&'a PlaylistItem>,
    /// Seconds into `source`, once it has loaded.
    pub position: Option<f64>,
    pub private_session: bool,
    pub resume_enabled: bool,
}

/// One shell process' side of the handoff.
#[derive(Debug, Default)]
pub struct ShellQueueResume {
    profile: Option<PathBuf>,
    pending: Option<Receiver<ResumeQueue>>,
    ready: bool,
    /// Where the restored item starts, for a quit before it has loaded.
    opening_at: Option<f64>,
}

impl ShellQueueResume {
    /// The process started. `explicit` says it was started with something to
    /// open, even if that turns out to be unusable: such a start opens that and
    /// drops the saved queue, and so does a switched-off resume setting. A
    /// private session neither reads nor drops it.
    pub fn launch(
        &mut self,
        profile: Option<&Path>,
        explicit: bool,
        private_session: bool,
        resume_enabled: bool,
    ) {
        self.cancel();
        self.profile = profile.map(Path::to_owned);
        if private_session {
            return;
        }
        if explicit || !resume_enabled {
            self.clear();
            return;
        }
        // Claimed here, so that a slow reader never takes a later quit's queue.
        // Without a saved queue this is one failed lookup and no thread.
        let Some(Ok(Some(claim))) = self.profile.as_deref().map(queue_resume::claim) else {
            return;
        };
        let (send, receive) = mpsc::channel();
        let reader = thread::Builder::new()
            .name("queue-resume".into())
            .spawn(move || {
                if let Ok(Some(queue)) = claim.read() {
                    let _ = send.send(queue);
                }
            });
        self.pending = reader.is_ok().then_some(receive);
    }

    /// The player can take media now.
    pub fn player_ready(&mut self) {
        self.ready = true;
    }

    /// Something else was opened, closed or asked for: nothing comes back.
    pub fn cancel(&mut self) {
        self.pending = None;
        self.opening_at = None;
    }

    /// History was cleared or something was removed from it. A queue that is
    /// still being read may hold it, so that queue does not come back.
    pub fn discard_unread(&mut self) {
        self.pending = None;
    }

    /// The saved queue, once, when it was read and the player is ready. The
    /// caller loads its current item paused, or drops the queue.
    pub fn take(&mut self) -> Option<ResumeQueue> {
        if !self.ready {
            return None;
        }
        match self.pending.as_ref()?.try_recv() {
            Err(TryRecvError::Empty) => None,
            result => {
                self.pending = None;
                result.ok()
            }
        }
    }

    /// Whether a saved queue may still come back: [`Self::take`] is worth asking again.
    #[must_use]
    pub fn is_reading(&self) -> bool {
        self.pending.is_some()
    }

    /// The taken queue is loading, `position` seconds into its current item.
    pub fn restoring(&mut self, position: f64) {
        self.opening_at = Some(position);
    }

    fn clear(&self) {
        if let Some(profile) = &self.profile
            && let Err(error) = queue_resume::clear(profile)
        {
            eprintln!("Could not drop the saved queue: {}", error.kind());
        }
    }

    /// The shell closes: keep `front` for the next start, or make sure nothing
    /// comes back. Returns the thread that writes, which publishes nothing once
    /// `grace` has passed.
    pub fn quit(&mut self, front: &FrontQueue<'_>, grace: Duration) -> Option<JoinHandle<()>> {
        let pending = self.pending.take();
        if front.private_session {
            return None;
        }
        let profile = self.profile.clone()?;
        let deadline = Instant::now() + grace;
        let queue = self.capture(front);
        // Closed before the queue of the last start was on screen: keep it.
        let unread = pending.filter(|_| front.source.is_none() && front.resume_enabled);
        if queue.is_none() && unread.is_none() {
            self.clear();
            return None;
        }
        thread::Builder::new()
            .name("queue-quit".into())
            .spawn(move || {
                let Some(queue) =
                    queue.or_else(|| unread.and_then(|read| read.recv_timeout(grace).ok()))
                else {
                    return;
                };
                let saved = queue_resume::prepare(&profile, &queue).and_then(|prepared| {
                    if Instant::now() < deadline {
                        prepared.commit()
                    } else {
                        Err(std::io::ErrorKind::TimedOut.into())
                    }
                });
                if let Err(error) = saved {
                    eprintln!("Could not keep the queue: {}", error.kind());
                }
            })
            .ok()
    }

    fn capture(&self, front: &FrontQueue<'_>) -> Option<ResumeQueue> {
        let list = front.playlist?;
        if !front.resume_enabled || front.source.is_none() || front.source != list.current() {
            return None;
        }
        let queue = ResumeQueue::capture(list, front.position.or(self.opening_at)?)?;
        // Nothing can authorize a Jellyfin stream for the next start yet, and no
        // other item may stand in for the current one.
        (!queue.current_is_jellyfin()).then(|| queue.in_lane(front.lane))
    }
}
