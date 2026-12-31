//! [`okp_core::queue_handoff`] for a shell that holds a
//! [`SessionPlaylist`](crate::playlist::SessionPlaylist): its queue is
//! [`for_next_start`](crate::playlist::SessionPlaylist::for_next_start).

pub use okp_core::queue_handoff::{Answered, FrontQueue, JellyfinRows, ShellQueueResume};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playlist::SessionPlaylist;
    use okp_core::media_lanes::MediaLane;
    use okp_core::playlist::{Playlist, PlaylistItem};
    use okp_core::queue_resume::{self, ResumeQueue};
    use std::fs;
    use std::thread;
    use std::time::{Duration, Instant};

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
                playlist: playlist.for_next_start(),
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
        while shell.is_reading() && Instant::now() < deadline {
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
    fn private_local_queue_returns_without_retiring_the_source() {
        let profile = Profile::new();
        let mut queue = profile.queue();
        let mut shell = profile.started(true, false, true);
        assert!(shell.hold_local(&FrontQueue {
            playlist: queue.for_next_start(),
            lane: MediaLane::Video,
            source: queue.list().current(),
            position: Some(20.0),
            private_session: false,
            resume_enabled: true,
        }));
        shell.set_private(true);
        queue.private_session_changed(true);
        queue.clear_queue();
        assert!(!shell.returns_local());
        shell.set_private(false);
        let returned = shell
            .take_public_local()
            .expect("the public Up Next list returns");
        assert_eq!(returned.position, 20.0);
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
            playlist: empty.for_next_start(),
            lane: MediaLane::Video,
            source: None,
            position: None,
            private_session: false,
            resume_enabled: true,
        };
        let mut shell = profile.started(false, false, true);
        // It was not read yet and stays, or was read and is written again.
        if let Some(writer) = shell.quit(&idle, crate::WAIT_LIMIT) {
            writer.join().unwrap();
        }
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
            playlist: queue.for_next_start(),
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
