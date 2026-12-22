//! An opt-in, one-launch handoff of the primary queue. The profile
//! claim and final rename belong to the session. Only a worker probes media,
//! which may be on a sleeping or disconnected volume.
use super::*;
use okp_core::queue_resume::{self, ResumeQueue};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

/// Upper bound on preparing `queue-resume.json` during quit. Long enough to
/// survive local `sync_all()` / journal flush contention on busy disks, while
/// still bounding shutdown if the current media file sits on a sleeping or
/// disconnected volume.
pub(super) const QUIT_SAVE_TIMEOUT: Duration = Duration::from_millis(1_500);

/// Fresh, profile-bound authorization for persisted Jellyfin queue entries.
/// Returns one fresh `okpjellyfin://` stream URI per requested reference (in
/// order, with unavailable rows marked unavailable), or `None` when signed out,
/// in private mode, or the active profile does not match.
///
/// The session reads it when it restores the queue, not when the read
/// starts. Without one, a queue whose current row is a Jellyfin item stays
/// saved and waits for it; any other queue restores with its Jellyfin rows
/// marked unavailable, and those rows are saved again on the next quit.
pub type JellyfinAuthorizer =
    Arc<dyn Fn(&[queue_resume::JellyfinRef]) -> Option<Vec<String>> + Send + Sync>;

pub(super) enum Read {
    /// A claimed, validated queue. Jellyfin rows still need a decision.
    Queue(ResumeQueue),
    /// The queue was put back on disk to wait for an authorizer.
    Kept(ResumeQueue),
    /// `streams` is `None` when the active client refused the rows.
    Authorized {
        queue: ResumeQueue,
        streams: Option<Vec<String>>,
    },
}

fn authorize(authorizer: &JellyfinAuthorizer, queue: &ResumeQueue) -> Option<Vec<String>> {
    let refs = queue.jellyfin_refs();
    authorizer(&refs).filter(|streams| {
        streams.len() == refs.len()
            && streams
                .iter()
                .all(|url| okp_core::jellyfin::is_direct_play(url))
    })
}

#[derive(Default)]
pub(super) struct Relaunch {
    profile: Option<PathBuf>,
    attempted: bool,
    pending: Option<Receiver<Read>>,
    authorizer: Option<JellyfinAuthorizer>,
    signal: Option<Arc<Signal>>,
    // A queue whose current Jellyfin row waits for an authorizer. Its
    // document is back on disk, so a quit in the meantime keeps it.
    held: Option<ResumeQueue>,
    // The claimed document is being put back while Jellyfin rows authorize.
    authorizing: bool,
    // Bumped under its lock when a new open replaces a waiting queue. A
    // worker publishes the put-back document under the same lock only if
    // the count is unchanged, so a replaced queue cannot reappear on disk.
    superseded: Arc<Mutex<u64>>,
    generation: u64,
    // `QUIT_SAVE_TIMEOUT`, unless a test lifted it.
    quit_save_timeout: Duration,
    // Only a successful new open may release a forgotten queue.
    forgotten: bool,
    pub(super) privacy_serial: u64,
    pub(super) public_scan: bool,
}

impl Relaunch {
    pub(super) fn new(settings: Option<&SettingsStore>) -> Self {
        Self {
            profile: settings.and_then(|s| s.path().parent()).map(Path::to_owned),
            quit_save_timeout: QUIT_SAVE_TIMEOUT,
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(super) fn reading(&self) -> bool {
        self.pending.is_some()
    }

    #[cfg(test)]
    pub(super) fn holding(&self) -> bool {
        self.held.is_some()
    }

    pub(super) fn start_read(&mut self) -> mpsc::Sender<Read> {
        let (send, receive) = mpsc::channel();
        self.pending = Some(receive);
        send
    }

    pub(super) fn cancel(&mut self) {
        self.attempted = true;
        self.pending = None;
        self.held = None;
        self.authorizing = false;
        self.generation = self.generation.wrapping_add(1);
    }

    /// A new open replaces a queue that was waiting for an authorizer, so
    /// the document put back for it must not come back on the next launch.
    pub(super) fn supersede(&mut self) {
        let waiting = self.waits_for_jellyfin();
        self.cancel();
        if waiting {
            let mut superseded = lock(&self.superseded);
            *superseded = superseded.wrapping_add(1);
            if let Some(profile) = &self.profile {
                let _ = queue_resume::clear(profile);
            }
        }
    }

    /// A quit must not discard a queue that waits for Jellyfin authorization.
    fn waits_for_jellyfin(&self) -> bool {
        self.held.is_some() || self.authorizing
    }

    fn clear_kept(&self) {
        if let Some(profile) = &self.profile {
            let _ = queue_resume::clear(profile);
        }
    }

    pub(super) fn discard(&mut self) {
        self.cancel();
        if let Some(profile) = &self.profile {
            let _ = queue_resume::clear(profile);
        }
    }
}

impl State {
    pub(super) fn new_queue_open(&mut self, result: &DispatchResult) {
        let private = self.history.is_private();
        let public_scan = !private && matches!(result, DispatchResult::Applied {});
        if public_scan && !self.relaunch.public_scan && self.playlist.is_guest() {
            self.playlist.discard_pending_additions();
        }
        self.relaunch.public_scan = public_scan;
        if matches!(result, DispatchResult::Accepted { .. }) {
            self.playlist.set_guest(private);
            self.relaunch.forgotten = false;
        } else if private && matches!(result, DispatchResult::Applied {}) {
            self.playlist.set_guest(true);
        }
        self.sync_url_privacy();
    }

    pub(super) fn history_relaunch_boundary(&mut self, action: &HistoryAction) {
        match action {
            HistoryAction::SetPrivate { enabled } if *enabled != self.history.is_private() => {
                // An off-thread link validation may finish on the other side
                // of the privacy boundary. Invalidate it without joining it.
                self.user_open_serial = self.user_open_serial.wrapping_add(1);
                self.relaunch.privacy_serial = self.user_open_serial;
                if *enabled {
                    self.relaunch.cancel();
                    self.playlist.set_guest(true);
                    if !self.playlist.list().is_empty()
                        && let Some(playlist) = self.playlist.take_changed()
                    {
                        self.queue.set_playlist(playlist);
                    }
                }
            }
            HistoryAction::Clear {} => {
                self.relaunch.discard();
                self.relaunch.forgotten = true;
            }
            HistoryAction::Remove { source } | HistoryAction::CommitTrashed { source } => {
                self.relaunch.discard();
                if self.playlist.is_reading()
                    || queue_resume::contains_source(self.playlist.list(), &source.to_item())
                {
                    self.relaunch.forgotten = true;
                }
            }
            _ => return,
        }
        self.relaunch.public_scan = false;
    }

    pub(super) fn begin_relaunch(&mut self, signal: Arc<Signal>) -> DispatchResult {
        if self.relaunch.attempted
            || !self.history.can_resume()
            || self.machine.machine().snapshot().source.is_some()
            || self.playlist.is_reading()
        {
            return DispatchResult::NoOp {};
        }
        self.relaunch.attempted = true;
        let Some(profile) = &self.relaunch.profile else {
            return DispatchResult::NoOp {};
        };
        let Ok(Some(claim)) = queue_resume::claim(profile) else {
            return DispatchResult::NoOp {};
        };
        let send = self.relaunch.start_read();
        self.relaunch.signal = Some(Arc::clone(&signal));
        let result = thread::Builder::new()
            .name("queue-resume".into())
            .spawn(move || {
                if let Ok(Some(queue)) = claim.read() {
                    let _ = send.send(Read::Queue(queue));
                }
                drop(send);
                signal.notify();
            });
        if result.is_err() {
            self.relaunch.cancel();
            return rejected(RejectReason::Unavailable);
        }
        DispatchResult::Applied {}
    }

    fn can_restore(&self) -> bool {
        self.history.can_resume()
            && self.machine.machine().snapshot().source.is_none()
            && !self.playlist.is_reading()
    }

    pub(super) fn poll_relaunch(&mut self, engine: &dyn Engine) {
        let Some(read) = &self.relaunch.pending else {
            return;
        };
        let result = read.try_recv();
        if matches!(result, Err(TryRecvError::Empty)) {
            return;
        }
        self.relaunch.pending = None;
        self.relaunch.authorizing = false;
        match result {
            Ok(Read::Queue(queue)) => {
                if !self.can_restore() {
                    return;
                }
                if !queue.has_jellyfin() {
                    self.restore_queue(engine, queue, Vec::new());
                } else if self.relaunch.authorizer.is_none() && !queue.current_is_jellyfin() {
                    // Nothing can authorize the Jellyfin rows yet, but the
                    // current row does not need them. Keep them as unavailable
                    // rows; the next quit saves their references again.
                    let rows = queue.unavailable_jellyfin_rows();
                    self.restore_queue(engine, queue, rows);
                } else {
                    self.authorize_queue(queue);
                }
            }
            Ok(Read::Kept(queue)) => {
                if self.can_restore() {
                    self.relaunch.held = Some(queue);
                }
            }
            Ok(Read::Authorized { queue, streams }) => {
                // The decision is made: the document put back while waiting
                // is consumed, as a read without Jellyfin rows would be.
                self.relaunch.clear_kept();
                if !self.can_restore() {
                    return;
                }
                // Signed out or another profile: the rows stay, unavailable.
                // An unavailable current row starts nothing.
                let streams = streams.unwrap_or_else(|| queue.unavailable_jellyfin_rows());
                self.restore_queue(engine, queue, streams);
            }
            Err(_) => {}
        }
    }

    /// Put the claimed document back before any network access, then ask the
    /// authorizer installed now (or wait for one). A quit meanwhile keeps it.
    fn authorize_queue(&mut self, queue: ResumeQueue) {
        let Some(signal) = self.relaunch.signal.clone() else {
            return;
        };
        let profile = self.relaunch.profile.clone();
        let authorizer = self.relaunch.authorizer.clone();
        let superseded = Arc::clone(&self.relaunch.superseded);
        let count = *lock(&superseded);
        let send = self.relaunch.start_read();
        self.relaunch.authorizing = true;
        let waiting = queue.clone();
        let result = thread::Builder::new()
            .name("queue-resume-auth".into())
            .spawn(move || {
                // Probe and write outside the lock; publish under it.
                if let Some(profile) = &profile
                    && let Ok(prepared) = queue_resume::prepare(profile, &queue)
                {
                    let superseded = lock(&superseded);
                    if *superseded == count {
                        let _ = prepared.commit_if_absent();
                    }
                }
                let read = match authorizer {
                    Some(authorizer) => Read::Authorized {
                        streams: authorize(&authorizer, &queue),
                        queue,
                    },
                    None => Read::Kept(queue),
                };
                let _ = send.send(read);
                signal.notify();
            });
        if result.is_err() {
            self.relaunch.pending = None;
            self.relaunch.authorizing = false;
            self.relaunch.held = Some(waiting);
        }
    }

    fn restore_queue(&mut self, engine: &dyn Engine, queue: ResumeQueue, streams: Vec<String>) {
        let Some(current) = queue.current_source(&streams) else {
            return;
        };
        let command = Command::Open {
            source: MediaSource::from_item(&current),
            resume_from: Some(queue.position),
            audio_track: None,
            subtitle_track: None,
        };
        let result = self.forward_load(
            engine,
            &command,
            HistoryOpenIntent::Automatic,
            None,
            true,
            None,
        );
        if matches!(result, DispatchResult::Accepted { .. }) {
            self.history.defer_restored_open();
            self.playlist.restored(queue, streams, &self.history);
        }
    }

    fn capture_queue(&self) -> Option<(PathBuf, ResumeQueue)> {
        let player = self.machine.machine();
        let current = player.snapshot();
        let list = self.playlist.list();
        if !self.history.can_resume()
            || self.relaunch.forgotten
            || self.playlist.is_guest()
            || !player.status().is_active()
            || self.playlist.is_opening()
            || current.source.as_ref() != list.current()
        {
            return None;
        }
        Some((
            self.relaunch.profile.clone()?,
            ResumeQueue::capture(list, current.time_pos?)?,
        ))
    }
}

impl Session {
    /// Provide fresh, profile-bound authorization for persisted Jellyfin queue
    /// entries on relaunch. Install it once the client is signed in or known
    /// to be signed out. It may arrive after `RestoreQueue`: a queue waiting
    /// for it then restores, as long as nothing else was opened meanwhile.
    pub fn set_jellyfin_authorizer(&self, authorizer: Option<JellyfinAuthorizer>) {
        let mut state = lock(&self.shared.state);
        state.relaunch.authorizer = authorizer.clone();
        let Some(authorizer) = authorizer else {
            return;
        };
        if !state.can_restore() {
            return;
        }
        let Some(queue) = state.relaunch.held.take() else {
            return;
        };
        let send = state.relaunch.start_read();
        state.relaunch.authorizing = true;
        let signal = Arc::clone(&self.shared.signal);
        let waiting = queue.clone();
        let result = thread::Builder::new()
            .name("queue-resume-auth".into())
            .spawn(move || {
                let streams = authorize(&authorizer, &queue);
                let _ = send.send(Read::Authorized { queue, streams });
                signal.notify();
            });
        if result.is_err() {
            state.relaunch.pending = None;
            state.relaunch.authorizing = false;
            state.relaunch.held = Some(waiting);
        }
    }

    /// Replace `QUIT_SAVE_TIMEOUT` for a test that quits and expects its queue
    /// back: a disk busy with other work can take longer than the real bound to
    /// sync the document. Returns the bound it replaced. Absent from application
    /// builds.
    #[cfg(any(test, feature = "loopback-fixtures"))]
    #[doc(hidden)]
    pub fn set_quit_save_timeout(&self, timeout: Duration) -> Duration {
        std::mem::replace(
            &mut lock(&self.shared.state).relaunch.quit_save_timeout,
            timeout,
        )
    }

    pub(super) fn close_for_quit(&self) -> DispatchResult {
        self.close_preparing(queue_resume::prepare)
    }

    pub(super) fn close_preparing(
        &self,
        prepare: impl FnOnce(&Path, &ResumeQueue) -> std::io::Result<queue_resume::PreparedSave>
        + Send
        + 'static,
    ) -> DispatchResult {
        let engine = &*self.shared.engine;
        let (capture, generation, timeout, result) = {
            let mut state = lock(&self.shared.state);
            let waiting = state.relaunch.waits_for_jellyfin();
            state.relaunch.cancel();
            state.refresh(engine, Instant::now());
            let capture = state.capture_queue();
            // A replacement owns the final rename. Leave any pending document
            // in place until commit, even if the worker fails or times out.
            // A queue put back for Jellyfin authorization stays for the next
            // launch.
            let result = state.dispatch_player_with_resume(
                engine,
                &Command::Close {},
                capture.is_some() || waiting,
            );
            (
                capture,
                state.relaunch.generation,
                state.relaunch.quit_save_timeout,
                result,
            )
        };
        self.shared.signal.notify();
        let Some((profile, queue)) = capture else {
            return result;
        };
        // Never join an unresponsive media read, or hold the state lock while
        // waiting for the worker. A cancelled or late save cannot be published.
        let (send, receive) = mpsc::channel();
        let _ = thread::Builder::new()
            .name("queue-quit".into())
            .spawn(move || {
                let _ = send.send(prepare(&profile, &queue));
            });
        if let Ok(Ok(prepared)) = receive.recv_timeout(timeout) {
            let state = lock(&self.shared.state);
            if state.relaunch.generation == generation && prepared.commit().is_err() {
                return rejected(RejectReason::Unavailable);
            }
        } else {
            return rejected(RejectReason::Unavailable);
        }
        result
    }
}
