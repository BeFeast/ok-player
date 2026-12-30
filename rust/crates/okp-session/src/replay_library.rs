//! Background coordination shared by the native engine session and the Linux shell.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, sync_channel};
use std::thread;
use std::time::{Duration, Instant};

use okp_core::replay_cache::ReplayCache;
use okp_core::replay_library::{Client, Error, Metadata, Video, VideoId, WatchTime, milliseconds};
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
    action: Option<(VideoId, Action)>,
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
    Video(Video, u64, Option<u64>),
    Saved(Video),
    Deleted(VideoId),
    Unavailable,
    Unchanged,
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

    pub fn load_settings(&mut self, config_dir: &std::path::Path) {
        #[derive(serde::Deserialize)]
        struct Connection {
            address: String,
            device_token: String,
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
        self.action = None;
        self.enabled = Some((address, token));
        self.reconnect();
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
            self.action = None;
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

    pub fn manage_copy(&mut self, url: &str, action: Action) {
        if let Some(video) = self.video(url).filter(|video| video.state.playable()) {
            self.action = Some((video.id.clone(), action));
        }
    }

    pub fn source_changed(&mut self) {
        if let Some(active) = self.active.take().filter(|active| {
            active.eligible || (active.has_played && self.videos.iter().any(|v| v.id == active.id))
        }) {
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
        if let Some(reply) = self
            .worker
            .as_ref()
            .and_then(|worker| match worker.try_recv() {
                Ok(reply) => Some(reply),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Reply::Unavailable),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
            })
        {
            self.worker = None;
            match reply {
                Reply::Collection(videos) => self.videos = videos,
                Reply::Video(video, generation, synced) => {
                    let active = self
                        .active
                        .as_mut()
                        .filter(|active| active.id == video.id && active.generation == generation);
                    if let Some(active) = active {
                        active.synced_position = synced.or(active.synced_position);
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
                                || pending
                                    .position
                                    .is_some_and(|p| Some(p) != synced.or(pending.synced_position))
                        });
                    }
                    if let Some(pending) = self
                        .pending
                        .iter_mut()
                        .find(|p| p.id == video.id && p.generation == generation)
                    {
                        pending.synced_position = synced.or(pending.synced_position);
                    }
                    self.videos.retain(|other| other.id != video.id);
                    self.videos.insert(0, video);
                }
                Reply::Saved(video) => {
                    self.videos.retain(|other| other.id != video.id);
                    self.videos.insert(0, video);
                }
                Reply::Deleted(id) => {
                    self.videos.retain(|other| other.id != id);
                    self.pending.retain(|pending| pending.id != id);
                    if let Some(watching) = self.active.take_if(|watching| watching.id == id) {
                        self.private_generation = Some(watching.generation);
                    }
                }
                Reply::Unavailable => self.videos.clear(),
                Reply::Unchanged => {}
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
            active.position = sample.position.and_then(milliseconds).or(active.position);
            if paused {
                active.last_sync = None;
            }
        }
        if self.worker.is_some() {
            return;
        }

        self.pending
            .retain(|pending| now.duration_since(pending.sampled_at) < PENDING_TIMEOUT);
        if let Some((id, action)) = self.action.take() {
            self.spawn(move || match action {
                Action::Save => handle(client.save(&id).map(Reply::Saved)),
                Action::Delete => handle(client.delete(&id).map(|()| Reply::Deleted(id))),
            });
        } else if let Some(pending) = self.pending.iter_mut().find(|pending| {
            pending
                .last_sync
                .is_none_or(|last| now.duration_since(last) >= RETRY_INTERVAL)
        }) {
            pending.last_sync = Some(now);
            let watched = pending.clone();
            let cache = cache.cloned();
            self.spawn(move || synchronize(&client, &watched, cache.as_ref()));
        } else if let Some(active) = self.active.as_mut().filter(|a| {
            let unresolved = self
                .videos
                .iter()
                .find(|video| video.id == a.id)
                .is_none_or(|video| !video.state.playable());
            (unresolved || a.position != a.synced_position)
                && (a.eligible || a.has_played && !unresolved)
                && a.last_sync
                    .is_none_or(|last| now.duration_since(last) >= RETRY_INTERVAL)
        }) {
            active.last_sync = Some(now);
            let active = active.clone();
            let cache = cache.cloned();
            self.spawn(move || synchronize(&client, &active, cache.as_ref()));
        } else if self.refresh_at.is_none_or(|at| now >= at) {
            self.refresh_at = Some(now + SYNC_INTERVAL);
            self.spawn(move || handle(client.list().map(Reply::Collection)));
        }
    }

    pub(crate) fn next_wake(&self, now: Instant) -> Option<Instant> {
        self.client.as_ref()?;
        if self.worker.is_some()
            || !self.pending.is_empty()
            || self.action.is_some()
            || self.active.as_ref().is_some_and(|active| active.playing)
        {
            Some(now + Duration::from_millis(250))
        } else {
            self.refresh_at
        }
    }

    fn spawn(&mut self, work: impl FnOnce() -> Reply + Send + 'static) {
        let (send, receive) = sync_channel(1);
        if thread::Builder::new()
            .name("okp-replay-library".to_owned())
            .spawn(move || {
                let _ = send.send(work());
            })
            .is_ok()
        {
            self.worker = Some(receive);
        }
    }
}

fn handle(result: Result<Reply, Error>) -> Reply {
    match result {
        Ok(reply) => reply,
        Err(Error::Unavailable | Error::Status(401 | 403 | 500..=599)) => Reply::Unavailable,
        Err(_) => Reply::Unchanged,
    }
}

fn synchronize(client: &Client, active: &Watching, cache: Option<&ReplayCache>) -> Reply {
    handle((|| {
        let mut video = match client.get(&active.id)? {
            Some(existing) => existing,
            None if active.eligible => {
                client.request_copy(&active.id, active.height, &active.metadata)?
            }
            None => return Ok(Reply::Unchanged),
        };
        let synced = active
            .position
            .filter(|position| Some(*position) != active.synced_position);
        if let Some(position) = synced {
            client.progress(&active.id, position)?;
            video.position_ms = position;
        }
        if video.needs_upload()
            && let Some(cache) = cache
            && let Some(uploaded) =
                client.upload_cached(&active.id, cache, active.format.as_deref())?
        {
            video = uploaded;
        }
        Ok(Reply::Video(video, active.generation, synced))
    })())
}

impl Drop for ReplayLibrary {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}
