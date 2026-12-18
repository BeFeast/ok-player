use std::collections::hash_map::DefaultHasher;
use std::collections::{HashSet, VecDeque};
use std::env;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::{self, Read};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, mpsc::Sender};
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

use okp_core::image_luma;
use okp_core::local_artwork::LocalPoster;
use okp_core::playlist::PlaylistItem;
use okp_core::poster_frame::{
    PosterFrameScorer, PosterSource, PosterVerdict, classify_source, poster_cache_key,
    poster_sample_offsets, url_poster_cache_key,
};
use okp_core::recents_shelf::HistoryItem;
use okp_mpv::Chapter;

const THUMB_WIDTH: u32 = 144;
const THUMB_HEIGHT: u32 = 81;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThumbnailEvent {
    ChapterReady,
}

pub fn request_key(media_path: &Path, chapters: &[Chapter]) -> String {
    let mut hasher = DefaultHasher::new();
    media_fingerprint(media_path).hash(&mut hasher);
    for chapter in chapters {
        chapter.index.hash(&mut hasher);
        chapter_time_key(chapter.time).hash(&mut hasher);
        chapter.title.hash(&mut hasher);
    }

    format!("{:016x}", hasher.finish())
}

pub fn thumbnail_path(media_path: &Path, chapter: &Chapter) -> PathBuf {
    cache_root()
        .join(media_fingerprint(media_path))
        .join(format!(
            "chapter-{:04}-{}.jpg",
            chapter.index.max(0),
            chapter_time_key(chapter.time)
        ))
}

pub fn existing_thumbnail_path(media_path: &Path, chapter: &Chapter) -> Option<PathBuf> {
    let path = thumbnail_path(media_path, chapter);
    path.exists().then_some(path)
}

pub fn hover_thumbnail_path(media_path: &Path, seconds: f64) -> PathBuf {
    cache_root()
        .join(media_fingerprint(media_path))
        .join("hover")
        .join(format!("hover-{}.jpg", chapter_time_key(seconds)))
}

pub fn warm_chapter_thumbnails(
    media_path: PathBuf,
    chapters: Vec<Chapter>,
    sender: Sender<ThumbnailEvent>,
) {
    thread::spawn(move || {
        let mut wrote_any = false;
        for chapter in chapters {
            let output = thumbnail_path(&media_path, &chapter);
            if output.exists() {
                continue;
            }

            if let Some(parent) = output.parent()
                && let Err(error) = fs::create_dir_all(parent)
            {
                eprintln!("Failed to create thumbnail cache: {error}");
                break;
            }

            if generate_thumbnail(&media_path, chapter.time, &output) {
                wrote_any = true;
                let _ = sender.send(ThumbnailEvent::ChapterReady);
            }
        }

        if wrote_any {
            let _ = sender.send(ThumbnailEvent::ChapterReady);
        }
    });
}

/// Decode a frame using the existing Linux image cache and ffmpeg backend.
pub fn decode_hover_thumbnail(media_path: &Path, seconds: f64) -> Option<PathBuf> {
    let output = hover_thumbnail_path(media_path, seconds);
    if !output.is_file() {
        fs::create_dir_all(output.parent()?).ok()?;
        if !generate_thumbnail(media_path, seconds, &output) {
            return None;
        }
    }
    Some(output)
}

fn generate_thumbnail(media_path: &Path, seconds: f64, output: &Path) -> bool {
    if !seconds.is_finite() || seconds < 0.0 {
        return false;
    }

    let tmp = output.with_extension("tmp.jpg");
    let timestamp = format!("{:.3}", seconds.max(0.0));
    let filter = format!(
        "scale={THUMB_WIDTH}:{THUMB_HEIGHT}:force_original_aspect_ratio=increase,crop={THUMB_WIDTH}:{THUMB_HEIGHT}"
    );
    let status = Command::new("ffmpeg")
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-y")
        .arg("-ss")
        .arg(&timestamp)
        .arg("-i")
        .arg(media_path)
        .arg("-frames:v")
        .arg("1")
        .arg("-vf")
        .arg(filter)
        .arg("-q:v")
        .arg("4")
        .arg(&tmp)
        .status();

    match status {
        Ok(status) if status.success() => fs::rename(&tmp, output).is_ok(),
        Ok(status) => {
            eprintln!("ffmpeg thumbnail generation failed with status {status}");
            let _ = fs::remove_file(&tmp);
            false
        }
        Err(error) => {
            eprintln!("ffmpeg thumbnail generation failed: {error}");
            let _ = fs::remove_file(&tmp);
            false
        }
    }
}

fn cache_root() -> PathBuf {
    cache_base().join("chapter-thumbnails")
}

/// The `ok-player` root under the XDG cache home (with `$HOME/.cache` and the system temp dir
/// as fallbacks). Every thumbnail family — chapter, hover, and Continue Watching posters —
/// hangs off this so they share one prunable location.
pub(crate) fn cache_base() -> PathBuf {
    if let Some(cache_home) = env::var_os("XDG_CACHE_HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(cache_home).join("ok-player");
    }

    if let Some(home) = env::var_os("HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(home).join(".cache/ok-player");
    }

    env::temp_dir().join("ok-player")
}

fn media_fingerprint(path: &Path) -> String {
    let mut hasher = DefaultHasher::new();
    path.to_string_lossy().hash(&mut hasher);

    if let Ok(metadata) = fs::metadata(path) {
        metadata.len().hash(&mut hasher);
        if let Ok(modified) = metadata.modified()
            && let Ok(duration) = modified.duration_since(UNIX_EPOCH)
        {
            duration.as_secs().hash(&mut hasher);
            duration.subsec_nanos().hash(&mut hasher);
        }
    }

    format!("{:016x}", hasher.finish())
}

fn chapter_time_key(seconds: f64) -> i64 {
    (seconds.max(0.0) * 1000.0).round() as i64
}

// ---- Continue Watching / History posters -------------------------------------------------
//
// The idle welcome shelf and the full History list render a representative frame for every
// resumable local video. Generation is bounded and asynchronous: a single background worker
// decodes candidate frames with ffmpeg (the same tool the hover/chapter thumbnails already
// use), scores them with the shared [`okp_core::poster_frame`] policy, and writes one small
// JPEG per file into the XDG cache. The GTK side is a thin projection: on each idle poll it
// resolves each row's poster from the cache and, for any still missing, enqueues one bounded
// generation. The pure identity/scoring/sampling rules live in the core so both surfaces (and
// a future non-GTK shell) share one cached result and one selection policy.

/// The scoring decode is deliberately tiny — mean luma does not need a full-resolution frame,
/// and a small scale keeps each probe cheap so sampling several positions stays bounded.
const POSTER_SCORE_WIDTH: u32 = 128;
const POSTER_SCORE_HEIGHT: u32 = 72;

/// A queued poster generation: the media to sample, its duration hint, and the cache targets
/// derived from the file's identity key.
#[derive(Clone, Debug)]
struct PosterJob {
    media_path: PathBuf,
    duration: f64,
    /// Where a usable frame is written.
    poster: PathBuf,
    /// The durable "no usable frame" sentinel written when even the brightest sample is black.
    sentinel: PathBuf,
    /// The History path, for the local cover and embedded artwork lookup.
    history_path: String,
    /// A sidecar cover or an embedded picture may exist: reuse it before sampling video.
    reuse_artwork: bool,
    /// Whether frames may be sampled when no artwork is usable (false for audio).
    sample_video: bool,
}

#[derive(Default)]
struct PosterController {
    generation: AtomicU64,
    shutdown: AtomicBool,
    active_child: Mutex<Option<u32>>,
}

/// A cheap, cloneable lifecycle token handed to the worker's processor so a long sampling run
/// can bail promptly when playback supersedes the idle surface or the shelf shuts down.
#[derive(Clone)]
struct PosterCancel {
    controller: Arc<PosterController>,
    generation: u64,
}

impl PosterCancel {
    fn is_cancelled(&self) -> bool {
        self.controller.shutdown.load(Ordering::Acquire)
            || self.controller.generation.load(Ordering::Acquire) != self.generation
    }

    fn register_child(&self, pid: u32) {
        *self
            .controller
            .active_child
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(pid);
    }

    fn try_wait_child(&self, child: &mut Child) -> io::Result<Option<ExitStatus>> {
        let pid = child.id();
        let mut active = self
            .controller
            .active_child
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match child.try_wait() {
            Ok(Some(status)) => {
                if *active == Some(pid) {
                    *active = None;
                }
                Ok(Some(status))
            }
            Ok(None) => Ok(None),
            Err(error) => {
                if *active == Some(pid) {
                    *active = None;
                }
                Err(error)
            }
        }
    }
}

impl PosterController {
    fn token(self: &Arc<Self>) -> PosterCancel {
        PosterCancel {
            controller: Arc::clone(self),
            generation: self.generation.load(Ordering::Acquire),
        }
    }

    fn cancel_active(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        let active = self
            .active_child
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(pid) = *active {
            // The worker still owns and reaps this one registered child; the signal only
            // interrupts its blocking decoder promptly. Holding the registration lock through
            // kill prevents a reaped PID from being reused between lookup and signal delivery.
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGKILL);
            }
        }
    }
}

#[derive(Default)]
struct PosterQueue {
    pending: VecDeque<PosterJob>,
    /// Keys queued or in flight — dedupes concurrent requests for the same file.
    active: HashSet<String>,
    /// Keys resolved this session (any outcome). Prevents a transient failure — which leaves
    /// neither a poster nor a sentinel on disk — from re-enqueuing on every 200 ms poll (a hot
    /// loop). It is in-memory only, so a genuinely transient failure still retries next launch,
    /// while a durable black-film verdict is remembered by the on-disk sentinel across launches.
    done: HashSet<String>,
    in_flight: Option<String>,
    suspended: bool,
    shutdown: bool,
}

struct PosterShared {
    state: Mutex<PosterQueue>,
    wake: Condvar,
}

/// Bounded, asynchronous poster generation for the idle surfaces. Owns a single worker thread
/// (decoder concurrency of one, so a burst of resumable videos never spawns a pile of native
/// decodes) and the cache directory the projection reads from.
pub(crate) struct PosterShelf {
    dir: PathBuf,
    shared: Arc<PosterShared>,
    controller: Arc<PosterController>,
}

impl PosterShelf {
    /// The production shelf: decode with ffmpeg and score with the shared luma policy.
    fn production(dir: PathBuf) -> Self {
        Self::with_processor(dir, process_poster)
    }

    /// Construct a shelf with an injected processor so the queue/dedup/cancellation behaviour
    /// can be unit-tested without a decoder.
    fn with_processor<F>(dir: PathBuf, mut process: F) -> Self
    where
        F: FnMut(&PosterJob, &PosterCancel) + Send + 'static,
    {
        let shared = Arc::new(PosterShared {
            state: Mutex::new(PosterQueue::default()),
            wake: Condvar::new(),
        });
        let controller = Arc::new(PosterController::default());
        let worker_shared = Arc::clone(&shared);
        let worker_controller = Arc::clone(&controller);
        thread::spawn(move || {
            loop {
                let (job, worker_cancel) = {
                    let mut state = worker_shared
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    while state.pending.is_empty() && !state.shutdown {
                        state = worker_shared
                            .wake
                            .wait(state)
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                    }
                    if state.shutdown {
                        return;
                    }
                    let job = state
                        .pending
                        .pop_front()
                        .expect("pending job checked above");
                    state.in_flight = Some(poster_key_of(&job));
                    let cancel = worker_controller.token();
                    (job, cancel)
                };

                process(&job, &worker_cancel);
                let cancelled = worker_cancel.is_cancelled();

                let mut state = worker_shared
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.active.remove(&poster_key_of(&job));
                state.in_flight = None;
                if !cancelled {
                    state.done.insert(poster_key_of(&job));
                    // Welcome and History rebuild to show it.
                    POSTERS_FINISHED.fetch_add(1, Ordering::Release);
                }
            }
        });

        Self {
            dir,
            shared,
            controller,
        }
    }

    /// Retire all Welcome/History work while another player surface owns the window. Returning
    /// to idle resumes the queue, and unfinished rows are eligible for projection again.
    fn suspend(&self) {
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.suspended || state.shutdown {
            return;
        }
        state.suspended = true;
        state.pending.clear();
        let in_flight = state.in_flight.clone();
        state
            .active
            .retain(|key| in_flight.as_ref().is_some_and(|active| active == key));
        // Invalidate the worker token before releasing the queue lock so a fast idle resume
        // cannot admit a new job into the generation being retired.
        self.controller.cancel_active();
    }

    fn resume(&self) {
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !state.shutdown {
            state.suspended = false;
        }
    }

    /// Fill each row's `poster_path` from the cache and, unless the session is private, kick
    /// off bounded generation for any still missing. Private sessions keep existing history
    /// fully readable but never generate a new poster trace.
    fn project(&self, items: &mut [HistoryItem], private_session: bool) {
        for item in items.iter_mut() {
            item.poster_path = self.resolve(item, !private_session);
        }
    }

    /// Resolve one row to a poster path if the cache already holds one, enqueuing bounded
    /// generation for a missing local-video poster. URL posters are captured from successful
    /// playback and are lookup-only here: rendering History never resolves or downloads the
    /// online source. Audio/network paths and a local file whose durable sentinel says it has
    /// no usable frame keep the honest placeholder.
    fn resolve(&self, item: &HistoryItem, allow_generation: bool) -> Option<String> {
        if let Some(existing) = item.poster_path.as_deref()
            && is_nonempty_file(Path::new(existing))
        {
            return Some(existing.to_owned());
        }

        // Deterministic render hook for the visual smokes: a poster placed by file stem in
        // OKP_POSTER_FIXTURE_DIR is used verbatim, so the render/projection path can be proven
        // without invoking a decoder. Never enqueues generation.
        if let Some(fixture) = poster_fixture_dir()
            && let Some(stem) = Path::new(&item.path)
                .file_stem()
                .and_then(|stem| stem.to_str())
        {
            for ext in ["jpg", "png", "webp"] {
                let candidate = fixture.join(format!("{stem}.{ext}"));
                if is_nonempty_file(&candidate) {
                    return Some(candidate.to_string_lossy().into_owned());
                }
            }
        }

        if let PlaylistItem::Url(url) = item.source() {
            // The same YouTube video under another link reuses its poster offline; a broken
            // entry is skipped so the session refetches it on the next playback.
            if let Some(poster) = okp_core::url_poster::cached_url_poster(&self.dir, &url) {
                return Some(poster.to_string_lossy().into_owned());
            }
            let poster = self.dir.join(format!("{}.jpg", url_poster_cache_key(&url)));
            if fs::symlink_metadata(&poster).is_ok_and(|meta| meta.is_file() && meta.len() == 0) {
                let _ = fs::remove_file(&poster);
            }
            return None; // cache miss stays offline and is retried only after later playback
        }

        // The exact path: History keys a path that is not UTF-8 losslessly (#1056).
        let PlaylistItem::Local(media_path) = item.source() else {
            return None;
        };
        // Covers next to the file and embedded pictures come before sampling a frame. The
        // lookup only reads the selected file and its own sidecars; posters stay in the cache.
        let local = LocalPoster::discover(&item.path);
        let sample_video =
            classify_source(&media_path.to_string_lossy()) == PosterSource::LocalVideo;
        let reuse_artwork = local.as_ref().is_some_and(LocalPoster::may_have_artwork);
        if !sample_video && !reuse_artwork {
            return None; // network path or ineligible audio: honest non-video fallback
        }
        let metadata = fs::metadata(&media_path).ok()?;
        if !metadata.is_file() {
            return None; // missing/deleted since it was listed — placeholder, no retry loop
        }
        // A plain video keeps its existing key; one with artwork also tracks every candidate
        // revision, so replacing or repairing a cover yields a fresh poster.
        let key = local.as_ref().map(LocalPoster::key).unwrap_or_else(|| {
            let (modified_secs, modified_nanos) = modified_parts(&metadata);
            poster_cache_key(&item.path, metadata.len(), modified_secs, modified_nanos)
        });
        let poster = self.dir.join(format!("{key}.jpg"));
        if is_nonempty_file(&poster) {
            return Some(poster.to_string_lossy().into_owned());
        }
        // A zero-byte leftover (an interrupted write that somehow reached the final name) is
        // treated as absent and cleared so a healthy frame can replace it.
        if poster.exists() {
            let _ = fs::remove_file(&poster);
        }
        let sentinel = self.dir.join(format!("{key}.none"));
        if sentinel.is_file() {
            return None; // durably no usable frame — keep the placeholder, never re-derive
        }

        if allow_generation {
            self.enqueue(PosterJob {
                media_path,
                duration: item.duration,
                poster,
                sentinel,
                history_path: item.path.clone(),
                reuse_artwork,
                sample_video,
            });
        }
        None
    }

    fn enqueue(&self, job: PosterJob) {
        let key = poster_key_of(&job);
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.shutdown
            || state.suspended
            || state.active.contains(&key)
            || state.done.contains(&key)
        {
            return;
        }
        state.active.insert(key);
        state.pending.push_back(job);
        self.shared.wake.notify_one();
    }
}

impl Drop for PosterShelf {
    fn drop(&mut self) {
        self.controller.shutdown.store(true, Ordering::Release);
        self.controller.cancel_active();
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.shutdown = true;
        state.pending.clear();
        self.shared.wake.notify_all();
    }
}

/// How many poster generations have finished, with a poster or a durable "no frame" verdict:
/// Welcome and History rebuild when it moves.
static POSTERS_FINISHED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn posters_finished() -> u64 {
    POSTERS_FINISHED.load(Ordering::Acquire)
}

/// The process-wide shelf. Lazily started on first idle projection, so the worker thread and
/// its cache directory come from the environment in effect at first use (the smokes set
/// `XDG_CACHE_HOME` before launch).
static POSTER_SHELF: OnceLock<PosterShelf> = OnceLock::new();

fn poster_shelf() -> &'static PosterShelf {
    POSTER_SHELF.get_or_init(|| PosterShelf::production(poster_cache_dir()))
}

/// Fill the rows' posters from the cache and enqueue any missing generations. The single entry
/// point both idle surfaces call so they share one cached result and one crop/selection policy.
pub(crate) fn project_posters(items: &mut [HistoryItem], private_session: bool) {
    let shelf = poster_shelf();
    shelf.resume();
    shelf.project(items, private_session);
}

/// Stop idle-only poster work as soon as loading/playback/error content replaces Welcome.
pub(crate) fn suspend_poster_generation() {
    if let Some(shelf) = POSTER_SHELF.get() {
        shelf.suspend();
    }
}

/// Shared with the session, which stores page thumbnails of online sources there
/// ([`okp_core::url_poster`]); lookups and played-frame captures use the same key.
pub(crate) fn poster_cache_dir() -> PathBuf {
    cache_base().join(okp_core::url_poster::URL_POSTER_DIR)
}

fn poster_fixture_dir() -> Option<PathBuf> {
    env::var_os("OKP_POSTER_FIXTURE_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn poster_key_of(job: &PosterJob) -> String {
    job.poster
        .file_stem()
        .and_then(|stem| stem.to_str())
        .map(str::to_owned)
        .unwrap_or_default()
}

fn is_nonempty_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0)
}

fn modified_parts(metadata: &fs::Metadata) -> (u64, u32) {
    metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map(|duration| (duration.as_secs(), duration.subsec_nanos()))
        .unwrap_or((0, 0))
}

/// Sample the media at the bounded plan, keep the brightest lit frame, and write the poster —
/// or the durable "no usable frame" sentinel when the whole file reads as black. Nothing is
/// written on a purely transient decode failure, so a momentarily-unreadable file is retried
/// on the next launch instead of being marked posterless forever.
fn process_poster(job: &PosterJob, cancel: &PosterCancel) {
    if let Some(parent) = job.poster.parent()
        && let Err(error) = fs::create_dir_all(parent)
    {
        eprintln!("Failed to create poster cache: {error}");
        return;
    }
    if !reuse_poster_artwork(job, cancel) {
        return;
    }

    let mut scorer = PosterFrameScorer::new();
    for offset in poster_sample_offsets(job.duration) {
        if cancel.is_cancelled() {
            return; // shutting down — do not cache a verdict from a half-finished sampling run
        }
        if let Some(luma) = decode_frame_luma(&job.media_path, offset, cancel) {
            scorer.observe(offset, luma);
            if scorer.is_satisfied() {
                break;
            }
        }
    }

    match scorer.verdict() {
        PosterVerdict::Usable { offset, .. } => {
            let _ = generate_poster_thumbnail(&job.media_path, offset, &job.poster, cancel);
        }
        PosterVerdict::Unusable => write_poster_sentinel(&job.sentinel),
        PosterVerdict::NoFrame => { /* transient — leave the cache clean and retry next launch */
        }
    }
}

/// Write a local cover or embedded picture as the poster. Returns whether frame sampling should
/// continue: false once artwork was written, on cancellation, or for audio, which durably
/// records "no artwork" for this revision instead of handing a music file to a video decoder.
fn reuse_poster_artwork(job: &PosterJob, cancel: &PosterCancel) -> bool {
    if job.reuse_artwork
        && let Some(jpeg) =
            LocalPoster::discover(&job.history_path).and_then(|local| local.artwork_jpeg())
    {
        if cancel.is_cancelled() {
            return false;
        }
        let tmp = job.poster.with_extension("tmp.jpg");
        if fs::write(&tmp, &jpeg).is_err() || fs::rename(&tmp, &job.poster).is_err() {
            // A transient write failure is retried on the next launch, never recorded.
            let _ = fs::remove_file(&tmp);
        }
        return false;
    }
    if cancel.is_cancelled() {
        return false;
    }
    if !job.sample_video {
        write_poster_sentinel(&job.sentinel);
        return false;
    }
    true
}

/// Mean luma (0–255) of a single frame at `seconds`, decoded to a small raw BGRA buffer by
/// ffmpeg and scored by the shared [`image_luma`] policy. Input-side `-ss` gives a fast
/// keyframe seek, which is plenty accurate for a poster. Returns `None` when nothing decodes.
fn decode_frame_luma(media_path: &Path, seconds: f64, cancel: &PosterCancel) -> Option<f64> {
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    let timestamp = format!("{:.3}", seconds.max(0.0));
    let filter = format!("scale={POSTER_SCORE_WIDTH}:{POSTER_SCORE_HEIGHT}");
    let mut command = Command::new("ffmpeg");
    command
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-ss")
        .arg(&timestamp)
        .arg("-i")
        .arg(media_path)
        .arg("-frames:v")
        .arg("1")
        .arg("-vf")
        .arg(filter)
        .arg("-f")
        .arg("rawvideo")
        .arg("-pix_fmt")
        .arg("bgra")
        .arg("-");
    let output = run_poster_command_with_output(&mut command, cancel)?;
    if output.is_empty() {
        return None;
    }
    Some(image_luma::mean_bgra(&output, image_luma::DEFAULT_STRIDE))
}

fn generate_poster_thumbnail(
    media_path: &Path,
    seconds: f64,
    output: &Path,
    cancel: &PosterCancel,
) -> bool {
    if !seconds.is_finite() || seconds < 0.0 || cancel.is_cancelled() {
        return false;
    }

    let tmp = output.with_extension("tmp.jpg");
    let timestamp = format!("{:.3}", seconds.max(0.0));
    let filter = format!(
        "scale={THUMB_WIDTH}:{THUMB_HEIGHT}:force_original_aspect_ratio=increase,crop={THUMB_WIDTH}:{THUMB_HEIGHT}"
    );
    let mut command = Command::new("ffmpeg");
    command
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-y")
        .arg("-ss")
        .arg(&timestamp)
        .arg("-i")
        .arg(media_path)
        .arg("-frames:v")
        .arg("1")
        .arg("-vf")
        .arg(filter)
        .arg("-q:v")
        .arg("4")
        .arg(&tmp);

    match run_poster_command(&mut command, cancel) {
        Some(status) if status.success() && !cancel.is_cancelled() => {
            fs::rename(&tmp, output).is_ok()
        }
        Some(status) => {
            if !cancel.is_cancelled() {
                eprintln!("ffmpeg poster generation failed with status {status}");
            }
            let _ = fs::remove_file(&tmp);
            false
        }
        None => {
            let _ = fs::remove_file(&tmp);
            false
        }
    }
}

fn run_poster_command_with_output(command: &mut Command, cancel: &PosterCancel) -> Option<Vec<u8>> {
    let mut child = spawn_poster_command(command, Stdio::piped(), cancel).ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = thread::spawn(move || {
        let mut output = Vec::new();
        stdout.read_to_end(&mut output).map(|_| output)
    });
    let status = wait_for_poster_command(&mut child, cancel);
    let output = reader.join().ok()?.ok()?;
    status.filter(ExitStatus::success).map(|_| output)
}

fn run_poster_command(command: &mut Command, cancel: &PosterCancel) -> Option<ExitStatus> {
    let mut child = spawn_poster_command(command, Stdio::null(), cancel).ok()?;
    wait_for_poster_command(&mut child, cancel)
}

fn spawn_poster_command(
    command: &mut Command,
    stdout: Stdio,
    cancel: &PosterCancel,
) -> io::Result<Child> {
    command
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(Stdio::null());
    // The decoder must never outlive the GTK process or inherit its log/IPC descriptors. The
    // post-prctl parent check closes the small fork/exec race where the parent exits first.
    unsafe {
        command.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::getppid() == 1 {
                libc::raise(libc::SIGKILL);
            }
            Ok(())
        });
    }
    let mut child = command.spawn()?;
    let pid = child.id();
    cancel.register_child(pid);
    if cancel.is_cancelled() {
        let _ = child.kill();
    }
    Ok(child)
}

fn wait_for_poster_command(child: &mut Child, cancel: &PosterCancel) -> Option<ExitStatus> {
    loop {
        if cancel.is_cancelled() {
            let _ = child.kill();
        }
        match cancel.try_wait_child(child) {
            Ok(Some(status)) => {
                return (!cancel.is_cancelled()).then_some(status);
            }
            Ok(None) => thread::sleep(Duration::from_millis(10)),
            Err(error) => {
                if !cancel.is_cancelled() {
                    eprintln!("Failed to wait for poster decoder: {error}");
                }
                return None;
            }
        }
    }
}

fn write_poster_sentinel(sentinel: &Path) {
    if let Some(parent) = sentinel.parent()
        && fs::create_dir_all(parent).is_err()
    {
        return;
    }
    let tmp = sentinel.with_extension("none.tmp");
    if fs::write(&tmp, []).is_ok() && fs::rename(&tmp, sentinel).is_err() {
        let _ = fs::remove_file(&tmp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    // ---- Continue Watching / History posters ----

    use std::sync::atomic::AtomicUsize;

    fn unique_dir(tag: &str) -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!("okp-poster-test-{}-{tag}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create test dir");
        dir
    }

    fn touch(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(path, bytes).expect("write file");
    }

    fn video_item(path: &str, duration: f64) -> HistoryItem {
        HistoryItem {
            path: path.to_owned(),
            title: "Title".to_owned(),
            location: "loc".to_owned(),
            position: 10.0,
            duration,
            progress: 0.2,
            state_kind: okp_core::history_format::HistoryStateKind::Progress,
            state_label: "20%".to_owned(),
            updated_at_unix: 0,
            poster_path: None,
        }
    }

    /// The cache key the shelf will derive for a media file that exists on disk.
    fn key_for(media: &Path) -> String {
        let metadata = fs::metadata(media).expect("media metadata");
        let (secs, nanos) = modified_parts(&metadata);
        poster_cache_key(&media.to_string_lossy(), metadata.len(), secs, nanos)
    }

    fn url_poster_path(dir: &Path, url: &str) -> PathBuf {
        dir.join(format!("{}.jpg", url_poster_cache_key(url)))
    }

    /// A shelf whose injected processor records each processed media path, so queue/dedup
    /// behaviour is observable without a decoder.
    fn recording_shelf(dir: PathBuf) -> (PosterShelf, mpsc::Receiver<PathBuf>) {
        let (sender, receiver) = mpsc::channel();
        let shelf = PosterShelf::with_processor(dir, move |job, _cancel| {
            sender.send(job.media_path.clone()).unwrap();
        });
        (shelf, receiver)
    }

    #[test]
    fn resolve_serves_a_cached_poster_without_enqueuing() {
        let dir = unique_dir("cached");
        let media = dir.join("movie.mkv");
        touch(&media, b"fake video bytes");
        let poster = dir.join(format!("{}.jpg", key_for(&media)));
        touch(&poster, b"jpeg");

        let (shelf, processed) = recording_shelf(dir.clone());
        let mut items = vec![video_item(&media.to_string_lossy(), 600.0)];
        shelf.project(&mut items, false);

        assert_eq!(
            items[0].poster_path.as_deref(),
            Some(poster.to_str().unwrap())
        );
        assert!(
            processed.recv_timeout(Duration::from_millis(100)).is_err(),
            "a cache hit must not enqueue generation"
        );
    }

    #[test]
    fn resolve_reuses_a_persisted_url_poster_after_restart_without_network_work() {
        let dir = unique_dir("cached-url");
        let url = "http://127.0.0.1:9/watch?id=original#frame";
        let poster = url_poster_path(&dir, url);
        touch(&poster, b"\xff\xd8captured jpeg\xff\xd9");

        let (first_shelf, first_processed) = recording_shelf(dir.clone());
        let mut first_launch = vec![video_item(url, 600.0)];
        first_shelf.project(&mut first_launch, false);
        assert_eq!(first_launch[0].poster_path.as_deref(), poster.to_str());
        assert!(
            first_processed
                .recv_timeout(Duration::from_millis(100))
                .is_err(),
            "a URL cache hit must not enqueue a decoder or touch the network"
        );
        drop(first_shelf);

        let (restarted_shelf, restarted_processed) = recording_shelf(dir);
        let mut after_restart = vec![video_item(url, 600.0)];
        restarted_shelf.project(&mut after_restart, false);
        assert_eq!(after_restart[0].poster_path.as_deref(), poster.to_str());
        assert!(
            restarted_processed
                .recv_timeout(Duration::from_millis(100))
                .is_err(),
            "restart lookup must remain a cache-only operation"
        );
    }

    #[test]
    fn different_url_identities_do_not_share_a_persisted_poster() {
        let dir = unique_dir("distinct-urls");
        let first_url = "https://example.com/watch?id=one&token=same";
        let second_url = "https://example.com/watch?id=two&token=same";
        let first_poster = url_poster_path(&dir, first_url);
        touch(&first_poster, b"\xff\xd8first captured jpeg\xff\xd9");

        let (shelf, processed) = recording_shelf(dir);
        let mut items = vec![video_item(first_url, 600.0), video_item(second_url, 600.0)];
        shelf.project(&mut items, false);

        assert_eq!(items[0].poster_path.as_deref(), first_poster.to_str());
        assert_eq!(items[1].poster_path, None);
        assert!(processed.recv_timeout(Duration::from_millis(100)).is_err());
    }

    #[test]
    fn resolve_enqueues_generation_for_a_missing_poster() {
        let dir = unique_dir("missing-poster");
        let media = dir.join("movie.mkv");
        touch(&media, b"fake video bytes");

        let (shelf, processed) = recording_shelf(dir.clone());
        let mut items = vec![video_item(&media.to_string_lossy(), 600.0)];
        shelf.project(&mut items, false);

        assert_eq!(items[0].poster_path, None, "placeholder while pending");
        assert_eq!(
            processed.recv_timeout(Duration::from_secs(1)),
            Ok(media.clone())
        );
    }

    #[test]
    fn concurrent_requests_for_the_same_file_are_deduplicated() {
        let dir = unique_dir("dedup");
        let media = dir.join("movie.mkv");
        touch(&media, b"fake video bytes");

        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel();
        let shelf = PosterShelf::with_processor(dir.clone(), move |job, _cancel| {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap(); // hold the key "active" across the second request
            done_tx.send(job.media_path.clone()).unwrap();
        });

        let mut first = vec![video_item(&media.to_string_lossy(), 600.0)];
        shelf.project(&mut first, false);
        started_rx.recv_timeout(Duration::from_secs(1)).unwrap();

        // A second poll for the same still-missing file must not enqueue a duplicate.
        let mut second = vec![video_item(&media.to_string_lossy(), 600.0)];
        shelf.project(&mut second, false);
        release_tx.send(()).unwrap();

        assert_eq!(done_rx.recv_timeout(Duration::from_secs(1)), Ok(media));
        assert!(
            done_rx.recv_timeout(Duration::from_millis(100)).is_err(),
            "only one generation should have run"
        );
    }

    #[test]
    fn a_resolved_key_is_not_re_enqueued_on_the_next_poll() {
        // A transient failure leaves neither a poster nor a sentinel on disk; the in-memory
        // "done" set must still stop the 200 ms poll from re-enqueuing it in a hot loop.
        let dir = unique_dir("no-hot-loop");
        let media = dir.join("movie.mkv");
        touch(&media, b"fake video bytes");

        let (shelf, processed) = recording_shelf(dir.clone());
        let mut items = vec![video_item(&media.to_string_lossy(), 600.0)];
        shelf.project(&mut items, false);
        assert_eq!(
            processed.recv_timeout(Duration::from_secs(1)),
            Ok(media.clone())
        );

        // Second poll: the key is done, so nothing is enqueued.
        let mut again = vec![video_item(&media.to_string_lossy(), 600.0)];
        shelf.project(&mut again, false);
        assert!(processed.recv_timeout(Duration::from_millis(100)).is_err());
    }

    #[test]
    fn a_private_session_exposes_cached_posters_without_generating_new_ones() {
        let dir = unique_dir("private");
        let media = dir.join("movie.mkv");
        touch(&media, b"fake video bytes");
        let poster = dir.join(format!("{}.jpg", key_for(&media)));
        touch(&poster, b"jpeg");

        let (shelf, processed) = recording_shelf(dir.clone());
        let mut items = vec![video_item(&media.to_string_lossy(), 600.0)];
        shelf.project(&mut items, true);

        assert_eq!(items[0].poster_path.as_deref(), poster.to_str());
        assert!(processed.recv_timeout(Duration::from_millis(100)).is_err());
    }

    #[test]
    fn a_private_session_does_not_generate_a_missing_poster() {
        let dir = unique_dir("private-missing");
        let media = dir.join("movie.mkv");
        touch(&media, b"fake video bytes");

        let (shelf, processed) = recording_shelf(dir);
        let mut items = vec![video_item(&media.to_string_lossy(), 600.0)];
        shelf.project(&mut items, true);

        assert_eq!(items[0].poster_path, None);
        assert!(processed.recv_timeout(Duration::from_millis(100)).is_err());
    }

    #[test]
    fn missing_url_and_network_rows_keep_an_honest_fallback_without_enqueuing() {
        let dir = unique_dir("fallbacks");

        let (shelf, processed) = recording_shelf(dir.clone());
        let mut items = vec![
            video_item(&dir.join("gone.mkv").to_string_lossy(), 600.0), // never existed
            video_item(&dir.join("gone.flac").to_string_lossy(), 300.0), // never existed
            video_item("https://example.com/live.mkv", 600.0),          // URL
            video_item("smb://nas/share/song.flac", 300.0),             // network audio
        ];
        shelf.project(&mut items, false);

        assert!(items.iter().all(|item| item.poster_path.is_none()));
        assert!(
            processed.recv_timeout(Duration::from_millis(100)).is_err(),
            "no work should be attempted for missing/url/network rows"
        );
    }

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            width,
            height,
            image::Rgb([19, 55, 181]),
        ))
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
        bytes.into_inner()
    }

    /// An ID3v2.3 tag holding one front-cover APIC frame, then the audio payload.
    fn mp3_with_cover(picture: &[u8]) -> Vec<u8> {
        let data = [&[0u8], b"image/png".as_slice(), &[0, 3, 0], picture].concat();
        let frame = [
            b"APIC".as_slice(),
            &(data.len() as u32).to_be_bytes(),
            &[0, 0],
            &data,
        ]
        .concat();
        let n = frame.len();
        [
            b"ID3\x03\0\0\0\0".as_slice(),
            &[(n >> 7) as u8, (n & 127) as u8],
            &frame,
            b"audio frames",
        ]
        .concat()
    }

    /// Run the production processor once for the single row, without a decoder for artwork.
    fn generate_once(dir: &Path, item: HistoryItem) -> (Option<String>, Option<String>) {
        let (sender, receiver) = mpsc::channel();
        let shelf = PosterShelf::with_processor(dir.to_owned(), move |job, cancel| {
            process_poster(job, cancel);
            sender.send(()).unwrap();
        });
        let mut items = vec![item.clone()];
        shelf.project(&mut items, false);
        let first = items[0].poster_path.clone();
        receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("one generation");
        let mut items = vec![item];
        shelf.project(&mut items, false);
        (first, items[0].poster_path.clone())
    }

    fn assert_cover_poster(path: &str) {
        let bytes = fs::read(path).unwrap();
        assert_eq!(
            image::guess_format(&bytes).unwrap(),
            image::ImageFormat::Jpeg
        );
        let poster = image::load_from_memory(&bytes).unwrap().to_rgb8();
        let center = poster.get_pixel(poster.width() / 2, poster.height() / 2).0;
        for (actual, expected) in center.iter().zip([19u8, 55, 181]) {
            assert!(actual.abs_diff(expected) <= 6, "{center:?}");
        }
    }

    #[test]
    fn embedded_and_folder_audio_covers_become_cached_posters() {
        let dir = unique_dir("audio-cover");
        let cache = dir.join("cache");
        let music = dir.join("music");
        let tagged = music.join("tagged.mp3");
        touch(&tagged, &mp3_with_cover(&png(8, 8)));
        let (pending, poster) = generate_once(&cache, video_item(&tagged.to_string_lossy(), 200.0));
        assert_eq!(pending, None, "placeholder while the cover is read");
        let poster = poster.expect("embedded artwork poster");
        assert!(Path::new(&poster).starts_with(&cache), "{poster}");
        assert_cover_poster(&poster);

        let album = dir.join("album");
        let track = album.join("track.flac");
        touch(&track, b"fLaC no picture block");
        touch(&album.join("cover.png"), &png(16, 16));
        let (_, poster) = generate_once(&cache, video_item(&track.to_string_lossy(), 200.0));
        assert_cover_poster(&poster.expect("folder cover poster"));
        let mut names: Vec<_> = fs::read_dir(&album)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        assert_eq!(names, ["cover.png", "track.flac"], "media folder untouched");
    }

    #[test]
    fn a_video_reuses_its_own_poster_sidecar_and_a_replacement_refreshes_it() {
        let dir = unique_dir("video-cover");
        let cache = dir.join("cache");
        let film = dir.join("films").join("Film.mkv");
        touch(&film, b"not a decodable video");
        let sidecar = dir.join("films").join("Film-poster.png");
        touch(&sidecar, &png(32, 18));
        let item = video_item(&film.to_string_lossy(), 600.0);
        let (_, poster) = generate_once(&cache, item.clone());
        let poster = poster.expect("sidecar poster without sampling the video");
        assert_cover_poster(&poster);

        // Replacing the cover changes the key: a fresh poster, never the stale one.
        std::thread::sleep(Duration::from_millis(20));
        touch(&sidecar, &png(64, 36));
        let (sender, receiver) = mpsc::channel();
        let shelf = PosterShelf::with_processor(cache.clone(), move |job, _| {
            sender.send(job.poster.clone()).unwrap();
        });
        let mut items = vec![item];
        shelf.project(&mut items, false);
        assert_eq!(items[0].poster_path, None);
        let fresh = receiver.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_ne!(fresh, PathBuf::from(&poster));
    }

    #[test]
    fn audio_without_artwork_is_durably_remembered_and_private_never_writes() {
        let dir = unique_dir("audio-none");
        let cache = dir.join("cache");
        let song = dir.join("music").join("song.flac");
        touch(&song, b"fLaC no picture block");
        let item = video_item(&song.to_string_lossy(), 200.0);

        let (private_shelf, processed) = recording_shelf(cache.clone());
        let mut items = vec![item.clone()];
        private_shelf.project(&mut items, true);
        assert!(processed.recv_timeout(Duration::from_millis(100)).is_err());
        assert!(!cache.exists(), "Private mode writes nothing");
        drop(private_shelf);

        let (first, second) = generate_once(&cache, item.clone());
        assert_eq!((first, second), (None, None));
        let (shelf, processed) = recording_shelf(cache.clone());
        let mut items = vec![item];
        shelf.project(&mut items, false);
        assert_eq!(items[0].poster_path, None);
        assert!(
            processed.recv_timeout(Duration::from_millis(100)).is_err(),
            "a music file is never retried without a new revision or cover"
        );
    }

    #[test]
    fn another_link_of_the_same_youtube_video_reuses_its_poster_offline() {
        let dir = unique_dir("youtube-alias");
        let saved = "https://youtu.be/fixture0001";
        let poster = dir.join(
            okp_core::url_poster::url_poster_relative_path_at(saved, 1)
                .unwrap()
                .rsplit('/')
                .next()
                .unwrap(),
        );
        touch(&poster, b"\xff\xd8legacy jpeg\xff\xd9");
        let (shelf, processed) = recording_shelf(dir.clone());
        let mut items = vec![
            video_item("https://www.youtube.com/watch?v=fixture0001&t=30", 600.0),
            video_item("https://m.youtube.com/shorts/fixture0001?si=x", 600.0),
            video_item("https://example.com/watch?v=fixture0001", 600.0),
        ];
        shelf.project(&mut items, false);
        assert_eq!(items[0].poster_path.as_deref(), poster.to_str());
        assert_eq!(items[1].poster_path.as_deref(), poster.to_str());
        assert_eq!(items[2].poster_path, None);
        assert!(processed.recv_timeout(Duration::from_millis(100)).is_err());
    }

    #[test]
    fn a_broken_url_poster_is_not_shown() {
        let dir = unique_dir("broken-url");
        let url = "https://example.com/watch?id=1";
        let poster = url_poster_path(&dir, url);
        touch(&poster, b"<html>error page</html>");
        let (shelf, _processed) = recording_shelf(dir);
        let mut items = vec![video_item(url, 600.0)];
        shelf.project(&mut items, false);
        assert_eq!(items[0].poster_path, None);
        assert!(
            poster.exists(),
            "kept for the session to replace on the next playback"
        );
    }

    #[test]
    fn a_durable_sentinel_keeps_the_placeholder_without_re_deriving() {
        let dir = unique_dir("sentinel");
        let media = dir.join("black-film.mkv");
        touch(&media, b"fake video bytes");
        touch(&dir.join(format!("{}.none", key_for(&media))), b"");

        let (shelf, processed) = recording_shelf(dir.clone());
        let mut items = vec![video_item(&media.to_string_lossy(), 600.0)];
        shelf.project(&mut items, false);

        assert_eq!(items[0].poster_path, None);
        assert!(processed.recv_timeout(Duration::from_millis(100)).is_err());
    }

    #[test]
    fn a_zero_byte_poster_is_treated_as_corrupt_and_regenerated() {
        let dir = unique_dir("corrupt");
        let media = dir.join("movie.mkv");
        touch(&media, b"fake video bytes");
        let poster = dir.join(format!("{}.jpg", key_for(&media)));
        touch(&poster, b""); // interrupted write left a 0-byte file at the final name

        let (shelf, processed) = recording_shelf(dir.clone());
        let mut items = vec![video_item(&media.to_string_lossy(), 600.0)];
        shelf.project(&mut items, false);

        assert_eq!(items[0].poster_path, None);
        assert!(!poster.exists(), "the corrupt leftover is cleared");
        assert_eq!(processed.recv_timeout(Duration::from_secs(1)), Ok(media));
    }

    #[test]
    fn a_changed_file_invalidates_its_old_poster() {
        let dir = unique_dir("invalidate");
        let media = dir.join("movie.mkv");
        touch(&media, b"original bytes");
        let old_poster = dir.join(format!("{}.jpg", key_for(&media)));
        touch(&old_poster, b"jpeg");

        // The unchanged file serves the cached poster.
        let (shelf, processed) = recording_shelf(dir.clone());
        let mut items = vec![video_item(&media.to_string_lossy(), 600.0)];
        shelf.project(&mut items, false);
        assert_eq!(
            items[0].poster_path.as_deref(),
            Some(old_poster.to_str().unwrap())
        );
        assert!(processed.recv_timeout(Duration::from_millis(100)).is_err());

        // Replacing the file changes its size, so the derived key — and thus the expected
        // poster path — changes: the stale frame is no longer served and a fresh one is queued.
        touch(&media, b"a longer set of replacement bytes");
        let mut items = vec![video_item(&media.to_string_lossy(), 600.0)];
        shelf.project(&mut items, false);
        assert_eq!(items[0].poster_path, None);
        assert_eq!(processed.recv_timeout(Duration::from_secs(1)), Ok(media));
    }

    #[test]
    fn playback_suspend_cancels_active_work_and_resumes_from_a_clean_queue() {
        let dir = unique_dir("suspend");
        let first = dir.join("first.mkv");
        let second = dir.join("second.mkv");
        touch(&first, b"fake video bytes");
        touch(&second, b"other video bytes");

        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel();
        let shelf = PosterShelf::with_processor(dir.clone(), move |job, cancel| {
            started_tx.send(job.media_path.clone()).unwrap();
            release_rx.recv().unwrap();
            done_tx
                .send((job.media_path.clone(), cancel.is_cancelled()))
                .unwrap();
        });

        let mut items = vec![video_item(&first.to_string_lossy(), 600.0)];
        shelf.project(&mut items, false);
        assert_eq!(
            started_rx.recv_timeout(Duration::from_secs(1)),
            Ok(first.clone())
        );

        let mut items = vec![video_item(&second.to_string_lossy(), 600.0)];
        shelf.project(&mut items, false);
        shelf.suspend();
        release_tx.send(()).unwrap();

        assert_eq!(
            done_rx.recv_timeout(Duration::from_secs(1)),
            Ok((first, true))
        );
        assert!(
            started_rx.recv_timeout(Duration::from_millis(100)).is_err(),
            "queued idle work must not start behind playback"
        );

        shelf.resume();
        let mut items = vec![video_item(&second.to_string_lossy(), 600.0)];
        shelf.project(&mut items, false);
        assert_eq!(
            started_rx.recv_timeout(Duration::from_secs(1)),
            Ok(second.clone())
        );
        release_tx.send(()).unwrap();
        assert_eq!(
            done_rx.recv_timeout(Duration::from_secs(1)),
            Ok((second, false))
        );
    }

    #[test]
    fn shutdown_cancels_pending_work_and_stops_the_worker() {
        let dir = unique_dir("cancel");
        let first = dir.join("first.mkv");
        let second = dir.join("second.mkv");
        touch(&first, b"fake video bytes");
        touch(&second, b"other video bytes");

        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel();
        let cancel_seen = Arc::new(AtomicBool::new(false));
        let worker_cancel_seen = Arc::clone(&cancel_seen);
        let shelf = PosterShelf::with_processor(dir.clone(), move |job, cancel| {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            if cancel.is_cancelled() {
                worker_cancel_seen.store(true, Ordering::Relaxed);
            }
            done_tx.send(job.media_path.clone()).unwrap();
        });

        // Job A starts and blocks; job B queues behind it.
        let mut items = vec![video_item(&first.to_string_lossy(), 600.0)];
        shelf.project(&mut items, false);
        started_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let mut items = vec![video_item(&second.to_string_lossy(), 600.0)];
        shelf.project(&mut items, false);

        // Drop signals shutdown + cancellation and clears the pending queue (job B).
        drop(shelf);
        release_tx.send(()).unwrap();

        assert_eq!(done_rx.recv_timeout(Duration::from_secs(1)), Ok(first));
        assert!(
            done_rx.recv_timeout(Duration::from_millis(200)).is_err(),
            "the pending second job must be dropped on shutdown"
        );
        assert!(
            cancel_seen.load(Ordering::Relaxed),
            "the in-flight processor observes the cancellation signal"
        );
    }
}
