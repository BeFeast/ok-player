use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::env;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::{self, Read};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak, mpsc::Sender};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

use okp_core::image_luma;
use okp_core::playlist::PlaylistItem;
use okp_core::poster_frame::{
    PosterFrameScorer, PosterSource, PosterVerdict, classify_source, poster_cache_key,
    poster_sample_offsets, url_poster_cache_key,
};
use okp_core::recents_shelf::HistoryItem;
use okp_mpv::Chapter;
use okp_session::history::disk::{DiskQuestions, Volume, volume_of};

const THUMB_WIDTH: u32 = 144;
const THUMB_HEIGHT: u32 = 81;
/// A history poster is shown as wide as the Home lead, so it is kept at a size that
/// survives that on a 2x panel: the band is about 1230 logical pixels wide there, and a
/// 960 pixel frame was upscaled 2.6 times.
pub(crate) const POSTER_WIDTH: u32 = 1600;
pub(crate) const POSTER_HEIGHT: u32 = 900;
/// File name suffix of a poster at [`POSTER_WIDTH`].
const POSTER_SUFFIX: &str = ".p1600";
/// Posters written before, newest first: one of them is shown until its replacement at
/// [`POSTER_WIDTH`] has been generated, so a row is never blank meanwhile.
const EARLIER_POSTER_SUFFIXES: [&str; 2] = [".p960", ""];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThumbnailEvent {
    ChapterReady {
        generation: u64,
        request: u64,
        index: usize,
        cached: Option<PathBuf>,
        jpeg: Vec<u8>,
    },
    StoryboardBatch {
        generation: u64,
        frames: Vec<(i64, Vec<u8>)>,
    },
}

/// Touches no disk: an open forgets the key of the one before, so a file that changed since is
/// asked for anew.
pub fn request_key(media_path: &Path, chapters: &[Chapter]) -> String {
    let mut hasher = DefaultHasher::new();
    media_path.hash(&mut hasher);
    for chapter in chapters {
        chapter.index.hash(&mut hasher);
        chapter_time_key(chapter.time).hash(&mut hasher);
        chapter.title.hash(&mut hasher);
    }

    format!("{:016x}", hasher.finish())
}

/// The place in the cache for the pictures of a file. Asks its disk: never on the window's thread.
fn pictures_folder(media_path: &Path) -> PathBuf {
    cache_root().join(media_fingerprint(media_path))
}

fn thumbnail_path(folder: &Path, chapter: &Chapter) -> PathBuf {
    folder.join(format!(
        "chapter-{:04}-{}.jpg",
        chapter.index.max(0),
        chapter_time_key(chapter.time)
    ))
}

pub fn hover_thumbnail_path(media_path: &Path, seconds: f64) -> PathBuf {
    pictures_folder(media_path)
        .join("hover")
        .join(format!("hover-{}.jpg", chapter_time_key(seconds)))
}

/// Make the pictures of `chapters` on a thread, until `cancel` is set. They go to the image cache,
/// or to the window alone when [`keeps_pictures`] does not allow that.
pub fn warm_chapter_thumbnails(
    media_path: PathBuf,
    chapters: Vec<Chapter>,
    job: ChapterThumbnailJob,
    sender: Sender<ThumbnailEvent>,
) {
    thread::spawn(move || {
        let folder = pictures_folder(&media_path);
        make_chapter_pictures(
            &media_path,
            &folder,
            &chapters,
            &job,
            decode_frame,
            |event| {
                let _ = sender.send(event);
            },
        );
    });
}

pub(crate) struct ChapterThumbnailJob {
    pub generation: u64,
    pub request: u64,
    pub cancel: Arc<AtomicBool>,
}

fn make_chapter_pictures(
    media_path: &Path,
    folder: &Path,
    chapters: &[Chapter],
    job: &ChapterThumbnailJob,
    decode: impl Fn(&Path, f64) -> Option<Vec<u8>>,
    mut send: impl FnMut(ThumbnailEvent),
) {
    if job.cancel.load(Ordering::Acquire) {
        return;
    }
    for (index, chapter) in chapters.iter().enumerate() {
        if job.cancel.load(Ordering::Acquire) {
            return;
        }
        let output = thumbnail_path(folder, chapter);
        let (jpeg, cached) = match read_chapter_picture(&output) {
            Some(jpeg) => (jpeg, keeps_pictures(media_path).then_some(output)),
            None => {
                let Some(jpeg) = decode(media_path, chapter.time) else {
                    continue;
                };
                let stored = !job.cancel.load(Ordering::Acquire)
                    && keeps_pictures(media_path)
                    && fs::create_dir_all(folder).is_ok()
                    && keep_picture(media_path, &output, &jpeg);
                (jpeg, stored.then_some(output))
            }
        };
        if !job.cancel.load(Ordering::Acquire) {
            send(ThumbnailEvent::ChapterReady {
                generation: job.generation,
                request: job.request,
                index,
                cached,
                jpeg,
            });
        }
    }
}

// A leftover FIFO in the cache must not hold up the remaining chapters.
fn read_chapter_picture(path: &Path) -> Option<Vec<u8>> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = fs::File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    file.metadata().ok()?.is_file().then_some(())?;
    let mut bytes = Vec::new();
    file.take(4 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (!bytes.is_empty() && bytes.len() <= 4 * 1024 * 1024).then_some(bytes)
}

/// Decode a frame with ffmpeg, or take it from the image cache. It is kept there only when
/// [`keeps_pictures`] says so; otherwise it never touches the disk.
fn decode_hover_thumbnail(media_path: &Path, seconds: f64) -> Option<Vec<u8>> {
    let kept = hover_thumbnail_path(media_path, seconds);
    if let Ok(picture) = fs::read(&kept) {
        return Some(picture);
    }
    let picture = decode_frame(media_path, seconds)?;
    if keeps_pictures(media_path)
        && kept
            .parent()
            .is_some_and(|folder| fs::create_dir_all(folder).is_ok())
    {
        keep_picture(media_path, &kept, &picture);
    }
    Some(picture)
}

struct HoverDecode {
    path: PathBuf,
    seconds: f64,
    answer: Sender<Option<Vec<u8>>>,
}

/// A blocked metadata lookup belongs to its volume and cannot monopolize the seek preview worker.
pub(crate) fn hover_decoder() -> impl Fn(&Path, f64) -> Option<Vec<u8>> + Send + 'static {
    let disks = DiskQuestions::new(|request: &HoverDecode| {
        let _ = request
            .answer
            .send(decode_hover_thumbnail(&request.path, request.seconds));
    });
    move |path, seconds| {
        let (answer, result) = std::sync::mpsc::channel();
        disks.retain(|_| false);
        disks.ask([(
            "hover".to_owned(),
            Some(path.to_owned()),
            HoverDecode {
                path: path.to_owned(),
                seconds,
                answer,
            },
        )]);
        result
            .recv_timeout(THUMBNAIL_LIMIT + KILL_LIMIT)
            .ok()
            .flatten()
    }
}

/// The files whose pictures may stay on the disk: what plays, unless History must not know of it.
static KEPT: Mutex<BTreeMap<PathBuf, Arc<AtomicBool>>> = Mutex::new(BTreeMap::new());
static PICTURE_WRITERS: Mutex<BTreeMap<PathBuf, Weak<Mutex<()>>>> = Mutex::new(BTreeMap::new());

fn kept() -> std::sync::MutexGuard<'static, BTreeMap<PathBuf, Arc<AtomicBool>>> {
    KEPT.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(crate) fn keeps_pictures(media_path: &Path) -> bool {
    kept().contains_key(media_path)
}

/// Pictures of `next` may be kept from now on, or revoked without waiting for a writer.
pub(crate) fn keep_pictures_of(last: Option<&Path>, next: Option<&Path>) {
    let mut kept = kept();
    if let Some(last) = last
        && let Some(permit) = kept.remove(last)
    {
        permit.store(false, Ordering::Release);
    }
    if let Some(next) = next {
        kept.entry(next.to_owned())
            .or_insert_with(|| Arc::new(AtomicBool::new(true)));
    }
}

/// Serialize publication and rollback for this destination among workers only.
fn picture_writer(output: &Path) -> Arc<Mutex<()>> {
    let mut writers = PICTURE_WRITERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    writers.retain(|_, lock| lock.strong_count() > 0);
    if let Some(lock) = writers.get(output).and_then(Weak::upgrade) {
        return lock;
    }
    let lock = Arc::new(Mutex::new(()));
    writers.insert(output.to_owned(), Arc::downgrade(&lock));
    lock
}

fn keep_picture(media_path: &Path, output: &Path, picture: &[u8]) -> bool {
    keep_picture_with(media_path, output, |tmp| fs::write(tmp, picture))
}

fn keep_picture_with(
    media_path: &Path,
    output: &Path,
    write: impl FnOnce(&Path) -> io::Result<()>,
) -> bool {
    let Some(permit) = kept().get(media_path).cloned() else {
        return false;
    };
    let writer = picture_writer(output);
    let _writer = writer
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let tmp = output.with_extension("tmp.jpg");
    if permit.load(Ordering::Acquire)
        && write(&tmp).is_ok()
        && permit.load(Ordering::Acquire)
        && fs::rename(&tmp, output).is_ok()
    {
        if permit.load(Ordering::Acquire) {
            return true;
        }
        let _ = fs::remove_file(output);
    }
    let _ = fs::remove_file(&tmp);
    false
}

/// One frame as a JPEG, in memory.
fn decode_frame(media_path: &Path, seconds: f64) -> Option<Vec<u8>> {
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }

    let timestamp = format!("{:.3}", seconds.max(0.0));
    let filter = format!(
        "scale={THUMB_WIDTH}:{THUMB_HEIGHT}:force_original_aspect_ratio=increase,crop={THUMB_WIDTH}:{THUMB_HEIGHT}"
    );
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
        .arg("-q:v")
        .arg("4")
        .args(["-c:v", "mjpeg", "-f", "image2pipe", "pipe:1"]);
    run_thumbnail_command(&mut command, media_path, THUMBNAIL_LIMIT)
}

fn run_thumbnail_command(
    command: &mut Command,
    media_path: &Path,
    limit: Duration,
) -> Option<Vec<u8>> {
    static HUNG: OnceLock<Mutex<HashSet<Volume>>> = OnceLock::new();
    let hung = HUNG.get_or_init(Mutex::default);
    let volume = volume_of(media_path);
    if hung
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .contains(&volume)
    {
        return None;
    }
    let mut cancel = Arc::new(PosterController::default()).token();
    cancel.limit = limit;
    let result = run_poster_command_with_output(command, &cancel);
    if let Some(mut child) = cancel.take_hung() {
        hung.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(volume.clone());
        thread::spawn(move || {
            let _ = child.wait();
            hung.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&volume);
        });
    }
    result.filter(|output| !output.is_empty())
}

const PICTURES_DIR: &str = "chapter-thumbnails";

/// Delete the pictures of one file, by its [`media_fingerprint`] from when it was there.
pub(crate) fn forget_media_pictures(cache_dir: &Path, fingerprint: &str) {
    if !fingerprint.is_empty() {
        let _ = fs::remove_dir_all(cache_dir.join(PICTURES_DIR).join(fingerprint));
    }
}

/// Delete the pictures of chapters and timelines: History was cleared.
pub(crate) fn clear_media_pictures(cache_dir: &Path) {
    let folder = cache_dir.join(PICTURES_DIR);
    if fs::symlink_metadata(&folder).is_ok_and(|metadata| metadata.is_dir()) {
        let _ = fs::remove_dir_all(folder);
    }
}

fn cache_root() -> PathBuf {
    cache_base().join(PICTURES_DIR)
}

/// The `ok-player` root under the XDG cache home (with `$HOME/.cache` and the system temp dir
/// as fallbacks). Every thumbnail family — chapter, hover, and Continue Watching posters —
/// hangs off this so they share one prunable location. It also holds `replay-cache/` and the
/// fetched lyrics (`lyrics/`).
pub(crate) fn cache_base() -> PathBuf {
    if let Some(cache_home) = env::var_os("XDG_CACHE_HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(cache_home).join("ok-player");
    }

    if let Some(home) = env::var_os("HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(home).join(".cache/ok-player");
    }

    env::temp_dir().join("ok-player")
}

pub(crate) fn media_fingerprint(path: &Path) -> String {
    fingerprint_of(path, fs::metadata(path).ok().as_ref())
}

fn fingerprint_of(path: &Path, metadata: Option<&fs::Metadata>) -> String {
    let mut hasher = DefaultHasher::new();
    path.to_string_lossy().hash(&mut hasher);

    if let Some(metadata) = metadata {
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

pub(crate) fn chapter_time_key(seconds: f64) -> i64 {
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
    /// The one that holds the media.
    volume: Volume,
}

/// How long a decoder may take for one frame. A drive that wakes up needs some seconds.
const DECODER_LIMIT: Duration = Duration::from_secs(30);
/// An interactive picture can be retried when the drive wakes up.
const THUMBNAIL_LIMIT: Duration = Duration::from_secs(6);
/// A file whose decoder took longer is tried again after this.
const LATE_AGAIN: Duration = Duration::from_secs(5 * 60);
/// A decoder that is not gone this long after it was killed hangs in a question to its disk.
const KILL_LIMIT: Duration = Duration::from_secs(2);
/// So many posters are made at a time, each from another volume: one that hangs leaves the others
/// a place.
const POSTER_WORKERS: usize = 2;

#[derive(Default)]
struct PosterController {
    generation: AtomicU64,
    shutdown: AtomicBool,
    /// The decoders that run. Each leads a process group of its own.
    active_children: Mutex<HashSet<u32>>,
}

/// End a decoder and whatever it has started.
fn kill_group(pid: u32) {
    unsafe {
        libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
    }
}

/// A cheap, cloneable lifecycle token handed to the worker's processor so a long sampling run
/// can bail promptly when playback supersedes the idle surface or the shelf shuts down.
#[derive(Clone)]
struct PosterCancel {
    controller: Arc<PosterController>,
    generation: u64,
    limit: Duration,
    /// A decoder took longer than `limit`: this file is given up.
    late: Arc<AtomicBool>,
    /// The decoder that did not go when it was killed.
    hung: Arc<Mutex<Option<Child>>>,
}

impl PosterCancel {
    fn is_cancelled(&self) -> bool {
        self.is_superseded() || self.late.load(Ordering::Acquire)
    }

    /// The posters are not wanted any more.
    fn is_superseded(&self) -> bool {
        self.controller.shutdown.load(Ordering::Acquire)
            || self.controller.generation.load(Ordering::Acquire) != self.generation
    }

    fn leave_hanging(&self, child: Child) {
        self.late.store(true, Ordering::Release);
        self.children().remove(&child.id());
        *self
            .hung
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(child);
    }

    fn take_hung(&self) -> Option<Child> {
        self.hung
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    fn children(&self) -> std::sync::MutexGuard<'_, HashSet<u32>> {
        self.controller
            .active_children
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn register_child(&self, pid: u32) {
        self.children().insert(pid);
    }

    fn try_wait_child(&self, child: &mut Child) -> io::Result<Option<ExitStatus>> {
        let mut active = self.children();
        let answer = child.try_wait();
        if !matches!(answer, Ok(None)) {
            active.remove(&child.id());
        }
        answer
    }
}

impl PosterController {
    fn token(self: &Arc<Self>) -> PosterCancel {
        PosterCancel {
            controller: Arc::clone(self),
            generation: self.generation.load(Ordering::Acquire),
            limit: DECODER_LIMIT,
            late: Arc::default(),
            hung: Arc::default(),
        }
    }

    fn cancel_active(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        let active = self
            .active_children
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for pid in active.iter() {
            // The workers still own and reap the registered children; the signal only
            // interrupts a blocking decoder promptly. Holding the registration lock through
            // kill prevents a reaped PID from being reused between lookup and signal delivery.
            kill_group(*pid);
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
    /// When a decoder took too long for these. Their disk may be back later.
    late: HashMap<String, Instant>,
    in_flight: HashSet<String>,
    /// A poster is being made from these, or a decoder hangs there. Nothing else is, until then.
    busy: HashSet<Volume>,
    suspended: bool,
    shutdown: bool,
}

impl PosterQueue {
    fn next(&mut self) -> Option<PosterJob> {
        let free = |job: &PosterJob| !self.busy.contains(&job.volume);
        let next = self.pending.iter().position(free)?;
        self.pending.remove(next)
    }
}

struct PosterShared {
    state: Mutex<PosterQueue>,
    wake: Condvar,
}

impl PosterShared {
    fn state(&self) -> std::sync::MutexGuard<'_, PosterQueue> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Bounded, asynchronous poster generation for the idle surfaces. Owns [`POSTER_WORKERS`] threads
/// (one decoder for each volume, so a burst of resumable videos never spawns a pile of native
/// decodes) and the cache directory the projection reads from.
pub(crate) struct PosterShelf {
    dir: PathBuf,
    volume_of: Box<dyn Fn(&Path) -> Volume + Send + Sync>,
    shared: Arc<PosterShared>,
    controller: Arc<PosterController>,
}

impl PosterShelf {
    /// The production shelf: decode with ffmpeg and score with the shared luma policy.
    fn production(dir: PathBuf) -> Self {
        Self::on_volumes(dir, volume_of, process_poster)
    }

    /// Construct a shelf with an injected processor so the queue/dedup/cancellation behaviour
    /// can be unit-tested without a decoder. It makes one poster at a time.
    #[cfg(test)]
    fn with_processor<F>(dir: PathBuf, process: F) -> Self
    where
        F: FnMut(&PosterJob, &PosterCancel) + Send + 'static,
    {
        let process = Mutex::new(process);
        let one = |_: &Path| Volume::default();
        Self::on_volumes(dir, one, move |job, cancel| {
            (process.lock().unwrap())(job, cancel);
        })
    }

    fn on_volumes<F>(
        dir: PathBuf,
        volume_of: impl Fn(&Path) -> Volume + Send + Sync + 'static,
        process: F,
    ) -> Self
    where
        F: Fn(&PosterJob, &PosterCancel) + Send + Sync + 'static,
    {
        let shared = Arc::new(PosterShared {
            state: Mutex::new(PosterQueue::default()),
            wake: Condvar::new(),
        });
        let controller = Arc::new(PosterController::default());
        let process = Arc::new(process);
        for _ in 0..POSTER_WORKERS {
            let (shared, controller, process) = (
                Arc::clone(&shared),
                Arc::clone(&controller),
                Arc::clone(&process),
            );
            thread::spawn(move || Self::work(&shared, &controller, &*process));
        }

        Self {
            dir,
            volume_of: Box::new(volume_of),
            shared,
            controller,
        }
    }

    fn work(
        shared: &Arc<PosterShared>,
        controller: &Arc<PosterController>,
        process: &dyn Fn(&PosterJob, &PosterCancel),
    ) {
        loop {
            let (job, cancel) = {
                let mut state = shared.state();
                let job = loop {
                    if state.shutdown {
                        return;
                    }
                    if let Some(job) = state.next() {
                        break job;
                    }
                    state = shared
                        .wake
                        .wait(state)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                };
                state.in_flight.insert(poster_key_of(&job));
                state.busy.insert(job.volume.clone());
                (job, controller.token())
            };

            process(&job, &cancel);

            let key = poster_key_of(&job);
            let hung = cancel.take_hung();
            let mut state = shared.state();
            state.active.remove(&key);
            state.in_flight.remove(&key);
            if let Some(mut child) = hung {
                // Its disk is silent. The poster is made once the disk is back and it is listed.
                let (shared, volume) = (Arc::clone(shared), job.volume.clone());
                thread::spawn(move || {
                    let _ = child.wait();
                    shared.state().busy.remove(&volume);
                    shared.wake.notify_all();
                });
                continue;
            }
            state.busy.remove(&job.volume);
            if !cancel.is_superseded() {
                if cancel.late.load(Ordering::Acquire) {
                    state.late.insert(key, Instant::now());
                } else {
                    state.done.insert(key);
                }
                // Welcome and History rebuild to show it.
                POSTERS_FINISHED.fetch_add(1, Ordering::Release);
            }
            shared.wake.notify_all(); // the volume is free for the other worker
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
        state.active.retain(|key| in_flight.contains(key));
        // Invalidate the worker token before releasing the queue lock so a fast idle resume
        // cannot admit a new job into the generation being retired.
        self.controller.cancel_active();
    }

    /// Let posters that were made in this session be made again.
    fn forget(&self, gone: impl Fn(&str) -> bool) {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .done
            .retain(|name| !gone(name.split_once('.').map_or(name.as_str(), |(key, _)| key)));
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
    #[cfg(test)]
    fn project(&self, items: &mut [HistoryItem], private_session: bool) {
        for item in items.iter_mut() {
            let permit = if private_session {
                PosterPermit::Never
            } else {
                PosterPermit::Always
            };
            item.poster_path = self.resolve(item, permit);
            item.poster_modified = item
                .poster_path
                .as_deref()
                .and_then(|path| poster_modified(Path::new(path)));
        }
    }

    #[cfg(test)]
    fn is_suspended(&self) -> bool {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .suspended
    }

    #[cfg(test)]
    fn resolve_active_media_poster_for_playback(
        &self,
        items: &[HistoryItem],
        current_file: Option<&Path>,
        current_url: Option<&str>,
        _private_session: bool,
    ) -> Option<String> {
        items
            .iter()
            .find(|item| item.source().is_current(current_file, current_url))
            .and_then(|item| lookup_cached_poster_in_dir(&self.dir, item))
    }

    /// Resolve one row to a poster path if the cache already holds one, enqueuing bounded
    /// generation for a missing local-video poster. URL posters are captured from successful
    /// playback and are lookup-only here: rendering History never resolves or downloads the
    /// online source. Audio/network paths and a local file whose durable sentinel says it has
    /// no usable frame keep the honest placeholder.
    fn resolve(&self, item: &HistoryItem, permit: PosterPermit) -> Option<String> {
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
            let poster = self.dir.join(format!("{}.jpg", url_poster_cache_key(&url)));
            if is_nonempty_file(&poster) {
                return Some(poster.to_string_lossy().into_owned());
            }
            if poster.exists() {
                let _ = fs::remove_file(&poster);
            }
            return None; // cache miss stays offline and is retried only after later playback
        }

        // The exact path: History keys a path that is not UTF-8 losslessly (#1056).
        let PlaylistItem::Local(media_path) = item.source() else {
            return None;
        };
        let source = classify_source(&media_path.to_string_lossy());
        if source == PosterSource::Audio {
            return resolve_audio_poster(&self.dir, &media_path, permit);
        }
        if source != PosterSource::LocalVideo {
            return None; // network / unknown path: honest non-video fallback, no decode
        }
        let metadata = fs::metadata(&media_path).ok()?;
        if !metadata.is_file() {
            return None; // missing/deleted since it was listed — placeholder, no retry loop
        }
        let (modified_secs, modified_nanos) = modified_parts(&metadata);
        let key = poster_cache_key(&item.path, metadata.len(), modified_secs, modified_nanos);
        let poster = self.dir.join(format!("{key}{POSTER_SUFFIX}.jpg"));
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

        // Behind a link it is on another volume. Its disk has just answered.
        let real = media_path.canonicalize();
        let volume = (self.volume_of)(real.as_deref().unwrap_or(&media_path));
        let job = PosterJob {
            volume,
            media_path,
            duration: item.duration,
            poster,
            sentinel,
        };
        self.enqueue(job, permit);
        // A poster from before stands in until the sharp one above is written.
        EARLIER_POSTER_SUFFIXES
            .iter()
            .map(|suffix| self.dir.join(format!("{key}{suffix}.jpg")))
            .find(|earlier| is_nonempty_file(earlier))
            .map(|earlier| earlier.to_string_lossy().into_owned())
    }

    fn enqueue(&self, job: PosterJob, permit: PosterPermit) {
        let key = poster_key_of(&job);
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Its share was mounted anew while it waited behind a decoder that hangs on the old mount.
        let waits = state.pending.iter_mut();
        if let Some(waiting) = waits.into_iter().find(|job| poster_key_of(job) == key) {
            waiting.volume = job.volume;
            self.shared.wake.notify_all();
            return;
        }
        if state.shutdown
            || state.suspended
            || !permit.holds()
            || state.active.contains(&key)
            || state.done.contains(&key)
            || state
                .late
                .get(&key)
                .is_some_and(|late| late.elapsed() < LATE_AGAIN)
        {
            return;
        }
        state.active.insert(key);
        state.pending.push_back(job);
        self.shared.wake.notify_all();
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

/// Counts what ends the permission to make posters: a private session, a film in front, an entry
/// that left History.
static POSTER_PERMITS_ENDED: AtomicU64 = AtomicU64::new(0);

/// Whether a missing poster may be made. A question to the disk takes it along: the answer can
/// come after the permission has ended.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PosterPermit {
    Never,
    Until(u64),
    #[cfg(test)]
    Always,
}

impl PosterPermit {
    pub(crate) fn now(private_session: bool) -> Self {
        if private_session {
            Self::Never
        } else {
            Self::Until(POSTER_PERMITS_ENDED.load(Ordering::Acquire))
        }
    }

    /// Roll back a publication if its permission ended during the filesystem call.
    /// The caller owns this poster key until publication or rollback finishes.
    fn publish(self, path: &Path, write: impl FnOnce() -> bool) -> bool {
        if !self.holds() || !write() {
            return false;
        }
        if self.holds() {
            return true;
        }
        let _ = fs::remove_file(path);
        false
    }

    pub(crate) fn holds(self) -> bool {
        match self {
            Self::Never => false,
            Self::Until(ended) => POSTER_PERMITS_ENDED.load(Ordering::Acquire) == ended,
            #[cfg(test)]
            Self::Always => true,
        }
    }
}

fn poster_shelf() -> &'static PosterShelf {
    POSTER_SHELF.get_or_init(|| PosterShelf::production(poster_cache_dir()))
}

/// Lookup-only poster check for the active playback surface. Never initializes or resumes
/// the idle `PosterShelf` worker and never enqueues ffmpeg generation (#1090). Asks the disk for
/// the media: never on the window's thread.
pub(crate) fn lookup_cached_poster(item: &HistoryItem) -> Option<String> {
    lookup_cached_poster_in_dir(&poster_cache_dir(), item)
}

fn lookup_cached_poster_in_dir(dir: &Path, item: &HistoryItem) -> Option<String> {
    if let Some(existing) = item.poster_path.as_deref()
        && is_nonempty_file(Path::new(existing))
    {
        return Some(existing.to_owned());
    }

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
        let poster = dir.join(format!("{}.jpg", url_poster_cache_key(&url)));
        if is_nonempty_file(&poster) {
            return Some(poster.to_string_lossy().into_owned());
        }
        return None;
    }

    let PlaylistItem::Local(media_path) = item.source() else {
        return None;
    };
    let source = classify_source(&media_path.to_string_lossy());
    if source == PosterSource::Audio {
        return resolve_audio_poster(dir, &media_path, PosterPermit::Never);
    }
    if source != PosterSource::LocalVideo {
        return None;
    }
    let metadata = fs::metadata(&media_path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let (modified_secs, modified_nanos) = modified_parts(&metadata);
    let key = poster_cache_key(&item.path, metadata.len(), modified_secs, modified_nanos);
    let poster = dir.join(format!("{key}{POSTER_SUFFIX}.jpg"));
    if is_nonempty_file(&poster) {
        return Some(poster.to_string_lossy().into_owned());
    }
    let sentinel = dir.join(format!("{key}.none"));
    if sentinel.is_file() {
        return None;
    }
    EARLIER_POSTER_SUFFIXES
        .iter()
        .map(|suffix| dir.join(format!("{key}{suffix}.jpg")))
        .find(|earlier| is_nonempty_file(earlier))
        .map(|earlier| earlier.to_string_lossy().into_owned())
}

/// Home, History or the search is on screen. In a private session no poster is made, also not one
/// that was asked for before it: its frame would be written now.
pub(crate) fn resume_poster_generation(private_session: bool) {
    if private_session {
        suspend_poster_generation();
    } else {
        poster_shelf().resume();
    }
}

/// The poster of `item` in the cache and when it was written. One that is missing is made when
/// `permit` allows it. Asks the disk for the media: never on the window's thread.
pub(crate) fn find_poster(
    item: &HistoryItem,
    permit: PosterPermit,
) -> Option<(String, Option<std::time::SystemTime>)> {
    let poster = poster_shelf().resolve(item, permit)?;
    let modified = poster_modified(Path::new(&poster));
    Some((poster, modified))
}

/// A song that History names after its file is named by its title tag instead, as Music
/// and Home name it. Read once per file revision: History is rebuilt often. Never on the
/// window's thread.
pub(crate) fn tag_title(item: &HistoryItem) -> Option<String> {
    use std::collections::HashMap;
    /// Title tags by history key, file size and modification time.
    type TitleCache = Mutex<HashMap<(String, u64, u64), Option<String>>>;
    static TITLES: OnceLock<TitleCache> = OnceLock::new();
    let PlaylistItem::Local(path) = item.source() else {
        return None;
    };
    if !okp_core::media_formats::is_audio(&path) {
        return None;
    }
    let shown = okp_core::playlist::history_key_display(&item.path);
    let from_file_name = okp_core::recents_shelf::file_title(&shown);
    if item.title != okp_core::recents_shelf::audio_track_title(&shown, &from_file_name) {
        return None; // a title of its own, kept as it is
    }
    let metadata = fs::metadata(&path).ok()?;
    let (modified, _) = modified_parts(&metadata);
    let key = (item.path.clone(), metadata.len(), modified);
    let titles = TITLES.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(known) = titles
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&key)
    {
        return known.clone();
    }
    let title = okp_core::music_library::track_title(&path).filter(|title| !title.is_empty());
    titles
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(key, title.clone());
    title
}

/// No question that is under way may still have a poster made.
fn end_poster_permits() {
    POSTER_PERMITS_ENDED.fetch_add(1, Ordering::AcqRel);
}

/// Stop idle-only poster work as soon as loading/playback/error content replaces Welcome.
pub(crate) fn suspend_poster_generation() {
    end_poster_permits();
    if let Some(shelf) = POSTER_SHELF.get() {
        shelf.suspend();
    }
}

/// Delete the posters and the "no usable frame" marks of a local file that left History, as
/// macOS does. A file that is gone or changed has no key any more: its poster stays until
/// History is cleared. The file may be on a volume that does not answer, so a thread asks for it
/// and the window does not wait.
pub(crate) fn forget_local_poster(cache_dir: &Path, media_path: &Path) {
    forget_local_poster_with(cache_dir, media_path, |path| fs::metadata(path));
}

fn forget_local_poster_with(
    cache_dir: &Path,
    media_path: &Path,
    look: impl FnOnce(&Path) -> io::Result<fs::Metadata> + Send + 'static,
) {
    // Work under way must not write a poster after this; the next projection resumes.
    suspend_poster_generation();
    let (cache_dir, media_path) = (cache_dir.to_owned(), media_path.to_owned());
    // Without a thread the poster stays until History is cleared.
    let _ = thread::Builder::new()
        .name("okp-forget-poster".to_owned())
        .spawn(move || {
            if let Ok(metadata) = look(&media_path) {
                remove_posters_named(&cache_dir, &poster_keys_of(&media_path, &metadata));
                let fingerprint = fingerprint_of(&media_path, Some(&metadata));
                forget_media_pictures(&cache_dir, &fingerprint);
            }
        });
}

/// What the posters of a local file are named by: its size and time, so a file on its way to
/// the Trash is asked before it goes. Its volume may not answer: never on the window's thread.
pub(crate) fn local_poster_keys(media_path: &Path) -> Vec<String> {
    fs::metadata(media_path)
        .map(|metadata| poster_keys_of(media_path, &metadata))
        .unwrap_or_default()
}

/// Delete the posters [`local_poster_keys`] named.
pub(crate) fn forget_posters(cache_dir: &Path, keys: &[String]) {
    suspend_poster_generation(); // as above
    remove_posters_named(cache_dir, keys);
}

fn remove_posters_named(cache_dir: &Path, keys: &[String]) {
    remove_local_posters(cache_dir, |key| keys.iter().any(|gone| gone == key));
}

fn poster_keys_of(media_path: &Path, metadata: &fs::Metadata) -> Vec<String> {
    let (seconds, nanos) = modified_parts(metadata);
    let history_path = PlaylistItem::Local(media_path.to_owned()).history_key();
    let video = poster_cache_key(&history_path, metadata.len(), seconds, nanos);
    let audio = media_path
        .to_str()
        .and_then(okp_core::local_artwork::LocalPoster::discover)
        .map(|poster| poster.key());
    std::iter::once(video).chain(audio).collect()
}

/// Delete the posters of all local files: History was cleared.
pub(crate) fn clear_local_posters(cache_dir: &Path) {
    suspend_poster_generation(); // as above
    remove_local_posters(cache_dir, |_| true);
}

fn remove_local_posters(cache_dir: &Path, gone: impl Fn(&str) -> bool) {
    let directory = cache_dir.join(okp_core::url_poster::URL_POSTER_DIR);
    if !fs::symlink_metadata(&directory).is_ok_and(|metadata| metadata.is_dir()) {
        return;
    }
    if let Some(shelf) = POSTER_SHELF.get() {
        shelf.forget(&gone);
    }
    for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
        if entry
            .file_name()
            .to_str()
            .and_then(local_poster_key)
            .is_some_and(&gone)
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// The file key a local poster is named by: 16 hex digits before the first dot.
fn local_poster_key(name: &str) -> Option<&str> {
    let (key, _) = name.split_once('.')?;
    (key.len() == 16 && key.bytes().all(|c| c.is_ascii_hexdigit())).then_some(key)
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

/// Which version of the poster at `path` is there: a URL poster is replaced under its name.
pub(crate) fn poster_modified(path: &Path) -> Option<std::time::SystemTime> {
    fs::metadata(path).and_then(|meta| meta.modified()).ok()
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
        // Of a run that was ended the brightest frame may be the one it did not come to.
        PosterVerdict::Unusable if cancel.is_cancelled() => {}
        PosterVerdict::Unusable => write_poster_sentinel(&job.sentinel),
        PosterVerdict::NoFrame => { /* transient — leave the cache clean and retry next launch */
        }
    }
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

/// The ffmpeg filter that fits a frame to the poster's 16:9, cropping what overflows.
/// A frame smaller than the poster is not blown up beyond its own pixels by more than the
/// crop needs: the scale is by aspect, to the poster's size.
fn poster_scale_filter() -> String {
    format!(
        "scale={POSTER_WIDTH}:{POSTER_HEIGHT}:force_original_aspect_ratio=increase,crop={POSTER_WIDTH}:{POSTER_HEIGHT}"
    )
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
    let filter = poster_scale_filter();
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
    // Without a status nobody waits for the reader either: the decoder may still hold the pipe.
    wait_for_poster_command(child, cancel).filter(ExitStatus::success)?;
    reader.join().ok()?.ok()
}

fn run_poster_command(command: &mut Command, cancel: &PosterCancel) -> Option<ExitStatus> {
    let child = spawn_poster_command(command, Stdio::null(), cancel).ok()?;
    wait_for_poster_command(child, cancel)
}

fn spawn_poster_command(
    command: &mut Command,
    stdout: Stdio,
    cancel: &PosterCancel,
) -> io::Result<Child> {
    command
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(Stdio::null())
        .process_group(0);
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
    let child = command.spawn()?;
    let pid = child.id();
    cancel.register_child(pid);
    if cancel.is_cancelled() {
        kill_group(pid);
    }
    Ok(child)
}

fn wait_for_poster_command(mut child: Child, cancel: &PosterCancel) -> Option<ExitStatus> {
    let begun = Instant::now();
    let mut killed: Option<Instant> = None;
    loop {
        if begun.elapsed() >= cancel.limit {
            cancel.late.store(true, Ordering::Release);
        }
        if cancel.is_cancelled() {
            kill_group(child.id());
            if killed.get_or_insert_with(Instant::now).elapsed() >= KILL_LIMIT {
                cancel.leave_hanging(child);
                return None;
            }
        }
        match cancel.try_wait_child(&mut child) {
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
#[allow(clippy::items_after_test_module)]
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
            poster_modified: None,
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
    fn a_volume_that_does_not_answer_does_not_hold_up_a_removal() {
        let cache = unique_dir("forget");
        let film = cache.join("film.mkv");
        fs::write(&film, b"fixture").unwrap();
        let metadata = fs::metadata(&film).unwrap();
        let (seconds, nanos) = modified_parts(&metadata);
        let history_path = PlaylistItem::Local(film.clone()).history_key();
        let key = poster_cache_key(&history_path, metadata.len(), seconds, nanos);
        let posters = cache.join(okp_core::url_poster::URL_POSTER_DIR);
        fs::create_dir(&posters).unwrap();
        let poster = posters.join(format!("{key}{POSTER_SUFFIX}.jpg"));
        fs::write(&poster, b"fixture").unwrap();

        let (answer, answered) = mpsc::channel::<()>();
        forget_local_poster_with(&cache, &film, move |path| {
            let _ = answered.recv_timeout(Duration::from_secs(5));
            fs::metadata(path)
        });
        assert!(poster.is_file(), "the volume has not answered yet");

        answer.send(()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while poster.exists() {
            assert!(std::time::Instant::now() < deadline, "the poster stayed");
            thread::sleep(Duration::from_millis(5));
        }
        fs::remove_dir_all(cache).unwrap();
    }

    #[test]
    fn a_picture_that_is_ready_late_is_kept_only_while_history_may_name_the_file() {
        let root = tempfile::tempdir().unwrap();
        let film = root.path().join("film.mkv");
        let output = root.path().join("chapter-0000-0.jpg");
        assert!(!keep_picture(&film, &output, b"picture"));
        keep_pictures_of(None, Some(&film));
        assert!(keep_picture(&film, &output, b"picture"));
        assert_eq!(fs::read(&output).unwrap(), b"picture");
        fs::remove_file(&output).unwrap();
        keep_pictures_of(Some(&film), None);
        assert!(!keep_picture(&film, &output, b"picture"));
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[test]
    fn changing_film_revokes_a_chapter_write_while_the_cache_is_silent() {
        let root = tempfile::tempdir().unwrap();
        let film = root.path().join("film.mkv");
        let other = root.path().join("other.mkv");
        let output = root.path().join("chapter.jpg");
        keep_pictures_of(None, Some(&film));
        let (started, writing) = std::sync::mpsc::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        let patience = Duration::from_secs(5);
        thread::scope(|scope| {
            let worker = scope.spawn(|| {
                keep_picture_with(&film, &output, move |tmp| {
                    started.send(()).unwrap();
                    blocked
                        .recv_timeout(patience)
                        .expect("film change waited for the cache");
                    fs::write(tmp, b"late picture")
                })
            });
            writing.recv_timeout(patience).unwrap();
            keep_pictures_of(Some(&film), Some(&other));
            release.send(()).unwrap();
            assert!(!worker.join().unwrap());
        });
        keep_pictures_of(Some(&other), None);
        assert!(!output.exists());
    }

    #[test]
    fn cached_chapter_is_delivered_to_the_panel_without_decoding_again() {
        let root = tempfile::tempdir().unwrap();
        let film = root.path().join("film.mkv");
        let chapter = Chapter {
            index: 0,
            time: 0.0,
            title: None,
        };
        let folder = root.path().join("cache");
        let output = thumbnail_path(&folder, &chapter);
        fs::create_dir_all(&folder).unwrap();
        fs::write(&output, b"cached frame").unwrap();
        keep_pictures_of(None, Some(&film));
        let mut frames = Vec::new();
        make_chapter_pictures(
            &film,
            &folder,
            &[chapter],
            &ChapterThumbnailJob {
                generation: 7,
                request: 2,
                cancel: Arc::new(AtomicBool::new(false)),
            },
            |_, _| panic!("the cached frame needs no decoder"),
            |event| frames.push(event),
        );
        keep_pictures_of(Some(&film), None);
        assert_eq!(
            frames,
            [ThumbnailEvent::ChapterReady {
                generation: 7,
                request: 2,
                index: 0,
                cached: Some(output),
                jpeg: b"cached frame".to_vec(),
            }]
        );
    }

    #[test]
    fn the_chapters_of_a_file_that_history_must_not_know_have_pictures_in_memory_only() {
        let root = tempfile::tempdir().unwrap();
        let film = root.path().join("film.mkv");
        let chapters = [0.0, 60.0].map(|time| Chapter {
            index: 0,
            time,
            title: None,
        });
        let cache = root.path().join("cache");
        let made = |cancel: bool| {
            let events = std::cell::RefCell::new(Vec::new());
            let job = ChapterThumbnailJob {
                generation: 7,
                request: 2,
                cancel: Arc::new(AtomicBool::new(cancel)),
            };
            let decode = |_: &Path, time: f64| Some(vec![time as u8]);
            make_chapter_pictures(&film, &cache, &chapters, &job, decode, |event| {
                events.borrow_mut().push(event);
            });
            events.into_inner()
        };
        let alone = |index, time| ThumbnailEvent::ChapterReady {
            generation: 7,
            request: 2,
            index,
            cached: None,
            jpeg: vec![time],
        };
        assert_eq!(made(false), [alone(0, 0), alone(1, 60)]);
        assert!(!thumbnail_path(&cache, &chapters[0]).exists());
        assert_eq!(made(true), [], "it has closed");
    }

    #[test]
    fn a_film_removed_from_history_takes_the_pictures_of_its_timeline_along() {
        let cache = tempfile::tempdir().unwrap();
        let [film, other] = ["film.mkv", "other.mkv"].map(|name| {
            let path = cache.path().join(name);
            fs::write(&path, b"fixture").unwrap();
            path
        });
        let folder = |film: &Path| {
            cache
                .path()
                .join(PICTURES_DIR)
                .join(media_fingerprint(film))
        };
        for film in [&film, &other] {
            fs::create_dir_all(folder(film).join("hover")).unwrap();
            fs::write(folder(film).join("hover/hover-5000.jpg"), b"picture").unwrap();
        }
        forget_local_poster(cache.path(), &film);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while folder(&film).exists() {
            assert!(std::time::Instant::now() < deadline, "its pictures stayed");
            thread::sleep(Duration::from_millis(5));
        }
        assert!(folder(&other).join("hover/hover-5000.jpg").is_file());
    }
    #[test]
    fn resolve_serves_a_cached_poster_without_enqueuing() {
        let dir = unique_dir("cached");
        let media = dir.join("movie.mkv");
        touch(&media, b"fake video bytes");
        let poster = dir.join(format!("{}{POSTER_SUFFIX}.jpg", key_for(&media)));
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
    fn a_small_poster_from_before_is_shown_while_its_sharp_replacement_is_made() {
        let dir = unique_dir("upgrade");
        let media = dir.join("movie.mkv");
        touch(&media, b"fake video bytes");
        // What earlier builds wrote: a 144 pixel frame under the bare key.
        let small = dir.join(format!("{}.jpg", key_for(&media)));
        touch(&small, b"small jpeg");

        let (shelf, processed) = recording_shelf(dir.clone());
        let mut items = vec![video_item(&media.to_string_lossy(), 600.0)];
        shelf.project(&mut items, false);
        // The row is never blank while the replacement is generated...
        assert_eq!(items[0].poster_path.as_deref(), small.to_str());
        // ...and the replacement is asked for, under the sharp name.
        assert_eq!(
            processed.recv_timeout(Duration::from_secs(1)),
            Ok(media.clone())
        );

        // Once the sharp poster exists it is the one served, and nothing more is generated.
        let sharp = dir.join(format!("{}{POSTER_SUFFIX}.jpg", key_for(&media)));
        touch(&sharp, b"sharp jpeg");
        let (shelf, processed) = recording_shelf(dir);
        let mut items = vec![video_item(&media.to_string_lossy(), 600.0)];
        shelf.project(&mut items, false);
        assert_eq!(items[0].poster_path.as_deref(), sharp.to_str());
        assert!(processed.recv_timeout(Duration::from_millis(100)).is_err());
        assert!(poster_scale_filter().starts_with("scale=1600:900:"));
    }

    #[test]
    fn the_960_poster_of_the_last_build_stands_in_for_the_sharper_one() {
        let dir = unique_dir("upgrade-960");
        let media = dir.join("movie.mkv");
        touch(&media, b"fake video bytes");
        let small = dir.join(format!("{}.jpg", key_for(&media)));
        touch(&small, b"small jpeg");
        let previous = dir.join(format!("{}.p960.jpg", key_for(&media)));
        touch(&previous, b"960 jpeg");

        let (shelf, processed) = recording_shelf(dir.clone());
        let mut items = vec![video_item(&media.to_string_lossy(), 600.0)];
        shelf.project(&mut items, false);
        // The sharper of the two earlier posters is shown, and the 1600 one is asked for.
        assert_eq!(items[0].poster_path.as_deref(), previous.to_str());
        assert_eq!(
            processed.recv_timeout(Duration::from_secs(1)),
            Ok(media.clone())
        );
        assert_eq!(POSTER_SUFFIX, ".p1600");
    }

    #[test]
    fn a_poster_replaced_under_its_name_is_another_item() {
        let dir = unique_dir("replaced");
        let url = "https://example.com/watch?id=802";
        let poster = url_poster_path(&dir, url);
        touch(&poster, b"dim frame");
        let shelf = PosterShelf::with_processor(dir.clone(), |_, _| {});
        let project = || {
            let mut items = [video_item(url, 100.0)];
            shelf.project(&mut items, false);
            items
        };
        let dim = project();
        assert_eq!(dim, project(), "an unchanged file changes nothing");
        touch(&poster, b"lit frame");
        let later = std::time::SystemTime::now() + Duration::from_secs(60);
        let file = fs::File::options().write(true).open(&poster).unwrap();
        file.set_modified(later).unwrap();
        let lit = project();
        assert_eq!(lit[0].poster_path, dim[0].poster_path);
        assert_ne!(lit, dim);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_reuses_a_persisted_url_poster_after_restart_without_network_work() {
        let dir = unique_dir("cached-url");
        let url = "http://127.0.0.1:9/watch?id=original#frame";
        let poster = url_poster_path(&dir, url);
        touch(&poster, b"captured jpeg");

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
        touch(&first_poster, b"first captured jpeg");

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

    fn volume_by_folder(path: &Path) -> Volume {
        (path.parent().unwrap().to_owned(), 0)
    }

    /// A film in the folder of a volume.
    fn film_on(dir: &Path, volume: &str, name: &str) -> PathBuf {
        let path = dir.canonicalize().unwrap().join(volume).join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        touch(&path, name.as_bytes());
        path
    }

    fn list(shelf: &PosterShelf, films: &[&PathBuf]) {
        let item = |film: &&PathBuf| video_item(&film.to_string_lossy(), 600.0);
        let mut items: Vec<_> = films.iter().map(item).collect();
        shelf.project(&mut items, false);
    }

    const PATIENCE: Duration = Duration::from_secs(20);

    #[test]
    fn a_thumbnail_decoder_has_a_deadline_and_the_next_frame_can_decode() {
        let root = tempfile::tempdir().unwrap();
        let film = root.path().join("film.mkv");
        let mut stalled = Command::new("sh");
        stalled.args(["-c", "sleep 2; printf late"]);
        assert_eq!(
            run_thumbnail_command(&mut stalled, &film, Duration::from_millis(100)),
            None
        );
        let mut ready = Command::new("printf");
        ready.arg("frame");
        assert_eq!(
            run_thumbnail_command(&mut ready, &film, PATIENCE).as_deref(),
            Some(b"frame".as_slice())
        );
    }

    #[test]
    fn a_volume_that_hangs_does_not_stop_the_posters_of_the_others() {
        let dir = unique_dir("hangs");
        let [silent, behind] = ["1.mkv", "2.mkv"].map(|name| film_on(&dir, "nas", name));
        let [first, second] = ["3.mkv", "4.mkv"].map(|name| film_on(&dir, "disk", name));
        let (made, posters) = mpsc::channel();
        let (release, held) = mpsc::channel::<()>();
        let held = Mutex::new(held);
        let shelf = PosterShelf::on_volumes(dir.clone(), volume_by_folder, move |job, _| {
            let _ = made.send(job.media_path.clone());
            if job.volume.0.ends_with("nas") {
                let _ = held.lock().unwrap().recv_timeout(PATIENCE);
            }
        });
        list(&shelf, &[&silent, &behind, &first, &second]);
        let mut begun: Vec<_> = (0..3)
            .map(|_| posters.recv_timeout(PATIENCE).unwrap())
            .collect();
        begun.sort();
        assert_eq!(begun, [first, second, silent]);
        assert!(posters.recv_timeout(Duration::from_millis(50)).is_err());
        release.send(()).unwrap();
        assert_eq!(posters.recv_timeout(PATIENCE), Ok(behind));
    }

    #[test]
    fn a_decoder_that_cannot_be_killed_holds_its_volume_and_no_place() {
        let dir = unique_dir("unkillable");
        let [silent, behind] = ["1.mkv", "2.mkv"].map(|name| film_on(&dir, "nas", name));
        let [disk, other] = ["disk", "other"].map(|volume| film_on(&dir, volume, "3.mkv"));
        let (made, posters) = mpsc::channel();
        let decoder = || Command::new("sleep").arg("60").spawn().unwrap();
        let hung = Mutex::new(Some(decoder()));
        let pid = hung.lock().unwrap().as_ref().unwrap().id();
        // Two posters at a time are only possible when the one that hangs has given up its place.
        let both = Arc::new(std::sync::Barrier::new(2));
        let shelf = PosterShelf::on_volumes(dir.clone(), volume_by_folder, move |job, cancel| {
            if !job.volume.0.ends_with("nas") {
                both.wait();
            } else if let Some(child) = hung.lock().unwrap().take() {
                cancel.leave_hanging(child);
            }
            let _ = made.send(job.media_path.clone());
        });
        list(&shelf, &[&silent]);
        assert_eq!(posters.recv_timeout(PATIENCE), Ok(silent.clone()));
        list(&shelf, &[&behind, &disk, &other]);
        for _ in 0..2 {
            assert_ne!(posters.recv_timeout(PATIENCE), Ok(behind.clone()));
        }
        assert!(posters.recv_timeout(Duration::from_millis(50)).is_err());
        // The disk is back, and the decoder ends.
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
        assert_eq!(posters.recv_timeout(PATIENCE), Ok(behind));
        list(&shelf, &[&silent]);
        assert_eq!(posters.recv_timeout(PATIENCE), Ok(silent), "tried again");
    }

    #[test]
    fn a_poster_that_waits_for_an_old_mount_is_made_from_the_new_one() {
        let dir = unique_dir("remount");
        let [hangs, behind] = ["1.mkv", "2.mkv"].map(|name| film_on(&dir, "nas", name));
        let mount = Arc::new(AtomicU64::new(1));
        let now = Arc::clone(&mount);
        let (made, posters) = mpsc::channel();
        let (release, held) = mpsc::channel::<()>();
        let held = Mutex::new(held);
        let first = hangs.clone();
        let volume = move |path: &Path| {
            let folder = path.parent().unwrap().to_owned();
            (folder, now.load(Ordering::SeqCst))
        };
        let shelf = PosterShelf::on_volumes(dir.clone(), volume, move |job, _| {
            let _ = made.send(job.media_path.clone());
            if job.media_path == first {
                let _ = held.lock().unwrap().recv(); // until the end of the test, whatever that is
            }
        });
        list(&shelf, &[&hangs, &behind]);
        assert_eq!(posters.recv_timeout(PATIENCE), Ok(hangs));
        assert!(posters.recv_timeout(Duration::from_millis(50)).is_err());
        mount.store(2, Ordering::SeqCst);
        list(&shelf, &[&behind]);
        let answer = posters.recv_timeout(Duration::from_secs(60));
        let _ = release.send(());
        assert_eq!(answer, Ok(behind));
    }

    #[test]
    fn a_film_whose_disk_was_too_slow_gets_its_poster_later() {
        let dir = unique_dir("late");
        let film = film_on(&dir, "nas", "1.mkv");
        let (made, posters) = mpsc::channel();
        let shelf = PosterShelf::on_volumes(dir.clone(), volume_by_folder, move |job, cancel| {
            cancel.late.store(true, Ordering::Release);
            let _ = made.send(job.media_path.clone());
        });
        list(&shelf, &[&film]);
        assert_eq!(posters.recv_timeout(PATIENCE), Ok(film.clone()));
        let deadline = Instant::now() + PATIENCE;
        while shelf.shared.state().late.is_empty() {
            assert!(Instant::now() < deadline, "it is taken for done");
            thread::sleep(Duration::from_millis(2));
        }
        list(&shelf, &[&film]);
        assert!(posters.recv_timeout(Duration::from_millis(50)).is_err());
        for late in shelf.shared.state().late.values_mut() {
            *late = late.checked_sub(LATE_AGAIN).unwrap();
        }
        list(&shelf, &[&film]);
        assert_eq!(posters.recv_timeout(PATIENCE), Ok(film));
    }

    #[test]
    fn a_decoder_that_takes_too_long_is_ended_with_what_it_has_started() {
        let dir = unique_dir("too-long");
        let note = dir.join("pid");
        let controller = Arc::new(PosterController::default());
        // On a busy machine the shell may not come to its note within the limit, or not go within
        // the time it is given for that. Then it has more time in the next round.
        let mut child = String::new();
        for seconds in [1, 4, 16, 64] {
            let mut cancel = controller.token();
            cancel.limit = Duration::from_secs(seconds);
            let _ = fs::remove_file(&note);
            let mut command = Command::new("sh");
            command
                .args(["-c", "sleep 600 & echo $! > \"$0\"; wait"])
                .arg(&note);
            let begun = Instant::now();
            assert_eq!(run_poster_command_with_output(&mut command, &cancel), None);
            assert!(begun.elapsed() < cancel.limit + PATIENCE, "it has no limit");
            assert!(cancel.is_cancelled() && !cancel.is_superseded());
            assert!(cancel.children().is_empty());
            let hung = cancel.take_hung();
            child = fs::read_to_string(&note).unwrap_or_default();
            if let Some(mut hung) = hung {
                kill_group(hung.id());
                let _ = hung.wait();
                child.clear();
            } else if !child.trim().is_empty() {
                break;
            }
        }
        assert!(!child.trim().is_empty(), "it never went by itself");
        let state = PathBuf::from(format!("/proc/{}/stat", child.trim()));
        let runs = || {
            // Ended, but nobody has asked for its status: that is up to the system.
            fs::read_to_string(&state).is_ok_and(|text| !text.contains(") Z "))
        };
        let deadline = Instant::now() + PATIENCE;
        while runs() {
            assert!(Instant::now() < deadline, "its child runs on");
            thread::sleep(Duration::from_millis(5));
        }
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
    fn an_answer_that_comes_after_the_permission_ended_makes_no_poster() {
        let dir = unique_dir("late");
        let media = dir.join("movie.mkv");
        touch(&media, b"fake video bytes");
        let (shelf, processed) = recording_shelf(dir);
        let permit = PosterPermit::now(false);
        // A private session began, or the entry left History, while the disk was silent.
        end_poster_permits();
        let item = video_item(&media.to_string_lossy(), 600.0);
        assert_eq!(shelf.resolve(&item, permit), None);
        assert!(processed.recv_timeout(Duration::from_millis(100)).is_err());
        shelf.resolve(&item, PosterPermit::Always);
        assert_eq!(processed.recv_timeout(Duration::from_secs(5)), Ok(media));
    }

    #[test]
    fn missing_url_network_and_audio_rows_keep_an_honest_fallback_without_enqueuing() {
        let dir = unique_dir("fallbacks");
        let audio = dir.join("song.flac");
        touch(&audio, b"fake audio bytes");

        let (shelf, processed) = recording_shelf(dir.clone());
        let mut items = vec![
            video_item(&dir.join("gone.mkv").to_string_lossy(), 600.0), // never existed
            video_item("https://example.com/live.mkv", 600.0),          // URL
            video_item(&audio.to_string_lossy(), 300.0),                // audio-only
        ];
        shelf.project(&mut items, false);

        assert!(items.iter().all(|item| item.poster_path.is_none()));
        assert!(
            processed.recv_timeout(Duration::from_millis(100)).is_err(),
            "no decode should be attempted for missing/url/audio rows"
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
        let poster = dir.join(format!("{}{POSTER_SUFFIX}.jpg", key_for(&media)));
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
        let old_poster = dir.join(format!("{}{POSTER_SUFFIX}.jpg", key_for(&media)));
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

    #[test]
    fn playback_poster_lookup_does_not_resume_suspended_shelf_or_enqueue_generation() {
        let dir = unique_dir("playback-suspended");
        let active = dir.join("active.mkv");
        let other = dir.join("other.mkv");
        touch(&active, b"fake video bytes");
        touch(&other, b"other video bytes");

        let (shelf, processed) = recording_shelf(dir.clone());
        shelf.suspend();
        assert!(shelf.is_suspended());

        let mut items = vec![
            video_item(&active.to_string_lossy(), 600.0),
            video_item(&other.to_string_lossy(), 600.0),
        ];
        let poster =
            shelf.resolve_active_media_poster_for_playback(&items, Some(&active), None, false);
        assert_eq!(poster, None);
        assert!(
            shelf.is_suspended(),
            "playback poll must keep the idle poster shelf suspended"
        );
        assert!(
            processed.recv_timeout(Duration::from_millis(100)).is_err(),
            "playback poll must not enqueue background poster generation"
        );

        // Cache hit is still returned while suspended, without resuming generation.
        let cached = dir.join(format!("{}{POSTER_SUFFIX}.jpg", key_for(&active)));
        touch(&cached, b"sharp jpeg");
        let poster =
            shelf.resolve_active_media_poster_for_playback(&items, Some(&active), None, false);
        assert_eq!(poster.as_deref(), cached.to_str());
        assert!(shelf.is_suspended());
        assert!(processed.recv_timeout(Duration::from_millis(100)).is_err());

        // Negative control: resuming and projecting on idle DOES enqueue missing posters.
        shelf.resume();
        shelf.project(&mut items, false);
        assert_eq!(
            processed.recv_timeout(Duration::from_secs(1)),
            Ok(other),
            "idle projection must still enqueue missing posters once resumed"
        );
    }
}

fn resolve_audio_poster(dir: &Path, media_path: &Path, permit: PosterPermit) -> Option<String> {
    use okp_core::local_artwork::{LocalPoster, POSTER_HEIGHT, POSTER_WIDTH};
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};

    static AUDIO_IN_FLIGHT: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

    let path_str = media_path.to_str()?;
    let local = LocalPoster::discover(path_str)?;
    let key = local.key();
    let output = dir.join(format!("{key}.png"));
    if is_nonempty_file(&output) {
        return Some(output.to_string_lossy().into_owned());
    }
    let sentinel = dir.join(format!("{key}.png.none"));
    if sentinel.is_file() || !permit.holds() {
        return None;
    }

    let in_flight = AUDIO_IN_FLIGHT.get_or_init(|| Mutex::new(HashSet::new()));
    {
        let mut guard = in_flight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !guard.insert(key.clone()) {
            return None;
        }
    }

    let media_string = path_str.to_owned();
    let dir = dir.to_path_buf();
    let _ = std::thread::Builder::new()
        .name("okp-audio-poster".to_owned())
        .spawn(move || {
            let outcome = LocalPoster::discover(&media_string).and_then(|discovered| {
                use super::gdk::prelude::TextureExt;
                let mut pixels = discovered.artwork()?;
                let stride = POSTER_WIDTH * 4;
                if pixels.len() < POSTER_HEIGHT * stride {
                    return None;
                }
                for px in pixels[..POSTER_HEIGHT * stride].as_chunks_mut::<4>().0 {
                    px[3] = 255;
                }
                let bytes =
                    super::glib::Bytes::from_owned(pixels[..POSTER_HEIGHT * stride].to_vec());
                let texture = super::gdk::MemoryTexture::new(
                    POSTER_WIDTH as i32,
                    POSTER_HEIGHT as i32,
                    super::gdk::MemoryFormat::B8g8r8a8,
                    &bytes,
                    stride,
                );
                // The song may be on a drive that answered only now.
                if !permit.holds() {
                    return None;
                }
                let _ = fs::create_dir_all(&dir);
                let staging = dir.join(format!("{key}.png.tmp"));
                texture.save_to_png(&staging).ok()?;
                let placed = permit.publish(&output, || fs::rename(&staging, &output).is_ok());
                if !placed {
                    let _ = fs::remove_file(&staging);
                }
                placed.then_some(())
            });
            if outcome.is_none() {
                permit.publish(&sentinel, || {
                    fs::create_dir_all(&dir).is_ok() && fs::write(&sentinel, b"").is_ok()
                });
            }
            if let Some(in_flight) = AUDIO_IN_FLIGHT.get()
                && let Ok(mut guard) = in_flight.lock()
            {
                guard.remove(&key);
            }
            POSTERS_FINISHED.fetch_add(1, Ordering::Release);
        });
    None
}
