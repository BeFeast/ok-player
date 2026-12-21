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

/// Expected byte length of one decoded 160×90 BGRx preview frame.
pub const PREVIEW_FRAME_BYTES: usize = PREVIEW_THUMB_WIDTH * PREVIEW_THUMB_HEIGHT * 4;

/// Only consult the in-process registry on a shell query. Manifest and tile
/// requests must run outside both the session and scheduler locks.
/// Scale one storyboard cell (JPEG) to the 160×90 BGRx frame the session ABI carries.
fn storyboard_bgrx(jpeg: &[u8]) -> Option<Vec<u8>> {
    let cell = image::load_from_memory(jpeg).ok()?;
    let rgba = cell
        .resize_exact(
            PREVIEW_THUMB_WIDTH as u32,
            PREVIEW_THUMB_HEIGHT as u32,
            image::imageops::FilterType::Triangle,
        )
        .to_rgba8();
    let mut out = Vec::with_capacity(PREVIEW_FRAME_BYTES);
    for pixel in rgba.pixels() {
        let [r, g, b, _] = pixel.0;
        out.extend_from_slice(&[b, g, r, 0xff]);
    }
    Some(out)
}

fn has_thumbnails(source: &MediaSource) -> bool {
    match source.kind {
        SourceKind::Local => !jellyfin::is_direct_play(&source.location),
        SourceKind::Url => jellyfin::has_trickplay_source(&source.location),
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
        storyboard: bool,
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
            storyboard || snapshot.source.as_ref().is_some_and(has_thumbnails),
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
        let storyboard = worker.has_storyboard();
        let mut hover = seek_preview::project_hover(
            has_media,
            storyboard || snapshot.source.as_ref().is_some_and(has_thumbnails),
            duration,
            &chapters,
            fraction,
        );
        if hover.thumbnail_time.is_some()
            && !storyboard
            && let Some(source) = &snapshot.source
            && source.kind == SourceKind::Url
        {
            // Trickplay tiles cover intervals starting at their timestamp.
            // Before the first manifest arrives, ask for the actual pointer
            // time, never a rounded local keyframe in the next interval.
            hover.thumbnail_time = Some(
                jellyfin::trickplay_time(&source.location, hover.time)
                    .unwrap_or_else(|| (hover.time * 1000.0).floor() / 1000.0),
            );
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
}

impl SessionPreviewWorker {
    pub(crate) fn new(notify_session: Arc<dyn Fn() + Send + Sync>) -> Self {
        let cells = crate::storyboard_hover::StoryboardCells::new();
        Self::with_source_decoder(
            notify_session,
            move |source, time| {
                match source {
                    PreviewSource::Local(path) => okp_mpv::decode_frame_at(path.to_str()?, time),
                    PreviewSource::Jellyfin(location) => {
                        jellyfin::trickplay_preview(location, time)
                    }
                    // The session ABI hands shells BGRx frames (#1357).
                    PreviewSource::Storyboard { timeline, .. } => {
                        storyboard_bgrx(&cells.decode(timeline, time)?)
                    }
                }
                .filter(|bytes| bytes.len() == PREVIEW_FRAME_BYTES)
            },
            DEFAULT_CACHE_CAPACITY,
        )
    }

    /// Track the handoff identity even while libmpv claims it. Eligibility
    /// is checked at hover time so sign-out and missing manifests take effect.
    pub(crate) fn set_media_source(&self, source: Option<&MediaSource>) -> u64 {
        let source = source.and_then(|source| {
            if jellyfin::is_direct_play(&source.location) {
                (source.kind == SourceKind::Url)
                    .then(|| PreviewSource::Jellyfin(source.location.clone()))
            } else {
                source.local_path().map(PreviewSource::Local)
            }
        });
        self.set_preview_source(source).0
    }

    /// Offer the storyboard of the playing public stream for hover frames
    /// (#1357). `None` leaves a stream time-only.
    pub(crate) fn set_stream_storyboard(
        &self,
        timeline: Option<Arc<StoryboardTimeline>>,
    ) -> (u64, bool) {
        self.set_preview_source(timeline.map(|timeline| PreviewSource::Storyboard {
            timeline,
            private: false,
        }))
    }

    /// Drop a storyboard source, e.g. when Private Session starts mid-stream.
    pub(crate) fn drop_storyboard(&self) -> Option<(u64, bool)> {
        self.has_storyboard().then(|| self.set_preview_source(None))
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
                PreviewSource::Local(path) => decoder(path, time),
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
                PreviewSource::Local(path) => local(path, time),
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

    fn with_source_decoder(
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
        Self { shared, thread }
    }

    pub fn generation(&self) -> u64 {
        lock(&self.shared.state).scheduler.generation()
    }

    /// The active source is a YouTube storyboard plan.
    pub fn has_storyboard(&self) -> bool {
        matches!(
            lock(&self.shared.state).scheduler.source(),
            Some(PreviewSource::Storyboard { .. })
        )
    }

    /// Update the active local source path (`None` for idle or streams).
    /// Returns `(generation, changed)`.
    pub fn set_source(&self, source_path: Option<&Path>) -> (u64, bool) {
        self.set_preview_source(source_path.map(|path| PreviewSource::Local(path.to_owned())))
    }

    fn set_preview_source(&self, source: Option<PreviewSource>) -> (u64, bool) {
        let mut state = lock(&self.shared.state);
        let before = state.scheduler.generation();
        let after = state.scheduler.set_preview_source(source);
        if after != before {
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

    /// #1357: a storyboard cell reaches the session ABI as a 160×90 BGRx frame.
    #[test]
    fn storyboard_cell_becomes_a_bgrx_frame() {
        let cell = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            160,
            90,
            image::Rgb([200, 20, 20]),
        ));
        let mut jpeg = std::io::Cursor::new(Vec::new());
        cell.write_to(&mut jpeg, image::ImageFormat::Jpeg).unwrap();
        let frame = storyboard_bgrx(jpeg.get_ref()).unwrap();
        assert_eq!(frame.len(), PREVIEW_FRAME_BYTES);
        let centre = (45 * PREVIEW_THUMB_WIDTH + 80) * 4;
        let [b, _, r, x] = [
            frame[centre],
            frame[centre + 1],
            frame[centre + 2],
            frame[centre + 3],
        ];
        assert!(r > 150 && b < 80, "r={r} b={b}");
        assert_eq!(x, 0xff);
        assert!(storyboard_bgrx(b"not a jpeg").is_none());
    }

    /// #1357: a stream's storyboard makes hover offer thumbnails; Private
    /// Session drops it.
    #[test]
    fn stream_storyboard_source_is_offered_and_dropped() {
        let worker = SessionPreviewWorker::new(Arc::new(|| {}));
        assert!(!worker.has_storyboard());
        assert!(worker.drop_storyboard().is_none());
        let reply = serde_json::json!({
            "videoDetails": { "videoId": "0e1CVWymBj0", "lengthSeconds": "7200" },
            "storyboards": { "playerStoryboardSpecRenderer": { "spec":
                "https://i.ytimg.com/sb/0e1CVWymBj0/storyboard3_L$L/$N.jpg?sqp=x|160#90#720#5#5#10000#M$M#rs$x"
            } }
        });
        let timeline = StoryboardTimeline::from_player_reply(
            "https://www.youtube.com/watch?v=0e1CVWymBj0",
            &reply,
            Some(7200.0),
        )
        .unwrap();
        let (_, changed) = worker.set_stream_storyboard(Some(Arc::new(timeline)));
        assert!(changed);
        assert!(worker.has_storyboard());
        assert_eq!(
            worker.drop_storyboard().map(|(_, changed)| changed),
            Some(true)
        );
        assert!(!worker.has_storyboard());
    }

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
