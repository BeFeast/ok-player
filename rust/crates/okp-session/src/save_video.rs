//! Portable Save Video lifecycle, download/copy coordination, staging cleanup,
//! and privacy-aware URL-to-file index management for [`crate::Session`].
//!
//! All eligibility, destination validation, download/copy workers, atomic
//! no-clobber publication, original URL identity, and Private Session
//! suppression live here and in [`okp_core::save_export`]. Native shells only
//! present the destination chooser (`NSSavePanel`), live progress/cancel UI,
//! and interactive saved toast / Finder reveal.
//!
//! A shell that drives its own engine (the Linux GTK shell) holds a
//! [`SessionSaveVideo`] of its own, fills [`PrepareInput`] from its player and
//! polls the coordinator; the session does the same from its snapshot.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use okp_core::media_download::{
    DownloadContainer, DownloadJobId, DownloadPurpose, DownloadTarget, MediaDownloadEvent,
    MediaDownloadOutcome, MediaDownloadProgress, MediaDownloadRequest,
};
use okp_core::replay_cache::{
    AcquiredReplay, PinnedReplayCandidate, ReplayCache, ReplayCachePin, ReplayIntegrityVerdict,
    verify_pinned_candidate,
};
use okp_core::replay_handoff::is_transient_verify_io_error;
use okp_core::save_export::{
    SAVE_DOWNLOAD_STAGING_PREFIX, SAVE_STAGING_MANIFEST_FILENAME, SaveExportCancellation,
    SaveExportError, SaveExportProgress, SaveExportRequest, SaveMediaPlan, SavePickerDecision,
    SavePickerOutcome, SaveProgressStage, SaveStagingJournal, SaveVideoSnapshot, SavedVideo,
    SavedVideoStore, decide_after_picker, export_saved_video_with_journal, save_video_title,
};
use okp_core::screenshot::toast_display_path;
use serde::{Deserialize, Serialize};

use crate::media_download::{MediaDownloadJob, Notify};
use crate::replay_share::{SharedOutcome, SharedReplayDownload, SharedSource};

mod chapters;

use chapters::{ChapterSave, PageSource, SILENCE_LIMIT, Unmade, Unsaved};

const EXPLICIT_SAVE_MAX_BYTES: u64 = u64::MAX;
const COPY_SHUTDOWN_GRACE: Duration = Duration::from_secs(1);

/// Commands a shell sends to control explicit Save Video operations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum SaveVideoAction {
    /// Prepare a Save Video snapshot for the current online video (when
    /// `source_url` is `None`) or for an explicit online URL (such as a History
    /// row). Does not start downloading or expose a completed file.
    Prepare {
        #[serde(default)]
        source_url: Option<String>,
        #[serde(default)]
        title: Option<String>,
    },
    /// Submit the local path chosen in the native destination chooser.
    ConfirmDestination { job_id: u64, path: String },
    /// Report that the user dismissed the destination chooser or it failed.
    DismissPicker {
        job_id: u64,
        #[serde(default)]
        error: Option<String>,
    },
    /// Cancel the active Save Video job (or awaiting picker).
    Cancel {
        #[serde(default)]
        job_id: Option<u64>,
    },
}

/// Synchronous reply to `Command::SaveVideo`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum SaveVideoActionResult {
    /// Snapshot prepared and pinned (if cached); shell should open `NSSavePanel`
    /// with `suggested_filename` and `required_extension`.
    Prepared {
        job_id: u64,
        original_url: String,
        title: String,
        suggested_filename: String,
        required_extension: String,
        from_cache: bool,
    },
    /// Download or copy worker started; progress and terminal outcomes arrive via
    /// `Event::SaveVideo`.
    Started { job_id: u64 },
    /// Chosen destination had a mismatched extension or already existed; the
    /// prepared snapshot remains pinned so the shell can re-open the chooser.
    ChooseAgain {
        job_id: u64,
        message: String,
        suggested_filename: String,
        required_extension: String,
    },
    /// Picker dismissal or cancel request was accepted.
    Done {},
    /// Refused synchronously (idle/local media, busy, live/playlist, missing
    /// `yt-dlp`, or unwritable destination folder).
    Unavailable { message: String },
}

/// High-level lifecycle phase of the active Save Video job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SaveVideoPhase {
    Idle,
    AwaitingDestination,
    Downloading,
    Finalizing,
    Copying,
    Canceling,
}

/// Portable snapshot of Save Video state returned by `Query::SaveVideo {}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveVideoView {
    pub phase: SaveVideoPhase,
    pub job_id: Option<u64>,
    pub original_url: Option<String>,
    pub title: Option<String>,
    pub suggested_filename: Option<String>,
    pub required_extension: Option<String>,
    pub target_path: Option<String>,
    pub stage_label: Option<String>,
    pub progress_fraction: Option<f64>,
    pub percent: Option<u8>,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub can_cancel: bool,
    pub from_cache: bool,
    pub current_saved_path: Option<String>,
}

/// Asynchronous Save Video lifecycle events inside `Event::SaveVideo`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum SaveVideoEvent {
    Progress {
        job_id: u64,
        phase: SaveVideoPhase,
        title: String,
        target_path: String,
        stage_label: String,
        progress_fraction: Option<f64>,
        percent: Option<u8>,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
        can_cancel: bool,
    },
    ChooseAgain {
        job_id: u64,
        message: String,
        suggested_filename: String,
        required_extension: String,
    },
    Saved {
        job_id: u64,
        original_url: String,
        path: String,
        display_path: String,
        extension: String,
        bytes: u64,
        recorded_mapping: bool,
        notice: String,
    },
    Canceled {
        job_id: u64,
        message: String,
    },
    Dismissed {
        job_id: u64,
    },
    Failed {
        job_id: u64,
        message: String,
    },
}

struct RegisteredDownloadStaging {
    directory: Option<tempfile::TempDir>,
    staging_path: PathBuf,
    journal: Option<Arc<SaveStagingJournal>>,
}

impl Drop for RegisteredDownloadStaging {
    fn drop(&mut self) {
        // Drop TempDir first so the directory is removed before clearing the record.
        let _ = self.directory.take();
        if let Some(journal) = self.journal.as_ref() {
            let _ = journal.unregister(&self.staging_path);
        }
    }
}

enum SaveSourceGuard {
    ReplayCache {
        _pin: ReplayCachePin,
    },
    PinnedReplay(Box<PinnedReplayCandidate>),
    DownloadStaging {
        _staging: RegisteredDownloadStaging,
    },
    /// The file of a download shared with the replay cache.
    Shared(SharedSource),
    /// The Matroska file made of it, in a folder beside the destination.
    Matroska {
        _folder: RegisteredDownloadStaging,
    },
}

impl SaveSourceGuard {
    /// The cache entry that is checked before it is exported.
    fn pinned(&self) -> Option<&PinnedReplayCandidate> {
        match self {
            Self::PinnedReplay(candidate) | Self::Shared(SharedSource::Pinned(candidate)) => {
                Some(candidate)
            }
            _ => None,
        }
    }
}

struct PreparedJob {
    job_id: u64,
    snapshot: Box<SaveVideoSnapshot>,
    source_guard: Option<Arc<SaveSourceGuard>>,
    from_cache: bool,
    /// The place in a running replay-cache download, held while the viewer chooses where
    /// to save.
    share: Option<SharedReplayDownload>,
}

/// Where the bytes of a save come from.
enum SaveDownload {
    Own(MediaDownloadJob),
    /// The replay cache was downloading the same video already.
    Shared(SharedReplayDownload),
}

impl SaveDownload {
    fn cancel(&self) -> bool {
        match self {
            Self::Own(job) => job.cancel(),
            Self::Shared(share) => {
                share.cancel();
                false
            }
        }
    }

    fn shutdown(&mut self) {
        match self {
            Self::Own(job) => job.shutdown(),
            // Dropping it leaves.
            Self::Shared(_) => {}
        }
    }
}

struct ActiveDownloadJob {
    job_id: u64,
    snapshot: Box<SaveVideoSnapshot>,
    source_guard: Option<Arc<SaveSourceGuard>>,
    target: PathBuf,
    download: SaveDownload,
    phase: SaveVideoPhase,
    stage_label: String,
    progress_fraction: Option<f64>,
    percent: Option<u8>,
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
    cancel_requested: bool,
}

enum CopyOutcome {
    Saved(SavedVideo),
    ExportError(SaveExportError),
    CorruptSource(String),
    TransientIo(String),
    /// The shared download could not be turned into the promised Matroska file.
    KeepsItsContainer,
}

enum CopyEvent {
    Progress(SaveExportProgress),
    /// Something else than the plain copy goes on, and so many bytes are written.
    Stage(SaveProgressStage, u64),
    /// The shared download is a Matroska file here now, kept by the guard.
    Matroska(PathBuf, Arc<SaveSourceGuard>),
    Terminal(CopyOutcome),
}

struct ActiveCopyJob {
    job_id: u64,
    snapshot: Box<SaveVideoSnapshot>,
    source_guard: Option<Arc<SaveSourceGuard>>,
    from_cache: bool,
    target: PathBuf,
    cancellation: SaveExportCancellation,
    verify_cancel: Arc<AtomicBool>,
    receiver: mpsc::Receiver<CopyEvent>,
    worker: Option<JoinHandle<()>>,
    phase: SaveVideoPhase,
    stage_label: String,
    progress_fraction: Option<f64>,
    percent: Option<u8>,
    copied_bytes: u64,
    total_bytes: Option<u64>,
    cancel_requested: bool,
}

enum SaveJobState {
    Idle,
    AwaitingDestination(PreparedJob),
    Downloading(ActiveDownloadJob),
    Copying(ActiveCopyJob),
}

/// What [`SessionSaveVideo::prepare`] needs to know about the video and the player.
pub struct PrepareInput {
    pub original_url: String,
    /// The title the user asked for (a History row), if any.
    pub requested_title: Option<String>,
    /// The title the player shows, when `original_url` is the playing video.
    pub current_title: Option<String>,
    /// The title History remembers for `original_url`.
    pub history_title: Option<String>,
    pub format_selector: Option<String>,
    pub private_at_start: bool,
    pub is_live: bool,
    pub yt_dlp_available: bool,
    /// A pinned replay cache copy to export instead of downloading again.
    pub acquired_replay: Option<AcquiredReplay>,
}

/// Save Video coordinator: one job at a time, from the destination chooser through
/// download or copy to the published file and the remembered URL-to-file mapping.
pub struct SessionSaveVideo {
    store: Option<SavedVideoStore>,
    staging_journal: Option<Arc<SaveStagingJournal>>,
    replay_cache: Option<ReplayCache>,
    notify: Notify,
    next_job_id: u64,
    state: SaveJobState,
    closing: bool,
    js_runtime: Vec<String>,
    ffmpeg: Option<PathBuf>,
    pages: PageSource,
    /// The `yt-dlp` of the last confirmed destination, for a download of its own when the
    /// shared one turns out not to serve the save.
    yt_dlp: Option<PathBuf>,
}

impl SessionSaveVideo {
    pub fn new(data_dir: Option<PathBuf>, notify: Notify) -> Self {
        Self::new_with_privacy(data_dir, false, notify)
    }

    /// Construct the coordinator and, for non-Private initialization, run
    /// bounded recovery of any orphaned Save-owned staging artifacts recorded
    /// by an interrupted previous process.
    pub fn new_with_privacy(
        data_dir: Option<PathBuf>,
        private_at_init: bool,
        notify: Notify,
    ) -> Self {
        let (store, staging_journal) = match data_dir {
            Some(dir) => {
                let store = SavedVideoStore::open_path(dir.join("saved-videos.json"));
                let journal = Arc::new(SaveStagingJournal::open_path(
                    dir.join(SAVE_STAGING_MANIFEST_FILENAME),
                ));
                if !private_at_init {
                    let _ = journal.recover_orphaned();
                }
                (Some(store), Some(journal))
            }
            None => (None, None),
        };
        Self {
            store,
            staging_journal,
            replay_cache: None,
            notify,
            next_job_id: 1,
            state: SaveJobState::Idle,
            closing: false,
            js_runtime: Vec::new(),
            ffmpeg: None,
            pages: PageSource::NETWORK,
            yt_dlp: None,
        }
    }

    /// The cache the next pinned copy comes from. A copy found damaged while it is saved is
    /// quarantined there; without it the next save would take the same copy and fail again.
    pub fn set_replay_cache(&mut self, cache: Option<ReplayCache>) {
        self.replay_cache = cache;
    }

    /// The player's own tools, which `yt-dlp` does not find by itself: the options that name
    /// its JavaScript runtime, and its ffmpeg. They apply to the next save. Without an ffmpeg
    /// named here the chapters are written by the one of the system.
    pub fn set_download_tools(&mut self, js_runtime: Vec<String>, ffmpeg: Option<PathBuf>) {
        self.js_runtime = js_runtime;
        self.ffmpeg = ffmpeg;
    }

    pub fn prepare(&mut self, input: PrepareInput) -> SaveVideoActionResult {
        self.prepare_with_pinned(input, None)
    }

    /// [`Self::prepare`] with a place in the download the replay cache is running for the
    /// same video, if it is
    /// ([`crate::replay_cache::SessionReplayCache::share_download`]). The save waits for
    /// that download instead of starting another. A save in a private session does not.
    pub fn prepare_sharing(
        &mut self,
        input: PrepareInput,
        share: Option<SharedReplayDownload>,
    ) -> SaveVideoActionResult {
        self.prepare_from(input, None, share)
    }

    pub fn prepare_with_pinned(
        &mut self,
        input: PrepareInput,
        pinned_replay: Option<PinnedReplayCandidate>,
    ) -> SaveVideoActionResult {
        self.prepare_from(input, pinned_replay, None)
    }

    pub(crate) fn prepare_from(
        &mut self,
        input: PrepareInput,
        pinned_replay: Option<PinnedReplayCandidate>,
        share: Option<SharedReplayDownload>,
    ) -> SaveVideoActionResult {
        if self.closing || !matches!(self.state, SaveJobState::Idle) {
            return SaveVideoActionResult::Unavailable {
                message: "A video save is already open".to_owned(),
            };
        }
        let dummy_target = DownloadTarget::new(".", "media").expect("static safe target");
        if let Err(rejection) = MediaDownloadRequest::public_vod(
            input.original_url.clone(),
            dummy_target,
            DownloadPurpose::UserSave,
            DownloadContainer::Matroska,
            1,
        ) {
            return SaveVideoActionResult::Unavailable {
                message: format!("This video cannot be saved: {rejection}"),
            };
        }
        if input.is_live {
            return SaveVideoActionResult::Unavailable {
                message: "This video cannot be saved: live streams are not downloaded".to_owned(),
            };
        }

        let title = save_video_title(
            input.requested_title,
            input.current_title,
            input.history_title,
        );

        let (media, source_guard, from_cache) = if !input.private_at_start {
            if let Some(pinned) = pinned_replay {
                (
                    SaveMediaPlan::ReadyCache {
                        source: pinned.path.clone(),
                        extension: pinned.extension.clone(),
                    },
                    Some(Arc::new(SaveSourceGuard::PinnedReplay(Box::new(pinned)))),
                    true,
                )
            } else if let Some(acquired) = input.acquired_replay {
                (
                    SaveMediaPlan::ReadyCache {
                        source: acquired.path,
                        extension: acquired.extension,
                    },
                    Some(Arc::new(SaveSourceGuard::ReplayCache {
                        _pin: acquired.pin,
                    })),
                    true,
                )
            } else if !input.yt_dlp_available {
                return SaveVideoActionResult::Unavailable {
                    message: "yt-dlp is required to save this video. Install yt-dlp and try again."
                        .to_owned(),
                };
            } else {
                (SaveMediaPlan::DownloadMatroska, None, false)
            }
        } else if !input.yt_dlp_available {
            return SaveVideoActionResult::Unavailable {
                message: "yt-dlp is required to save this video. Install yt-dlp and try again."
                    .to_owned(),
            };
        } else {
            (SaveMediaPlan::DownloadMatroska, None, false)
        };

        let snapshot = Box::new(SaveVideoSnapshot {
            original_url: input.original_url.clone(),
            title: title.clone(),
            format_selector: input.format_selector,
            private_at_start: input.private_at_start,
            media,
        });
        let suggested_filename = snapshot.suggested_filename();
        let required_extension = snapshot.media.required_extension().to_ascii_lowercase();
        let job_id = self.allocate_job_id();
        let share = share.filter(|_| !from_cache && !input.private_at_start);

        self.state = SaveJobState::AwaitingDestination(PreparedJob {
            job_id,
            snapshot,
            source_guard,
            from_cache,
            share,
        });

        SaveVideoActionResult::Prepared {
            job_id,
            original_url: input.original_url,
            title,
            suggested_filename,
            required_extension,
            from_cache,
        }
    }

    pub fn confirm_destination(
        &mut self,
        job_id: u64,
        path: String,
        yt_dlp_executable: Option<PathBuf>,
    ) -> (SaveVideoActionResult, Vec<SaveVideoEvent>) {
        if self.closing {
            return (
                SaveVideoActionResult::Unavailable {
                    message: "The session is closing".to_owned(),
                },
                Vec::new(),
            );
        }
        let prepared = match std::mem::replace(&mut self.state, SaveJobState::Idle) {
            SaveJobState::AwaitingDestination(prepared) if prepared.job_id == job_id => prepared,
            other => {
                self.state = other;
                return (
                    SaveVideoActionResult::Unavailable {
                        message: "No video save is waiting for a destination".to_owned(),
                    },
                    Vec::new(),
                );
            }
        };

        let target_path = PathBuf::from(path.trim());
        let suggested_filename = prepared.snapshot.suggested_filename();
        let required_extension = prepared
            .snapshot
            .media
            .required_extension()
            .to_ascii_lowercase();

        if target_path.as_os_str().is_empty() || !target_path.is_absolute() {
            self.state = SaveJobState::AwaitingDestination(prepared);
            return (
                SaveVideoActionResult::ChooseAgain {
                    job_id,
                    message: "Choose a valid local destination".to_owned(),
                    suggested_filename,
                    required_extension,
                },
                Vec::new(),
            );
        }

        match decide_after_picker(
            (*prepared.snapshot).clone(),
            SavePickerOutcome::Selected(target_path),
        ) {
            SavePickerDecision::NoWork => (SaveVideoActionResult::Done {}, Vec::new()),
            SavePickerDecision::PickerFailed(message) => {
                (SaveVideoActionResult::Unavailable { message }, Vec::new())
            }
            SavePickerDecision::ExtensionMismatch {
                required_extension, ..
            } => {
                let message = format!("Choose a .{required_extension} name for this video");
                self.state = SaveJobState::AwaitingDestination(prepared);
                (
                    SaveVideoActionResult::ChooseAgain {
                        job_id,
                        message,
                        suggested_filename,
                        required_extension,
                    },
                    Vec::new(),
                )
            }
            SavePickerDecision::ExportReady { request, .. } => {
                match fs::symlink_metadata(&request.target) {
                    Ok(_) => {
                        self.state = SaveJobState::AwaitingDestination(prepared);
                        return (
                            SaveVideoActionResult::ChooseAgain {
                                job_id,
                                message: "A file already exists there; choose another name"
                                    .to_owned(),
                                suggested_filename,
                                required_extension,
                            },
                            Vec::new(),
                        );
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => {
                        self.state = SaveJobState::AwaitingDestination(prepared);
                        return (
                            SaveVideoActionResult::ChooseAgain {
                                job_id,
                                message: format!("Could not inspect that destination: {error}"),
                                suggested_filename,
                                required_extension,
                            },
                            Vec::new(),
                        );
                    }
                }
                match self.start_copy(prepared, request) {
                    Ok(initial_event) => (
                        SaveVideoActionResult::Started { job_id },
                        vec![initial_event],
                    ),
                    Err((message, prepared)) => {
                        self.state = SaveJobState::AwaitingDestination(prepared);
                        (
                            SaveVideoActionResult::ChooseAgain {
                                job_id,
                                message,
                                suggested_filename,
                                required_extension,
                            },
                            Vec::new(),
                        )
                    }
                }
            }
            SavePickerDecision::DownloadReady { target, .. } => {
                match fs::symlink_metadata(&target) {
                    Ok(_) => {
                        self.state = SaveJobState::AwaitingDestination(prepared);
                        return (
                            SaveVideoActionResult::ChooseAgain {
                                job_id,
                                message: "A file already exists there; choose another name"
                                    .to_owned(),
                                suggested_filename,
                                required_extension,
                            },
                            Vec::new(),
                        );
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => {
                        self.state = SaveJobState::AwaitingDestination(prepared);
                        return (
                            SaveVideoActionResult::ChooseAgain {
                                job_id,
                                message: format!("Could not inspect that destination: {error}"),
                                suggested_filename,
                                required_extension,
                            },
                            Vec::new(),
                        );
                    }
                }
                let Some(parent_directory) = target.parent().map(PathBuf::from) else {
                    self.state = SaveJobState::AwaitingDestination(prepared);
                    return (
                        SaveVideoActionResult::ChooseAgain {
                            job_id,
                            message: "Choose a destination inside a local folder".to_owned(),
                            suggested_filename,
                            required_extension,
                        },
                        Vec::new(),
                    );
                };
                match self.start_download(prepared, target, parent_directory, yt_dlp_executable) {
                    Ok(initial_event) => (
                        SaveVideoActionResult::Started { job_id },
                        vec![initial_event],
                    ),
                    Err(message) => (SaveVideoActionResult::Unavailable { message }, Vec::new()),
                }
            }
        }
    }

    pub fn dismiss_picker(
        &mut self,
        job_id: u64,
        error: Option<String>,
    ) -> (SaveVideoActionResult, Vec<SaveVideoEvent>) {
        match &self.state {
            SaveJobState::AwaitingDestination(prepared) if prepared.job_id == job_id => {
                self.state = SaveJobState::Idle;
                let event = if let Some(detail) = error.filter(|s| !s.trim().is_empty()) {
                    eprintln!("Save video destination chooser failed: {detail}");
                    SaveVideoEvent::Failed {
                        job_id,
                        message: "Could not open the Save video chooser".to_owned(),
                    }
                } else {
                    SaveVideoEvent::Dismissed { job_id }
                };
                (SaveVideoActionResult::Done {}, vec![event])
            }
            _ => (SaveVideoActionResult::Done {}, Vec::new()),
        }
    }

    pub fn cancel(&mut self, job_id: Option<u64>) -> (SaveVideoActionResult, Vec<SaveVideoEvent>) {
        let active_id = self.active_job_id();
        if let Some(requested) = job_id
            && active_id != Some(requested)
        {
            return (SaveVideoActionResult::Done {}, Vec::new());
        }
        match &mut self.state {
            SaveJobState::Idle => (SaveVideoActionResult::Done {}, Vec::new()),
            SaveJobState::AwaitingDestination(_) => {
                let id = active_id.expect("awaiting destination has job_id");
                self.state = SaveJobState::Idle;
                (
                    SaveVideoActionResult::Done {},
                    vec![SaveVideoEvent::Dismissed { job_id: id }],
                )
            }
            SaveJobState::Downloading(active) => {
                active.cancel_requested = true;
                let changed = active.download.cancel();
                if matches!(active.download, SaveDownload::Shared(_)) {
                    // No worker of this save reports the end; the next poll does.
                    (self.notify)();
                }
                if changed || active.phase != SaveVideoPhase::Canceling {
                    active.phase = SaveVideoPhase::Canceling;
                    active.stage_label = SaveProgressStage::Canceling.label();
                    active.progress_fraction = None;
                    let event = active.progress_event();
                    return (SaveVideoActionResult::Done {}, vec![event]);
                }
                (SaveVideoActionResult::Done {}, Vec::new())
            }
            SaveJobState::Copying(active) => {
                active.cancel_requested = true;
                active.verify_cancel.store(true, Ordering::Release);
                active.cancellation.cancel();
                if active.phase != SaveVideoPhase::Canceling {
                    active.phase = SaveVideoPhase::Canceling;
                    active.stage_label = SaveProgressStage::Canceling.label();
                    active.progress_fraction = None;
                    let event = active.progress_event();
                    return (SaveVideoActionResult::Done {}, vec![event]);
                }
                (SaveVideoActionResult::Done {}, Vec::new())
            }
        }
    }

    pub fn poll(&mut self, private_at_completion: bool) -> Vec<SaveVideoEvent> {
        let state = std::mem::replace(&mut self.state, SaveJobState::Idle);
        match state {
            SaveJobState::Idle => Vec::new(),
            SaveJobState::AwaitingDestination(prepared) => {
                self.state = SaveJobState::AwaitingDestination(prepared);
                Vec::new()
            }
            SaveJobState::Downloading(mut active) => {
                let Some(drained) = active.drain_download() else {
                    return vec![self.download_alone(
                        active.job_id,
                        active.snapshot,
                        active.target,
                    )];
                };
                let mut out = Vec::new();
                let mut terminal = None;
                let mut progress_dirty = false;

                for event in drained {
                    match event {
                        MediaDownloadEvent::Started { .. } => {}
                        MediaDownloadEvent::Progress(progress)
                            if progress.job_id.0 == active.job_id =>
                        {
                            active.downloaded_bytes =
                                active.downloaded_bytes.max(progress.downloaded_bytes);
                            if progress.total_bytes.is_some() {
                                active.total_bytes = progress.total_bytes;
                            }
                            if !active.cancel_requested {
                                let percent = progress.percent();
                                let finalizing = percent == Some(100);
                                let stage = if finalizing {
                                    SaveProgressStage::Finalizing
                                } else {
                                    SaveProgressStage::Downloading { percent }
                                };
                                let next_phase = if finalizing {
                                    SaveVideoPhase::Finalizing
                                } else {
                                    SaveVideoPhase::Downloading
                                };
                                let next_label = stage.label();
                                let next_fraction = stage.fraction();
                                if active.phase != next_phase
                                    || active.stage_label != next_label
                                    || active.percent != percent
                                    || active.progress_fraction != next_fraction
                                {
                                    active.phase = next_phase;
                                    active.stage_label = next_label;
                                    active.percent = percent;
                                    active.progress_fraction = next_fraction;
                                    progress_dirty = true;
                                }
                            }
                        }
                        MediaDownloadEvent::Progress(_) => {}
                        MediaDownloadEvent::Terminal { job_id, outcome }
                            if job_id.0 == active.job_id =>
                        {
                            terminal = Some(outcome);
                        }
                        MediaDownloadEvent::Terminal { .. } => {}
                    }
                }

                let Some(outcome) = terminal else {
                    if progress_dirty {
                        out.push(active.progress_event());
                    }
                    self.state = SaveJobState::Downloading(active);
                    return out;
                };

                active.download.shutdown();

                let job_id = active.job_id;
                match outcome {
                    MediaDownloadOutcome::Completed(media) => {
                        if active.cancel_requested {
                            drop(active);
                            out.push(SaveVideoEvent::Canceled {
                                job_id,
                                message: "Save canceled".to_owned(),
                            });
                            return out;
                        }
                        // The cache keeps the container of the page. The viewer was promised
                        // a Matroska file, and the copy worker makes it.
                        let shared = matches!(active.download, SaveDownload::Shared(_));
                        let mut snapshot = active.snapshot;
                        snapshot.media = SaveMediaPlan::ReadyCache {
                            source: media.path.clone(),
                            extension: if shared {
                                "mkv".to_owned()
                            } else {
                                media.extension.clone()
                            },
                        };
                        let prepared = PreparedJob {
                            job_id,
                            snapshot,
                            source_guard: active.source_guard.take(),
                            from_cache: false,
                            share: None,
                        };
                        let chosen_extension =
                            active.target.extension().and_then(|ext| ext.to_str());
                        if !shared
                            && !chosen_extension
                                .is_some_and(|chosen| chosen.eq_ignore_ascii_case(&media.extension))
                        {
                            let suggested_filename = prepared.snapshot.suggested_filename();
                            let required_extension = media.extension.to_ascii_lowercase();
                            self.state = SaveJobState::AwaitingDestination(prepared);
                            out.push(SaveVideoEvent::ChooseAgain {
                                job_id,
                                message: format!(
                                    "The completed video is .{required_extension}; choose a matching name"
                                ),
                                suggested_filename,
                                required_extension,
                            });
                            return out;
                        }
                        let request = SaveExportRequest::new(
                            prepared.snapshot.original_url.clone(),
                            media.path,
                            active.target,
                        );
                        match self.start_copy(prepared, request) {
                            Ok(copy_progress) => out.push(copy_progress),
                            Err((message, prepared)) => {
                                let suggested_filename = prepared.snapshot.suggested_filename();
                                let required_extension = prepared
                                    .snapshot
                                    .media
                                    .required_extension()
                                    .to_ascii_lowercase();
                                self.state = SaveJobState::AwaitingDestination(prepared);
                                out.push(SaveVideoEvent::ChooseAgain {
                                    job_id,
                                    message,
                                    suggested_filename,
                                    required_extension,
                                });
                            }
                        }
                        out
                    }
                    MediaDownloadOutcome::Cancelled => {
                        drop(active);
                        out.push(SaveVideoEvent::Canceled {
                            job_id,
                            message: "Save canceled".to_owned(),
                        });
                        out
                    }
                    MediaDownloadOutcome::Rejected(reason) => {
                        drop(active);
                        out.push(SaveVideoEvent::Failed {
                            job_id,
                            message: format!("This video cannot be saved: {reason}"),
                        });
                        out
                    }
                    MediaDownloadOutcome::Failed { message } => {
                        drop(active);
                        out.push(SaveVideoEvent::Failed { job_id, message });
                        out
                    }
                }
            }
            SaveJobState::Copying(mut active) => {
                // Join before draining when the worker has finished so we never miss
                // its terminal send.
                let finished = active
                    .worker
                    .as_ref()
                    .is_some_and(|worker| worker.is_finished());
                if finished
                    && let Some(worker) = active.worker.take()
                    && worker.thread().id() != thread::current().id()
                {
                    let _ = worker.join();
                }

                let mut out = Vec::new();
                let mut terminal = None;
                let mut progress_dirty = false;
                for event in active.receiver.try_iter() {
                    match event {
                        CopyEvent::Progress(progress) => {
                            active.copied_bytes = progress.copied_bytes;
                            active.total_bytes = Some(progress.total_bytes);
                            if !active.cancel_requested {
                                let fraction = progress.fraction();
                                let percent =
                                    Some((fraction * 100.0).round().clamp(0.0, 100.0) as u8);
                                let label = SaveProgressStage::Copying { fraction }.label();
                                if active.stage_label != label || active.percent != percent {
                                    active.stage_label = label;
                                    active.progress_fraction = Some(fraction);
                                    active.percent = percent;
                                    progress_dirty = true;
                                }
                            }
                        }
                        CopyEvent::Matroska(source, guard) => {
                            active.source_guard = Some(guard);
                            active.snapshot.media = SaveMediaPlan::ReadyCache {
                                source,
                                extension: "mkv".to_owned(),
                            };
                        }
                        CopyEvent::Stage(stage, bytes) => {
                            active.copied_bytes = bytes;
                            // The finished file is not exactly as long as the source.
                            active.total_bytes = None;
                            if !active.cancel_requested {
                                let label = stage.label();
                                let fraction = stage.fraction();
                                if active.stage_label != label {
                                    active.stage_label = label;
                                    active.percent =
                                        fraction.map(|fraction| (fraction * 100.0).round() as u8);
                                    active.progress_fraction = fraction;
                                    progress_dirty = true;
                                }
                            }
                        }
                        CopyEvent::Terminal(result) => terminal = Some(result),
                    }
                }

                if let Some(outcome) = terminal {
                    if let Some(worker) = active.worker.take()
                        && worker.thread().id() != thread::current().id()
                    {
                        let _ = worker.join();
                    }
                    let job_id = active.job_id;
                    match outcome {
                        CopyOutcome::Saved(saved) => {
                            let private_at_start = active.snapshot.private_at_start;
                            let store_result = match self.store.as_mut() {
                                Some(store) => store.record_completed(
                                    &saved,
                                    unix_now_i64(),
                                    private_at_start,
                                    private_at_completion,
                                ),
                                None => Ok(false),
                            };
                            let (recorded_mapping, notice) = match store_result {
                                Ok(recorded) => {
                                    let filename = saved
                                        .path
                                        .file_name()
                                        .and_then(|name| name.to_str())
                                        .unwrap_or("the chosen destination");
                                    (recorded, format!("Video saved to {filename}"))
                                }
                                Err(error) => {
                                    eprintln!(
                                        "Video saved but saved-path state could not be written: {error}"
                                    );
                                    (
                                        false,
                                        "Video saved, but its location could not be remembered"
                                            .to_owned(),
                                    )
                                }
                            };
                            let display_path = toast_display_path(&saved.path);
                            let extension = saved
                                .path
                                .extension()
                                .and_then(|ext| ext.to_str())
                                .map(str::to_ascii_lowercase)
                                .unwrap_or_default();
                            drop(active);
                            out.push(SaveVideoEvent::Saved {
                                job_id,
                                original_url: saved.original_url,
                                path: saved.path.to_string_lossy().into_owned(),
                                display_path,
                                extension,
                                bytes: saved.bytes,
                                recorded_mapping,
                                notice,
                            });
                        }
                        CopyOutcome::ExportError(SaveExportError::Cancelled) => {
                            drop(active);
                            out.push(SaveVideoEvent::Canceled {
                                job_id,
                                message: "Save canceled".to_owned(),
                            });
                        }
                        CopyOutcome::ExportError(error) if error.blames_destination() => {
                            // The video is there, and only this place would not take it.
                            let message = if matches!(error, SaveExportError::DestinationExists) {
                                "A file appeared there; choose another name"
                            } else {
                                eprintln!("Save video copy failed: {error}");
                                "The video could not be saved there; choose another place"
                            };
                            let prepared = PreparedJob {
                                job_id,
                                snapshot: active.snapshot,
                                source_guard: active.source_guard.take(),
                                from_cache: active.from_cache,
                                share: None,
                            };
                            let suggested_filename = prepared.snapshot.suggested_filename();
                            let required_extension = prepared
                                .snapshot
                                .media
                                .required_extension()
                                .to_ascii_lowercase();
                            self.state = SaveJobState::AwaitingDestination(prepared);
                            out.push(SaveVideoEvent::ChooseAgain {
                                job_id,
                                message: message.to_owned(),
                                suggested_filename,
                                required_extension,
                            });
                        }
                        CopyOutcome::KeepsItsContainer => {
                            if let SaveMediaPlan::ReadyCache { source, extension } =
                                &mut active.snapshot.media
                                && let Some(real) = source.extension().and_then(|ext| ext.to_str())
                            {
                                *extension = real.to_owned();
                            }
                            let prepared = PreparedJob {
                                job_id,
                                snapshot: active.snapshot,
                                source_guard: active.source_guard.take(),
                                from_cache: active.from_cache,
                                share: None,
                            };
                            let suggested_filename = prepared.snapshot.suggested_filename();
                            let required_extension = prepared
                                .snapshot
                                .media
                                .required_extension()
                                .to_ascii_lowercase();
                            self.state = SaveJobState::AwaitingDestination(prepared);
                            out.push(SaveVideoEvent::ChooseAgain {
                                job_id,
                                message: format!(
                                    "The completed video is .{required_extension}; choose a matching name"
                                ),
                                suggested_filename,
                                required_extension,
                            });
                        }
                        CopyOutcome::ExportError(error) => {
                            eprintln!("Save video copy failed: {error}");
                            drop(active);
                            out.push(SaveVideoEvent::Failed {
                                job_id,
                                message: error.user_message().to_owned(),
                            });
                        }
                        CopyOutcome::CorruptSource(reason) | CopyOutcome::TransientIo(reason)
                            if active.source_guard.as_deref().is_some_and(|guard| {
                                matches!(guard, SaveSourceGuard::Shared(_))
                            }) =>
                        {
                            // Playback refused the shared copy, or it is damaged. The viewer
                            // asked for the video and not for that file.
                            eprintln!("Save video shared source is not usable: {reason}");
                            if active.cancel_requested {
                                out.push(SaveVideoEvent::Canceled {
                                    job_id,
                                    message: "Save canceled".to_owned(),
                                });
                                return out;
                            }
                            active.source_guard = None;
                            out.push(self.download_alone(job_id, active.snapshot, active.target));
                        }
                        CopyOutcome::CorruptSource(reason) => {
                            eprintln!("Save video cached source failed verification: {reason}");
                            drop(active);
                            out.push(SaveVideoEvent::Failed {
                                job_id,
                                message: "The cached video is unavailable or damaged".to_owned(),
                            });
                        }
                        CopyOutcome::TransientIo(reason) => {
                            eprintln!("Save video cached source read failed: {reason}");
                            drop(active);
                            out.push(SaveVideoEvent::Failed {
                                job_id,
                                message: "Could not read the cached video".to_owned(),
                            });
                        }
                    }
                    return out;
                }

                if finished {
                    let job_id = active.job_id;
                    drop(active);
                    out.push(SaveVideoEvent::Failed {
                        job_id,
                        message: "The video copy stopped unexpectedly".to_owned(),
                    });
                    return out;
                }

                if progress_dirty {
                    out.push(active.progress_event());
                }
                self.state = SaveJobState::Copying(active);
                out
            }
        }
    }

    #[must_use]
    pub fn view(&self, current_online_url: Option<&str>, is_private: bool) -> SaveVideoView {
        let current_saved_path = if is_private {
            None
        } else {
            current_online_url.and_then(|url| {
                self.store
                    .as_ref()
                    .and_then(|store| store.saved_path(url))
                    .map(|path| path.to_string_lossy().into_owned())
            })
        };

        match &self.state {
            SaveJobState::Idle => SaveVideoView {
                phase: SaveVideoPhase::Idle,
                job_id: None,
                original_url: None,
                title: None,
                suggested_filename: None,
                required_extension: None,
                target_path: None,
                stage_label: None,
                progress_fraction: None,
                percent: None,
                downloaded_bytes: 0,
                total_bytes: None,
                can_cancel: false,
                from_cache: false,
                current_saved_path,
            },
            SaveJobState::AwaitingDestination(prepared) => SaveVideoView {
                phase: SaveVideoPhase::AwaitingDestination,
                job_id: Some(prepared.job_id),
                original_url: Some(prepared.snapshot.original_url.clone()),
                title: Some(prepared.snapshot.title.clone()),
                suggested_filename: Some(prepared.snapshot.suggested_filename()),
                required_extension: Some(
                    prepared
                        .snapshot
                        .media
                        .required_extension()
                        .to_ascii_lowercase(),
                ),
                target_path: None,
                stage_label: None,
                progress_fraction: None,
                percent: None,
                downloaded_bytes: 0,
                total_bytes: None,
                can_cancel: true,
                from_cache: prepared.from_cache,
                current_saved_path,
            },
            SaveJobState::Downloading(active) => SaveVideoView {
                phase: active.phase,
                job_id: Some(active.job_id),
                original_url: Some(active.snapshot.original_url.clone()),
                title: Some(active.snapshot.title.clone()),
                suggested_filename: Some(active.snapshot.suggested_filename()),
                required_extension: Some(
                    active
                        .snapshot
                        .media
                        .required_extension()
                        .to_ascii_lowercase(),
                ),
                target_path: Some(active.target.to_string_lossy().into_owned()),
                stage_label: Some(active.stage_label.clone()),
                progress_fraction: active.progress_fraction,
                percent: active.percent,
                downloaded_bytes: active.downloaded_bytes,
                total_bytes: active.total_bytes,
                can_cancel: !active.cancel_requested,
                from_cache: false,
                current_saved_path,
            },
            SaveJobState::Copying(active) => SaveVideoView {
                phase: active.phase,
                job_id: Some(active.job_id),
                original_url: Some(active.snapshot.original_url.clone()),
                title: Some(active.snapshot.title.clone()),
                suggested_filename: Some(active.snapshot.suggested_filename()),
                required_extension: Some(
                    active
                        .snapshot
                        .media
                        .required_extension()
                        .to_ascii_lowercase(),
                ),
                target_path: Some(active.target.to_string_lossy().into_owned()),
                stage_label: Some(active.stage_label.clone()),
                progress_fraction: active.progress_fraction,
                percent: active.percent,
                downloaded_bytes: active.copied_bytes,
                total_bytes: active.total_bytes,
                can_cancel: !active.cancel_requested,
                from_cache: active.from_cache,
                current_saved_path,
            },
        }
    }

    /// Stop for good without blocking: a download is canceled and joined (killing
    /// `yt-dlp` returns at once); a copy is canceled and its worker handed back, so a
    /// shell can keep its loop running while the copy removes its partial file.
    pub fn shutdown_detached(&mut self) -> Option<JoinHandle<()>> {
        self.closing = true;
        match std::mem::replace(&mut self.state, SaveJobState::Idle) {
            SaveJobState::Idle | SaveJobState::AwaitingDestination(_) => None,
            SaveJobState::Downloading(mut active) => {
                active.download.cancel();
                active.download.shutdown();
                None
            }
            SaveJobState::Copying(mut active) => {
                active.verify_cancel.store(true, Ordering::Release);
                active.cancellation.cancel();
                active
                    .worker
                    .take()
                    .filter(|worker| worker.thread().id() != thread::current().id())
            }
        }
    }

    /// Stop for good, waiting up to a second for a canceled copy to clean up.
    pub fn shutdown(&mut self) {
        if let Some(worker) = self.shutdown_detached() {
            let deadline = Instant::now() + COPY_SHUTDOWN_GRACE;
            while !worker.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            if worker.is_finished() {
                let _ = worker.join();
            }
        }
    }

    fn allocate_job_id(&mut self) -> u64 {
        let id = self.next_job_id;
        self.next_job_id = self.next_job_id.wrapping_add(1).max(1);
        id
    }

    fn active_job_id(&self) -> Option<u64> {
        match &self.state {
            SaveJobState::Idle => None,
            SaveJobState::AwaitingDestination(job) => Some(job.job_id),
            SaveJobState::Downloading(job) => Some(job.job_id),
            SaveJobState::Copying(job) => Some(job.job_id),
        }
    }

    fn start_download(
        &mut self,
        mut prepared: PreparedJob,
        target: PathBuf,
        parent_directory: PathBuf,
        yt_dlp_executable: Option<PathBuf>,
    ) -> Result<SaveVideoEvent, String> {
        let Some(executable) = yt_dlp_executable else {
            return Err(
                "yt-dlp is required to save this video. Install yt-dlp and try again.".to_owned(),
            );
        };

        let staging = tempfile::Builder::new()
            .prefix(SAVE_DOWNLOAD_STAGING_PREFIX)
            .tempdir_in(download_folder(&parent_directory, std::env::temp_dir()))
            .map_err(|error| format!("Could not prepare the destination folder: {error}"))?;
        let staging_path = staging.path().to_path_buf();
        let download_journal = if prepared.snapshot.private_at_start {
            None
        } else {
            self.staging_journal.clone()
        };
        if let Some(journal) = download_journal.as_ref() {
            let _ = journal.register_download_dir(&staging_path, &target);
        }
        let staging_guard = RegisteredDownloadStaging {
            directory: Some(staging),
            staging_path,
            journal: download_journal,
        };
        let job_id = prepared.job_id;
        let download = match prepared.share.take() {
            Some(share) => {
                share.confirm();
                SaveDownload::Shared(share)
            }
            None => SaveDownload::Own(self.own_download(
                &prepared,
                &staging_guard.staging_path,
                executable.clone(),
            )?),
        };
        self.yt_dlp = Some(executable);

        let stage_label = SaveProgressStage::Downloading { percent: None }.label();
        let active = ActiveDownloadJob {
            job_id,
            snapshot: prepared.snapshot,
            source_guard: Some(Arc::new(SaveSourceGuard::DownloadStaging {
                _staging: staging_guard,
            })),
            target,
            download,
            phase: SaveVideoPhase::Downloading,
            stage_label,
            progress_fraction: None,
            percent: None,
            downloaded_bytes: 0,
            total_bytes: None,
            cancel_requested: false,
        };
        let initial = active.progress_event();
        self.state = SaveJobState::Downloading(active);
        Ok(initial)
    }

    /// The shared download gave no usable file: start one for this save alone, to the same
    /// destination. It is not shared, so this happens once.
    fn download_alone(
        &mut self,
        job_id: u64,
        mut snapshot: Box<SaveVideoSnapshot>,
        target: PathBuf,
    ) -> SaveVideoEvent {
        snapshot.media = SaveMediaPlan::DownloadMatroska;
        let prepared = PreparedJob {
            job_id,
            snapshot,
            source_guard: None,
            from_cache: false,
            share: None,
        };
        let parent = target.parent().map(PathBuf::from).unwrap_or_default();
        let yt_dlp = self.yt_dlp.clone();
        self.start_download(prepared, target, parent, yt_dlp)
            .unwrap_or_else(|message| SaveVideoEvent::Failed { job_id, message })
    }

    fn own_download(
        &self,
        prepared: &PreparedJob,
        staging: &Path,
        executable: PathBuf,
    ) -> Result<MediaDownloadJob, String> {
        let download_target = DownloadTarget::new(staging, "media")
            .map_err(|error| format!("Could not prepare the video download: {error}"))?;
        let mut request = MediaDownloadRequest::public_vod(
            prepared.snapshot.original_url.clone(),
            download_target,
            DownloadPurpose::UserSave,
            DownloadContainer::Matroska,
            EXPLICIT_SAVE_MAX_BYTES,
        )
        .map_err(|error| format!("This video cannot be saved: {error}"))?;
        request.format_selector = prepared.snapshot.format_selector.clone();
        request.ffmpeg_location = self.ffmpeg.clone();

        MediaDownloadJob::start_with_js_runtime(
            DownloadJobId(prepared.job_id),
            request,
            executable,
            self.js_runtime.clone(),
            Arc::clone(&self.notify),
        )
        .map_err(|error| format!("Could not start the video download worker: {error}"))
    }

    fn start_copy(
        &mut self,
        prepared: PreparedJob,
        request: SaveExportRequest,
    ) -> Result<SaveVideoEvent, (String, PreparedJob)> {
        let (sender, receiver) = mpsc::channel();
        let cancellation = SaveExportCancellation::default();
        let worker_cancellation = cancellation.clone();
        let verify_cancel = Arc::new(AtomicBool::new(false));
        let worker_verify_cancel = Arc::clone(&verify_cancel);
        let source_guard = prepared.source_guard.clone();
        let replay_cache = self.replay_cache.clone();
        let copy_journal = if prepared.snapshot.private_at_start {
            None
        } else {
            self.staging_journal.clone()
        };
        let notify = Arc::clone(&self.notify);
        let target = request.target.clone();
        let job_id = prepared.job_id;
        let title = prepared.snapshot.title.clone();
        let ffmpeg = self.ffmpeg.clone();
        let pages = self.pages;

        let worker = match thread::Builder::new()
            .name(format!("okp-save-video-copy-{job_id}"))
            .spawn(move || {
                let mut request = request;
                let mut source_guard = source_guard;
                if let Some(candidate) = source_guard.as_deref().and_then(SaveSourceGuard::pinned) {
                    match verify_pinned_candidate(candidate, &worker_verify_cancel) {
                        ReplayIntegrityVerdict::Verified => {
                            if let Some(cache) = replay_cache.as_ref()
                                && let Err(err) = cache.open_pinned_for_read(candidate)
                            {
                                let outcome = if is_transient_verify_io_error(&err) {
                                    CopyOutcome::TransientIo(err.to_string())
                                } else {
                                    let reason = err.to_string();
                                    let _ = cache.quarantine_versioned(
                                        &candidate.canonical_source_key,
                                        candidate.format_selector.as_deref(),
                                        candidate.version(),
                                        true,
                                        &reason,
                                    );
                                    CopyOutcome::CorruptSource(reason)
                                };
                                let _ = sender.send(CopyEvent::Terminal(outcome));
                                notify();
                                return;
                            }
                        }
                        ReplayIntegrityVerdict::Cancelled => {
                            let _ = sender.send(CopyEvent::Terminal(CopyOutcome::ExportError(
                                SaveExportError::Cancelled,
                            )));
                            notify();
                            return;
                        }
                        ReplayIntegrityVerdict::CorruptOrInvalid(reason) => {
                            if let Some(cache) = replay_cache.as_ref() {
                                let _ = cache.quarantine_versioned(
                                    &candidate.canonical_source_key,
                                    candidate.format_selector.as_deref(),
                                    candidate.version(),
                                    true,
                                    &reason,
                                );
                            }
                            let _ = sender
                                .send(CopyEvent::Terminal(CopyOutcome::CorruptSource(reason)));
                            notify();
                            return;
                        }
                        ReplayIntegrityVerdict::TransientIo(reason) => {
                            let _ =
                                sender.send(CopyEvent::Terminal(CopyOutcome::TransientIo(reason)));
                            notify();
                            return;
                        }
                    }
                }
                let has_extension = |path: &Path, wanted: &str| {
                    path.extension()
                        .is_some_and(|extension| extension.eq_ignore_ascii_case(wanted))
                };
                if has_extension(&request.target, "mkv")
                    && !has_extension(&request.source, "mkv")
                    && matches!(source_guard.as_deref(), Some(SaveSourceGuard::Shared(_)))
                {
                    let _ = sender.send(CopyEvent::Stage(SaveProgressStage::Finalizing, 0));
                    notify();
                    let made = ChapterSave {
                        request: &request,
                        title: &title,
                        ffmpeg: ffmpeg.clone(),
                        pages,
                        cancellation: &worker_cancellation,
                        journal: copy_journal.as_ref(),
                        silence_limit: SILENCE_LIMIT,
                    }
                    .make_matroska();
                    let (matroska, folder) = match made {
                        Ok(made) => made,
                        Err(unmade) => {
                            let outcome = match unmade {
                                Unmade::Cancelled => {
                                    CopyOutcome::ExportError(SaveExportError::Cancelled)
                                }
                                Unmade::Destination(error) => CopyOutcome::ExportError(
                                    SaveExportError::DestinationWrite(error),
                                ),
                                Unmade::Container => CopyOutcome::KeepsItsContainer,
                            };
                            let _ = sender.send(CopyEvent::Terminal(outcome));
                            notify();
                            return;
                        }
                    };
                    let guard = Arc::new(SaveSourceGuard::Matroska { _folder: folder });
                    let _ = sender.send(CopyEvent::Matroska(matroska.clone(), Arc::clone(&guard)));
                    source_guard = Some(guard);
                    request.source = matroska;
                }
                // Kept until the worker is done with the file.
                let _source_guard = source_guard;
                let with_chapters = ChapterSave {
                    request: &request,
                    title: &title,
                    ffmpeg,
                    pages,
                    cancellation: &worker_cancellation,
                    journal: copy_journal.as_ref(),
                    silence_limit: SILENCE_LIMIT,
                }
                .run(|stage, bytes| {
                    let _ = sender.send(CopyEvent::Stage(stage, bytes));
                    notify();
                });
                let finished = match with_chapters {
                    Ok(saved) => Some(CopyOutcome::Saved(saved)),
                    Err(Unsaved::Cancelled) => {
                        Some(CopyOutcome::ExportError(SaveExportError::Cancelled))
                    }
                    Err(Unsaved::DestinationExists) => {
                        Some(CopyOutcome::ExportError(SaveExportError::DestinationExists))
                    }
                    Err(Unsaved::CopyInstead) => None,
                };
                if let Some(outcome) = finished {
                    let _ = sender.send(CopyEvent::Terminal(outcome));
                    notify();
                    return;
                }
                let progress_sender = sender.clone();
                let progress_notify = Arc::clone(&notify);
                let result = export_saved_video_with_journal(
                    request,
                    &worker_cancellation,
                    copy_journal.as_deref(),
                    move |progress| {
                        let _ = progress_sender.send(CopyEvent::Progress(progress));
                        progress_notify();
                    },
                );
                let outcome = match result {
                    Ok(saved) => CopyOutcome::Saved(saved),
                    Err(err) => CopyOutcome::ExportError(err),
                };
                let _ = sender.send(CopyEvent::Terminal(outcome));
                notify();
            }) {
            Ok(worker) => worker,
            Err(error) => {
                return Err((format!("Could not start the video copy: {error}"), prepared));
            }
        };

        let active = ActiveCopyJob {
            job_id,
            snapshot: prepared.snapshot,
            source_guard: prepared.source_guard,
            from_cache: prepared.from_cache,
            target,
            cancellation,
            verify_cancel,
            receiver,
            worker: Some(worker),
            phase: SaveVideoPhase::Copying,
            stage_label: SaveProgressStage::Copying { fraction: 0.0 }.label(),
            progress_fraction: Some(0.0),
            percent: Some(0),
            copied_bytes: 0,
            total_bytes: None,
            cancel_requested: false,
        };
        let initial = active.progress_event();
        self.state = SaveJobState::Copying(active);
        Ok(initial)
    }
}

/// The longest folder, in UTF-16 units, that the names of a download in progress still fit
/// below: Windows ends a path at 259 of them for the programs that download.
const MAX_DOWNLOAD_FOLDER: usize = 160;

/// Where to download to: next to the destination, which has the room for a video. The copy
/// to the destination manages a long path, yt-dlp and ffmpeg may not.
fn download_folder(destination: &Path, temporary: PathBuf) -> PathBuf {
    let length = destination.to_string_lossy().encode_utf16().count();
    if cfg!(windows) && length > MAX_DOWNLOAD_FOLDER {
        temporary
    } else {
        destination.to_path_buf()
    }
}

impl ActiveDownloadJob {
    /// What the download reported since the last call, under this job's own id. `None`
    /// when the shared download does not serve a save and it needs one of its own.
    fn drain_download(&mut self) -> Option<Vec<MediaDownloadEvent>> {
        let share = match &self.download {
            SaveDownload::Own(job) => return Some(job.drain_events()),
            SaveDownload::Shared(share) => share,
        };
        let job_id = DownloadJobId(self.job_id);
        let (progress, outcome) = share.poll();
        let mut events = Vec::new();
        if let Some(progress) = progress {
            events.push(MediaDownloadEvent::Progress(MediaDownloadProgress {
                job_id,
                ..progress
            }));
        }
        let outcome = match outcome {
            None => return Some(events),
            Some(SharedOutcome::Completed { media, source }) => {
                self.source_guard = Some(Arc::new(SaveSourceGuard::Shared(source)));
                MediaDownloadOutcome::Completed(media)
            }
            Some(SharedOutcome::Cancelled) => MediaDownloadOutcome::Cancelled,
            Some(SharedOutcome::Rejected(reason)) => MediaDownloadOutcome::Rejected(reason),
            Some(SharedOutcome::Failed { message }) => MediaDownloadOutcome::Failed { message },
            Some(SharedOutcome::DownloadAlone) if self.cancel_requested => {
                MediaDownloadOutcome::Cancelled
            }
            Some(SharedOutcome::DownloadAlone) => return None,
        };
        events.push(MediaDownloadEvent::Terminal { job_id, outcome });
        Some(events)
    }

    fn progress_event(&self) -> SaveVideoEvent {
        SaveVideoEvent::Progress {
            job_id: self.job_id,
            phase: self.phase,
            title: self.snapshot.title.clone(),
            target_path: self.target.to_string_lossy().into_owned(),
            stage_label: self.stage_label.clone(),
            progress_fraction: self.progress_fraction,
            percent: self.percent,
            downloaded_bytes: self.downloaded_bytes,
            total_bytes: self.total_bytes,
            can_cancel: !self.cancel_requested,
        }
    }
}

impl ActiveCopyJob {
    fn progress_event(&self) -> SaveVideoEvent {
        SaveVideoEvent::Progress {
            job_id: self.job_id,
            phase: self.phase,
            title: self.snapshot.title.clone(),
            target_path: self.target.to_string_lossy().into_owned(),
            stage_label: self.stage_label.clone(),
            progress_fraction: self.progress_fraction,
            percent: self.percent,
            downloaded_bytes: self.copied_bytes,
            total_bytes: self.total_bytes,
            can_cancel: !self.cancel_requested,
        }
    }
}

impl Drop for SessionSaveVideo {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn unix_now_i64() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs().min(i64::MAX as u64) as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek, SeekFrom, Write};

    use okp_core::media_download::DownloadedMedia;
    use okp_core::replay_handoff::{CachedMediaMetadata, compute_content_fingerprint};

    fn valid_1s_wav() -> Vec<u8> {
        let sample_rate: u32 = 8000;
        let channels: u16 = 1;
        let bits_per_sample: u16 = 16;
        let byte_rate = sample_rate * u32::from(channels) * u32::from(bits_per_sample / 8);
        let block_align = channels * (bits_per_sample / 8);
        let data_size = byte_rate;
        let riff_size = 36 + data_size;
        let mut out = Vec::with_capacity((44 + data_size) as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&riff_size.to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&sample_rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&bits_per_sample.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_size.to_le_bytes());
        out.resize((44 + data_size) as usize, 0);
        out
    }

    fn seed_cached_wav(
        root: &std::path::Path,
        url: &str,
    ) -> (ReplayCache, std::path::PathBuf, Vec<u8>) {
        let cache = ReplayCache::open(root.join("cache"), 1024 * 1024).unwrap();
        let wav = valid_1s_wav();
        let staging = cache
            .begin_download_for_format(url, DownloadJobId(1), None)
            .unwrap();
        let staged_file = staging
            .download_target()
            .staging_directory
            .join("media.wav");
        fs::write(&staged_file, &wav).unwrap();
        let fp = compute_content_fingerprint(&staged_file).unwrap();
        let meta = CachedMediaMetadata {
            video_id: Some("dQw4w9WgXcQ".to_owned()),
            duration_ms: Some(1_000),
            verified_duration_ms: Some(1_000),
            has_video: Some(false),
            has_audio: Some(true),
            container_verified: true,
            audio_tracks: vec![okp_core::replay_handoff::TrackDescriptor {
                id: 1,
                lang: Some("und".to_owned()),
                ..Default::default()
            }],
            availability: Some("public".to_owned()),
            ..CachedMediaMetadata::default()
        };
        let commit = cache
            .complete_download_with_metadata(
                staging,
                DownloadedMedia::new(staged_file, wav.len() as u64).unwrap(),
                1_700_000_000,
                Some(fp),
                Some(meta),
            )
            .unwrap();
        (cache, commit.path, wav)
    }

    fn wait_terminal_events(save: &mut SessionSaveVideo) -> Vec<SaveVideoEvent> {
        let deadline = Instant::now() + crate::WAIT_LIMIT;
        let mut collected = Vec::new();
        while Instant::now() < deadline {
            let batch = save.poll(false);
            let done = batch.iter().any(|ev| {
                matches!(
                    ev,
                    SaveVideoEvent::Saved { .. }
                        | SaveVideoEvent::Failed { .. }
                        | SaveVideoEvent::Canceled { .. }
                )
            });
            collected.extend(batch);
            if done {
                return collected;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for SaveVideo terminal event: {collected:?}");
    }

    #[test]
    fn pinned_replay_copies_verified_media_and_releases_pin_on_dismiss() {
        let root = tempfile::tempdir().unwrap();
        let url = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
        let (cache, _cached_path, wav) = seed_cached_wav(root.path(), url);

        let mut save = SessionSaveVideo::new(None, Arc::new(|| {}));
        save.set_replay_cache(Some(cache.clone()));

        let pinned = cache.pin_for_verification(url, None).unwrap().unwrap();
        assert_eq!(cache.stats().unwrap().pinned_count, 1);

        let job_id = match save.prepare_with_pinned(
            PrepareInput {
                original_url: url.to_owned(),
                requested_title: Some("Verified Clip".to_owned()),
                current_title: None,
                history_title: None,
                format_selector: None,
                private_at_start: false,
                is_live: false,
                yt_dlp_available: false,
                acquired_replay: None,
            },
            Some(pinned),
        ) {
            SaveVideoActionResult::Prepared {
                job_id,
                from_cache: true,
                required_extension,
                ..
            } => {
                assert_eq!(required_extension, "wav");
                job_id
            }
            other => panic!("expected Prepared from_cache=true, got {other:?}"),
        };
        assert_eq!(cache.stats().unwrap().pinned_count, 1);

        // Dismissing releases the held pin cleanly.
        let (res, events) = save.dismiss_picker(job_id, None);
        assert_eq!(res, SaveVideoActionResult::Done {});
        assert!(matches!(
            events.as_slice(),
            [SaveVideoEvent::Dismissed { .. }]
        ));
        assert_eq!(cache.stats().unwrap().pinned_count, 0);

        // Confirming destination verifies off-lock and copies exact bytes.
        let pinned2 = cache.pin_for_verification(url, None).unwrap().unwrap();
        let job_id2 = match save.prepare_with_pinned(
            PrepareInput {
                original_url: url.to_owned(),
                requested_title: Some("Verified Clip".to_owned()),
                current_title: None,
                history_title: None,
                format_selector: None,
                private_at_start: false,
                is_live: false,
                yt_dlp_available: false,
                acquired_replay: None,
            },
            Some(pinned2),
        ) {
            SaveVideoActionResult::Prepared { job_id, .. } => job_id,
            other => panic!("expected Prepared, got {other:?}"),
        };
        let dest = root.path().join("Verified Clip.wav");
        let (start_res, _) =
            save.confirm_destination(job_id2, dest.to_string_lossy().into_owned(), None);
        assert!(matches!(start_res, SaveVideoActionResult::Started { .. }));

        let events = wait_terminal_events(&mut save);
        assert!(
            events
                .iter()
                .any(|ev| matches!(ev, SaveVideoEvent::Saved { .. })),
            "expected Saved event, got {events:?}"
        );
        assert_eq!(fs::read(&dest).unwrap(), wav);
        assert_eq!(cache.stats().unwrap().pinned_count, 0);
    }

    #[test]
    fn a_destination_that_fails_at_the_end_is_asked_for_again_and_the_video_stays() {
        let root = tempfile::tempdir().unwrap();
        let url = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
        let (cache, _cached_path, wav) = seed_cached_wav(root.path(), url);
        let mut save = SessionSaveVideo::new(None, Arc::new(|| {}));
        save.set_replay_cache(Some(cache.clone()));
        let pinned = cache.pin_for_verification(url, None).unwrap().unwrap();
        save.prepare_with_pinned(
            PrepareInput {
                original_url: url.to_owned(),
                requested_title: Some("Clip".to_owned()),
                current_title: None,
                history_title: None,
                format_selector: None,
                private_at_start: false,
                is_live: false,
                yt_dlp_available: false,
                acquired_replay: None,
            },
            Some(pinned),
        );
        let confirm = |save: &mut SessionSaveVideo, target: &Path| {
            save.confirm_destination(1, target.to_string_lossy().into_owned(), None)
                .0
        };

        // Nothing is there yet, so the name looks free. Only the write finds out.
        let gone = root.path().join("gone").join("Clip.wav");
        assert!(matches!(
            confirm(&mut save, &gone),
            SaveVideoActionResult::Started { .. }
        ));
        let deadline = Instant::now() + crate::WAIT_LIMIT;
        let message = 'asked: loop {
            for event in save.poll(false) {
                match event {
                    SaveVideoEvent::ChooseAgain { message, .. } => break 'asked message,
                    SaveVideoEvent::Progress { .. } => {}
                    other => panic!("{other:?}"),
                }
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(
            message,
            "The video could not be saved there; choose another place"
        );

        // A name the system refuses at once does not lose the video either.
        let refused = root.path().join(format!("{}.wav", "x".repeat(300)));
        let refusal = confirm(&mut save, &refused);
        if cfg!(unix) {
            assert!(
                matches!(refusal, SaveVideoActionResult::ChooseAgain { .. }),
                "{refusal:?}"
            );
            let target = root.path().join("Clip.wav");
            confirm(&mut save, &target);
            wait_terminal_events(&mut save);
            assert_eq!(fs::read(&target).unwrap(), wav);
        }
    }

    #[test]
    fn a_download_leaves_a_destination_folder_too_deep_for_windows() {
        let temporary = PathBuf::from("temporary");
        let deep = PathBuf::from("d".repeat(MAX_DOWNLOAD_FOLDER + 1));
        let expected = if cfg!(windows) { &temporary } else { &deep };
        assert_eq!(&download_folder(&deep, temporary.clone()), expected);
        assert_eq!(
            download_folder(Path::new("videos"), temporary),
            Path::new("videos")
        );
    }

    #[test]
    fn pinned_replay_defers_sha256_to_copy_worker_and_rejects_tamper_without_writing_dest() {
        let root = tempfile::tempdir().unwrap();
        let url = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
        let (cache, cached_path, _wav) = seed_cached_wav(root.path(), url);

        let pinned = cache.pin_for_verification(url, None).unwrap().unwrap();
        // Tamper payload bytes while preserving exact length and mtime.
        let meta = fs::metadata(&cached_path).unwrap();
        let mtime = meta.modified().unwrap();
        {
            let mut file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&cached_path)
                .unwrap();
            let offset = meta.len() / 2;
            let mut b = [0u8; 1];
            file.seek(SeekFrom::Start(offset)).unwrap();
            file.read_exact(&mut b).unwrap();
            b[0] ^= 0xFF;
            file.seek(SeekFrom::Start(offset)).unwrap();
            file.write_all(&b).unwrap();
            file.flush().unwrap();
            file.set_modified(mtime).unwrap();
        }

        let mut save = SessionSaveVideo::new(None, Arc::new(|| {}));
        save.set_replay_cache(Some(cache.clone()));

        // Prepare must succeed in O(1) without synchronous SHA-256 on caller thread.
        let job_id = match save.prepare_with_pinned(
            PrepareInput {
                original_url: url.to_owned(),
                requested_title: Some("Tampered Clip".to_owned()),
                current_title: None,
                history_title: None,
                format_selector: None,
                private_at_start: false,
                is_live: false,
                yt_dlp_available: false,
                acquired_replay: None,
            },
            Some(pinned),
        ) {
            SaveVideoActionResult::Prepared {
                job_id,
                from_cache: true,
                ..
            } => job_id,
            other => panic!("expected O(1) Prepared, got {other:?}"),
        };

        let dest = root.path().join("Tampered Clip.wav");
        let (start_res, _) =
            save.confirm_destination(job_id, dest.to_string_lossy().into_owned(), None);
        assert!(matches!(start_res, SaveVideoActionResult::Started { .. }));

        let events = wait_terminal_events(&mut save);
        assert!(
            events
                .iter()
                .any(|ev| matches!(ev, SaveVideoEvent::Failed { .. })),
            "expected off-lock verification to fail tampered copy, got {events:?}"
        );
        assert!(!dest.exists(), "tampered bytes must never be exported");
        assert_eq!(cache.stats().unwrap().pinned_count, 0);
    }

    #[test]
    fn startup_recovers_interrupted_save_staging_and_preserves_user_files_and_live_saves() {
        use okp_core::save_export::{
            SAVE_STAGING_MANIFEST_FILENAME, SAVE_STAGING_MANIFEST_VERSION, SaveStagingKind,
            SaveStagingManifest, SaveStagingRecord,
        };

        let root = tempfile::tempdir().unwrap();
        let data_dir = root.path().join("data");
        let dest_dir = root.path().join("videos");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&dest_dir).unwrap();

        let orphan_partial = dest_dir.join(".interrupted.mkv.ok-player-dead01.partial");
        fs::write(&orphan_partial, b"leftover partial").unwrap();
        let orphan_dl_dir = dest_dir.join(".ok-player-save-download-dead02");
        fs::create_dir_all(&orphan_dl_dir).unwrap();
        fs::write(orphan_dl_dir.join("media.mkv.part"), b"leftover dl").unwrap();

        let live_partial = dest_dir.join(".active.mkv.ok-player-live01.partial");
        fs::write(&live_partial, b"active save").unwrap();

        let user_final = dest_dir.join("interrupted.mkv");
        fs::write(&user_final, b"user final file").unwrap();
        let unrelated = dest_dir.join(".interrupted.mkv.other.partial");
        fs::write(&unrelated, b"unrelated sibling").unwrap();

        #[cfg(unix)]
        let dead_pid = {
            let mut child = std::process::Command::new("true").spawn().unwrap();
            let pid = child.id();
            let _ = child.wait();
            pid
        };
        #[cfg(not(unix))]
        let dead_pid = 999_999_u32;

        let manifest = SaveStagingManifest {
            version: SAVE_STAGING_MANIFEST_VERSION,
            entries: vec![
                SaveStagingRecord {
                    staging_path: orphan_partial.clone(),
                    kind: SaveStagingKind::CopyPartialFile,
                    target_file_name: "interrupted.mkv".to_owned(),
                    owner_pid: dead_pid,
                    owner_started: None,
                    created_at_unix: 1,
                },
                SaveStagingRecord {
                    staging_path: orphan_dl_dir.clone(),
                    kind: SaveStagingKind::DownloadTempDir,
                    target_file_name: "interrupted.mkv".to_owned(),
                    owner_pid: dead_pid,
                    owner_started: None,
                    created_at_unix: 1,
                },
                SaveStagingRecord {
                    staging_path: live_partial.clone(),
                    kind: SaveStagingKind::CopyPartialFile,
                    target_file_name: "active.mkv".to_owned(),
                    owner_pid: std::process::id(),
                    owner_started: None,
                    created_at_unix: unix_now_i64(),
                },
                SaveStagingRecord {
                    staging_path: user_final.clone(),
                    kind: SaveStagingKind::CopyPartialFile,
                    target_file_name: "interrupted.mkv".to_owned(),
                    owner_pid: dead_pid,
                    owner_started: None,
                    created_at_unix: 1,
                },
            ],
        };
        let manifest_path = data_dir.join(SAVE_STAGING_MANIFEST_FILENAME);
        fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();

        // Non-Private startup runs bounded recovery.
        let _save = SessionSaveVideo::new(Some(data_dir), Arc::new(|| {}));

        assert!(!orphan_partial.exists());
        assert!(!orphan_dl_dir.exists());
        assert_eq!(fs::read(&live_partial).unwrap(), b"active save");
        assert_eq!(fs::read(&user_final).unwrap(), b"user final file");
        assert_eq!(fs::read(&unrelated).unwrap(), b"unrelated sibling");
        assert!(manifest_path.exists());
    }

    #[test]
    fn private_session_never_persists_staging_paths_or_runs_recovery_at_init() {
        use okp_core::save_export::{
            SAVE_STAGING_MANIFEST_FILENAME, SAVE_STAGING_MANIFEST_VERSION, SaveStagingKind,
            SaveStagingManifest, SaveStagingRecord,
        };

        let root = tempfile::tempdir().unwrap();
        let data_dir = root.path().join("private-data");
        let dest_dir = root.path().join("videos");
        fs::create_dir_all(&dest_dir).unwrap();

        // Private initialization must not create data_dir or save-staging.json.
        let mut save =
            SessionSaveVideo::new_with_privacy(Some(data_dir.clone()), true, Arc::new(|| {}));
        assert!(!data_dir.exists());

        // Even if an orphaned manifest already exists, private init skips recovery.
        let existing_data = root.path().join("existing-data");
        fs::create_dir_all(&existing_data).unwrap();
        let orphan = dest_dir.join(".priv.mkv.ok-player-dead99.partial");
        fs::write(&orphan, b"leftover").unwrap();
        let manifest = SaveStagingManifest {
            version: SAVE_STAGING_MANIFEST_VERSION,
            entries: vec![SaveStagingRecord {
                staging_path: orphan.clone(),
                kind: SaveStagingKind::CopyPartialFile,
                target_file_name: "priv.mkv".to_owned(),
                owner_pid: 999_999,
                owner_started: None,
                created_at_unix: 1,
            }],
        };
        fs::write(
            existing_data.join(SAVE_STAGING_MANIFEST_FILENAME),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        let _private_init =
            SessionSaveVideo::new_with_privacy(Some(existing_data), true, Arc::new(|| {}));
        assert!(orphan.exists());

        // Running an actual Private Save copy never creates save-staging.json or data_dir.
        let url = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
        let (cache, _cached_path, wav) = seed_cached_wav(root.path(), url);
        let pinned = cache.pin_for_verification(url, None).unwrap().unwrap();
        let request = SaveExportRequest::new(url, pinned.path.clone(), dest_dir.join("priv.wav"));
        let prepared = PreparedJob {
            job_id: 1,
            snapshot: Box::new(SaveVideoSnapshot {
                original_url: url.to_owned(),
                title: "Private Clip".to_owned(),
                format_selector: None,
                private_at_start: true,
                media: SaveMediaPlan::ReadyCache {
                    source: pinned.path.clone(),
                    extension: "wav".to_owned(),
                },
            }),
            source_guard: Some(Arc::new(SaveSourceGuard::PinnedReplay(Box::new(pinned)))),
            from_cache: true,
            share: None,
        };
        save.start_copy(prepared, request)
            .map_err(|(message, _)| message)
            .unwrap();
        let events = wait_terminal_events(&mut save);
        assert!(
            events
                .iter()
                .any(|ev| matches!(ev, SaveVideoEvent::Saved { .. })),
            "expected private Save to succeed, got {events:?}"
        );
        assert_eq!(fs::read(dest_dir.join("priv.wav")).unwrap(), wav);
        assert!(!data_dir.exists());
        assert!(!data_dir.join(SAVE_STAGING_MANIFEST_FILENAME).exists());
    }
}
