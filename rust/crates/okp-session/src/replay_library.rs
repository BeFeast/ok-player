//! Background coordination shared by the native engine session and the Linux shell.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, sync_channel};
use std::thread;
use std::time::{Duration, Instant};

use okp_core::replay_cache::ReplayCache;
use okp_core::replay_library::{
    Client, Error, Metadata, ProgressCursor, ProgressJournal, SavedProgress, Video, VideoId,
    WatchTime, milliseconds,
};
use okp_core::url_resolver::ResolvedUrlStream;

const SYNC_INTERVAL: Duration = Duration::from_secs(12);
const RETRY_INTERVAL: Duration = Duration::from_secs(5);
const PENDING_LIMIT: usize = 12;
const PENDING_TIMEOUT: Duration = Duration::from_secs(30 * 60);

#[derive(Default)]
pub struct ReplayLibrary {
    enabled: Option<(String, String)>,
    client: Option<Client>,
    cancelled: Arc<AtomicBool>,
    private: bool,
    worker: Option<Receiver<Reply>>,
    worker_video: Option<VideoId>,
    worker_cancel: Option<Arc<AtomicBool>>,
    videos: Vec<Video>,
    refresh_at: Option<Instant>,
    journal_retry_at: Option<Instant>,
    active: Option<Watching>,
    pending: VecDeque<Watching>,
    private_generation: Option<u64>,
    actions: VecDeque<(VideoId, Action)>,
    action_worker: Option<Receiver<Reply>>,
    deleting: Option<VideoId>,
    upload_worker: Option<UploadWork>,
    upload_retry: HashMap<VideoId, UploadRetry>,
    notice: Option<&'static str>,
    delete_marker: Option<PathBuf>,
    interrupted_delete: bool,
    progress_file: Option<PathBuf>,
    retained: ProgressJournal,
    deleted: HashSet<VideoId>,
    refused: HashSet<VideoId>,
    cleared: HashSet<VideoId>,
    resolved: Option<ResolvedMetadata>,
}

struct ResolvedMetadata {
    generation: u64,
    id: VideoId,
    metadata: Metadata,
    height: Option<u64>,
    format: Option<String>,
}

#[derive(Clone)]
struct Watching {
    id: VideoId,
    generation: u64,
    origin_generation: u64,
    cancelled: Arc<AtomicBool>,
    clock: WatchTime,
    sampled_at: Instant,
    eligible: bool,
    has_played: bool,
    position: Option<u64>,
    last_sync: Option<Instant>,
    synced_position: Option<u64>,
    cursor: Option<ProgressCursor>,
    deferred: bool,
    last_played_ms: Option<u64>,
    preview: okp_core::watch_activity::PreviewGuard,
    approached: Option<(u64, u64)>,
    completed: bool,
    playing: bool,
    metadata: Metadata,
    height: Option<u64>,
    format: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayOpenCause {
    User,
    Automatic,
    Fallback,
}

impl From<okp_core::history::HistoryOpenIntent> for ReplayOpenCause {
    fn from(intent: okp_core::history::HistoryOpenIntent) -> Self {
        if intent == okp_core::history::HistoryOpenIntent::Explicit {
            Self::User
        } else {
            Self::Automatic
        }
    }
}

#[derive(Clone, Copy)]
pub enum Action {
    Save,
    Delete,
}

enum Reply {
    Collection(Vec<Video>),
    Journal(SavedProgress, Option<Video>),
    Video(Video, u64, Option<u64>, Option<ProgressCursor>, bool),
    Refused(VideoId, u64),
    Missing(VideoId, u64),
    Saved(Video),
    Deleted(VideoId),
    Unavailable,
    ActionFailed,
    Unchanged,
}

struct UploadWork {
    id: VideoId,
    cancel: Arc<AtomicBool>,
    reply: Option<Receiver<Result<Option<Video>, Error>>>,
}

#[derive(Default)]
struct UploadRetry {
    attempts: u8,
    next: Option<Instant>,
    stopped: bool,
}

impl UploadRetry {
    fn allowed(&self, now: Instant) -> bool {
        !self.stopped && self.next.is_none_or(|when| now >= when)
    }

    fn finished(&mut self, now: Instant, result: &Result<Option<Video>, Error>) {
        match result {
            Ok(None) => self.next = Some(now + Duration::from_secs(10)),
            Ok(Some(_)) => self.stopped = true,
            Err(Error::Unavailable | Error::Status(409 | 429 | 500..=506 | 508..=599)) => {
                self.attempts += 1;
                self.stopped = self.attempts >= 4;
                self.next = Some(now + Duration::from_secs(15 << self.attempts));
            }
            Err(_) => self.stopped = true,
        }
    }
}

fn take_reply<T>(worker: &mut Option<Receiver<T>>) -> Option<T> {
    match worker.as_ref()?.try_recv() {
        Ok(reply) => {
            *worker = None;
            Some(reply)
        }
        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
            *worker = None;
            None
        }
        Err(std::sync::mpsc::TryRecvError::Empty) => None,
    }
}

fn spawn<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<Receiver<T>> {
    let (send, receive) = sync_channel(1);
    thread::Builder::new()
        .name("okp-replay-library".to_owned())
        .spawn(move || {
            let _ = send.send(work());
        })
        .ok()?;
    Some(receive)
}

pub struct Sample<'a> {
    pub generation: u64,
    pub url: Option<&'a str>,
    pub position: Option<f64>,
    pub duration: Option<f64>,
    /// Playing with a seekable timeline, without a stall.
    pub playing: bool,
    pub excluded: bool,
}

impl ReplayLibrary {
    pub fn load_settings(&mut self, config_dir: &Path) {
        #[derive(serde::Deserialize)]
        struct Connection {
            address: String,
            device_token: String,
        }
        self.progress_file = Some(config_dir.join("replay-library-positions.json"));
        let delete_marker = config_dir.join("replay-library-delete-pending");
        self.interrupted_delete = std::fs::remove_file(&delete_marker).is_ok();
        self.delete_marker = Some(delete_marker);
        if !self.private {
            self.restore_progress();
        }
        let path = config_dir.join("replay-library.json");
        let Ok(file) = std::fs::File::open(path) else {
            return;
        };
        let Ok(metadata) = file.metadata() else {
            return;
        };
        if !metadata.is_file() || metadata.len() > 16 * 1024 {
            return;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o077 != 0 {
                return;
            }
        }
        if let Ok(connection) =
            serde_json::from_reader::<_, Connection>(std::io::Read::take(file, 16 * 1024))
        {
            self.configure(connection.address, connection.device_token);
        }
    }

    pub fn configure(&mut self, address: String, token: String) {
        self.cancelled.store(true, Ordering::Release);
        self.worker = None;
        self.worker_video = None;
        if let Some(cancel) = self.worker_cancel.take() {
            cancel.store(true, Ordering::Release);
        }
        self.cancel_upload();
        self.active = None;
        self.pending.clear();
        self.videos.clear();
        self.refresh_at = None;
        self.journal_retry_at = None;
        self.actions.clear();
        self.action_worker = None;
        self.deleting = None;
        self.upload_worker = None;
        self.upload_retry.clear();
        self.notice = None;
        self.enabled = Some((address, token));
        self.retained = ProgressJournal::default();
        self.deleted.clear();
        self.refused.clear();
        self.cleared.clear();
        if !self.private {
            self.restore_progress();
        }
        self.reconnect();
    }

    fn restore_progress(&mut self) {
        #[derive(serde::Deserialize)]
        struct JournalAddress {
            address: String,
        }
        let saved_address = || {
            use std::io::Read;
            let file = std::fs::File::open(self.progress_file.as_ref()?).ok()?;
            serde_json::from_reader::<_, JournalAddress>(file.take(64 * 1024))
                .ok()
                .map(|journal| journal.address)
        };
        let address = self
            .enabled
            .as_ref()
            .map(|(address, _)| address.clone())
            .or_else(saved_address);
        if let Some(address) = address {
            self.retained = ProgressJournal::open(self.progress_file.clone(), &address);
        }
    }

    fn retain_position(&mut self, active: &Watching) {
        let Some((cursor, position)) = active.cursor.zip(active.position) else {
            return;
        };
        if Some(position) == active.synced_position && !active.playing {
            self.retained.forget(&active.id);
            return;
        }
        self.retained.remember(SavedProgress {
            id: active.id.clone(),
            cursor,
            position,
        });
    }

    pub fn begin_open(&mut self, url: &str, cause: ReplayOpenCause) {
        if cause == ReplayOpenCause::User
            && let Some(id) = VideoId::from_url(url)
            && self.deleting.as_ref() != Some(&id)
            && !self
                .actions
                .iter()
                .any(|(pending, action)| *pending == id && matches!(action, Action::Delete))
        {
            self.deleted.remove(&id);
            self.refused.remove(&id);
            self.cleared.remove(&id);
            self.upload_retry.remove(&id);
        }
    }

    #[cfg(feature = "loopback-fixtures")]
    pub fn configure_loopback_fixture(
        &mut self,
        address: String,
        token: String,
    ) -> Result<(), Error> {
        self.configure(address.clone(), token.clone());
        self.client = Some(
            Client::for_loopback_fixture(&address, &token)?
                .with_cancellation(self.cancelled.clone()),
        );
        Ok(())
    }

    fn reconnect(&mut self) {
        self.cancelled = Arc::new(AtomicBool::new(self.private));
        self.client = self
            .enabled
            .as_ref()
            .filter(|_| !self.private)
            .and_then(|(url, token)| Client::new(url, token, self.cancelled.clone()).ok());
    }

    pub fn set_private(&mut self, enabled: bool, generation: u64) {
        if self.private == enabled {
            return;
        }
        self.private = enabled;
        if enabled {
            self.private_generation = Some(generation);
            self.resolved = None;
            self.cancelled.store(true, Ordering::Release);
            self.worker = None;
            self.worker_video = None;
            if let Some(cancel) = self.worker_cancel.take() {
                cancel.store(true, Ordering::Release);
            }
            self.cancel_upload();
            self.active = None;
            self.pending.clear();
            self.videos.clear();
            self.actions.clear();
            self.action_worker = None;
            self.deleting = None;
            self.upload_worker = None;
            self.upload_retry.clear();
            self.notice = None;
            self.refresh_at = None;
            self.client = None;
        } else {
            self.reconnect();
        }
    }

    #[cfg(feature = "loopback-fixtures")]
    pub fn fixture_watches(&self, url: &str) -> bool {
        let id = VideoId::from_url(url);
        self.active
            .as_ref()
            .is_some_and(|active| Some(&active.id) == id.as_ref())
    }

    pub fn remember_metadata(
        &mut self,
        generation: u64,
        stream: &ResolvedUrlStream,
        format: Option<&str>,
    ) {
        if self.client.is_some()
            && stream.is_youtube_vod()
            && let Some(id) = VideoId::from_url(&stream.original_url)
        {
            self.resolved = Some(ResolvedMetadata {
                generation,
                id,
                metadata: Metadata::from_stream(stream),
                height: stream.video_height,
                format: format.map(str::to_owned),
            });
        }
    }

    pub fn video(&self, url: &str) -> Option<&Video> {
        let id = VideoId::from_url(url)?;
        self.videos.iter().find(|video| video.id == id)
    }

    pub fn finished(&mut self, generation: u64) {
        if let Some(active) = self
            .active
            .as_mut()
            .filter(|active| active.generation == generation)
        {
            active.position = Some(0);
            active.completed = true;
            active.last_sync = None;
        }
    }

    pub fn clear_history(&mut self, generation: u64, current_url: Option<&str>) {
        self.cancel_upload();
        if let Some(cancel) = &self.worker_cancel {
            cancel.store(true, Ordering::Release);
        }
        if let Some(id) = current_url.and_then(VideoId::from_url) {
            self.cleared.insert(id);
        }
        self.cleared.extend(
            self.active
                .iter()
                .chain(self.pending.iter())
                .map(|active| active.id.clone()),
        );
        self.retained.clear();
        for watch in self.active.iter().chain(self.pending.iter()) {
            watch.cancelled.store(true, Ordering::Release);
        }
        self.active = None;
        self.pending.clear();
        self.private_generation = Some(generation);
    }

    pub fn forget_history(&mut self, url: &str, current_generation: Option<u64>) {
        let Some(id) = VideoId::from_url(url) else {
            return;
        };
        self.retained.forget_from_disk(&id);
        for watch in self
            .active
            .iter()
            .chain(self.pending.iter())
            .filter(|watch| watch.id == id)
        {
            watch.cancelled.store(true, Ordering::Release);
        }
        if self
            .upload_worker
            .as_ref()
            .is_some_and(|upload| upload.id == id)
        {
            self.cancel_upload();
        }
        if self.worker_video.as_ref() == Some(&id)
            && let Some(cancel) = &self.worker_cancel
        {
            cancel.store(true, Ordering::Release);
        }
        self.pending.retain(|watch| watch.id != id);
        self.cleared.insert(id.clone());
        if let Some(generation) = current_generation {
            self.private_generation = Some(generation);
        }
        let _ = self.active.take_if(|watch| watch.id == id);
    }

    pub fn cancel_upload(&mut self) {
        if let Some(upload) = &self.upload_worker {
            upload.cancel.store(true, Ordering::Release);
        }
    }

    pub fn flush_on_shutdown(&mut self) {
        let unsent = |watching: &Watching| {
            watching.has_played
                && watching.cursor.is_some()
                && watching.position != watching.synced_position
                && !self.deleted.contains(&watching.id)
                && !self.cleared.contains(&watching.id)
        };
        let Some(mut active) = self.active.take().filter(unsent).or_else(|| {
            self.pending
                .iter()
                .rev()
                .find(|watching| unsent(watching))
                .cloned()
        }) else {
            return;
        };
        active.playing = false;
        if active.position == active.synced_position {
            self.retained.forget(&active.id);
            return;
        }
        if let Some((cursor, position)) = active.cursor.as_mut().zip(active.position) {
            let revision = cursor.revision();
            let can_send = !cursor.awaiting_reply();
            if can_send {
                cursor.attempt(position);
            }
            self.retain_position(&active);
            if can_send && let Some(client) = &self.client {
                client.final_progress(&active.id, position, revision);
            }
        }
    }

    pub fn take_notice(&mut self) -> Option<&'static str> {
        self.notice.take().or_else(|| {
            std::mem::take(&mut self.interrupted_delete)
                .then_some("A replay deletion may not have finished before the last exit.")
        })
    }

    pub fn manage_copy(&mut self, url: &str, action: Action) {
        if let Some(video) = self.video(url).filter(|video| video.state.playable()) {
            if self.actions.len() >= PENDING_LIMIT {
                self.notice = Some("Too many replay library actions. Try again.");
            } else {
                let id = video.id.clone();
                if matches!(action, Action::Delete) {
                    if let Some(path) = &self.delete_marker {
                        let _ = std::fs::File::options()
                            .write(true)
                            .create_new(true)
                            .open(path);
                    }
                    self.deleted.insert(id.clone());
                    self.retained.forget(&id);
                    self.pending.retain(|pending| pending.id != id);
                    self.upload_retry.remove(&id);
                    let _ = self.active.take_if(|watching| watching.id == id);
                }
                self.actions.push_back((id, action));
            }
        } else {
            self.notice = Some("This replay copy is unavailable. Refresh and try again.");
        }
    }

    pub fn source_changed(&mut self) {
        if let Some(active) = self
            .active
            .take()
            .filter(|active| active.eligible || (active.has_played && active.cursor.is_some()))
        {
            self.retain_position(&active);
            self.pending.retain(|pending| pending.id != active.id);
            if self.pending.len() >= PENDING_LIMIT {
                self.pending.pop_front();
            }
            self.pending.push_back(active);
        }
    }

    /// An internal reopen continues the same watch, including any reply still in flight.
    pub fn continue_source(&mut self, url: &str, generation: u64) {
        let id = VideoId::from_url(url);
        if let Some(active) = self
            .active
            .as_mut()
            .filter(|active| Some(&active.id) == id.as_ref())
        {
            active.generation = generation;
            active.playing = false;
        } else {
            self.source_changed();
        }
    }

    pub fn poll(&mut self, sample: Sample<'_>, cache: Option<&ReplayCache>) {
        self.poll_at(sample, cache, Instant::now());
    }

    fn poll_at(&mut self, sample: Sample<'_>, cache: Option<&ReplayCache>, now: Instant) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let action = take_reply(&mut self.action_worker);
        if self.action_worker.is_none()
            && self.deleting.take().is_some()
            && action.is_some()
            && !self
                .actions
                .iter()
                .any(|(_, action)| matches!(action, Action::Delete))
            && let Some(path) = &self.delete_marker
        {
            let _ = std::fs::remove_file(path);
        }
        let reply = take_reply(&mut self.worker);
        if self.worker.is_none() {
            self.worker_video = None;
            self.worker_cancel = None;
        }
        for reply in [reply, action].into_iter().flatten() {
            match reply {
                Reply::Collection(mut videos) => {
                    videos.retain(|video| {
                        !self.deleted.contains(&video.id)
                            || self.videos.iter().any(|known| known.id == video.id)
                    });
                    for video in &videos {
                        self.refused.remove(&video.id);
                    }
                    self.videos = videos;
                }
                Reply::Journal(saved, video) => {
                    if self.retained.get(&saved.id) == Some(&saved) {
                        self.retained.forget(&saved.id);
                    }
                    if let Some(video) = video
                        && !self.deleted.contains(&video.id)
                    {
                        self.upsert(video);
                    }
                }
                Reply::Video(video, generation, synced, cursor, superseded) => {
                    if self.deleted.contains(&video.id) {
                        continue;
                    }
                    let matching =
                        self.active
                            .iter_mut()
                            .chain(self.pending.iter_mut())
                            .find(|watching| {
                                watching.id == video.id && watching.origin_generation == generation
                            });
                    if let Some(watching) = matching {
                        watching.synced_position = synced.or(watching.synced_position);
                        watching.cursor = cursor;
                        watching.deferred = cursor.is_none() && video.progress_revision.is_some();
                        if superseded {
                            watching.preview =
                                okp_core::watch_activity::PreviewGuard::after_the_end();
                            watching.approached = None;
                            watching.last_played_ms = None;
                            self.retained.forget(&video.id);
                        } else {
                            let watching = watching.clone();
                            self.retain_position(&watching);
                        }
                    }
                    if video.state.playable()
                        || video
                            .error
                            .as_ref()
                            .is_some_and(|e| e.code == "live_unsupported")
                    {
                        self.pending.retain(|pending| {
                            pending.id != video.id
                                || pending.origin_generation != generation
                                || (pending.cursor.is_some()
                                    && pending.position != pending.synced_position)
                        });
                    }
                    self.upsert(video);
                }
                Reply::Missing(id, generation) => {
                    self.retained.forget(&id);
                    self.videos.retain(|video| video.id != id);
                    self.upload_retry.remove(&id);
                    self.pending.retain(|watching| {
                        watching.id != id
                            || watching.origin_generation != generation
                            || watching.eligible
                    });
                    for watching in self.active.iter_mut().chain(self.pending.iter_mut()) {
                        if watching.id == id && watching.origin_generation == generation {
                            watching.cursor = None;
                            watching.deferred = false;
                        }
                    }
                }
                Reply::Refused(id, generation) => {
                    self.pending.retain(|watching| {
                        watching.id != id || watching.origin_generation != generation
                    });
                    self.refused.insert(id);
                }
                Reply::Saved(video) => self.upsert(video),
                Reply::Deleted(id) => {
                    self.deleted.insert(id.clone());
                    self.retained.forget(&id);
                    self.videos.retain(|other| other.id != id);
                    self.pending.retain(|pending| pending.id != id);
                    self.upload_retry.remove(&id);
                    if let Some(watching) = self.active.take_if(|watching| watching.id == id) {
                        self.private_generation = Some(watching.generation);
                    }
                }
                Reply::Unavailable => self.videos.clear(),
                Reply::ActionFailed => {
                    self.notice = Some("The replay server could not update this copy.")
                }
                Reply::Unchanged => {}
            }
        }
        if let Some(upload) = self.upload_worker.as_mut() {
            let result = take_reply(&mut upload.reply);
            if upload.reply.is_none() {
                let id = upload.id.clone();
                let cancelled = upload.cancel.load(Ordering::Acquire);
                self.upload_worker = None;
                if let Some(result) = result.filter(|_| !cancelled) {
                    self.upload_retry
                        .entry(id)
                        .or_default()
                        .finished(now, &result);
                    if let Ok(Some(video)) = result
                        && !self.deleted.contains(&video.id)
                        && !self.cleared.contains(&video.id)
                    {
                        self.upsert(video);
                    }
                }
            }
        }

        let id = (!sample.excluded && self.private_generation != Some(sample.generation))
            .then(|| sample.url.and_then(VideoId::from_url))
            .flatten()
            .filter(|id| !self.cleared.contains(id) && !self.deleted.contains(id));
        if self.active.as_ref().is_some_and(|active| {
            active.generation != sample.generation || id.as_ref() != Some(&active.id)
        }) {
            if sample.excluded
                && self
                    .active
                    .as_ref()
                    .is_some_and(|a| a.generation == sample.generation)
            {
                if let Some(watching) = self.active.take() {
                    watching.cancelled.store(true, Ordering::Release);
                }
            } else {
                self.source_changed();
            }
        }
        if let Some(id) = id {
            let baseline = self
                .videos
                .iter()
                .find(|video| video.id == id)
                .and_then(|video| Some((video.progress_revision?, video.position_ms)));
            let active = self.active.get_or_insert_with(|| Watching {
                id,
                generation: sample.generation,
                origin_generation: sample.generation,
                cancelled: Arc::new(AtomicBool::new(false)),
                clock: WatchTime::default(),
                sampled_at: now,
                eligible: false,
                has_played: false,
                position: None,
                last_sync: None,
                synced_position: None,
                cursor: None,
                deferred: false,
                last_played_ms: None,
                preview: okp_core::watch_activity::PreviewGuard::after_the_end(),
                approached: None,
                completed: false,
                playing: false,
                metadata: Metadata::default(),
                height: None,
                format: None,
            });
            if let Some(resolved) = self.resolved.take()
                && resolved.generation == active.generation
                && resolved.id == active.id
            {
                active.metadata = resolved.metadata;
                active.height = resolved.height;
                active.format = resolved.format;
            }
            let playing =
                sample.playing && sample.duration.is_some_and(|d| d.is_finite() && d > 0.0);
            let paused = active.playing && !playing;
            active.has_played |= playing;
            let elapsed = now.duration_since(active.sampled_at);
            active.eligible = active.clock.sample(elapsed, playing);
            if let Some(position) = sample.position {
                if playing && let Some(played) = milliseconds(position) {
                    if let Some((revision, shared)) = baseline {
                        let crossed = active.playing
                            && active.last_played_ms.is_some_and(|last| {
                                last <= shared
                                    && played >= shared
                                    && played.saturating_sub(last) as f64
                                        <= elapsed.as_secs_f64() * 4_000.0 + 1_000.0
                            });
                        if crossed || played.abs_diff(shared) <= 1_000 {
                            active.approached = Some((revision, shared));
                        }
                    }
                    active.last_played_ms = Some(played);
                }
                active.preview.observe(now, position, playing);
            }
            active.sampled_at = now;
            active.playing = playing;
            if !active.completed {
                active.position = sample.position.and_then(milliseconds).or(active.position);
            }
            if paused {
                active.last_sync = None;
            }
            if active.cursor.is_none() && active.has_played {
                active.deferred = baseline.is_some();
            }
        }
        if self.action_worker.is_none()
            && let Some(index) = self.actions.iter().position(|(id, action)| {
                !matches!(action, Action::Delete)
                    || (self.worker_video.as_ref() != Some(id)
                        && self
                            .upload_worker
                            .as_ref()
                            .is_none_or(|upload| &upload.id != id))
            })
            && let Some((id, action)) = self.actions.remove(index)
        {
            let client = client.clone();
            if matches!(action, Action::Delete) {
                self.deleting = Some(id.clone());
            }
            self.action_worker = spawn(move || {
                let outcome = match action {
                    Action::Save => client.save(&id).map(Reply::Saved),
                    Action::Delete => {
                        let mut result = client.delete(&id);
                        if matches!(result, Err(Error::Unavailable | Error::Status(500..=599))) {
                            result = client.delete(&id);
                        }
                        match result {
                            Ok(()) | Err(Error::Status(404)) => Ok(Reply::Deleted(id)),
                            Err(error) => Err(error),
                        }
                    }
                };
                outcome.unwrap_or(Reply::ActionFailed)
            });
            if self.action_worker.is_none() {
                self.notice = Some("The replay server could not update this copy.");
            }
        }
        self.pending.retain(|pending| {
            !self.deleted.contains(&pending.id)
                && !self.cleared.contains(&pending.id)
                && !self.refused.contains(&pending.id)
                && now.duration_since(pending.sampled_at) < PENDING_TIMEOUT
        });
        if self.upload_worker.is_none()
            && let Some(cache) = cache
        {
            let candidate = self
                .active
                .iter()
                .chain(self.pending.iter())
                .find(|watching| {
                    watching.eligible
                        && !self.deleted.contains(&watching.id)
                        && !self.refused.contains(&watching.id)
                        && self
                            .videos
                            .iter()
                            .any(|video| video.id == watching.id && video.needs_upload())
                        && self
                            .upload_retry
                            .get(&watching.id)
                            .is_none_or(|retry| retry.allowed(now))
                });
            if let Some(watching) = candidate {
                let cancel = Arc::new(AtomicBool::new(false));
                let client = client.with_cancellation(cancel.clone());
                let cache = cache.clone();
                let id = watching.id.clone();
                let format = watching.format.clone();
                let upload_id = id.clone();
                let reply =
                    spawn(move || client.upload_cached(&upload_id, &cache, format.as_deref()));
                self.upload_worker = Some(UploadWork { id, cancel, reply });
            }
        }

        if self.worker.is_some() {
            return;
        }
        if let Some(pending) = self.pending.iter_mut().find(|pending| {
            pending
                .last_sync
                .is_none_or(|last| now.duration_since(last) >= RETRY_INTERVAL)
        }) {
            pending.last_sync = Some(now);
            let watched = pending.clone();
            self.checkpoint_write(&watched);
            self.worker_video = Some(watched.id.clone());
            self.worker_cancel = Some(watched.cancelled.clone());
            self.worker = spawn(move || synchronize(&client, &watched));
        } else if let Some(active) = self.active.as_mut().filter(|a| {
            if self.refused.contains(&a.id) || self.deleted.contains(&a.id) {
                return false;
            }
            let unresolved = self
                .videos
                .iter()
                .find(|video| video.id == a.id)
                .is_none_or(|video| !video.state.playable());
            ((unresolved && a.eligible)
                || (a.has_played
                    && (a.cursor.is_some() || a.deferred)
                    && a.position != a.synced_position))
                && a.last_sync
                    .is_none_or(|last| now.duration_since(last) >= RETRY_INTERVAL)
        }) {
            active.last_sync = Some(now);
            let active = active.clone();
            self.checkpoint_write(&active);
            self.worker_video = Some(active.id.clone());
            self.worker_cancel = Some(active.cancelled.clone());
            self.worker = spawn(move || synchronize(&client, &active));
        } else if self.journal_retry_at.is_none_or(|at| now >= at)
            && let Some((saved, video)) = self.videos.iter().find_map(|video| {
                (!self
                    .active
                    .iter()
                    .chain(self.pending.iter())
                    .any(|watching| watching.id == video.id)
                    && !self.deleted.contains(&video.id)
                    && !self.cleared.contains(&video.id))
                .then(|| Some((self.retained.get(&video.id)?.clone(), video.clone())))
                .flatten()
            })
        {
            self.journal_retry_at = Some(now + RETRY_INTERVAL);
            let mut cursor = saved.cursor;
            if !cursor.reconcile(&video) || video.position_ms == saved.position {
                self.retained.forget(&saved.id);
            } else {
                let mut saved = saved;
                let revision = cursor.attempt(saved.position);
                saved.cursor = cursor;
                self.retained.remember(saved.clone());
                self.worker_video = Some(saved.id.clone());
                let cancel = Arc::new(AtomicBool::new(false));
                self.worker_cancel = Some(cancel.clone());
                let client = client.with_cancellation(cancel);
                self.worker = spawn(move || {
                    match client.conditional_progress(&saved.id, saved.position, revision) {
                        Ok(video) => Reply::Journal(saved, Some(video)),
                        Err(Error::Status(404)) => Reply::Journal(saved, None),
                        Err(_) => Reply::Unchanged,
                    }
                });
            }
        } else if self.refresh_at.is_none_or(|at| now >= at) {
            self.refresh_at = Some(now + SYNC_INTERVAL);
            self.worker = spawn(move || match client.list() {
                Ok(videos) => Reply::Collection(videos),
                Err(Error::Unavailable | Error::Status(401 | 403 | 500..=599)) => {
                    Reply::Unavailable
                }
                Err(_) => Reply::Unchanged,
            });
        }
    }

    fn checkpoint_write(&mut self, watching: &Watching) {
        let mut saved = watching.clone();
        if let Some((cursor, position)) = saved.cursor.as_mut().zip(saved.position)
            && Some(position) != saved.synced_position
            && !cursor.awaiting_reply()
        {
            cursor.attempt(position);
        }
        self.retain_position(&saved);
    }

    fn upsert(&mut self, mut video: Video) {
        if let Some(previous) = self.videos.iter().find(|previous| previous.id == video.id)
            && previous.progress_revision > video.progress_revision
        {
            video.position_ms = previous.position_ms;
            video.progress_revision = previous.progress_revision;
        }
        self.videos.retain(|other| other.id != video.id);
        self.videos.insert(0, video);
    }

    pub(crate) fn next_wake(&self, now: Instant) -> Option<Instant> {
        self.client.as_ref()?;
        if self.worker.is_some()
            || !self.pending.is_empty()
            || !self.actions.is_empty()
            || self.action_worker.is_some()
            || self.upload_worker.is_some()
            || self.active.as_ref().is_some_and(|active| active.playing)
        {
            Some(now + Duration::from_millis(250))
        } else {
            match (
                self.refresh_at,
                self.journal_retry_at.filter(|&at| at > now),
            ) {
                (Some(refresh), Some(retry)) => Some(refresh.min(retry)),
                (refresh, retry) => refresh.or(retry),
            }
        }
    }
}

fn synchronize(client: &Client, active: &Watching) -> Reply {
    let result: Result<Reply, Error> = (|| {
        let mut cursor = active.cursor;
        let current = client.get(&active.id)?;
        if active.cancelled.load(Ordering::Acquire) {
            return Ok(Reply::Unchanged);
        }
        let mut video = match current {
            Some(existing) => existing,
            None if active.eligible && !active.cancelled.load(Ordering::Acquire) => {
                cursor = None;
                client.request_copy(&active.id, active.height, &active.metadata)?
            }
            None => return Ok(Reply::Missing(active.id.clone(), active.origin_generation)),
        };
        if cursor.is_none() && active.has_played {
            cursor = video
                .progress_revision
                .filter(|revision| {
                    (*revision == 0 && video.position_ms == 0)
                        || active.approached == Some((*revision, video.position_ms))
                        || !active.preview.keeps_the_end()
                })
                .map(ProgressCursor::new);
            return Ok(Reply::Video(
                video,
                active.origin_generation,
                None,
                cursor,
                false,
            ));
        }
        let mut superseded = false;
        let mut synced = None;
        if let Some(mut expected) = cursor {
            if !expected.reconcile(&video) {
                cursor = None;
                superseded = video.progress_revision.is_some();
            } else if expected.awaiting_reply()
                && expected.revision() == video.progress_revision.unwrap_or_default()
                && active.position != Some(video.position_ms)
            {
                // The original write did not advance the revision. Clear its acknowledgement
                // candidate before a different position is checkpointed and attempted.
                cursor = Some(ProgressCursor::new(expected.revision()));
            } else if active
                .cursor
                .is_some_and(|old| expected.revision() != old.revision())
            {
                // Persist the new revision before sending a new position on it.
                synced = Some(video.position_ms);
                cursor = Some(expected);
            } else if let Some(position) = active
                .position
                .filter(|position| Some(*position) != active.synced_position)
            {
                if video.position_ms == position {
                    synced = Some(position);
                    cursor = Some(expected);
                } else {
                    let revision = expected.attempt(position);
                    cursor = Some(expected);
                    if active.cancelled.load(Ordering::Acquire) {
                        return Ok(Reply::Unchanged);
                    }
                    match client.conditional_progress(&active.id, position, revision) {
                        Ok(updated) => {
                            synced = Some(position);
                            cursor = updated.progress_revision.map(ProgressCursor::new);
                            video = updated;
                        }
                        // A lost or conflicting response must be reconciled before the next write.
                        Err(Error::Unavailable | Error::Status(409 | 429 | 500..=599)) => {}
                        Err(error) => return Err(error),
                    }
                }
            }
        }
        Ok(Reply::Video(
            video,
            active.origin_generation,
            synced,
            cursor,
            superseded,
        ))
    })();
    match result {
        Ok(reply) => reply,
        Err(Error::Configuration | Error::Status(400..=428 | 430..=499 | 507)) => {
            Reply::Refused(active.id.clone(), active.origin_generation)
        }
        Err(_) => Reply::Unchanged,
    }
}

impl Drop for ReplayLibrary {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://youtu.be/abcdefghijk";

    fn playable(position_ms: u64, revision: u64) -> Video {
        Video {
            id: VideoId::from_url(URL).unwrap(),
            state: okp_core::replay_library::State::Ready,
            metadata: Metadata::default(),
            file_url: None,
            error: None,
            progress_revision: Some(revision),
            position_ms,
        }
    }

    struct ReplayFixture {
        listener: std::net::TcpListener,
        library: ReplayLibrary,
        now: Instant,
    }

    impl ReplayFixture {
        fn new() -> Self {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let mut library = ReplayLibrary::default();
            library
                .configure_loopback_fixture(
                    format!("http://{}", listener.local_addr().unwrap()),
                    "synthetic-token".to_owned(),
                )
                .unwrap();
            Self {
                listener,
                library,
                now: Instant::now(),
            }
        }

        fn poll(&mut self, generation: u64, seconds: f64) {
            self.poll_playback(generation, seconds, true);
        }

        fn poll_playback(&mut self, generation: u64, seconds: f64, playing: bool) {
            self.library.poll_at(
                Sample {
                    generation,
                    url: Some(URL),
                    position: Some(seconds),
                    duration: Some(7200.0),
                    playing,
                    excluded: false,
                },
                None,
                self.now,
            );
        }

        fn request(&self, request: &str) -> (std::net::TcpStream, String) {
            use std::io::{BufRead, BufReader, Read};
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut socket = loop {
                match self.listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(2))
                    }
                    Err(error) => panic!("Missing request {request}: {error}"),
                }
            };
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut header = String::new();
            reader.read_line(&mut header).unwrap();
            assert!(header.starts_with(request), "{header}");
            let mut size = 0;
            loop {
                header.clear();
                assert_ne!(reader.read_line(&mut header).unwrap(), 0);
                if header == "\r\n" {
                    break;
                }
                if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                    size = value.trim().parse().unwrap();
                }
            }
            let mut payload = vec![0; size];
            reader.read_exact(&mut payload).unwrap();
            (socket, String::from_utf8(payload).unwrap())
        }

        fn reply(mut socket: std::net::TcpStream, status: &str, body: serde_json::Value) {
            use std::io::Write;
            let body = body.to_string();
            write!(socket, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }

        fn answer(&self, request: &str, status: &str, body: serde_json::Value) -> String {
            let (socket, payload) = self.request(request);
            Self::reply(socket, status, body);
            payload
        }

        fn video(&self, position_ms: u64, revision: u64) {
            self.answer(
                "GET /v1/videos/abcdefghijk ",
                "200 OK",
                serde_json::json!(playable(position_ms, revision)),
            );
        }

        fn until(&mut self, generation: u64, seconds: f64, check: impl Fn(&ReplayLibrary) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(3);
            while !check(&self.library) {
                assert!(
                    Instant::now() < deadline,
                    "Replay worker did not reach expected state"
                );
                thread::sleep(Duration::from_millis(2));
                self.poll(generation, seconds);
            }
        }

        fn cursor(&self) -> Option<u64> {
            self.library
                .active
                .as_ref()?
                .cursor
                .map(|cursor| cursor.revision())
        }
    }

    #[test]
    fn a_conflict_defers_the_watch_and_a_far_seek_cannot_overwrite_the_other_device() {
        let mut fixture = ReplayFixture::new();
        fixture.library.videos = vec![playable(30_000, 7)];
        fixture.library.refresh_at = Some(fixture.now + Duration::from_secs(3600));
        fixture.poll(1, 30.0);
        fixture.video(30_000, 7);
        fixture.until(1, 30.0, |library| library.worker.is_none());
        assert_eq!(fixture.cursor(), Some(7));

        fixture.now += RETRY_INTERVAL;
        fixture.poll(1, 35.0);
        fixture.video(300_000, 8);
        fixture.until(1, 35.0, |library| library.worker.is_none());
        assert_eq!(fixture.cursor(), None);

        fixture.now += RETRY_INTERVAL;
        fixture.poll(1, 500.0);
        fixture.video(300_000, 8);
        fixture.until(1, 500.0, |library| library.worker.is_none());
        assert_eq!(fixture.cursor(), None);

        for step in 1..=180 {
            fixture.now += Duration::from_secs(1);
            fixture.poll(1, 500.0 + f64::from(step));
            if step % RETRY_INTERVAL.as_secs() as i32 == 0 {
                fixture.video(300_000, 8);
                fixture.until(1, 500.0 + f64::from(step), |library| {
                    library.worker.is_none()
                });
            }
        }
        assert_eq!(fixture.cursor(), Some(8));
    }

    #[test]
    fn a_reply_for_an_old_viewing_does_not_grant_the_new_viewing_a_cursor() {
        let mut fixture = ReplayFixture::new();
        fixture.library.videos = vec![playable(30_000, 7)];
        fixture.library.refresh_at = Some(fixture.now + Duration::from_secs(3600));
        fixture.poll(1, 30.0);
        fixture.video(30_000, 7);
        fixture.until(1, 30.0, |library| library.worker.is_none());
        assert_eq!(fixture.cursor(), Some(7));

        fixture.now += RETRY_INTERVAL;
        fixture.poll(1, 35.0);
        fixture.poll_playback(2, 0.0, false);
        fixture.video(30_000, 7);
        let body = fixture.answer(
            "PUT /v1/videos/abcdefghijk/progress ",
            "200 OK",
            serde_json::json!(playable(35_000, 8)),
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body).unwrap(),
            serde_json::json!({"position_ms": 35000, "expected_revision": 7})
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        while fixture.library.worker.is_some() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(2));
            fixture.poll_playback(2, 0.0, false);
        }
        assert_eq!(fixture.cursor(), None);
        assert_eq!(fixture.library.active.as_ref().unwrap().generation, 2);

        fixture.poll(2, 1.0);
        fixture.video(35_000, 8);
        fixture.until(2, 1.0, |library| library.worker.is_none());
        assert_eq!(fixture.cursor(), None);
    }

    #[test]
    fn privacy_and_history_changes_stop_mutations_waiting_for_a_service_read() {
        for action in ["private", "clear", "remove alias"] {
            for existing in [false, true] {
                let mut fixture = ReplayFixture::new();
                let video = playable(30_000, 7);
                fixture.library.videos = vec![video.clone()];
                fixture.library.refresh_at = Some(fixture.now + Duration::from_secs(3600));
                fixture.poll(1, 30.0);
                fixture.video(30_000, 7);
                fixture.until(1, 30.0, |library| library.worker.is_none());

                let active = fixture.library.active.as_mut().unwrap();
                for _ in 0..60 {
                    active.clock.sample(Duration::from_secs(1), true);
                }
                fixture.now += RETRY_INTERVAL;
                fixture.poll(1, 35.0);
                let (read, _) = fixture.request("GET /v1/videos/abcdefghijk ");
                let finished = fixture.library.worker.take().unwrap();
                let public_position = fixture.library.retained.get(&video.id).cloned();
                match action {
                    "private" => fixture.library.set_private(true, 1),
                    "clear" => fixture.library.clear_history(1, Some(URL)),
                    _ => fixture
                        .library
                        .forget_history("https://www.youtube.com/watch?v=abcdefghijk&t=10", None),
                }
                if existing {
                    ReplayFixture::reply(read, "200 OK", serde_json::json!(video));
                } else {
                    ReplayFixture::reply(read, "404 Not Found", serde_json::json!({}));
                }
                let reply = finished.recv_timeout(Duration::from_secs(2)).unwrap();
                assert!(
                    matches!(reply, Reply::Unchanged | Reply::Missing(..)),
                    "{action}"
                );
                assert!(
                    fixture.listener.accept().is_err(),
                    "{action} issued a mutation"
                );
                assert!(fixture.library.active.is_none());
                if action == "private" {
                    assert_eq!(
                        fixture.library.retained.get(&video.id),
                        public_position.as_ref()
                    );
                } else {
                    assert!(fixture.library.retained.get(&video.id).is_none());
                }
            }
        }
    }

    #[test]
    fn a_same_page_continuation_keeps_its_progress_cursor() {
        let mut fixture = ReplayFixture::new();
        fixture.library.videos = vec![playable(30_000, 7)];
        fixture.library.refresh_at = Some(fixture.now + Duration::from_secs(3600));
        fixture.poll(1, 30.0);
        let (read, _) = fixture.request("GET /v1/videos/abcdefghijk ");
        fixture.library.continue_source(URL, 2);
        ReplayFixture::reply(read, "200 OK", serde_json::json!(playable(30_000, 7)));
        fixture.until(2, 100.0, |library| library.worker.is_none());
        assert_eq!(fixture.cursor(), Some(7));
        assert!(fixture.library.pending.is_empty());
    }

    #[test]
    fn delete_can_run_while_another_video_is_uploading() {
        let mut fixture = ReplayFixture::new();
        let video = playable(30_000, 7);
        let (_hold, receiver) = sync_channel(1);
        fixture.library.upload_worker = Some(UploadWork {
            id: VideoId::from_url("https://youtu.be/ABCDEFGHIJK").unwrap(),
            cancel: Arc::new(AtomicBool::new(false)),
            reply: Some(receiver),
        });
        fixture.library.videos = vec![video];
        fixture.library.refresh_at = Some(fixture.now + Duration::from_secs(3600));
        fixture.library.manage_copy(URL, Action::Delete);
        fixture.poll(1, 30.0);
        fixture.answer(
            "DELETE /v1/videos/abcdefghijk ",
            "404 Not Found",
            serde_json::json!({}),
        );
        fixture.until(1, 30.0, |library| library.action_worker.is_none());
        assert!(fixture.library.video(URL).is_none());
        assert!(fixture.library.upload_worker.is_some());
    }

    #[test]
    fn history_removal_preserves_other_entries_at_a_previous_service_address() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("replay-library-positions.json");
        let old_address = "https://old.example.invalid";
        let target = VideoId::from_url(URL).unwrap();
        let other = VideoId::from_url("https://youtu.be/ABCDEFGHIJK").unwrap();
        let mut journal = ProgressJournal::open(Some(path.clone()), old_address);
        for id in [target.clone(), other.clone()] {
            journal.remember(SavedProgress {
                id,
                cursor: ProgressCursor::new(7),
                position: 32_000,
            });
        }
        let mut library = ReplayLibrary::default();
        library.load_settings(dir.path());
        library.configure(
            "https://new.example.invalid".to_owned(),
            "synthetic-token".to_owned(),
        );
        library.forget_history("https://www.youtube.com/watch?v=abcdefghijk&t=10", None);
        let restored = ProgressJournal::open(Some(path), old_address);
        assert!(restored.get(&target).is_none());
        assert!(restored.get(&other).is_some());
    }

    #[test]
    fn delete_drains_a_copy_request_and_accepts_already_deleted_after_a_lost_reply() {
        let mut fixture = ReplayFixture::new();
        let video = playable(30_000, 7);
        fixture.library.videos = vec![video.clone()];
        fixture.library.refresh_at = Some(fixture.now + Duration::from_secs(3600));
        fixture.library.videos.clear();
        fixture.poll(1, 30.0);
        let watch = fixture.library.active.as_mut().unwrap();
        for _ in 0..60 {
            watch.clock.sample(Duration::from_secs(1), true);
        }
        fixture.poll(1, 31.0);
        fixture.answer(
            "GET /v1/videos/abcdefghijk ",
            "404 Not Found",
            serde_json::json!({}),
        );
        fixture.library.videos = vec![video.clone()];
        fixture.library.manage_copy(URL, Action::Delete);
        assert!(fixture.library.deleted.contains(&video.id));
        assert!(fixture.library.active.is_none());
        fixture.answer("POST /v1/videos ", "200 OK", serde_json::json!(video));
        fixture.until(1, 31.0, |library| library.action_worker.is_some());
        fixture.answer(
            "DELETE /v1/videos/abcdefghijk ",
            "503 Unavailable",
            serde_json::json!({}),
        );
        fixture.answer(
            "DELETE /v1/videos/abcdefghijk ",
            "404 Not Found",
            serde_json::json!({}),
        );
        fixture.until(1, 31.0, |library| library.action_worker.is_none());
        assert!(fixture.library.video(URL).is_none());
        assert!(fixture.library.take_notice().is_none());
        assert!(fixture.library.active.is_none());
    }

    #[test]
    fn the_first_collection_sends_only_journal_entries_with_a_matching_revision() {
        for current_revision in [7, 8] {
            let mut fixture = ReplayFixture::new();
            let video = playable(30_000, current_revision);
            fixture.library.retained.remember(SavedProgress {
                id: video.id.clone(),
                cursor: ProgressCursor::new(7),
                position: 32_000,
            });
            let tick = |fixture: &mut ReplayFixture| {
                fixture.library.poll_at(
                    Sample {
                        generation: 0,
                        url: None,
                        position: None,
                        duration: None,
                        playing: false,
                        excluded: false,
                    },
                    None,
                    fixture.now,
                );
            };
            tick(&mut fixture);
            fixture.answer(
                "GET /v1/videos ",
                "200 OK",
                serde_json::json!({"videos":[video]}),
            );
            let deadline = Instant::now() + Duration::from_secs(3);
            while fixture.library.videos.is_empty() {
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(2));
                tick(&mut fixture);
            }
            if current_revision == 7 {
                let body = fixture.answer(
                    "PUT /v1/videos/abcdefghijk/progress ",
                    "200 OK",
                    serde_json::json!(playable(32_000, 8)),
                );
                assert_eq!(
                    serde_json::from_str::<serde_json::Value>(&body).unwrap(),
                    serde_json::json!({"position_ms": 32000, "expected_revision": 7})
                );
            }
            while fixture.library.retained.get(&video.id).is_some() {
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(2));
                tick(&mut fixture);
            }
        }
    }

    #[test]
    fn an_offline_history_removal_drops_the_on_disk_replay_entry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("replay-library-positions.json");
        let video = playable(30_000, 7);
        let address = "https://example.invalid";
        for clear_all in [false, true] {
            let mut journal = ProgressJournal::open(Some(path.clone()), address);
            journal.remember(SavedProgress {
                id: video.id.clone(),
                cursor: ProgressCursor::new(7),
                position: 32_000,
            });
            let mut offline = ReplayLibrary::default();
            offline.load_settings(dir.path());
            assert!(offline.client.is_none());
            if clear_all {
                offline.clear_history(1, None);
            } else {
                offline.forget_history(URL, None);
            }
            assert!(
                ProgressJournal::open(Some(path.clone()), address)
                    .get(&video.id)
                    .is_none()
            );
        }
    }

    #[test]
    fn pending_position_survives_restart_until_another_device_moves_it() {
        use okp_core::replay_library::State;
        let directory = tempfile::tempdir().unwrap();
        let id = VideoId::from_url("https://youtu.be/abcdefghijk").unwrap();
        let mut library = ReplayLibrary::default();
        library.load_settings(directory.path());
        library.configure(
            "https://example.com".to_owned(),
            "synthetic-token".to_owned(),
        );
        let mut cursor = ProgressCursor::new(4);
        cursor.attempt(50_000);
        library.retained.remember(SavedProgress {
            id: id.clone(),
            cursor,
            position: 60_000,
        });
        let mut restarted = ReplayLibrary::default();
        restarted.load_settings(directory.path());
        restarted.configure(
            "https://example.com".to_owned(),
            "synthetic-token".to_owned(),
        );
        let mut video = Video {
            id,
            state: State::Ready,
            metadata: Metadata::default(),
            file_url: None,
            error: None,
            progress_revision: Some(4),
            position_ms: 30_000,
        };
        let saved = restarted.retained.get(&video.id).unwrap();
        let mut cursor = saved.cursor;
        assert_eq!(saved.position, 60_000);
        assert!(cursor.reconcile(&video));
        video.progress_revision = Some(5);
        video.position_ms = 50_000;
        assert!(cursor.reconcile(&video));
        video.position_ms = 75_000;
        let mut previous = saved.cursor;
        assert!(!previous.reconcile(&video));
    }

    #[test]
    fn an_unselected_service_place_defers_progress_without_changing_playback() {
        use okp_core::replay_library::State;
        let url = "https://youtu.be/abcdefghijk";
        let id = VideoId::from_url(url).unwrap();
        let mut library = ReplayLibrary::default();
        library.configure(
            "https://example.invalid".to_owned(),
            "synthetic-token".to_owned(),
        );
        library.videos.push(Video {
            id,
            state: State::Ready,
            metadata: Metadata::default(),
            file_url: None,
            error: None,
            progress_revision: Some(8),
            position_ms: 300_000,
        });
        let (_send, receive) = sync_channel(1);
        library.worker = Some(receive);
        library.poll(
            Sample {
                generation: 1,
                url: Some(url),
                position: Some(43.0),
                duration: Some(7200.0),
                playing: true,
                excluded: false,
            },
            None,
        );
        let watch = library.active.as_ref().unwrap();
        assert_eq!(watch.position, Some(43_000));
        assert!(watch.cursor.is_none());
        assert!(watch.deferred);
    }

    #[test]
    fn clearing_history_forgets_the_journal_and_blocks_the_current_generation() {
        let directory = tempfile::tempdir().unwrap();
        let url = "https://youtu.be/abcdefghijk";
        let id = VideoId::from_url(url).unwrap();
        let mut library = ReplayLibrary::default();
        library.load_settings(directory.path());
        library.configure(
            "https://example.invalid".to_owned(),
            "synthetic-token".to_owned(),
        );
        library.retained.remember(SavedProgress {
            id: id.clone(),
            cursor: ProgressCursor::new(7),
            position: 40_000,
        });
        library.clear_history(1, Some(url));
        library.poll(
            Sample {
                generation: 1,
                url: Some(url),
                position: Some(45.0),
                duration: Some(90.0),
                playing: true,
                excluded: false,
            },
            None,
        );
        assert!(library.active.is_none());
        library.begin_open(url, ReplayOpenCause::Automatic);
        library.poll(
            Sample {
                generation: 2,
                url: Some(url),
                position: Some(46.0),
                duration: Some(90.0),
                playing: true,
                excluded: false,
            },
            None,
        );
        assert!(library.active.is_none());
        library.begin_open(url, ReplayOpenCause::User);
        assert!(!library.cleared.contains(&id));
        let restored =
            ProgressJournal::open(library.progress_file.clone(), "https://example.invalid");
        assert!(restored.get(&id).is_none());
    }

    #[test]
    fn a_local_delete_blocks_only_automatic_reopens() {
        let url = "https://youtu.be/abcdefghijk";
        let id = VideoId::from_url(url).unwrap();
        let mut library = ReplayLibrary::default();
        library.deleted.insert(id.clone());
        library.begin_open(url, ReplayOpenCause::Automatic);
        assert!(library.deleted.contains(&id));
        library.begin_open(url, ReplayOpenCause::User);
        assert!(!library.deleted.contains(&id));
    }

    #[test]
    fn upload_backoff_ends_and_refusals_do_not_retry() {
        let now = Instant::now();
        let mut retry = UploadRetry::default();
        for expected in [30, 60, 120, 240] {
            assert!(retry.allowed(now + Duration::from_secs(250)));
            retry.finished(now, &Err(Error::Unavailable));
            assert!(!retry.allowed(now + Duration::from_secs(expected - 1)));
        }
        assert!(!retry.allowed(now + Duration::from_secs(1000)));
        for status in [413, 422, 507] {
            let mut retry = UploadRetry::default();
            retry.finished(now, &Err(Error::Status(status)));
            assert!(!retry.allowed(now + Duration::from_secs(1000)));
        }
    }

    #[test]
    fn actions_for_different_videos_keep_their_order_and_private_discards_them() {
        let mut library = ReplayLibrary::default();
        for url in [
            "https://youtu.be/abcdefghijk",
            "https://youtu.be/ABCDEFGHIJK",
        ] {
            library.videos.push(Video {
                id: VideoId::from_url(url).unwrap(),
                state: okp_core::replay_library::State::Ready,
                metadata: Metadata::default(),
                position_ms: 0,
                progress_revision: Some(0),
                file_url: None,
                error: None,
            });
        }
        library.manage_copy("https://youtu.be/abcdefghijk", Action::Save);
        library.manage_copy("https://youtu.be/ABCDEFGHIJK", Action::Delete);
        assert!(matches!(
            library.actions.pop_front(),
            Some((_, Action::Save))
        ));
        assert!(matches!(library.actions.front(), Some((_, Action::Delete))));
        library.set_private(true, 1);
        assert!(library.actions.is_empty());
        assert!(library.videos.is_empty());
    }
}
