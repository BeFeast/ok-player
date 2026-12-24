//! The queue handoff between two starts for a shell that drives its own engine
//! (the GTK shell, #993): what a normal quit leaves of Up Next, and what the next
//! start without a file brings back.
//!
//! A shell over [`crate::Session`] gets this from the session. Here the shell says
//! how it was started ([`ShellQueueResume::launch`]), when its player can take
//! media ([`ShellQueueResume::player_ready`]) and that something else was opened
//! ([`ShellQueueResume::cancel`]); it loads what [`ShellQueueResume::take`] returns
//! paused, and reports its front queue when it closes
//! ([`ShellQueueResume::quit`]). The document and its rules are
//! [`okp_core::queue_resume`]'s. Reads and writes of the queue run on threads of
//! their own: the media may be on a sleeping or disconnected volume.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use okp_core::media_lanes::MediaLane;
use okp_core::playlist::PlaylistItem;
use okp_core::queue_resume::{self, ResumeQueue};

use crate::playlist::SessionPlaylist;

/// The queue in front when the shell closes.
pub struct FrontQueue<'a> {
    pub playlist: &'a SessionPlaylist,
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
        let list = front.playlist.list();
        if !front.resume_enabled
            || front.playlist.is_kept_from_next_start()
            || front.playlist.is_opening()
            || front.source.is_none()
            || front.source != list.current()
        {
            return None;
        }
        let queue = ResumeQueue::capture(list, front.position.or(self.opening_at)?)?;
        // Nothing can authorize a Jellyfin stream for the next start yet, and no
        // other item may stand in for the current one.
        (!queue.current_is_jellyfin()).then(|| queue.in_lane(front.lane))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use okp_core::playlist::Playlist;
    use std::fs;

    struct Profile {
        dir: tempfile::TempDir,
        items: Vec<PlaylistItem>,
    }

    impl Profile {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let items = ["a.mkv", "b.mkv", "c.mkv"].map(|name| {
                let path = dir.path().join(name);
                fs::write(&path, b"media").unwrap();
                PlaylistItem::Local(path)
            });
            Self {
                dir,
                items: items.to_vec(),
            }
        }

        fn queue(&self) -> SessionPlaylist {
            Playlist::from_items(self.items.clone(), Some(&self.items[1]), false).into()
        }

        fn started(&self, explicit: bool, private: bool, resume: bool) -> ShellQueueResume {
            let mut resumed = ShellQueueResume::default();
            resumed.launch(Some(self.dir.path()), explicit, private, resume);
            resumed.player_ready();
            resumed
        }

        fn quit(&self, playlist: &SessionPlaylist, change: impl FnOnce(&mut FrontQueue<'_>)) {
            let mut shell = self.started(true, false, true);
            let mut front = FrontQueue {
                playlist,
                lane: MediaLane::Video,
                source: playlist.list().current(),
                position: Some(77.0),
                private_session: false,
                resume_enabled: true,
            };
            change(&mut front);
            if let Some(worker) = shell.quit(&front, crate::WAIT_LIMIT) {
                worker.join().unwrap();
            }
        }

        fn saved(&self) -> bool {
            queue_resume::may_have_pending_queue(self.dir.path())
        }
    }

    fn read(shell: &mut ShellQueueResume) -> Option<ResumeQueue> {
        let deadline = Instant::now() + crate::WAIT_LIMIT;
        while shell.pending.is_some() && Instant::now() < deadline {
            if let Some(queue) = shell.take() {
                return Some(queue);
            }
            thread::sleep(Duration::from_millis(2));
        }
        None
    }

    #[test]
    fn a_quit_leaves_the_front_queue_for_one_plain_start() {
        let profile = Profile::new();
        profile.quit(&profile.queue(), |front| front.lane = MediaLane::Music);

        let queue = read(&mut profile.started(false, false, true)).expect("the saved queue");
        assert_eq!((queue.index, queue.position), (1, 77.0));
        assert_eq!(queue.lane(), MediaLane::Music);
        assert!(read(&mut profile.started(false, false, true)).is_none());
    }

    #[test]
    fn a_playlist_file_that_leads_through_the_folder_above_comes_back() {
        let profile = Profile::new();
        let lists = profile.dir.path().join("lists");
        fs::create_dir(&lists).unwrap();
        let file = lists.join("album.m3u");
        fs::write(&file, "#EXTM3U\n../a.mkv\n../b.mkv\n../gone/d.mkv\n").unwrap();
        let items = crate::playlist::read_m3u(&file).unwrap();
        let playlist = Playlist::from_items(items.clone(), Some(&items[1]), false).into();
        profile.quit(&playlist, |_| {});

        let queue = read(&mut profile.started(false, false, true)).expect("the saved queue");
        assert_eq!(queue.index, 1);
        assert_eq!(
            queue.entries,
            ["a.mkv", "b.mkv", "gone/d.mkv"]
                .map(|name| queue_resume::Entry::Local(profile.dir.path().join(name)))
        );
    }

    #[test]
    fn a_private_a_switched_off_and_a_closed_player_leave_nothing() {
        let profile = Profile::new();
        let queue = profile.queue();
        profile.quit(&queue, |front| front.private_session = true);
        assert!(!profile.saved());
        profile.quit(&queue, |front| front.resume_enabled = false);
        assert!(!profile.saved());
        profile.quit(&queue, |front| front.source = None);
        assert!(!profile.saved());
        profile.quit(&queue, |_| {});
        assert!(profile.saved());
    }

    #[test]
    fn a_private_queue_stays_private_after_the_session_ends_until_a_new_open() {
        let profile = Profile::new();
        let mut queue = profile.queue();
        queue.private_session_changed(true);
        queue.private_session_changed(false);
        profile.quit(&queue, |_| {});
        assert!(!profile.saved());
        queue.new_queue_opened(false);
        profile.quit(&queue, |_| {});
        assert!(profile.saved());
    }

    #[test]
    fn a_start_with_something_to_open_or_resume_off_drops_the_queue() {
        for (explicit, resume) in [(true, true), (false, false)] {
            let profile = Profile::new();
            profile.quit(&profile.queue(), |_| {});
            assert!(read(&mut profile.started(explicit, false, resume)).is_none());
            assert!(!profile.saved());
        }
    }

    #[test]
    fn a_queue_that_was_not_shown_yet_survives_a_quick_close_but_not_another_open() {
        let profile = Profile::new();
        profile.quit(&profile.queue(), |_| {});
        let empty = SessionPlaylist::default();
        let idle = FrontQueue {
            playlist: &empty,
            lane: MediaLane::Video,
            source: None,
            position: None,
            private_session: false,
            resume_enabled: true,
        };
        let mut shell = profile.started(false, false, true);
        shell
            .quit(&idle, crate::WAIT_LIMIT)
            .expect("the queue is written again")
            .join()
            .unwrap();
        assert!(profile.saved());

        for forget in [ShellQueueResume::cancel, ShellQueueResume::discard_unread] {
            profile.quit(&profile.queue(), |_| {});
            let mut shell = profile.started(false, false, true);
            forget(&mut shell);
            assert!(shell.take().is_none());
            assert!(shell.quit(&idle, crate::WAIT_LIMIT).is_none());
            assert!(!profile.saved());
        }
    }

    #[test]
    fn a_write_after_the_grace_period_publishes_nothing() {
        let profile = Profile::new();
        let queue = profile.queue();
        let front = FrontQueue {
            playlist: &queue,
            lane: MediaLane::Video,
            source: queue.list().current(),
            position: Some(1.0),
            private_session: false,
            resume_enabled: true,
        };
        let mut shell = profile.started(false, false, true);
        shell
            .quit(&front, Duration::ZERO)
            .expect("a writer")
            .join()
            .unwrap();
        assert!(!profile.saved());
    }

    #[test]
    fn a_damaged_document_or_a_missing_current_file_starts_empty() {
        let profile = Profile::new();
        fs::write(profile.dir.path().join("queue-resume.json"), b"{broken").unwrap();
        assert!(read(&mut profile.started(false, false, true)).is_none());
        assert!(!profile.saved());

        profile.quit(&profile.queue(), |_| {});
        fs::remove_file(profile.dir.path().join("b.mkv")).unwrap();
        assert!(read(&mut profile.started(false, false, true)).is_none());
    }
}
