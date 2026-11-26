//! Portable Save Video lifecycle, download/copy coordination, staging cleanup,
//! and privacy-aware URL-to-file index management for [`crate::Session`].
//!
//! All eligibility, destination validation, download/copy workers, atomic
//! no-clobber publication, original URL identity, and Private Session
//! suppression live here and in [`okp_core::save_export`]. Native shells only
//! present the destination chooser (`NSSavePanel`), live progress/cancel UI,
//! and interactive saved toast / Finder reveal.

use std::collections::VecDeque;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use okp_core::media_download::{
    DownloadContainer, DownloadJobId, DownloadPurpose, DownloadTarget, MediaDownloadEvent,
    MediaDownloadOutcome, MediaDownloadRequest,
};
use okp_core::replay_cache::{
    self, AcquiredReplay, ReplayCachePin, infer_direct_media_extension, is_direct_replay_eligible,
};
use okp_core::save_export::{
    SaveExportCancellation, SaveExportError, SaveExportProgress, SaveExportRequest, SaveMediaPlan,
    SavePickerDecision, SavePickerOutcome, SaveProgressStage, SaveVideoSnapshot, SavedVideo,
    SavedVideoStore, decide_after_picker, export_saved_video, save_video_title,
};
use okp_core::screenshot::toast_display_path;
use okp_core::url_resolver;
use serde::{Deserialize, Serialize};

use crate::media_download::{DownloadControl, Notify, push_event, run_yt_dlp_download};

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

enum SaveSourceGuard {
    ReplayCache { _pin: ReplayCachePin },
    DownloadStaging { _directory: tempfile::TempDir },
}

struct PreparedJob {
    job_id: u64,
    snapshot: Box<SaveVideoSnapshot>,
    source_guard: Option<Arc<SaveSourceGuard>>,
    from_cache: bool,
}

struct ActiveDownloadJob {
    job_id: u64,
    snapshot: Box<SaveVideoSnapshot>,
    source_guard: Option<Arc<SaveSourceGuard>>,
    target: PathBuf,
    is_direct: bool,
    control: Arc<DownloadControl>,
    events: Arc<Mutex<VecDeque<MediaDownloadEvent>>>,
    worker: Option<JoinHandle<()>>,
    phase: SaveVideoPhase,
    stage_label: String,
    progress_fraction: Option<f64>,
    percent: Option<u8>,
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
    cancel_requested: bool,
}

enum CopyEvent {
    Progress(SaveExportProgress),
    Terminal(Result<SavedVideo, SaveExportError>),
}

struct ActiveCopyJob {
    job_id: u64,
    snapshot: Box<SaveVideoSnapshot>,
    source_guard: Option<Arc<SaveSourceGuard>>,
    from_cache: bool,
    target: PathBuf,
    cancellation: SaveExportCancellation,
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

pub(crate) struct PrepareInput {
    pub(crate) original_url: String,
    pub(crate) requested_title: Option<String>,
    pub(crate) current_title: Option<String>,
    pub(crate) history_title: Option<String>,
    pub(crate) format_selector: Option<String>,
    pub(crate) private_at_start: bool,
    pub(crate) is_live: bool,
    pub(crate) yt_dlp_available: bool,
    pub(crate) acquired_replay: Option<AcquiredReplay>,
}

/// Session-owned Save Video coordinator.
pub(crate) struct SessionSaveVideo {
    store: Option<SavedVideoStore>,
    notify: Notify,
    next_job_id: u64,
    state: SaveJobState,
    closing: bool,
}

impl SessionSaveVideo {
    pub(crate) fn new(data_dir: Option<PathBuf>, notify: Notify) -> Self {
        let store = data_dir.map(|dir| SavedVideoStore::open_path(dir.join("saved-videos.json")));
        Self {
            store,
            notify,
            next_job_id: 1,
            state: SaveJobState::Idle,
            closing: false,
        }
    }

    pub(crate) fn prepare(&mut self, input: PrepareInput) -> SaveVideoActionResult {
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

        let (media, source_guard, from_cache) = if let Some(acquired) =
            input.acquired_replay.filter(|_| !input.private_at_start)
        {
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
        } else if url_resolver::needs_yt_dlp(&input.original_url) {
            if !input.yt_dlp_available {
                return SaveVideoActionResult::Unavailable {
                    message: "yt-dlp is required to save this video. Install yt-dlp and try again."
                        .to_owned(),
                };
            }
            (SaveMediaPlan::DownloadMatroska, None, false)
        } else if is_direct_replay_eligible(&input.original_url) {
            if let Some(extension) = infer_direct_media_extension(&input.original_url, None) {
                (SaveMediaPlan::DownloadDirect { extension }, None, false)
            } else if input.yt_dlp_available {
                (SaveMediaPlan::DownloadMatroska, None, false)
            } else {
                return SaveVideoActionResult::Unavailable {
                    message: "This video cannot be saved: unsupported media format".to_owned(),
                };
            }
        } else {
            return SaveVideoActionResult::Unavailable {
                message: "This video cannot be saved: playlists are not downloaded".to_owned(),
            };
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

        self.state = SaveJobState::AwaitingDestination(PreparedJob {
            job_id,
            snapshot,
            source_guard,
            from_cache,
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

    pub(crate) fn confirm_destination(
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
                        return (
                            SaveVideoActionResult::Unavailable {
                                message: format!("Could not inspect that destination: {error}"),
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
                        return (
                            SaveVideoActionResult::Unavailable {
                                message: format!("Could not inspect that destination: {error}"),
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

    pub(crate) fn dismiss_picker(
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

    pub(crate) fn cancel(
        &mut self,
        job_id: Option<u64>,
    ) -> (SaveVideoActionResult, Vec<SaveVideoEvent>) {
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
                let changed = active.control.cancel();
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

    pub(crate) fn poll(&mut self, private_at_completion: bool) -> Vec<SaveVideoEvent> {
        let state = std::mem::replace(&mut self.state, SaveJobState::Idle);
        match state {
            SaveJobState::Idle => Vec::new(),
            SaveJobState::AwaitingDestination(prepared) => {
                self.state = SaveJobState::AwaitingDestination(prepared);
                Vec::new()
            }
            SaveJobState::Downloading(mut active) => {
                let drained: Vec<MediaDownloadEvent> = {
                    let mut queue = active
                        .events
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    queue.drain(..).collect()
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
                                let finalizing = percent == Some(100) && !active.is_direct;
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

                if let Some(worker) = active.worker.take()
                    && worker.thread().id() != thread::current().id()
                {
                    let _ = worker.join();
                }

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
                        let mut snapshot = active.snapshot;
                        snapshot.media = SaveMediaPlan::ReadyCache {
                            source: media.path.clone(),
                            extension: media.extension.clone(),
                        };
                        let prepared = PreparedJob {
                            job_id,
                            snapshot,
                            source_guard: active.source_guard.take(),
                            from_cache: false,
                        };
                        let chosen_extension =
                            active.target.extension().and_then(|ext| ext.to_str());
                        if !chosen_extension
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
                        CopyEvent::Terminal(result) => terminal = Some(result),
                    }
                }

                if let Some(result) = terminal {
                    if let Some(worker) = active.worker.take()
                        && worker.thread().id() != thread::current().id()
                    {
                        let _ = worker.join();
                    }
                    let job_id = active.job_id;
                    match result {
                        Ok(saved) => {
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
                        Err(SaveExportError::Cancelled) => {
                            drop(active);
                            out.push(SaveVideoEvent::Canceled {
                                job_id,
                                message: "Save canceled".to_owned(),
                            });
                        }
                        Err(SaveExportError::DestinationExists) => {
                            let prepared = PreparedJob {
                                job_id,
                                snapshot: active.snapshot,
                                source_guard: active.source_guard.take(),
                                from_cache: active.from_cache,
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
                                message: "A file appeared there; choose another name".to_owned(),
                                suggested_filename,
                                required_extension,
                            });
                        }
                        Err(error) => {
                            eprintln!("Save video copy failed: {error}");
                            drop(active);
                            out.push(SaveVideoEvent::Failed {
                                job_id,
                                message: error.user_message().to_owned(),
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
    pub(crate) fn view(&self, current_online_url: Option<&str>, is_private: bool) -> SaveVideoView {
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

    pub(crate) fn shutdown(&mut self) {
        self.closing = true;
        match std::mem::replace(&mut self.state, SaveJobState::Idle) {
            SaveJobState::Idle | SaveJobState::AwaitingDestination(_) => {}
            SaveJobState::Downloading(mut active) => {
                active.control.cancel();
                if let Some(worker) = active.worker.take()
                    && worker.thread().id() != thread::current().id()
                {
                    let _ = worker.join();
                }
                drop(active);
            }
            SaveJobState::Copying(mut active) => {
                active.cancellation.cancel();
                if let Some(worker) = active.worker.take()
                    && worker.thread().id() != thread::current().id()
                {
                    let deadline = Instant::now() + COPY_SHUTDOWN_GRACE;
                    while !worker.is_finished() && Instant::now() < deadline {
                        thread::sleep(Duration::from_millis(10));
                    }
                    if worker.is_finished() {
                        let _ = worker.join();
                    }
                }
                drop(active);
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
        prepared: PreparedJob,
        target: PathBuf,
        parent_directory: PathBuf,
        yt_dlp_executable: Option<PathBuf>,
    ) -> Result<SaveVideoEvent, String> {
        let is_direct = matches!(
            prepared.snapshot.media,
            SaveMediaPlan::DownloadDirect { .. }
        );
        let extractor_bin = if is_direct {
            None
        } else {
            let Some(executable) = yt_dlp_executable else {
                return Err(
                    "yt-dlp is required to save this video. Install yt-dlp and try again."
                        .to_owned(),
                );
            };
            Some(executable)
        };

        let staging = tempfile::Builder::new()
            .prefix(".ok-player-save-download-")
            .tempdir_in(&parent_directory)
            .map_err(|error| format!("Could not prepare the destination folder: {error}"))?;
        let download_target = DownloadTarget::new(staging.path(), "media")
            .map_err(|error| format!("Could not prepare the video download: {error}"))?;
        let container = if is_direct {
            DownloadContainer::Preserve
        } else {
            DownloadContainer::Matroska
        };
        let mut request = MediaDownloadRequest::public_vod(
            prepared.snapshot.original_url.clone(),
            download_target,
            DownloadPurpose::UserSave,
            container,
            EXPLICIT_SAVE_MAX_BYTES,
        )
        .map_err(|error| format!("This video cannot be saved: {error}"))?;
        request.format_selector = prepared.snapshot.format_selector.clone();

        let job_id = prepared.job_id;
        let dl_job_id = DownloadJobId(job_id);
        let control = Arc::new(DownloadControl::default());
        let worker_control = Arc::clone(&control);
        let events = Arc::new(Mutex::new(VecDeque::new()));
        let worker_events = Arc::clone(&events);
        let notify = Arc::clone(&self.notify);

        let worker = thread::Builder::new()
            .name(format!("okp-save-video-dl-{job_id}"))
            .spawn(move || {
                let outcome = if let Some(executable) = extractor_bin {
                    run_yt_dlp_download(
                        dl_job_id,
                        &request,
                        &executable,
                        &worker_control,
                        &worker_events,
                        &notify,
                    )
                } else {
                    replay_cache::download_direct_http_media(
                        &request,
                        dl_job_id,
                        &worker_control.cancelled,
                        &mut |progress| {
                            push_event(
                                &worker_events,
                                &notify,
                                MediaDownloadEvent::Progress(progress),
                            );
                        },
                    )
                };
                push_event(
                    &worker_events,
                    &notify,
                    MediaDownloadEvent::Terminal {
                        job_id: dl_job_id,
                        outcome,
                    },
                );
            })
            .map_err(|error| format!("Could not start the video download worker: {error}"))?;

        let stage_label = SaveProgressStage::Downloading { percent: None }.label();
        let active = ActiveDownloadJob {
            job_id,
            snapshot: prepared.snapshot,
            source_guard: Some(Arc::new(SaveSourceGuard::DownloadStaging {
                _directory: staging,
            })),
            target,
            is_direct,
            control,
            events,
            worker: Some(worker),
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

    fn start_copy(
        &mut self,
        prepared: PreparedJob,
        request: SaveExportRequest,
    ) -> Result<SaveVideoEvent, (String, PreparedJob)> {
        let (sender, receiver) = mpsc::channel();
        let cancellation = SaveExportCancellation::default();
        let worker_cancellation = cancellation.clone();
        let source_guard = prepared.source_guard.clone();
        let notify = Arc::clone(&self.notify);
        let target = request.target.clone();
        let job_id = prepared.job_id;

        let worker = match thread::Builder::new()
            .name(format!("okp-save-video-copy-{job_id}"))
            .spawn(move || {
                let _source_guard = source_guard;
                let progress_sender = sender.clone();
                let progress_notify = Arc::clone(&notify);
                let result = export_saved_video(request, &worker_cancellation, move |progress| {
                    let _ = progress_sender.send(CopyEvent::Progress(progress));
                    progress_notify();
                });
                let _ = sender.send(CopyEvent::Terminal(result));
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

impl ActiveDownloadJob {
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
