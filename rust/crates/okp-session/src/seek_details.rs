//! Portable seek details, A–B loop projection, frame stepping, Go to Time,
//! Copy current time, and single-worker seek-preview thumbnail scheduling/caching.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};

use okp_core::ab_loop::{self, AbLoopMarker, AbLoopPoints, AbLoopRegion};
use okp_core::clip_export::{ClipExportLimits, ClipExportTooling, clip_export_eligibility};
use okp_core::jellyfin;
use okp_core::seek_preview::{
    self, DEFAULT_CACHE_CAPACITY, HoverProjection, PREVIEW_THUMB_HEIGHT, PREVIEW_THUMB_WIDTH,
    PreviewCapability, PreviewChapter, PreviewCompletion, PreviewJob, PreviewScheduleDecision,
    PreviewScheduler, PreviewSource,
};
use okp_core::youtube_storyboard_timeline::StoryboardTimeline;
use okp_core::{seek_readout, time_code};
use okp_mpv::{AbLoopState, Mpv, MpvError};
use serde::{Deserialize, Serialize};

use crate::protocol::{MediaSource, SessionSnapshot, SourceKind, Status};
use crate::storyboard_hover::StoryboardCells;

/// Expected byte length of one decoded 160×90 BGRx preview frame.
pub const PREVIEW_FRAME_BYTES: usize = PREVIEW_THUMB_WIDTH * PREVIEW_THUMB_HEIGHT * 4;

/// Only consult the in-process registry on a shell query. Manifest and tile
/// requests must run outside both the session and scheduler locks. A stream
/// offers frames when the session gave the worker its public storyboard or
/// completed replay (#1357).
fn has_thumbnails<F>(source: &MediaSource, worker: &SessionPreviewWorker<F>) -> bool {
    match source.kind {
        SourceKind::Local => !jellyfin::is_direct_play(&source.location),
        SourceKind::Url => {
            jellyfin::has_trickplay_source(&source.location)
                || worker.offers_stream_frames(&source.location)
        }
    }
}

/// The preview source a file or Jellyfin handoff has on its own. Any other
/// stream has none here: only the session knows whether it is public and has
/// a storyboard or a completed replay.
pub(crate) fn media_preview_source(source: &MediaSource) -> Option<PreviewSource> {
    if jellyfin::is_direct_play(&source.location) {
        (source.kind == SourceKind::Url).then(|| PreviewSource::Jellyfin(source.location.clone()))
    } else {
        source.local_path().map(PreviewSource::Local)
    }
}

/// `{"seek_details":{"action":{...}}}` inside a command envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum SeekDetailsAction {
    /// Step playback by one video frame (`forward: true` = `.`, `false` = `,`).
    FrameStep { forward: bool },
    /// Parse and seek to a user-supplied timecode or seconds value.
    GoToTime { text: String },
    /// Cycle A–B loop: inactive -> set A -> set B -> clear.
    ToggleAbLoop {},
    /// Clear any active A–B loop endpoints.
    ClearAbLoop {},
    /// Format the current playhead timestamp for the clipboard and emit confirmation.
    CopyCurrentTime {},
    /// Pointer left the scrubber; cancel queued hover probes while keeping cache warm.
    ClearPreviewHover {},
}

/// The answer to a `seek_details` command inside `{"result":{"seek_details":{"result":{...}}}}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum SeekDetailsActionResult {
    Stepped {
        target: f64,
        readout: String,
    },
    Jumped {
        target: f64,
        readout: String,
    },
    InvalidTimecode {
        message: String,
    },
    CopiedTime {
        text: String,
        readout: String,
    },
    AbLoopUpdated {
        ab_loop: Box<AbLoopView>,
        notice: Option<String>,
    },
    Cleared {},
    Unavailable {
        message: String,
    },
}

/// Cycle A → B → clear and read back the endpoints accepted by the engine.
pub fn toggle_mpv_ab_loop(mpv: &Mpv) -> Result<AbLoopState, MpvError> {
    mpv.toggle_ab_loop()?;
    mpv.ab_loop_state()
}

/// Projected A–B loop state for the scrubber, badge, menus, and M30 Clip Export.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AbLoopView {
    pub a: Option<f64>,
    pub b: Option<f64>,
    pub active: bool,
    pub looping: bool,
    pub a_label: Option<String>,
    pub b_label: Option<String>,
    pub indicator: Option<String>,
    pub markers: Vec<AbLoopMarker>,
    pub region: Option<AbLoopRegion>,
    pub clip_export_ready: bool,
}

impl AbLoopView {
    #[must_use]
    pub fn project(points: AbLoopPoints, duration: Option<f64>) -> Self {
        let clean = points.sanitized();
        let (markers, region) = ab_loop::markers_and_region(clean, duration);
        let clip_export_ready = clip_export_eligibility(
            clean.a,
            clean.b,
            ClipExportTooling::Available,
            ClipExportLimits::default(),
        )
        .is_ready();
        Self {
            a: clean.a,
            b: clean.b,
            active: clean.is_active(),
            looping: clean.is_looping(),
            a_label: clean.a.map(time_code::format_clock),
            b_label: clean.b.map(time_code::format_clock),
            indicator: ab_loop::format_indicator(clean),
            markers,
            region,
            clip_export_ready,
        }
    }
}

/// Scoped seek details projection returned by `Query::SeekDetails {}`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeekDetailsView {
    pub has_media: bool,
    pub seekable: bool,
    pub live_unknown_duration: bool,
    pub position: Option<f64>,
    pub duration: Option<f64>,
    pub container_fps: Option<f64>,
    pub current_frame: Option<i64>,
    pub current_readout: Option<String>,
    pub copy_time_text: Option<String>,
    pub go_to_time_initial: String,
    pub go_to_time_hint: String,
    pub preview_capability: PreviewCapability,
    pub source_generation: u64,
    pub ab_loop: AbLoopView,
}

impl SeekDetailsView {
    #[must_use]
    pub fn project(
        snapshot: &SessionSnapshot,
        container_fps: Option<f64>,
        ab_loop: AbLoopPoints,
        source_generation: u64,
        worker: &SessionPreviewWorker,
    ) -> Self {
        let has_media = snapshot.source.is_some();
        let is_url = snapshot
            .source
            .as_ref()
            .is_some_and(|source| source.kind == SourceKind::Url);
        let duration = snapshot
            .duration
            .filter(|value| value.is_finite() && *value > 0.0);
        let position = snapshot
            .time_pos
            .filter(|value| value.is_finite() && *value >= 0.0);
        let loaded = matches!(
            snapshot.status,
            Status::Playing | Status::Paused | Status::Ended
        );
        let seekable = has_media && loaded && duration.is_some();
        let live_unknown_duration = has_media && is_url && duration.is_none();
        let fps = container_fps.filter(|value| value.is_finite() && *value > 0.0);
        let current_frame = position.and_then(|pos| seek_readout::frame_number(pos, fps));
        let current_readout = position.map(|pos| seek_readout::format_readout(pos, fps));
        let copy_time_text = position.and_then(seek_readout::format_copy_time);
        let go_to_time_initial = position
            .map(time_code::format)
            .unwrap_or_else(|| "0:00".to_owned());
        let go_to_time_hint = match duration {
            Some(dur) => format!("Duration {}", time_code::format(dur)),
            None => "Duration unknown".to_owned(),
        };
        let preview_capability = seek_preview::capability(
            has_media && loaded,
            snapshot
                .source
                .as_ref()
                .is_some_and(|source| has_thumbnails(source, worker)),
            duration,
        );

        Self {
            has_media,
            seekable,
            live_unknown_duration,
            position,
            duration,
            container_fps: fps,
            current_frame,
            current_readout,
            copy_time_text,
            go_to_time_initial,
            go_to_time_hint,
            preview_capability,
            source_generation,
            ab_loop: AbLoopView::project(ab_loop, duration),
        }
    }
}

/// Hover preview projection returned by `Query::SeekPreview { fraction }`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeekPreviewView {
    pub visible: bool,
    pub capability: PreviewCapability,
    pub source_generation: u64,
    pub fraction: f64,
    pub time: f64,
    pub time_label: String,
    pub chapter_index: Option<usize>,
    pub chapter_title: Option<String>,
    pub thumbnail_time: Option<f64>,
    pub thumbnail_key: Option<String>,
    pub thumbnail_ready: bool,
}

impl SeekPreviewView {
    #[must_use]
    pub fn project(
        snapshot: &SessionSnapshot,
        fraction: f64,
        worker: &SessionPreviewWorker,
    ) -> Self {
        let loaded = matches!(
            snapshot.status,
            Status::Playing | Status::Paused | Status::Ended
        );
        let has_media = snapshot.source.is_some() && loaded;
        let duration = snapshot
            .duration
            .filter(|value| value.is_finite() && *value > 0.0);
        let chapters: Vec<PreviewChapter<'_>> = snapshot
            .chapters
            .iter()
            .enumerate()
            .map(|(index, chapter)| PreviewChapter {
                index,
                time: chapter.time,
                title: chapter.title.as_deref(),
            })
            .collect();
        let mut hover = seek_preview::project_hover(
            has_media,
            snapshot
                .source
                .as_ref()
                .is_some_and(|source| has_thumbnails(source, worker)),
            duration,
            &chapters,
            fraction,
        );
        if hover.thumbnail_time.is_some()
            && let Some(time) = worker.cell_time(hover.time)
        {
            hover.thumbnail_time = Some(time);
        }
        Self::schedule(hover, worker)
    }

    /// Project the time, chapter and thumbnail request from a native shell's playback state.
    pub fn project_hover<F: Send + 'static>(
        has_media: bool,
        is_local: bool,
        duration: Option<f64>,
        chapters: &[PreviewChapter<'_>],
        fraction: f64,
        worker: &SessionPreviewWorker<F>,
    ) -> Self {
        let hover = seek_preview::project_hover(has_media, is_local, duration, chapters, fraction);
        Self::schedule(hover, worker)
    }

    fn schedule<F: Send + 'static>(
        hover: HoverProjection,
        worker: &SessionPreviewWorker<F>,
    ) -> Self {
        let generation = worker.generation();

        if !hover.visible {
            worker.clear_hover();
            return Self {
                visible: false,
                capability: hover.capability,
                source_generation: generation,
                fraction: hover.fraction,
                time: hover.time,
                time_label: hover.time_label,
                chapter_index: None,
                chapter_title: None,
                thumbnail_time: None,
                thumbnail_key: None,
                thumbnail_ready: false,
            };
        }

        let (thumbnail_key, thumbnail_ready) = match hover.thumbnail_time {
            Some(thumb_time) => {
                let (key, ready) = worker.request_frame(thumb_time);
                (key, ready)
            }
            None => {
                worker.clear_hover();
                (None, false)
            }
        };

        Self {
            visible: true,
            capability: hover.capability,
            source_generation: generation,
            fraction: hover.fraction,
            time: hover.time,
            time_label: hover.time_label,
            chapter_index: hover.chapter_index,
            chapter_title: hover.chapter_title,
            thumbnail_time: hover.thumbnail_time,
            thumbnail_key,
            thumbnail_ready,
        }
    }
}

struct PreviewWorkerState<F> {
    scheduler: PreviewScheduler,
    frames: HashMap<String, F>,
    next_job: Option<PreviewJob>,
    ready_events: Vec<(String, u64)>,
    /// The stream page a storyboard or replay source belongs to (#1357).
    stream_page: Option<String>,
    shutdown: bool,
    /// Tests hold the worker back so a queued job stays unstarted.
    #[cfg(test)]
    held: bool,
}

struct PreviewWorkerShared<F> {
    state: Mutex<PreviewWorkerState<F>>,
    wake: Condvar,
    notify_session: Arc<dyn Fn() + Send + Sync>,
}

/// Single-thread background preview frame decoder + bounded in-memory cache
/// driven by [`okp_core::seek_preview::PreviewScheduler`].
///
/// Never writes seek-hover thumbnails to disk (Private Session safe by construction).
pub struct SessionPreviewWorker<F = Vec<u8>> {
    shared: Arc<PreviewWorkerShared<F>>,
    thread: Option<JoinHandle<()>>,
    /// Storyboard sheets of the default decoder, emptied on every source
    /// change so a Private Session or another video keeps none (#1357).
    storyboard_cells: Option<Arc<StoryboardCells>>,
}

impl SessionPreviewWorker {
    pub(crate) fn new(notify_session: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self::with_storyboard_cells(notify_session, StoryboardCells::new())
    }

    /// The default decoders, with storyboard sheets from `storyboard_cells`.
    /// Sheets live in this worker's memory only (#1357).
    pub(crate) fn with_storyboard_cells(
        notify_session: Arc<dyn Fn() + Send + Sync>,
        storyboard_cells: StoryboardCells,
    ) -> Self {
        let storyboard_cells = Arc::new(storyboard_cells);
        let cells = Arc::clone(&storyboard_cells);
        let mut worker = Self::with_source_decoder(
            notify_session,
            move |source, time| {
                match source {
                    PreviewSource::Local(path) | PreviewSource::Replay(path) => {
                        okp_mpv::decode_frame_at(path.to_str()?, time)
                    }
                    PreviewSource::Jellyfin(location) => {
                        jellyfin::trickplay_preview(location, time)
                    }
                    PreviewSource::Storyboard { timeline, .. } => cells.frame(timeline, time),
                }
                .filter(|bytes| bytes.len() == PREVIEW_FRAME_BYTES)
            },
            DEFAULT_CACHE_CAPACITY,
        );
        worker.storyboard_cells = Some(storyboard_cells);
        worker
    }

    /// Copy one cached 160×90 BGRx preview frame into `output`.
    pub fn copy_frame(&self, key: &str, output: &mut [u8]) -> bool {
        if output.len() != PREVIEW_FRAME_BYTES {
            return false;
        }
        let state = lock(&self.shared.state);
        if let Some(PreviewSource::Jellyfin(location)) = state.scheduler.source()
            && !jellyfin::has_trickplay_source(location)
        {
            return false;
        }
        let Some(pixels) = state.frames.get(key) else {
            return false;
        };
        if pixels.len() != PREVIEW_FRAME_BYTES {
            return false;
        }
        output.copy_from_slice(pixels);
        true
    }
}

impl<F: Send + 'static> SessionPreviewWorker<F> {
    /// Run a native decoder off-thread with the same coalescing and stale-source
    /// rules as the default frame decoder. Frame handles are cached per source.
    pub fn with_decoder(
        notify_session: Arc<dyn Fn() + Send + Sync>,
        decoder: impl Fn(&Path, f64) -> Option<F> + Send + 'static,
        capacity: usize,
    ) -> Self {
        Self::with_source_decoder(
            notify_session,
            move |source, time| match source {
                PreviewSource::Local(path) | PreviewSource::Replay(path) => decoder(path, time),
                PreviewSource::Jellyfin(_) | PreviewSource::Storyboard { .. } => None,
            },
            capacity,
        )
    }

    /// Like [`Self::with_decoder`], plus a decoder for YouTube storyboard
    /// sources (#1441). Storyboard frames stay in this worker's memory.
    pub fn with_hover_decoders(
        notify_session: Arc<dyn Fn() + Send + Sync>,
        local: impl Fn(&Path, f64) -> Option<F> + Send + 'static,
        storyboard: impl Fn(&StoryboardTimeline, f64) -> Option<F> + Send + 'static,
        capacity: usize,
    ) -> Self {
        Self::with_source_decoder(
            notify_session,
            move |source, time| match source {
                PreviewSource::Local(path) | PreviewSource::Replay(path) => local(path, time),
                PreviewSource::Storyboard { timeline, .. } => storyboard(timeline, time),
                PreviewSource::Jellyfin(_) => None,
            },
            capacity,
        )
    }

    /// Switch to any hover source (a local file, a storyboard plan, or none).
    /// A changed source drops every cached frame. Returns `(generation, changed)`.
    pub fn set_hover_source(&self, source: Option<PreviewSource>) -> (u64, bool) {
        self.set_preview_source(source)
    }

    pub(crate) fn with_source_decoder(
        notify_session: Arc<dyn Fn() + Send + Sync>,
        decoder: impl Fn(&PreviewSource, f64) -> Option<F> + Send + 'static,
        capacity: usize,
    ) -> Self {
        let shared = Arc::new(PreviewWorkerShared {
            state: Mutex::new(PreviewWorkerState {
                scheduler: PreviewScheduler::new(capacity),
                frames: HashMap::new(),
                next_job: None,
                ready_events: Vec::new(),
                stream_page: None,
                shutdown: false,
                #[cfg(test)]
                held: false,
            }),
            wake: Condvar::new(),
            notify_session,
        });
        let worker_shared = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("okp-seek-preview".to_owned())
            .spawn(move || preview_worker_loop(&worker_shared, decoder))
            .ok();
        Self {
            shared,
            thread,
            storyboard_cells: None,
        }
    }

    pub fn generation(&self) -> u64 {
        lock(&self.shared.state).scheduler.generation()
    }

    /// Update the active local source path (`None` for idle or streams).
    /// Returns `(generation, changed)`.
    pub fn set_source(&self, source_path: Option<&Path>) -> (u64, bool) {
        self.set_preview_source(source_path.map(|path| PreviewSource::Local(path.to_owned())))
    }

    /// Switch the active preview source. Track a Jellyfin handoff identity even
    /// while libmpv claims it: eligibility is checked at hover time, so sign-out
    /// and missing manifests take effect. Returns `(generation, changed)`.
    pub(crate) fn set_preview_source(&self, source: Option<PreviewSource>) -> (u64, bool) {
        self.switch_source(source, None)
    }

    /// Switch to the storyboard or completed replay of the stream at `page`.
    /// Only that stream's hover offers its frames (#1357).
    pub(crate) fn set_stream_preview_source(
        &self,
        page: &str,
        source: PreviewSource,
    ) -> (u64, bool) {
        self.switch_source(Some(source), Some(page.to_owned()))
    }

    fn switch_source(&self, source: Option<PreviewSource>, page: Option<String>) -> (u64, bool) {
        let mut state = lock(&self.shared.state);
        state.stream_page = page;
        let before = state.scheduler.generation();
        let after = state.scheduler.set_preview_source(source);
        if after != before {
            if let Some(cells) = &self.storyboard_cells {
                cells.clear();
            }
            state.frames.clear();
            state.next_job = None;
            state.ready_events.clear();
            (after, true)
        } else {
            (after, false)
        }
    }

    pub fn clear_hover(&self) {
        let mut state = lock(&self.shared.state);
        state.scheduler.clear_hover();
        // A job the worker has not picked up yet is dropped; the scheduler must
        // know, or it would wait for it forever (#1060).
        if let Some(job) = state.next_job.take() {
            state.scheduler.abandon(&job);
        }
    }

    /// Schedule or look up a quantized timestamp for the active preview source.
    /// Returns `(Some(key), ready)` when a source is active.
    pub fn request_frame(&self, time: f64) -> (Option<String>, bool) {
        if self.thread.is_none() {
            return (None, false);
        }
        let mut state = lock(&self.shared.state);
        match state.scheduler.request(time) {
            Some(PreviewScheduleDecision::Cached { key }) => {
                let ready = state.frames.contains_key(&key);
                (Some(key), ready)
            }
            Some(PreviewScheduleDecision::Failed { key }) => (Some(key), false),
            Some(PreviewScheduleDecision::InFlight { key, .. })
            | Some(PreviewScheduleDecision::Queued { key, .. }) => (Some(key), false),
            Some(PreviewScheduleDecision::DecodeNow(job)) => {
                let key = job.key.clone();
                state.next_job = Some(job);
                self.shared.wake.notify_one();
                (Some(key), false)
            }
            None => (None, false),
        }
    }

    /// Drain newly decoded `(key, source_generation)` notifications for the session event loop.
    pub fn drain_ready(&self) -> Vec<(String, u64)> {
        let mut state = lock(&self.shared.state);
        std::mem::take(&mut state.ready_events)
    }

    /// Fetch a cached native frame handle.
    pub fn frame(&self, key: &str) -> Option<F>
    where
        F: Clone,
    {
        lock(&self.shared.state).frames.get(key).cloned()
    }

    /// Stop scheduling jobs when a native window closes, without waiting for its
    /// in-flight decoder on the UI thread.
    pub fn shutdown_detached(&mut self) {
        self.stop();
        self.thread.take();
    }

    pub fn shutdown(&self) {
        self.stop();
    }
}

impl<F> SessionPreviewWorker<F> {
    /// Whether the active source gives frames for the stream at `location`:
    /// its public storyboard or its completed replay.
    pub fn offers_stream_frames(&self, location: &str) -> bool {
        let state = lock(&self.shared.state);
        self.thread.is_some()
            && state.stream_page.as_deref() == Some(location)
            && matches!(
                state.scheduler.source(),
                Some(PreviewSource::Storyboard { .. } | PreviewSource::Replay(_))
            )
    }

    /// The time of the preview cell that shows `time`, for sources made of
    /// cells. Every pointer position in a cell shares one cache key. Never
    /// waits for I/O.
    fn cell_time(&self, time: f64) -> Option<f64> {
        match lock(&self.shared.state).scheduler.source()? {
            // Trickplay tiles cover intervals starting at their timestamp.
            // Before the first manifest arrives, ask for the actual pointer
            // time, never a rounded local keyframe in the next interval.
            PreviewSource::Jellyfin(location) => Some(
                jellyfin::trickplay_time(location, time)
                    .unwrap_or_else(|| (time * 1000.0).floor() / 1000.0),
            ),
            PreviewSource::Storyboard { timeline, .. } => timeline.cell_start(time),
            PreviewSource::Local(_) | PreviewSource::Replay(_) => None,
        }
    }

    fn stop(&self) {
        let mut state = lock(&self.shared.state);
        state.shutdown = true;
        state.next_job = None;
        self.shared.wake.notify_one();
    }
}

impl<F> Drop for SessionPreviewWorker<F> {
    fn drop(&mut self) {
        self.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn preview_worker_loop<F>(
    shared: &PreviewWorkerShared<F>,
    decoder: impl Fn(&PreviewSource, f64) -> Option<F>,
) {
    loop {
        let job = {
            let mut state = lock(&shared.state);
            while (state.next_job.is_none() || worker_held(&state)) && !state.shutdown {
                state = shared
                    .wake
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
            if state.shutdown {
                return;
            }
            state.next_job.take()
        };
        let Some(job) = job else {
            continue;
        };

        let decoded = decoder(&job.source, job.time);
        let succeeded = decoded.is_some();

        let should_notify = {
            let mut state = lock(&shared.state);
            if state.shutdown {
                return;
            }
            match state
                .scheduler
                .complete(job.generation, &job.key, succeeded)
            {
                PreviewCompletion::Stale => false,
                PreviewCompletion::Applied {
                    show_now,
                    evicted,
                    next,
                } => {
                    if let Some(evicted_key) = evicted {
                        state.frames.remove(&evicted_key);
                    }
                    if let Some(bytes) = decoded {
                        state.frames.insert(job.key.clone(), bytes);
                    }
                    if let Some(next_job) = next {
                        state.next_job = Some(next_job);
                    }
                    if show_now {
                        state.ready_events.push((job.key.clone(), job.generation));
                        true
                    } else {
                        false
                    }
                }
            }
        };

        if should_notify {
            (shared.notify_session)();
        }
    }
}

#[cfg(test)]
fn worker_held<F>(state: &PreviewWorkerState<F>) -> bool {
    state.held
}

#[cfg(not(test))]
fn worker_held<F>(_state: &PreviewWorkerState<F>) -> bool {
    false
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn hold(worker: &SessionPreviewWorker, held: bool) {
        lock(&worker.shared.state).held = held;
        worker.shared.wake.notify_one();
    }

    fn ready_within(worker: &SessionPreviewWorker, key: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if worker.drain_ready().iter().any(|(ready, _)| ready == key) {
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        false
    }

    const PAGE: &str = "https://www.youtube.com/watch?v=0123456789a";

    /// Two 2×1 sheets of 160×90 cells, one cell per 2 s: red | green, blue | white.
    fn hover_timeline() -> Arc<StoryboardTimeline> {
        let reply = serde_json::json!({
            "videoDetails": { "videoId": "0123456789a", "lengthSeconds": "8" },
            "storyboards": { "playerStoryboardSpecRenderer": { "spec":
                "https://i.ytimg.com/sb/0123456789a/storyboard3_L$L/$N.jpg?sqp=x|160#90#4#2#1#2000#M$M#rs$s"
            } }
        });
        Arc::new(StoryboardTimeline::from_player_reply(PAGE, &reply, Some(8.0)).unwrap())
    }

    fn sheet(left: [u8; 3], right: [u8; 3]) -> image::DynamicImage {
        image::DynamicImage::ImageRgb8(image::RgbImage::from_fn(320, 90, |x, _| {
            image::Rgb(if x < 160 { left } else { right })
        }))
    }

    fn storyboard_source() -> PreviewSource {
        PreviewSource::Storyboard {
            timeline: hover_timeline(),
            private: false,
        }
    }

    /// A session worker whose storyboard sheets come from `fetch`, not the network.
    fn storyboard_worker(
        fetch: impl Fn(usize) -> Option<image::DynamicImage> + Send + Sync + 'static,
    ) -> SessionPreviewWorker {
        SessionPreviewWorker::with_storyboard_cells(
            Arc::new(|| {}),
            StoryboardCells::with_fetcher(
                move |_, sheet| fetch(sheet),
                crate::storyboard_hover::DEFAULT_SHEET_CAPACITY,
                crate::storyboard_hover::DEFAULT_RETRY_AFTER,
            ),
        )
    }

    fn counting_worker(
        fetches: &Arc<std::sync::atomic::AtomicUsize>,
        online: bool,
    ) -> SessionPreviewWorker {
        let fetches = Arc::clone(fetches);
        storyboard_worker(move |index| {
            fetches.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            online.then(|| {
                if index == 0 {
                    sheet([255, 0, 0], [0, 255, 0])
                } else {
                    sheet([0, 0, 255], [255, 255, 255])
                }
            })
        })
    }

    fn stream_snapshot(location: &str) -> SessionSnapshot {
        SessionSnapshot {
            status: Status::Playing,
            source: Some(MediaSource {
                kind: SourceKind::Url,
                location: location.to_owned(),
                path_bytes: None,
            }),
            duration: Some(8.0),
            time_pos: Some(1.0),
            ..SessionSnapshot::default()
        }
    }

    fn hover_until_ready(
        worker: &SessionPreviewWorker,
        snapshot: &SessionSnapshot,
        fraction: f64,
    ) -> SeekPreviewView {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let view = SeekPreviewView::project(snapshot, fraction, worker);
            if view.thumbnail_ready || Instant::now() > deadline {
                return view;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn centre_rgb(worker: &SessionPreviewWorker, key: &str) -> [u8; 3] {
        let mut frame = vec![0; PREVIEW_FRAME_BYTES];
        assert!(worker.copy_frame(key, &mut frame), "frame {key} is cached");
        let offset = (45 * PREVIEW_THUMB_WIDTH + 80) * 4;
        [frame[offset + 2], frame[offset + 1], frame[offset]]
    }

    fn near(actual: [u8; 3], expected: [u8; 3]) -> bool {
        actual.iter().zip(expected).all(|(a, e)| a.abs_diff(e) < 24)
    }

    /// #1357: hovering a YouTube stream's timeline shows the storyboard cell of
    /// that time, decoded on the worker into the same 160×90 BGRx surface as a
    /// local file. Every pointer position in one cell shares a frame and each
    /// sheet is downloaded once.
    #[test]
    fn a_youtube_storyboard_gives_the_timeline_hover_its_cell() {
        let fetches = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let worker = counting_worker(&fetches, true);
        let snapshot = stream_snapshot(PAGE);
        let plain = SeekDetailsView::project(&snapshot, None, AbLoopPoints::default(), 0, &worker);
        assert_eq!(plain.preview_capability, PreviewCapability::TimeOnly);

        let (generation, changed) = worker.set_stream_preview_source(PAGE, storyboard_source());
        assert!(changed);
        let details = SeekDetailsView::project(
            &snapshot,
            None,
            AbLoopPoints::default(),
            generation,
            &worker,
        );
        assert_eq!(
            details.preview_capability,
            PreviewCapability::LocalThumbnail
        );

        // 0.3 × 8 s = 2.4 s lies in the cell starting at 2 s: green.
        let green = hover_until_ready(&worker, &snapshot, 0.3);
        assert!(green.visible);
        assert_eq!(green.capability, PreviewCapability::LocalThumbnail);
        assert_eq!(green.time_label, "00:02");
        assert_eq!(green.thumbnail_time, Some(2.0));
        assert!(green.thumbnail_ready);
        let green_key = green.thumbnail_key.clone().unwrap();
        assert!(near(centre_rgb(&worker, &green_key), [0, 255, 0]));

        // Same cell: a cache hit without another request.
        let same = SeekPreviewView::project(&snapshot, 0.36, &worker);
        assert_eq!(same.thumbnail_key.as_deref(), Some(green_key.as_str()));
        assert!(same.thumbnail_ready);
        // Another cell on the same sheet: decoded without downloading it again.
        let red = hover_until_ready(&worker, &snapshot, 0.1);
        assert_eq!(red.thumbnail_time, Some(0.0));
        assert!(near(
            centre_rgb(&worker, red.thumbnail_key.as_deref().unwrap()),
            [255, 0, 0]
        ));
        assert_eq!(fetches.load(std::sync::atomic::Ordering::SeqCst), 1);
        let white = hover_until_ready(&worker, &snapshot, 0.99);
        assert_eq!(white.thumbnail_time, Some(6.0));
        assert!(near(
            centre_rgb(&worker, white.thumbnail_key.as_deref().unwrap()),
            [255, 255, 255]
        ));
        assert_eq!(fetches.load(std::sync::atomic::Ordering::SeqCst), 2);

        // Another page's storyboard never decorates this stream.
        let other = stream_snapshot("https://www.youtube.com/watch?v=1123456789a");
        let view = SeekPreviewView::project(&other, 0.3, &worker);
        assert_eq!(view.capability, PreviewCapability::TimeOnly);
        assert!(view.thumbnail_key.is_none());
    }

    /// Without a storyboard, or when its sheets cannot be fetched, the hover
    /// stays a clean timecode. A frame finished for an earlier source is never
    /// cached or shown for the next one.
    #[test]
    fn a_missing_or_failing_storyboard_degrades_to_time_only_and_stale_frames_are_dropped() {
        let fetches = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let worker = counting_worker(&fetches, false);
        let snapshot = stream_snapshot(PAGE);
        worker.set_stream_preview_source(PAGE, storyboard_source());
        let failed = SeekPreviewView::project(&snapshot, 0.3, &worker);
        let key = failed.thumbnail_key.clone().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while fetches.load(std::sync::atomic::Ordering::SeqCst) == 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        thread::sleep(Duration::from_millis(50));
        let again = SeekPreviewView::project(&snapshot, 0.3, &worker);
        assert!(again.visible);
        assert_eq!(again.time_label, "00:02");
        assert_eq!(again.thumbnail_key.as_deref(), Some(key.as_str()));
        assert!(!again.thumbnail_ready);
        assert!(!worker.copy_frame(&key, &mut vec![0; PREVIEW_FRAME_BYTES]));

        // A sheet still downloading when the source changes is discarded.
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let (started_tx, release_rx) = (Mutex::new(started_tx), Mutex::new(release_rx));
        let worker = storyboard_worker(move |_| {
            let _ = started_tx.lock().unwrap().send(());
            let _ = release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5));
            Some(sheet([0, 0, 255], [255, 255, 255]))
        });
        worker.set_stream_preview_source(PAGE, storyboard_source());
        let pending = SeekPreviewView::project(&snapshot, 0.6, &worker);
        let stale_key = pending.thumbnail_key.unwrap();
        started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the worker starts the download");
        let (generation, changed) = worker.set_preview_source(None);
        assert!(changed);
        release_tx.send(()).unwrap();
        thread::sleep(Duration::from_millis(100));
        assert!(!worker.copy_frame(&stale_key, &mut vec![0; PREVIEW_FRAME_BYTES]));
        assert!(worker.drain_ready().is_empty());
        let time_only = SeekPreviewView::project(&snapshot, 0.6, &worker);
        assert_eq!(time_only.capability, PreviewCapability::TimeOnly);
        assert_eq!(time_only.source_generation, generation);
        assert!(time_only.visible && time_only.thumbnail_key.is_none());
    }

    /// A stream's completed public replay previews like a local file while the
    /// stream keeps its identity: frames are decoded from the replay path.
    #[test]
    fn a_completed_replay_previews_the_stream_from_its_local_file() {
        let decoded = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&decoded);
        let worker = SessionPreviewWorker::with_decoder(
            Arc::new(|| {}),
            move |path, time| {
                log.lock().unwrap().push((path.to_owned(), time));
                Some(vec![7; PREVIEW_FRAME_BYTES])
            },
            8,
        );
        let snapshot = stream_snapshot(PAGE);
        let replay = Path::new("/cache/replay/files/0123.webm");
        worker.set_stream_preview_source(PAGE, PreviewSource::Replay(replay.to_owned()));
        let deadline = Instant::now() + Duration::from_secs(5);
        let view = loop {
            let view = SeekPreviewView::project(&snapshot, 0.5, &worker);
            if view.thumbnail_ready || Instant::now() > deadline {
                break view;
            }
            thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(view.capability, PreviewCapability::LocalThumbnail);
        assert!(view.thumbnail_ready);
        // A local decode uses the ordinary bucket grid, not stream cell times.
        assert_eq!(view.thumbnail_time, Some(4.0));
        assert_eq!(decoded.lock().unwrap()[0], (replay.to_owned(), 4.0));
        assert!(!worker.offers_stream_frames("https://www.youtube.com/watch?v=1123456789a"));
    }

    /// A clip saved by yt-dlp is an ordinary local file, whatever its name.
    #[test]
    fn a_yt_dlp_file_name_previews_as_a_local_file() {
        let name = "/media/Downloads/Ünïcode ｜ talk (2026) [0123456789a].f399+251.webm";
        let source = MediaSource {
            kind: SourceKind::Local,
            location: name.to_owned(),
            path_bytes: None,
        };
        assert_eq!(
            media_preview_source(&source),
            Some(PreviewSource::Local(name.into()))
        );
        let worker = SessionPreviewWorker::new(Arc::new(|| {}));
        assert!(has_thumbnails(&source, &worker));
        let stream = MediaSource {
            kind: SourceKind::Url,
            location: PAGE.to_owned(),
            path_bytes: None,
        };
        assert_eq!(media_preview_source(&stream), None);
    }

    /// #1060: the pointer left the scrubber after a hover asked for a frame but before
    /// the worker picked the job up. The dropped job must not stay "in flight" in the
    /// scheduler, or every later hover of the file waits behind it forever.
    #[test]
    fn a_hover_after_one_dropped_before_it_started_still_gets_its_frame() {
        let worker = SessionPreviewWorker::with_decoder(
            Arc::new(|| {}),
            |_, _| Some(vec![0; PREVIEW_FRAME_BYTES]),
            8,
        );
        worker.set_source(Some(Path::new("/media/clip.mkv")));
        hold(&worker, true);
        let (first, _) = worker.request_frame(2.0);
        assert!(first.is_some());
        worker.clear_hover();
        hold(&worker, false);

        let (key, ready) = worker.request_frame(15.0);
        let key = key.expect("a local source has preview keys");
        assert!(!ready);
        assert!(
            ready_within(&worker, &key, Duration::from_secs(5)),
            "the frame of the latest hover arrives"
        );
    }
}
