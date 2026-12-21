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
const QUIT_SAVE_TIMEOUT: Duration = Duration::from_millis(1_500);

/// Fresh, profile-bound authorization for persisted Jellyfin queue entries.
/// Returns one fresh `okpjellyfin://` stream URI per requested reference (in
/// order, with unavailable rows marked unavailable), or `None` when signed out,
/// in private mode, or the active profile does not match.
pub type JellyfinAuthorizer =
    Arc<dyn Fn(&[queue_resume::JellyfinRef]) -> Option<Vec<String>> + Send + Sync>;

pub(super) struct PendingRestore {
    pub(super) queue: ResumeQueue,
    pub(super) jellyfin_streams: Vec<String>,
}

#[derive(Default)]
pub(super) struct Relaunch {
    profile: Option<PathBuf>,
    attempted: bool,
    pending: Option<Receiver<PendingRestore>>,
    authorizer: Option<JellyfinAuthorizer>,
    generation: u64,
    // Only a successful new open may release a forgotten queue.
    forgotten: bool,
    pub(super) privacy_serial: u64,
    pub(super) public_scan: bool,
}

impl Relaunch {
    pub(super) fn new(settings: Option<&SettingsStore>) -> Self {
        Self {
            profile: settings.and_then(|s| s.path().parent()).map(Path::to_owned),
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(super) fn reading(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn start_read(&mut self) -> mpsc::Sender<PendingRestore> {
        let (send, receive) = mpsc::channel();
        self.pending = Some(receive);
        send
    }

    pub(super) fn cancel(&mut self) {
        self.attempted = true;
        self.pending = None;
        self.generation = self.generation.wrapping_add(1);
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
        let authorizer = self.relaunch.authorizer.clone();
        let result = thread::Builder::new()
            .name("queue-resume".into())
            .spawn(move || {
                if let Ok(Some(queue)) = claim.read() {
                    let jellyfin_refs = queue.jellyfin_refs();
                    let jellyfin_streams = if jellyfin_refs.is_empty() {
                        Some(Vec::new())
                    } else {
                        authorizer
                            .as_ref()
                            .and_then(|auth| auth(&jellyfin_refs))
                            .filter(|streams| {
                                streams.len() == jellyfin_refs.len()
                                    && streams
                                        .iter()
                                        .all(|url| okp_core::jellyfin::is_direct_play(url))
                            })
                    };
                    if let Some(jellyfin_streams) = jellyfin_streams {
                        let _ = send.send(PendingRestore {
                            queue,
                            jellyfin_streams,
                        });
                    }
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

    pub(super) fn poll_relaunch(&mut self, engine: &dyn Engine) {
        let Some(read) = &self.relaunch.pending else {
            return;
        };
        let result = read.try_recv();
        if matches!(result, Err(TryRecvError::Empty)) {
            return;
        }
        self.relaunch.pending = None;
        let Ok(PendingRestore {
            queue,
            jellyfin_streams,
        }) = result
        else {
            return;
        };
        if !self.history.can_resume()
            || self.machine.machine().snapshot().source.is_some()
            || self.playlist.is_reading()
        {
            return;
        }
        let Some(current) = queue.current_source(&jellyfin_streams) else {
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
            self.playlist
                .restored(queue, jellyfin_streams, &self.history);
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
    /// entries on relaunch.
    pub fn set_jellyfin_authorizer(&self, authorizer: Option<JellyfinAuthorizer>) {
        lock(&self.shared.state).relaunch.authorizer = authorizer;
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
        let (capture, generation, result) = {
            let mut state = lock(&self.shared.state);
            state.relaunch.cancel();
            state.refresh(engine, Instant::now());
            let capture = state.capture_queue();
            // A replacement owns the final rename. Leave any pending document
            // in place until commit, even if the worker fails or times out.
            let result =
                state.dispatch_player_with_resume(engine, &Command::Close {}, capture.is_some());
            (capture, state.relaunch.generation, result)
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
        if let Ok(Ok(prepared)) = receive.recv_timeout(QUIT_SAVE_TIMEOUT) {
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
