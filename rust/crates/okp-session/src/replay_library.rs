//! Background coordination shared by the native engine session and the Linux shell.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, sync_channel};
use std::thread;
use std::time::{Duration, Instant};

use okp_core::replay_cache::ReplayCache;
use okp_core::replay_library::{
    Client, Error, Metadata, ProgressCursor, Video, VideoId, WatchTime, milliseconds,
    resume_position,
};
use okp_core::url_resolver::{OpenUrlPlan, ResolvedUrlStream};

const SYNC_INTERVAL: Duration = Duration::from_secs(12);
const RETRY_INTERVAL: Duration = Duration::from_secs(5);
const PENDING_LIMIT: usize = 12;
const SAVED_PROGRESS_LIMIT: usize = 128;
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
    opened: Option<(u64, VideoId, u64)>,
    progress_file: Option<PathBuf>,
    retained: VecDeque<SavedProgress>,
    deleted: std::collections::HashSet<VideoId>,
    resolved: Option<ResolvedMetadata>,
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
struct SavedProgress {
    id: VideoId,
    cursor: ProgressCursor,
    position: u64,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct SavedPositions {
    address: String,
    positions: VecDeque<SavedProgress>,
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
    superseded: bool,
    refused: bool,
    completed: bool,
    playing: bool,
    metadata: Metadata,
    height: Option<u64>,
    format: Option<String>,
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
        self.retained.clear();
        self.deleted.clear();
        if !self.private {
            self.restore_progress();
        }
        self.reconnect();
    }

    fn restore_progress(&mut self) {
        let Some(((address, _), path)) = self.enabled.as_ref().zip(self.progress_file.as_ref())
        else {
            return;
        };
        if let Ok(file) = std::fs::File::open(path)
            && let Ok(saved) =
                serde_json::from_reader::<_, SavedPositions>(std::io::Read::take(file, 64 * 1024))
            && &saved.address == address
            && saved.positions.len() <= SAVED_PROGRESS_LIMIT
        {
            self.retained = saved.positions;
        }
    }

    fn persist_progress(&self) {
        let Some(((address, _), path)) = self.enabled.as_ref().zip(self.progress_file.as_ref())
        else {
            return;
        };
        let Some(dir) = path.parent() else {
            return;
        };
        if self.private {
            return;
        }
        let _ = (|| -> Result<(), Box<dyn std::error::Error>> {
            std::fs::create_dir_all(dir)?;
            let mut temp = tempfile::NamedTempFile::new_in(dir)?;
            serde_json::to_writer(
                temp.as_file_mut(),
                &SavedPositions {
                    address: address.clone(),
                    positions: self.retained.clone(),
                },
            )?;
            temp.persist(path)?;
            Ok(())
        })();
    }

    fn retain_position(&mut self, active: &Watching) {
        let Some((cursor, position)) = active.cursor.zip(active.position) else {
            return;
        };
        self.retained.retain(|old| old.id != active.id);
        if Some(position) != active.synced_position {
            self.retained.push_back(SavedProgress {
                id: active.id.clone(),
                cursor,
                position,
            });
            if self.retained.len() > SAVED_PROGRESS_LIMIT {
                self.retained.pop_front();
            }
        }
        self.persist_progress();
    }

    pub fn resume_seconds(&self, video: &Video) -> Option<f64> {
        video.progress_revision?;
        let position = self
            .retained
            .iter()
            .find_map(|saved| {
                let mut cursor = saved.cursor;
                (saved.id == video.id && cursor.reconcile(video)).then_some(saved.position)
            })
            .unwrap_or(video.position_ms);
        Some(resume_position(position, video.metadata.duration_ms) as f64 / 1000.0)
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
        let stream =
            okp_core::replay_library::PlaybackStream::open(self.client.as_ref()?, video).ok()?;
        Some((video.clone(), stream))
    }

    pub fn note_opened(&mut self, generation: u64, video: &Video) {
        self.opened = video
            .progress_revision
            .map(|revision| (generation, video.id.clone(), revision));
    }

    pub fn last_position(&self, url: &str) -> Option<f64> {
        let id = VideoId::from_url(url)?;
        self.active
            .as_ref()
            .filter(|active| active.id == id)
            .and_then(|active| active.position)
            .map(|ms| ms as f64 / 1000.0)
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

    pub fn flush_on_shutdown(&mut self) {
        if let Some(mut active) = self.active.take() {
            if let Some((cursor, position)) = active.cursor.as_mut().zip(active.position)
                && Some(position) != active.synced_position
            {
                let revision = cursor.attempt(position);
                self.retain_position(&active);
                if let Some(client) = &self.client {
                    client.final_progress(&active.id, position, revision);
                }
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
        if let Some(active) = self.active.take().filter(|active| {
            active.eligible || (active.has_played && self.videos.iter().any(|v| v.id == active.id))
        }) {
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
                Reply::Collection(videos) => self.videos = videos,
                Reply::Video(video, generation, synced, cursor, superseded) => {
                    if self.deleted.contains(&video.id) {
                        continue;
                    }
                    let mut seen = None;
                    for watching in self.active.iter_mut().chain(self.pending.iter_mut()) {
                        if watching.id == video.id && watching.generation >= generation {
                            watching.synced_position = synced.or(watching.synced_position);
                            if watching.generation == generation
                                || cursor.is_some_and(|new| {
                                    watching
                                        .cursor
                                        .is_none_or(|old| new.revision() > old.revision())
                                })
                            {
                                watching.cursor = cursor;
                                watching.superseded |= superseded;
                            }
                            seen = Some(watching.clone());
                        }
                    }
                    if let Some(watching) = seen {
                        if watching.superseded {
                            self.retained.retain(|item| item.id != video.id);
                            self.persist_progress();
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
                Reply::Refused(id, generation) => {
                    self.pending
                        .retain(|watching| watching.id != id || watching.generation != generation);
                    if let Some(active) = self
                        .active
                        .as_mut()
                        .filter(|watching| watching.id == id && watching.generation == generation)
                    {
                        active.refused = true;
                    }
                }
                Reply::Saved(video) => self.upsert(video),
                Reply::Deleted(id) => {
                    self.deleted.insert(id.clone());
                    self.retained.retain(|item| item.id != id);
                    self.persist_progress();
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
            if let Ok(Some(video)) = result {
                self.upsert(video);
            }
        }

        let id = (!sample.excluded && self.private_generation != Some(sample.generation))
            .then(|| sample.url.and_then(VideoId::from_url))
            .flatten();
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
            let video = self.videos.iter().find(|video| video.id == id);
            let revision = self
                .opened
                .as_ref()
                .filter(|(generation, opened, _)| *generation == sample.generation && *opened == id)
                .map(|(_, _, revision)| *revision)
                .or_else(|| video.and_then(|video| video.progress_revision));
            let saved = self.retained.iter().find(|saved| saved.id == id);
            let cursor = saved
                .and_then(|saved| {
                    let mut cursor = saved.cursor;
                    video
                        .is_none_or(|video| cursor.reconcile(video))
                        .then_some(cursor)
                })
                .or_else(|| revision.map(ProgressCursor::new));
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
                cursor,
                superseded: false,
                refused: false,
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
            if !active.completed {
                active.position = sample.position.and_then(milliseconds).or(active.position);
            }
            if paused {
                active.last_sync = None;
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

        self.pending
            .retain(|pending| now.duration_since(pending.sampled_at) < PENDING_TIMEOUT);
        if self.upload_worker.is_none()
            && let Some(cache) = cache
        {
            let candidate = self
                .active
                .iter()
                .chain(self.pending.iter())
                .find(|watching| {
                    watching.eligible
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
            self.worker = spawn(move || synchronize(&client, &watched));
        } else if let Some(active) = self.active.as_mut().filter(|a| {
            if a.refused || self.deleted.contains(&a.id) {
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
                    && a.cursor.is_some()
                    && a.position != a.synced_position))
                && a.last_sync
                    .is_none_or(|last| now.duration_since(last) >= RETRY_INTERVAL)
        }) {
            active.last_sync = Some(now);
            let active = active.clone();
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
            None if active.eligible && cursor.is_none() && !active.superseded => {
                client.request_copy(&active.id, active.height, &active.metadata)?
            }
            None => return Ok(Reply::Refused(active.id.clone(), active.generation)),
        };
        if cursor.is_none() && !active.superseded && active.eligible {
            cursor = video.progress_revision.map(ProgressCursor::new);
        }
        let mut superseded = active.superseded;
        let mut synced = None;
        if let Some(mut expected) = cursor {
            if !expected.reconcile(&video) {
                cursor = None;
                superseded = video.progress_revision.is_some();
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
        Err(Error::Configuration | Error::Status(400..=428 | 430..=499)) => {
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
        library.retained.push_back(SavedProgress {
            id: id.clone(),
            cursor,
            position: 60_000,
        });
        library.persist_progress();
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
        assert_eq!(restarted.resume_seconds(&video), Some(60.0));
        video.progress_revision = Some(5);
        video.position_ms = 50_000;
        assert_eq!(restarted.resume_seconds(&video), Some(60.0));
        video.position_ms = 75_000;
        assert_eq!(restarted.resume_seconds(&video), Some(75.0));
        video.progress_revision = None;
        assert_eq!(restarted.resume_seconds(&video), None);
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
