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
    Client, Error, Metadata, ProgressCursor, ProgressJournal, ReplayStart, ReplayWrite,
    SavedProgress, Video, VideoId, WatchTime, milliseconds, select_replay_start,
};
use okp_core::url_resolver::{OpenUrlPlan, ResolvedUrlStream};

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
    videos: Vec<Video>,
    refresh_at: Option<Instant>,
    active: Option<Watching>,
    pending: VecDeque<Watching>,
    private_generation: Option<u64>,
    actions: VecDeque<(VideoId, Action)>,
    action_worker: Option<Receiver<Reply>>,
    upload_worker: Option<Receiver<UploadReply>>,
    upload_retry: HashMap<VideoId, UploadRetry>,
    notice: Option<&'static str>,
    opened: Option<(u64, VideoId, ReplayStart)>,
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
    clock: WatchTime,
    sampled_at: Instant,
    eligible: bool,
    has_played: bool,
    position: Option<u64>,
    last_sync: Option<Instant>,
    synced_position: Option<u64>,
    cursor: Option<ProgressCursor>,
    deferred: bool,
    start_ms: Option<u64>,
    last_played_ms: Option<u64>,
    preview: okp_core::watch_activity::PreviewGuard,
    superseded: bool,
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
    Video(Video, u64, Option<u64>, Option<ProgressCursor>, bool),
    Refused(VideoId, u64),
    Missing(VideoId, u64),
    Saved(Video),
    Deleted(VideoId),
    Unavailable,
    ActionFailed,
    Unchanged,
}

struct UploadReply {
    id: VideoId,
    result: Result<Option<Video>, Error>,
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
    pub fn from_environment() -> Self {
        let mut this = Self::default();
        if let (Ok(address), Ok(token)) = (
            std::env::var("OKP_REPLAY_LIBRARY_URL"),
            std::env::var("OKP_REPLAY_LIBRARY_TOKEN"),
        ) {
            this.configure(address, token);
        }
        this
    }

    pub fn load_settings(&mut self, config_dir: &Path) {
        #[derive(serde::Deserialize)]
        struct Connection {
            address: String,
            device_token: String,
        }
        self.progress_file = Some(config_dir.join("replay-library-positions.json"));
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
        self.active = None;
        self.pending.clear();
        self.videos.clear();
        self.refresh_at = None;
        self.actions.clear();
        self.action_worker = None;
        self.upload_worker = None;
        self.upload_retry.clear();
        self.notice = None;
        self.opened = None;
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
        if let Some((address, _)) = &self.enabled {
            self.retained = ProgressJournal::open(self.progress_file.clone(), address);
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
        {
            self.deleted.remove(&id);
            self.refused.remove(&id);
            self.cleared.remove(&id);
            self.upload_retry.remove(&id);
        }
    }

    pub fn select_start(
        &self,
        url: &str,
        history: Option<f64>,
        explicit: Option<f64>,
        automatic: bool,
    ) -> ReplayStart {
        let id = VideoId::from_url(url);
        let id = id
            .as_ref()
            .filter(|id| !self.cleared.contains(*id) && !self.deleted.contains(*id));
        let video = id.and_then(|id| self.videos.iter().find(|video| &video.id == id));
        let pending = id.and_then(|id| self.retained.get(id));
        let finished = self
            .active
            .as_ref()
            .filter(|active| active.completed && id == Some(&active.id))
            .and_then(|active| {
                Some(SavedProgress {
                    id: active.id.clone(),
                    cursor: active.cursor?,
                    position: 0,
                })
            });
        select_replay_start(
            video,
            finished.as_ref().or(pending),
            history.and_then(milliseconds),
            explicit.and_then(milliseconds),
            automatic,
        )
    }

    #[cfg(feature = "loopback-fixtures")]
    pub fn configure_loopback_fixture(
        &mut self,
        address: String,
        token: String,
    ) -> Result<(), Error> {
        self.configure(address.clone(), token.clone());
        self.client = Some(Client::for_loopback_fixture(&address, &token)?);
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
            self.active = None;
            self.pending.clear();
            self.videos.clear();
            self.actions.clear();
            self.action_worker = None;
            self.upload_worker = None;
            self.upload_retry.clear();
            self.notice = None;
            self.opened = None;
            self.refresh_at = None;
            self.client = None;
        } else {
            self.reconnect();
        }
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

    pub fn open_plan(&self, plan: OpenUrlPlan) -> OpenUrlPlan {
        match plan {
            OpenUrlPlan::ToolingMissing { url, .. }
                if self.video(&url).is_some_and(|video| video.state.playable()) =>
            {
                OpenUrlPlan::PlayDirect { url }
            }
            plan => plan,
        }
    }

    pub fn open(&self, url: &str) -> Option<(Video, okp_core::replay_library::PlaybackStream)> {
        let video = self.video(url)?;
        if self.cleared.contains(&video.id) || self.deleted.contains(&video.id) {
            return None;
        }
        let stream =
            okp_core::replay_library::PlaybackStream::open(self.client.as_ref()?, video).ok()?;
        Some((video.clone(), stream))
    }

    pub fn note_opened(
        &mut self,
        generation: u64,
        url: &str,
        start: ReplayStart,
        cause: ReplayOpenCause,
    ) {
        if let Some(id) = VideoId::from_url(url) {
            let start = if cause == ReplayOpenCause::Fallback {
                let cursor = self
                    .pending
                    .iter()
                    .chain(self.active.iter())
                    .find(|active| active.id == id)
                    .and_then(|active| active.cursor);
                ReplayStart {
                    position_ms: start.position_ms,
                    write: cursor.map_or(ReplayWrite::None, ReplayWrite::Immediate),
                }
            } else {
                start
            };
            self.opened = Some((generation, id, start));
        }
    }

    pub fn last_position(&self, url: &str) -> Option<f64> {
        let id = VideoId::from_url(url)?;
        self.active
            .as_ref()
            .filter(|active| active.id == id)
            .and_then(|active| active.position)
            .map(|ms| ms as f64 / 1000.0)
            .or_else(|| {
                self.opened
                    .as_ref()
                    .filter(|(_, opened, _)| *opened == id)
                    .and_then(|(_, _, start)| start.seconds())
            })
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
        self.active = None;
        self.pending.clear();
        self.opened = None;
        self.private_generation = Some(generation);
    }

    pub fn forget_history(&mut self, url: &str, current_generation: Option<u64>) {
        if let Some(id) = VideoId::from_url(url) {
            self.retained.forget(&id);
            self.pending.retain(|watch| watch.id != id);
            self.cleared.insert(id);
            if let Some(generation) = current_generation {
                self.private_generation = Some(generation);
                self.active = None;
                self.opened = None;
            }
        }
    }

    pub fn flush_on_shutdown(&mut self) {
        let Some(mut active) = self.active.take().filter(|active| active.has_played) else {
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
        self.notice.take()
    }

    pub fn manage_copy(&mut self, url: &str, action: Action) {
        if let Some(video) = self.video(url).filter(|video| video.state.playable()) {
            if self.actions.len() >= PENDING_LIMIT {
                self.notice = Some("Too many replay library actions. Try again.");
            } else {
                self.actions.push_back((video.id.clone(), action));
            }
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

    pub fn poll(&mut self, sample: Sample<'_>, cache: Option<&ReplayCache>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let now = Instant::now();
        for reply in [
            take_reply(&mut self.worker),
            take_reply(&mut self.action_worker),
        ]
        .into_iter()
        .flatten()
        {
            match reply {
                Reply::Collection(mut videos) => {
                    videos.retain(|video| !self.deleted.contains(&video.id));
                    for video in &videos {
                        self.refused.remove(&video.id);
                    }
                    self.videos = videos;
                }
                Reply::Video(video, generation, synced, cursor, superseded) => {
                    if self.deleted.contains(&video.id) {
                        continue;
                    }
                    let mut seen = None;
                    for watching in self.active.iter_mut().chain(self.pending.iter_mut()) {
                        if watching.id == video.id && watching.generation >= generation {
                            if watching.generation == generation {
                                watching.synced_position = synced.or(watching.synced_position);
                                watching.cursor = cursor;
                                watching.deferred &= cursor.is_none();
                                watching.superseded |= superseded;
                            } else if !watching.deferred
                                && let Some(new) = cursor
                            {
                                let inherits =
                                    watching.cursor.map_or(!new.awaiting_reply(), |old| {
                                        new.revision() > old.revision()
                                            || new.revision() == old.revision()
                                                && new.awaiting_reply()
                                    });
                                if inherits {
                                    watching.synced_position = synced.or(watching.synced_position);
                                    watching.cursor = Some(new);
                                    watching.superseded = false;
                                }
                            }
                            seen = Some(watching.clone());
                        }
                    }
                    if let Some(watching) = seen {
                        if watching.superseded {
                            self.retained.forget(&video.id);
                        } else {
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
                                || pending.generation != generation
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
                        watching.id != id || watching.generation != generation || watching.eligible
                    });
                    for watching in self.active.iter_mut().chain(self.pending.iter_mut()) {
                        if watching.id == id && watching.generation == generation {
                            watching.cursor = None;
                            watching.deferred = false;
                        }
                    }
                }
                Reply::Refused(id, generation) => {
                    self.pending
                        .retain(|watching| watching.id != id || watching.generation != generation);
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
        if let Some(UploadReply { id, result }) = take_reply(&mut self.upload_worker) {
            self.upload_retry
                .entry(id)
                .or_default()
                .finished(now, &result);
            if let Ok(Some(video)) = result
                && !self.deleted.contains(&video.id)
            {
                self.upsert(video);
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
                self.active = None;
            } else {
                self.source_changed();
            }
        }
        if let Some(id) = id {
            let decision = self
                .opened
                .as_ref()
                .filter(|(generation, opened, _)| *generation == sample.generation && *opened == id)
                .map_or_else(
                    || {
                        self.select_start(
                            sample.url.unwrap_or_default(),
                            None,
                            sample.position,
                            true,
                        )
                    },
                    |(_, _, start)| *start,
                );
            let active = self.active.get_or_insert_with(|| Watching {
                id,
                generation: sample.generation,
                clock: WatchTime::default(),
                sampled_at: now,
                eligible: false,
                has_played: false,
                position: None,
                last_sync: None,
                synced_position: None,
                cursor: match decision.write {
                    ReplayWrite::Immediate(cursor) => Some(cursor),
                    _ => None,
                },
                deferred: matches!(decision.write, ReplayWrite::Deferred { .. }),
                start_ms: decision.position_ms,
                last_played_ms: None,
                preview: okp_core::watch_activity::PreviewGuard::after_the_end(),
                superseded: false,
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
            active.eligible = active
                .clock
                .sample(now.duration_since(active.sampled_at), playing);
            active.sampled_at = now;
            active.playing = playing;
            if let Some(position) = sample.position {
                if playing {
                    let played = milliseconds(position);
                    active.start_ms = active.start_ms.or(played);
                    active.last_played_ms = played;
                }
                active.preview.observe(now, position, playing);
            }
            if !active.completed {
                active.position = sample.position.and_then(milliseconds).or(active.position);
            }
            if paused {
                active.last_sync = None;
            }
            // The first collection response can arrive after playback is under way.
            // Compare the actual start without seeking a video that is already open.
            if active.cursor.is_none()
                && !active.superseded
                && active.has_played
                && let Some(video) = self.videos.iter().find(|video| video.id == active.id)
            {
                let start = select_replay_start(
                    Some(video),
                    self.retained.get(&active.id),
                    None,
                    active.start_ms.or(Some(0)),
                    true,
                );
                active.deferred = matches!(start.write, ReplayWrite::Deferred { .. });
                if matches!(start.write, ReplayWrite::Immediate(_)) {
                    active.cursor = start
                        .write
                        .cursor_after_viewing(active.last_played_ms, &active.preview);
                }
            }
        }
        if self.action_worker.is_none()
            && let Some((id, action)) = self.actions.pop_front()
        {
            let client = client.clone();
            self.action_worker = spawn(move || {
                let outcome = match action {
                    Action::Save => client.save(&id).map(Reply::Saved),
                    Action::Delete => client.delete(&id).map(|()| Reply::Deleted(id)),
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
                let client = client.clone();
                let cache = cache.clone();
                let id = watching.id.clone();
                let format = watching.format.clone();
                self.upload_worker = spawn(move || {
                    let result = client.upload_cached(&id, &cache, format.as_deref());
                    UploadReply { id, result }
                });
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
                    && !a.superseded
                    && (a.cursor.is_some() || a.deferred)
                    && a.position != a.synced_position))
                && a.last_sync
                    .is_none_or(|last| now.duration_since(last) >= RETRY_INTERVAL)
        }) {
            active.last_sync = Some(now);
            let active = active.clone();
            self.checkpoint_write(&active);
            self.worker = spawn(move || synchronize(&client, &active));
        } else if self.refresh_at.is_none_or(|at| now >= at) {
            self.refresh_at = Some(now + SYNC_INTERVAL);
            self.worker = spawn(move || match client.list() {
                Ok(videos) => Reply::Collection(videos),
                Err(Error::Unavailable | Error::Status(401 | 403 | 503)) => Reply::Unavailable,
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
            self.refresh_at
        }
    }
}

fn synchronize(client: &Client, active: &Watching) -> Reply {
    let result: Result<Reply, Error> = (|| {
        let mut cursor = active.cursor;
        let mut video = match client.get(&active.id)? {
            Some(existing) => existing,
            None if active.eligible && !active.superseded => {
                cursor = None;
                client.request_copy(&active.id, active.height, &active.metadata)?
            }
            None => return Ok(Reply::Missing(active.id.clone(), active.generation)),
        };
        if cursor.is_none() && !active.superseded && active.has_played {
            let start =
                select_replay_start(Some(&video), None, None, active.start_ms.or(Some(0)), true);
            cursor = start
                .write
                .cursor_after_viewing(active.last_played_ms, &active.preview);
            return Ok(Reply::Video(video, active.generation, None, cursor, false));
        }
        let mut superseded = active.superseded;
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
            active.generation,
            synced,
            cursor,
            superseded,
        ))
    })();
    match result {
        Ok(reply) => reply,
        Err(Error::Configuration | Error::Status(400..=428 | 430..=499 | 507)) => {
            Reply::Refused(active.id.clone(), active.generation)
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
        let url = video.id.watch_url();
        restarted.videos = vec![video.clone()];
        assert_eq!(
            restarted.select_start(&url, None, None, true).seconds(),
            Some(60.0)
        );
        video.progress_revision = Some(5);
        video.position_ms = 50_000;
        restarted.videos = vec![video.clone()];
        assert_eq!(
            restarted.select_start(&url, None, None, true).seconds(),
            Some(60.0)
        );
        video.position_ms = 75_000;
        restarted.videos = vec![video.clone()];
        assert_eq!(
            restarted.select_start(&url, None, None, true).seconds(),
            Some(75.0)
        );
        video.progress_revision = None;
        restarted.videos = vec![video.clone()];
        assert_eq!(
            restarted.select_start(&url, None, None, true).seconds(),
            None
        );
    }

    #[test]
    fn a_playback_starting_outside_the_library_keeps_the_known_revision() {
        use okp_core::replay_library::State;
        let url = "https://youtu.be/abcdefghijk";
        let id = VideoId::from_url(url).unwrap();
        let mut library = ReplayLibrary::default();
        library.configure(
            "https://example.invalid".to_owned(),
            "synthetic-token".to_owned(),
        );
        library.videos.push(Video {
            id: id.clone(),
            state: State::Ready,
            metadata: Metadata::default(),
            file_url: None,
            error: None,
            progress_revision: Some(8),
            position_ms: 30_000,
        });
        let start = library.select_start(url, Some(12.0), None, true);
        assert_eq!(start.seconds(), Some(30.0));
        library.note_opened(1, url, start, ReplayOpenCause::User);
        let (_send, receive) = sync_channel(1);
        library.worker = Some(receive);
        library.poll(
            Sample {
                generation: 1,
                url: Some(url),
                position: Some(42.0),
                duration: Some(90.0),
                playing: true,
                excluded: false,
            },
            None,
        );
        let active = library.active.as_ref().unwrap();
        assert_eq!(active.cursor.map(|cursor| cursor.revision()), Some(8));
        library.videos.clear();
        library.source_changed();
        assert_eq!(library.retained.get(&id).unwrap().position, 42_000);
        library.set_private(true, 2);
        library.poll(
            Sample {
                generation: 2,
                url: Some(url),
                position: Some(55.0),
                duration: Some(90.0),
                playing: true,
                excluded: true,
            },
            None,
        );
        assert_eq!(library.retained.get(&id).unwrap().position, 42_000);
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
        let start = library.select_start(url, Some(30.0), None, true);
        library.begin_open(url, ReplayOpenCause::Automatic);
        library.note_opened(2, url, start, ReplayOpenCause::Automatic);
        assert!(library.deleted.contains(&id));
        library.begin_open(url, ReplayOpenCause::User);
        library.note_opened(3, url, start, ReplayOpenCause::User);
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
