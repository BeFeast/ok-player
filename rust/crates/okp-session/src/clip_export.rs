//! Portable clip export coordinator and background FFmpeg worker for [`crate::Session`].
//!
//! All eligibility, range parsing, destination validation, exclusive sibling
//! staging, process-group cancellation, live progress parsing, and actual-duration
//! verification live here and in [`okp_core::clip_export`]. Native shells only
//! present the sheet, native save picker, progress, and errors.
//!
//! A shell that drives its own engine (the Linux GTK shell) holds a
//! [`SessionClipExport`] of its own and describes the loaded media with a
//! [`ClipExportSource`]; the session builds the same description from its snapshot.

use std::collections::VecDeque;
use std::fs;
use std::io::{self, BufRead, BufReader, Read};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use okp_core::ab_loop::AbLoopPoints;
use okp_core::clip_export::{
    self, ClipExportFormat, ClipExportLimits, ClipExportSelection, ClipExportSourceEligibility,
    ClipExportSourceKind, ClipExportTooling, ClipExporterConfig, ClipExporterMode,
};
pub use okp_core::clip_export::{ClipEdits, ClipExportAudio, ClipFrameSteps};
use okp_core::jellyfin::{self, ClipSource};
use serde::{Deserialize, Serialize};
use tempfile::TempPath;

use crate::clip_stream::{self, ClipStream};
use crate::protocol::{SessionSnapshot, SourceKind, Status};

/// Called from the export worker whenever it has news for [`SessionClipExport::poll`].
pub type Notify = Arc<dyn Fn() + Send + Sync>;

const PROCESS_POLL_INTERVAL: Duration = Duration::from_millis(20);
const PROCESS_TERM_GRACE: Duration = Duration::from_millis(300);
const MAX_DIAGNOSTIC_BYTES: usize = 16 * 1024;

/// `{"clip_export":{"action":{...}}}` inside a command envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ClipExportAction {
    /// Configure how `ffmpeg` is discovered or overridden for this session.
    Configure {
        mode: ClipExporterMode,
        #[serde(default)]
        executable: Option<String>,
    },
    /// Start exporting `[start_seconds, end_seconds]` of the active local source.
    Start {
        start_seconds: f64,
        end_seconds: f64,
        format: ClipExportFormat,
        destination: String,
    },
    /// Explicit audio selection. The original start command stays wire-compatible.
    StartWithAudio {
        start_seconds: f64,
        end_seconds: f64,
        format: ClipExportFormat,
        destination: String,
        audio: ClipExportAudio,
    },
    /// A native save picker can outlive the media for which it opened.
    StartForSource {
        source_generation: u64,
        start_seconds: f64,
        end_seconds: f64,
        format: ClipExportFormat,
        destination: String,
        audio: ClipExportAudio,
    },
    /// Render an edited MP4 or compare both versions of frame A.
    Render(ClipRenderRequest),
    /// Cooperatively cancel the running export job and remove its owned partial.
    Cancel {},
    /// Clear a finished, cancelled, or failed job summary back to idle.
    Dismiss {},
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipRenderRequest {
    pub source_generation: u64,
    pub start_seconds: f64,
    pub end_seconds: f64,
    pub edits: ClipEdits,
    pub output: ClipRenderOutput,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ClipRenderOutput {
    Preview {},
    File {
        destination: String,
        audio: ClipExportAudio,
    },
}

/// Answer to a `clip_export` command inside `{"result":{"clip_export":{"result":{...}}}}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ClipExportActionResult {
    Configured {},
    Started {
        job_id: u64,
        destination: String,
        requested_duration_seconds: f64,
    },
    PreviewStarted {
        job_id: u64,
    },
    Cancelling {
        job_id: u64,
    },
    Dismissed {},
    Rejected {
        reason: String,
    },
}

/// Lifecycle state of the session's clip export job.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipExportJobState {
    #[default]
    Idle,
    Running,
    Cancelling,
    Completed,
    Cancelled,
    Failed,
}

impl ClipExportJobState {
    #[must_use]
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::Cancelling)
    }
}

/// Projected state of the current or most recent clip export job.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipExportJobView {
    pub state: ClipExportJobState,
    pub job_id: Option<u64>,
    pub format: Option<ClipExportFormat>,
    pub destination: Option<String>,
    pub requested_start_seconds: Option<f64>,
    pub requested_end_seconds: Option<f64>,
    pub requested_duration_seconds: Option<f64>,
    pub actual_duration_seconds: Option<f64>,
    pub output_bytes: Option<u64>,
    pub progress_fraction: Option<f64>,
    pub progress_percent: Option<u8>,
    pub status_label: String,
    pub detail_message: Option<String>,
    pub can_cancel: bool,
}

/// Scoped clip export projection returned by `Query::ClipExport`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipExportView {
    pub source_eligible: bool,
    pub source_reason: Option<String>,
    pub ffmpeg_available: bool,
    pub source_title: Option<String>,
    pub source_duration: Option<f64>,
    pub ab_loop_start: Option<f64>,
    pub ab_loop_end: Option<f64>,
    pub default_start: Option<f64>,
    pub default_end: Option<f64>,
    pub default_start_label: String,
    pub default_end_label: String,
    pub evaluated_start_seconds: Option<f64>,
    pub evaluated_end_seconds: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluated_start_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluated_end_label: Option<String>,
    pub range_ready: bool,
    pub range_reason: String,
    pub requested_duration_seconds: Option<f64>,
    pub requested_duration_label: Option<String>,
    pub suggested_filename: String,
    pub format: ClipExportFormat,
    pub job: ClipExportJobView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_generation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_steps: Option<ClipFrameSteps>,
    /// A worker-owned preview. Valid until dismissal or the next job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_path: Option<String>,
}

impl ClipExportView {
    pub(crate) fn with_editor(mut self, generation: u64, fps: Option<f64>) -> Self {
        self.source_generation = Some(generation);
        self.frame_steps = ClipFrameSteps::project(
            self.evaluated_start_seconds,
            self.evaluated_end_seconds,
            self.source_duration,
            fps,
        );
        self
    }
}

/// What a clip export needs to know about the loaded media.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClipExportSource {
    /// The local file being played, if the media is a local file.
    pub local_path: Option<PathBuf>,
    /// Online location. A live Jellyfin reader can grant export of a verified original.
    pub url: Option<String>,
    /// Where the player reads an online video from, when a clip can be cut from it.
    pub stream: Option<ClipStream>,
    /// Why a clip cannot be cut from this online source, when that is known.
    pub refusal: Option<&'static str>,
    /// The media has loaded (playing, paused or ended), so its duration is known.
    pub loaded: bool,
    pub duration: Option<f64>,
    /// The playback position, used for the default range when no A–B loop is set.
    pub position: Option<f64>,
    /// The title the player shows, if any; the file name stands in otherwise.
    pub title: Option<String>,
}

impl ClipExportSource {
    /// The session's loaded media as a clip export source.
    #[must_use]
    pub fn from_snapshot(snapshot: &SessionSnapshot) -> Self {
        let loaded = matches!(
            snapshot.status,
            Status::Playing | Status::Paused | Status::Ended
        );
        let (local_path, url) = match snapshot.source.as_ref() {
            None => (None, None),
            Some(source) => match source.kind {
                SourceKind::Local => (source.local_path(), None),
                SourceKind::Url => (None, Some(source.location.clone())),
            },
        };
        Self {
            local_path,
            url,
            stream: None,
            refusal: None,
            loaded,
            duration: snapshot.duration,
            position: snapshot.time_pos,
            title: snapshot.title.clone(),
        }
    }
}

#[derive(Default)]
struct ExportControl {
    cancelled: AtomicBool,
    #[cfg(unix)]
    process_group: Mutex<Option<libc::pid_t>>,
}

impl ExportControl {
    fn cancel(&self) -> bool {
        if self.cancelled.swap(true, Ordering::AcqRel) {
            return false;
        }
        #[cfg(unix)]
        self.signal_process_group(libc::SIGTERM);
        true
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    #[cfg(unix)]
    fn register_pid(&self, pid: u32) -> io::Result<()> {
        let pid = libc::pid_t::try_from(pid)
            .map_err(|_| io::Error::other("child process id is outside pid_t range"))?;
        *self
            .process_group
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(pid);
        if self.is_cancelled() {
            self.signal_process_group(libc::SIGTERM);
        }
        Ok(())
    }

    #[cfg(unix)]
    fn clear_pid(&self, pid: u32) {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return;
        };
        let mut active = self
            .process_group
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *active == Some(pid) {
            *active = None;
        }
    }

    #[cfg(unix)]
    fn signal_process_group(&self, signal: libc::c_int) {
        let active = self
            .process_group
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(pid) = *active {
            // SAFETY: child starts its own process group (`process_group(0)`), so
            // `-pid` targets only this export job's process tree while locked.
            unsafe {
                libc::kill(-pid, signal);
            }
        }
    }
}

enum WorkerUpdate {
    Progress {
        job_id: u64,
        fraction: Option<f64>,
        percent: Option<u8>,
        status_label: String,
    },
    PreviewReady {
        job_id: u64,
        image: TempPath,
    },
    Completed {
        job_id: u64,
        actual_duration_seconds: f64,
        output_bytes: u64,
    },
    Cancelled {
        job_id: u64,
    },
    Failed {
        job_id: u64,
        message: String,
    },
}

struct ActiveExportJob {
    job_id: u64,
    control: Arc<ExportControl>,
    worker: Option<JoinHandle<()>>,
}

/// What [`SessionClipExport::poll`] found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ClipExportPoll {
    /// The job view changed; query the view again.
    pub changed: bool,
    /// One-line notices to show the user, oldest first.
    pub notices: Vec<String>,
}

/// Clip export runtime: FFmpeg config, single active job, cancellation, staging
/// cleanup, and view projection. The session owns one; a shell that drives its own
/// engine owns another and polls it (`notify` wakes the shell, or it polls on a timer).
pub struct SessionClipExport {
    config: ClipExporterConfig,
    next_job_id: u64,
    active: Option<ActiveExportJob>,
    job_view: ClipExportJobView,
    preview: Option<TempPath>,
    inbox: Arc<Mutex<VecDeque<WorkerUpdate>>>,
    notify: Notify,
}

impl SessionClipExport {
    #[must_use]
    pub fn new(notify: Notify) -> Self {
        Self {
            config: ClipExporterConfig::default(),
            next_job_id: 1,
            active: None,
            job_view: ClipExportJobView::default(),
            preview: None,
            inbox: Arc::new(Mutex::new(VecDeque::new())),
            notify,
        }
    }

    pub fn configure(
        &mut self,
        mode: ClipExporterMode,
        executable: Option<String>,
    ) -> ClipExportActionResult {
        let executable = executable
            .map(|path| path.trim().to_owned())
            .filter(|path| !path.is_empty())
            .map(PathBuf::from);
        if mode == ClipExporterMode::Executable && executable.is_none() {
            return ClipExportActionResult::Rejected {
                reason: "Executable mode requires a non-empty ffmpeg path.".to_owned(),
            };
        }
        self.config = ClipExporterConfig {
            mode,
            executable: if mode == ClipExporterMode::Executable {
                executable
            } else {
                None
            },
        };
        ClipExportActionResult::Configured {}
    }

    /// The dialog's projection for `source`: the A–B loop or the playback position gives
    /// the default range; `start_text` and `end_text`, when both are given, are what the
    /// user typed.
    #[must_use]
    pub fn view(
        &self,
        source: &ClipExportSource,
        ab_loop: AbLoopPoints,
        start_text: Option<&str>,
        end_text: Option<&str>,
        format: Option<ClipExportFormat>,
    ) -> ClipExportView {
        let format = format.unwrap_or_default();
        let limits = ClipExportLimits::default();
        let ffmpeg_available = clip_export::discover_ffmpeg(&self.config).is_some();
        let tooling = if ffmpeg_available {
            ClipExportTooling::Available
        } else {
            ClipExportTooling::MissingFfmpeg
        };

        let source_kind = source_kind_for(source);
        let source_eligibility =
            clip_export::evaluate_source_eligibility(source_kind, tooling, limits);
        let duration = source
            .duration
            .filter(|value| value.is_finite() && *value > 0.0);
        let clean_ab = ab_loop.sanitized();
        let default_pair =
            clip_export::default_range(clean_ab.a, clean_ab.b, source.position, duration, limits);
        let default_start = default_pair.map(|(start, _)| start);
        let default_end = default_pair.map(|(_, end)| end);
        let default_start_label = default_start
            .map(clip_export::format_editable_time)
            .unwrap_or_else(|| "00:00".to_owned());
        let default_end_label = default_end
            .map(clip_export::format_editable_time)
            .unwrap_or_else(|| "00:00".to_owned());

        let (evaluated_start, evaluated_end, validation) = match (start_text, end_text) {
            (Some(start_raw), Some(end_raw)) => {
                clip_export::evaluate_range_text(source_eligibility, start_raw, end_raw, limits)
            }
            _ => {
                let validation = clip_export::evaluate_range(
                    source_eligibility,
                    default_start,
                    default_end,
                    limits,
                );
                (default_start, default_end, validation)
            }
        };

        let selection = validation.selection();
        let requested_duration_seconds = selection.map(ClipExportSelection::duration_seconds);
        let requested_duration_label =
            requested_duration_seconds.map(clip_export::format_duration_summary);
        let busy = self.job_view.state.is_active();
        let range_ready = validation.is_ready() && !busy;
        let range_reason = if busy {
            self.job_view.status_label.clone()
        } else {
            validation.reason()
        };

        let title = source_display_title(source);
        let suggested_filename = clip_export::suggested_clip_filename(
            title.as_deref().unwrap_or("clip"),
            selection,
            format,
        );

        ClipExportView {
            source_eligible: source_eligibility.is_eligible(),
            source_reason: if matches!(
                source_eligibility,
                ClipExportSourceEligibility::UnsupportedNetworkSource
            ) && source.url.as_deref().is_some_and(jellyfin::is_direct_play)
            {
                source
                    .url
                    .as_deref()
                    .map(|url| ClipSource::unavailable_reason(url).into())
            } else if let Some(refusal) = source.refusal.filter(|_| source.local_path.is_none()) {
                Some(refusal.to_owned())
            } else {
                source_eligibility.reason()
            },
            ffmpeg_available,
            source_title: title,
            source_duration: duration,
            ab_loop_start: clean_ab.a,
            ab_loop_end: clean_ab.b,
            default_start,
            default_end,
            default_start_label,
            default_end_label,
            evaluated_start_seconds: evaluated_start,
            evaluated_end_seconds: evaluated_end,
            evaluated_start_label: evaluated_start.map(clip_export::format_editable_time),
            evaluated_end_label: evaluated_end.map(clip_export::format_editable_time),
            range_ready,
            range_reason,
            requested_duration_seconds,
            requested_duration_label,
            suggested_filename,
            format,
            job: self.job_view.clone(),
            source_generation: None,
            frame_steps: None,
            preview_path: self
                .preview
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
        }
    }

    /// The current or most recent job, as [`ClipExportView::job`] reports it.
    #[must_use]
    pub fn job(&self) -> &ClipExportJobView {
        &self.job_view
    }

    /// Start exporting `[start_seconds, end_seconds]` of `source` to `destination`.
    pub fn start(
        &mut self,
        source: &ClipExportSource,
        start_seconds: f64,
        end_seconds: f64,
        format: ClipExportFormat,
        destination: &str,
    ) -> ClipExportActionResult {
        self.start_with_audio(
            source,
            start_seconds,
            end_seconds,
            format,
            destination,
            ClipExportAudio::Original,
        )
    }

    /// Snapshot the audio choice with the interval before launching FFmpeg.
    pub fn start_with_audio(
        &mut self,
        source: &ClipExportSource,
        start_seconds: f64,
        end_seconds: f64,
        format: ClipExportFormat,
        destination: &str,
        audio: ClipExportAudio,
    ) -> ClipExportActionResult {
        self.launch(
            source,
            ClipExportSelection {
                start_seconds,
                end_seconds,
            },
            format,
            Some(destination),
            audio,
            None,
        )
    }

    pub(crate) fn render(
        &mut self,
        source: &ClipExportSource,
        generation: u64,
        request: &ClipRenderRequest,
    ) -> ClipExportActionResult {
        if request.source_generation != generation {
            return ClipExportActionResult::Rejected {
                reason: "Media changed. Reopen Export Clip.".into(),
            };
        }
        if let Err(reason) = request.edits.validate() {
            return ClipExportActionResult::Rejected {
                reason: reason.into(),
            };
        }
        let (destination, audio) = match &request.output {
            ClipRenderOutput::File { destination, audio } => (Some(destination.as_str()), *audio),
            ClipRenderOutput::Preview {} => (None, ClipExportAudio::Muted),
        };
        self.launch(
            source,
            ClipExportSelection {
                start_seconds: request.start_seconds,
                end_seconds: request.end_seconds,
            },
            ClipExportFormat::VideoClip,
            destination,
            audio,
            Some(request.edits.clone()),
        )
    }

    fn launch(
        &mut self,
        source: &ClipExportSource,
        interval: ClipExportSelection,
        format: ClipExportFormat,
        destination: Option<&str>,
        audio: ClipExportAudio,
        edits: Option<ClipEdits>,
    ) -> ClipExportActionResult {
        let ClipExportSelection {
            start_seconds,
            end_seconds,
        } = interval;
        if self.active.is_some() || self.job_view.state.is_active() {
            return ClipExportActionResult::Rejected {
                reason: "A clip export is already in progress.".to_owned(),
            };
        }

        let Some(ffmpeg_path) = clip_export::discover_ffmpeg(&self.config) else {
            return ClipExportActionResult::Rejected {
                reason: ClipExportSourceEligibility::MissingTooling
                    .reason()
                    .unwrap_or_else(|| "FFmpeg is required to export clips.".to_owned()),
            };
        };

        let limits = ClipExportLimits::default();
        let source_eligibility = clip_export::evaluate_source_eligibility(
            source_kind_for(source),
            ClipExportTooling::Available,
            limits,
        );
        let validation = clip_export::evaluate_range(
            source_eligibility,
            Some(start_seconds),
            Some(end_seconds),
            limits,
        );
        let Some(selection) = validation.selection() else {
            return ClipExportActionResult::Rejected {
                reason: validation.reason(),
            };
        };

        // Only pass a local path to FFmpeg. Even a comparison has its own
        // temporary file and never consumes the playback reader's cursor.
        let (source_path, remote) = if let Some(path) = source.local_path.clone() {
            (path, None)
        } else {
            let Some(movie) = source
                .url
                .as_deref()
                .and_then(ClipSource::current)
                .map(RemoteSource::Jellyfin)
                .or_else(|| source.stream.clone().map(RemoteSource::Stream))
            else {
                return ClipExportActionResult::Rejected {
                    reason: "Playback changed. Reopen Export Clip.".into(),
                };
            };
            let Ok(file) = tempfile::Builder::new().prefix("clip-source-").tempfile() else {
                return ClipExportActionResult::Rejected {
                    reason: "Could not create temporary storage for the clip.".into(),
                };
            };
            (file.path().to_owned(), Some((movie, file)))
        };

        let dest_path = destination.map(|name| PathBuf::from(name.trim()));
        let staging_file = if let Some(dest) = dest_path.as_deref() {
            if let Err(error) = clip_export::validate_destination(&source_path, dest, format) {
                return ClipExportActionResult::Rejected {
                    reason: error.to_string(),
                };
            }
            let (prefix, suffix) = clip_export::staging_file_parts(dest, format);
            tempfile::Builder::new()
                .prefix(&prefix)
                .suffix(&suffix)
                .tempfile_in(dest.parent().expect("validated destination has a parent"))
        } else {
            tempfile::Builder::new()
                .prefix("clip-comparison-")
                .suffix(".png")
                .tempfile()
        };
        let staging_file = match staging_file {
            Ok(file) => file,
            Err(error) => {
                return ClipExportActionResult::Rejected {
                    reason: format!("Could not prepare destination folder: {error}"),
                };
            }
        };
        let staging_path = staging_file.into_temp_path();

        let job_id = self.next_job_id;
        self.next_job_id = self.next_job_id.wrapping_add(1).max(1);
        let requested_duration = selection.duration_seconds();
        let plan = ExportPlan {
            source: source_path,
            remote,
            transport_origin: None,
            selection,
            format,
            audio,
            edits,
        };
        let control = Arc::new(ExportControl::default());
        let worker_control = Arc::clone(&control);
        let inbox = Arc::clone(&self.inbox);
        let notify = Arc::clone(&self.notify);
        let dest_for_worker = dest_path.clone();

        let spawn_result = thread::Builder::new()
            .name(format!("okp-clip-export-{job_id}"))
            .spawn(move || {
                run_export_worker(
                    job_id,
                    ffmpeg_path,
                    plan,
                    staging_path,
                    dest_for_worker,
                    worker_control,
                    inbox,
                    notify,
                );
            });

        let worker = match spawn_result {
            Ok(handle) => handle,
            Err(error) => {
                return ClipExportActionResult::Rejected {
                    reason: format!("Could not start clip export worker: {error}"),
                };
            }
        };

        let dest_string = dest_path.map(|path| path.to_string_lossy().into_owned());
        self.preview = None;
        self.active = Some(ActiveExportJob {
            job_id,
            control,
            worker: Some(worker),
        });
        self.job_view = ClipExportJobView {
            state: ClipExportJobState::Running,
            job_id: Some(job_id),
            format: Some(format),
            destination: dest_string.clone(),
            requested_start_seconds: Some(selection.start_seconds),
            requested_end_seconds: Some(selection.end_seconds),
            requested_duration_seconds: Some(requested_duration),
            actual_duration_seconds: None,
            output_bytes: None,
            progress_fraction: destination.map(|_| 0.0),
            progress_percent: destination.map(|_| 0),
            status_label: if destination.is_none() {
                "Preparing comparison…"
            } else {
                "Exporting clip…"
            }
            .to_owned(),
            detail_message: None,
            can_cancel: true,
        };

        match dest_string {
            Some(destination) => ClipExportActionResult::Started {
                job_id,
                destination,
                requested_duration_seconds: requested_duration,
            },
            None => ClipExportActionResult::PreviewStarted { job_id },
        }
    }

    pub fn cancel(&mut self) -> ClipExportActionResult {
        let Some(active) = self.active.as_ref() else {
            return ClipExportActionResult::Rejected {
                reason: "No clip export is running.".to_owned(),
            };
        };
        let job_id = active.job_id;
        active.control.cancel();
        self.job_view.state = ClipExportJobState::Cancelling;
        self.job_view.status_label = if self.job_view.destination.is_none() {
            "Canceling preview…"
        } else {
            "Canceling export…"
        }
        .to_owned();
        self.job_view.can_cancel = false;
        ClipExportActionResult::Cancelling { job_id }
    }

    pub fn dismiss(&mut self) -> ClipExportActionResult {
        if self.active.is_some() || self.job_view.state.is_active() {
            return ClipExportActionResult::Rejected {
                reason: "Cancel the running export before dismissing it.".to_owned(),
            };
        }
        self.preview = None;
        self.job_view = ClipExportJobView::default();
        ClipExportActionResult::Dismissed {}
    }

    /// Apply what the worker reported since the last poll.
    pub fn poll(&mut self) -> ClipExportPoll {
        let updates: Vec<WorkerUpdate> = {
            let mut inbox = self
                .inbox
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inbox.drain(..).collect()
        };
        if updates.is_empty() {
            return ClipExportPoll::default();
        }

        let mut changed = false;
        let mut notices = Vec::new();
        for update in updates {
            match update {
                WorkerUpdate::Progress {
                    job_id,
                    fraction,
                    percent,
                    status_label,
                } => {
                    if self.job_view.job_id == Some(job_id)
                        && self.job_view.state == ClipExportJobState::Running
                    {
                        self.job_view.progress_fraction = fraction;
                        self.job_view.progress_percent = percent;
                        self.job_view.status_label = status_label;
                        changed = true;
                    }
                }
                WorkerUpdate::PreviewReady { job_id, image } => {
                    if self.job_view.job_id == Some(job_id) {
                        self.preview = Some(image);
                        self.job_view.state = ClipExportJobState::Completed;
                        self.job_view.can_cancel = false;
                        self.job_view.progress_fraction = None;
                        self.job_view.progress_percent = None;
                        self.job_view.status_label = "Comparison ready".to_owned();
                        self.join_active_if(job_id);
                        changed = true;
                    }
                }
                WorkerUpdate::Completed {
                    job_id,
                    actual_duration_seconds,
                    output_bytes,
                } => {
                    if self.job_view.job_id == Some(job_id) {
                        let requested = self
                            .job_view
                            .requested_duration_seconds
                            .unwrap_or(actual_duration_seconds);
                        self.job_view.state = ClipExportJobState::Completed;
                        self.job_view.actual_duration_seconds = Some(actual_duration_seconds);
                        self.job_view.output_bytes = Some(output_bytes);
                        self.job_view.progress_fraction = Some(1.0);
                        self.job_view.progress_percent = Some(100);
                        self.job_view.can_cancel = false;
                        self.job_view.status_label = format!(
                            "Exported {} clip",
                            clip_export::format_duration_summary(actual_duration_seconds)
                        );
                        self.job_view.detail_message = Some(format!(
                            "Actual duration {actual_duration_seconds:.2} s (requested {requested:.2} s)"
                        ));
                        notices.push(format!(
                            "Exported clip ({})",
                            clip_export::format_duration_summary(actual_duration_seconds)
                        ));
                        self.join_active_if(job_id);
                        changed = true;
                    }
                }
                WorkerUpdate::Cancelled { job_id } => {
                    if self.job_view.job_id == Some(job_id) {
                        self.job_view.state = ClipExportJobState::Cancelled;
                        self.job_view.progress_fraction = None;
                        self.job_view.progress_percent = None;
                        self.job_view.can_cancel = false;
                        if self.job_view.destination.is_none() {
                            self.job_view.status_label = "Preview canceled".to_owned();
                        } else {
                            self.job_view.status_label = "Export canceled".to_owned();
                            self.job_view.detail_message = Some(
                                "Partial output removed; original media unchanged.".to_owned(),
                            );
                            notices.push("Clip export canceled".to_owned());
                        }
                        self.join_active_if(job_id);
                        changed = true;
                    }
                }
                WorkerUpdate::Failed { job_id, message } => {
                    if self.job_view.job_id == Some(job_id) {
                        self.job_view.state = ClipExportJobState::Failed;
                        self.job_view.progress_fraction = None;
                        self.job_view.progress_percent = None;
                        self.job_view.can_cancel = false;
                        self.job_view.status_label = if self.job_view.destination.is_none() {
                            "Preview failed"
                        } else {
                            notices.push("Clip export failed".to_owned());
                            "Clip export failed"
                        }
                        .to_owned();
                        self.job_view.detail_message = Some(message);
                        self.join_active_if(job_id);
                        changed = true;
                    }
                }
            }
        }

        ClipExportPoll { changed, notices }
    }

    /// Cancel a running job and wait for its worker; its partial output is removed.
    pub fn shutdown(&mut self) {
        self.preview = None;
        if let Some(mut active) = self.active.take() {
            active.control.cancel();
            if let Some(handle) = active.worker.take() {
                let _ = handle.join();
            }
        }
    }

    fn join_active_if(&mut self, job_id: u64) {
        if self.active.as_ref().is_some_and(|job| job.job_id == job_id)
            && let Some(mut active) = self.active.take()
            && let Some(handle) = active.worker.take()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for SessionClipExport {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn source_kind_for(source: &ClipExportSource) -> ClipExportSourceKind {
    if source.local_path.is_some()
        || source
            .url
            .as_deref()
            .and_then(ClipSource::current)
            .is_some()
        || source.stream.is_some()
    {
        let duration_seconds = if source.loaded {
            source
                .duration
                .filter(|value| value.is_finite() && *value > 0.0)
        } else {
            None
        };
        ClipExportSourceKind::Local { duration_seconds }
    } else if source.url.is_some() {
        ClipExportSourceKind::Network
    } else {
        ClipExportSourceKind::None
    }
}

fn source_display_title(source: &ClipExportSource) -> Option<String> {
    if let Some(title) = source
        .title
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        // A page title is not a file name: "Me vs. You" has no extension.
        return Some(if source.stream.is_some() {
            title.to_owned()
        } else {
            strip_extension(title)
        });
    }
    if let Some(path) = source.local_path.as_ref() {
        return Some(
            path.file_stem()
                .and_then(|stem| stem.to_str())
                .filter(|stem| !stem.is_empty())
                .unwrap_or("clip")
                .to_owned(),
        );
    }
    if source.url.as_deref().is_some_and(jellyfin::is_direct_play) {
        return Some("Jellyfin".into());
    }
    source.url.clone()
}

fn strip_extension(title: &str) -> String {
    Path::new(title)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.is_empty())
        .unwrap_or(title)
        .to_owned()
}

enum RemoteSource {
    Jellyfin(ClipSource),
    Stream(ClipStream),
}

impl RemoteSource {
    /// The container of the staged local file.
    fn demuxer(&self) -> &'static str {
        match self {
            Self::Jellyfin(movie) => movie.demuxer(),
            Self::Stream(_) => "matroska",
        }
    }

    /// A single online stream may be sound only.
    fn has_video(&self) -> bool {
        match self {
            Self::Jellyfin(_) => true,
            Self::Stream(stream) => stream.has_separate_audio(),
        }
    }

    fn has_audio(&self) -> bool {
        match self {
            Self::Jellyfin(movie) => movie.has_embedded_audio(),
            Self::Stream(stream) => stream.has_separate_audio(),
        }
    }
}

struct ExportPlan {
    source: PathBuf,
    remote: Option<(RemoteSource, tempfile::NamedTempFile)>,
    transport_origin: Option<f64>,
    selection: ClipExportSelection,
    format: ClipExportFormat,
    audio: ClipExportAudio,
    edits: Option<ClipEdits>,
}

impl ExportPlan {
    fn revoked(&self) -> bool {
        self.remote.as_ref().is_some_and(|(movie, _)| match movie {
            RemoteSource::Jellyfin(movie) => !movie.is_current(),
            // Its addresses stay valid after the player moves on.
            RemoteSource::Stream(_) => false,
        })
    }

    fn local_input(&self, mut args: Vec<String>) -> Vec<String> {
        if let Some((movie, _)) = &self.remote {
            if let Some(origin) = self.transport_origin {
                // A truncated transport excerpt must not silently export an
                // audio-only movie or lose audio known to exist on the server.
                for arg in &mut args {
                    if (arg == "0:v:0?" && movie.has_video())
                        || (arg == "0:a:0?" && movie.has_audio())
                    {
                        arg.pop();
                    }
                }
                // The local TS starts a few GOPs before A. Seek on decoded
                // frames against the original presentation clock. Demuxer
                // seeking can silently skip to the next keyframe in TS.
                let seek = args.iter().position(|s| s == "-ss").expect("clip seek");
                args.splice(seek..seek + 2, ["-copyts".to_owned()]);
                let after = args.iter().position(|s| s == "-i").expect("clip input") + 2;
                let start = origin + self.selection.start_seconds;
                args.splice(after..after, ["-ss".to_owned(), format!("{start:.6}")]);
                // The joined parts of an online video start at its beginning and
                // then jump to the clip. A GIF's constant frame rate would fill
                // that jump with thousands of frames, all held for the palette.
                if matches!(movie, RemoteSource::Stream(_))
                    && let Some(filter) = args.iter_mut().find(|arg| arg.starts_with("fps="))
                {
                    filter.insert_str(0, &format!("trim=start={start:.6},"));
                }
            }
            // Pin the demuxer so an untrusted playlist disguised as a video
            // cannot reach other files or the network.
            let i = args.iter().position(|s| s == "-i").expect("clip input");
            args.splice(
                i..i,
                ["-protocol_whitelist", "file", "-f", movie.demuxer()].map(str::to_owned),
            );
        }
        args
    }

    fn input_color(
        &self,
        ffmpeg: &Path,
        control: &Arc<ExportControl>,
    ) -> Result<Option<clip_export::ClipInputColor>, WorkerError> {
        if self.format != ClipExportFormat::VideoClip {
            return Ok(None);
        }
        let ffprobe = ffmpeg.with_file_name(if cfg!(windows) {
            "ffprobe.exe"
        } else {
            "ffprobe"
        });
        if !ffprobe.is_file() {
            // The basic exporter also ships in configurations with only FFmpeg.
            if self.edits.is_none() {
                return Ok(None);
            }
            return Err(WorkerError::Failed(
                "Editing needs ffprobe next to ffmpeg to verify the source color tags.".into(),
            ));
        }
        let args = self.local_input(clip_export::build_color_probe_args(&self.source));
        let (report, _) = run_probe(&ffprobe, &args, control)?;
        clip_export::inspect_clip_input(&report, self.edits.as_ref())
            .map_err(|reason| WorkerError::Failed(reason.into()))
    }

    fn prepare_input(
        &mut self,
        ffmpeg: &Path,
        preview: bool,
        control: &Arc<ExportControl>,
        progress: impl Fn(String, Option<f64>),
    ) -> Result<Option<clip_export::ClipInputColor>, WorkerError> {
        let Some((remote, file)) = &self.remote else {
            return self.input_color(ffmpeg, control);
        };
        let movie = match remote {
            RemoteSource::Jellyfin(movie) => movie,
            RemoteSource::Stream(stream) => {
                progress("Downloading the selection…".into(), None);
                self.stage_stream(stream, ffmpeg, preview, control)?;
                // Probe before the origin is known: the probe has no seek to move.
                let color = self.input_color(ffmpeg, control)?;
                // The staged packets keep the player's timeline.
                self.transport_origin = Some(0.0);
                return Ok(color);
            }
        };
        let mut out = file.reopen().map_err(|_| {
            WorkerError::Failed("Could not open temporary storage for the clip.".into())
        })?;
        let start = self.selection.start_seconds;
        let end = if preview {
            (start + 1.).min(self.selection.end_seconds)
        } else {
            self.selection.end_seconds
        };
        progress(
            if movie.demuxer() == "mpegts" {
                "Locating the selection in the Jellyfin stream…"
            } else {
                "Reading the Jellyfin file index…"
            }
            .into(),
            None,
        );
        let mut probe = None;
        let transfer = movie.stage_with_progress(
            &mut out,
            start,
            end,
            || control.is_cancelled(),
            || {
                progress("Checking the source format…".into(), None);
                let result = self.input_color(ffmpeg, control);
                let valid = result.is_ok();
                probe = Some(result);
                valid
                    .then_some(())
                    .ok_or("Could not verify the source format.")
            },
            |bytes, total| {
                let mib = 1_048_576.0;
                progress(
                    format!(
                        "Jellyfin · {:.1} / {:.1} MiB",
                        bytes as f64 / mib,
                        total as f64 / mib
                    ),
                    Some(bytes as f64 / total as f64),
                );
            },
        );
        if control.is_cancelled() || !movie.is_current() {
            return Err(WorkerError::Cancelled);
        }
        // Keep the precise format error from the initial probe. No second
        // probe of the completed selection is needed.
        if let Some(Err(error)) = probe {
            return Err(error);
        }
        self.transport_origin = transfer
            .map_err(|message| WorkerError::Failed(message.into()))?
            .transport_origin;
        probe.ok_or_else(|| WorkerError::Failed("Could not verify the source format.".into()))?
    }

    fn stage_stream(
        &self,
        stream: &ClipStream,
        ffmpeg: &Path,
        preview: bool,
        control: &Arc<ExportControl>,
    ) -> Result<(), WorkerError> {
        const FAILED: &str =
            "Could not download this part of the video. Reopen the video and try again.";
        let start = self.selection.start_seconds;
        let end = if preview {
            (start + 1.).min(self.selection.end_seconds)
        } else {
            self.selection.end_seconds
        };
        let failed = || WorkerError::Failed(FAILED.into());
        let (args, inputs) = stream
            .stage_args(start, end, &self.source, &|| control.is_cancelled())
            .map_err(|error| match error.kind() {
                _ if control.is_cancelled() => WorkerError::Cancelled,
                io::ErrorKind::Unsupported => WorkerError::Failed(clip_stream::PLAYLIST.into()),
                io::ErrorKind::StorageFull => {
                    WorkerError::Failed("Not enough space to prepare the clip.".into())
                }
                _ => failed(),
            })?;
        // The user gets one message for every way a download can break.
        run_probe(ffmpeg, &args, control).map_err(|error| match error {
            WorkerError::Cancelled => WorkerError::Cancelled,
            WorkerError::Failed(_) => failed(),
        })?;
        if inputs.are_complete() {
            Ok(())
        } else {
            Err(failed())
        }
    }

    fn encode(
        &self,
        input: Option<clip_export::ClipInputColor>,
        ffmpeg: &Path,
        staged: &Path,
        preview: bool,
        control: &Arc<ExportControl>,
        on_progress: impl FnMut(Option<f64>, Option<u8>) + Send + 'static,
    ) -> Result<(), WorkerError> {
        let duration = self.selection.duration_seconds();
        let Some(input) = input else {
            let args = clip_export::build_encode_args_with_audio(
                &self.source,
                self.selection,
                self.format,
                self.audio,
                staged,
            );
            return run_ffmpeg_encode(
                ffmpeg,
                &self.local_input(args),
                None,
                duration,
                control,
                on_progress,
            );
        };
        // A custom LUT changes the child working directory. Resolve every other path
        // against the parent first and never let a file name become an FFmpeg option.
        let absolute = |path: &Path| {
            std::path::absolute(path)
                .ok()
                .filter(|p| p.to_str().is_some())
                .ok_or_else(|| {
                    WorkerError::Failed("Editing requires valid local file paths.".into())
                })
        };
        let ffmpeg = absolute(ffmpeg)?;
        let source = absolute(&self.source)?;
        let staged = absolute(staged)?;
        let neutral = ClipEdits::NEUTRAL;
        let edits = self.edits.as_ref().unwrap_or(&neutral);
        let lut = edits
            .cube_path
            .as_deref()
            .map(clip_export::stage_cube)
            .transpose()
            .map_err(|reason| WorkerError::Failed(reason.into()))?;
        if control.is_cancelled() {
            return Err(WorkerError::Cancelled);
        }
        let args = if preview {
            clip_export::build_comparison_args(
                &source,
                self.selection.start_seconds,
                &staged,
                edits,
                input,
            )
        } else {
            clip_export::build_edited_args(
                &source,
                self.selection,
                self.audio,
                &staged,
                edits,
                input,
            )
        };
        run_ffmpeg_encode(
            &ffmpeg,
            &self.local_input(args),
            lut.as_ref().map(|dir| dir.path()),
            duration,
            control,
            on_progress,
        )
        .map_err(|error| match error {
            WorkerError::Failed(message) if input.is_hdr() => WorkerError::Failed(format!(
                "HDR to SDR conversion requires FFmpeg with zscale and tonemap. {message}"
            )),
            other => other,
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn run_export_worker(
    job_id: u64,
    ffmpeg_path: PathBuf,
    mut plan: ExportPlan,
    staging_path: TempPath,
    destination: Option<PathBuf>,
    control: Arc<ExportControl>,
    inbox: Arc<Mutex<VecDeque<WorkerUpdate>>>,
    notify: Notify,
) {
    let push = |update: WorkerUpdate| {
        inbox
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back(update);
        notify();
    };

    if control.is_cancelled() {
        drop(staging_path);
        push(WorkerUpdate::Cancelled { job_id });
        return;
    }

    let input = match plan.prepare_input(
        &ffmpeg_path,
        destination.is_none(),
        &control,
        |status_label, fraction| {
            push(WorkerUpdate::Progress {
                job_id,
                fraction,
                percent: fraction.map(|value| (100.0 * value).round() as u8),
                status_label,
            });
        },
    ) {
        Ok(input) => input,
        Err(error) => {
            drop(staging_path);
            push(match error {
                WorkerError::Cancelled => WorkerUpdate::Cancelled { job_id },
                WorkerError::Failed(message) => WorkerUpdate::Failed { job_id, message },
            });
            return;
        }
    };

    if plan.remote.is_some() {
        push(WorkerUpdate::Progress {
            job_id,
            fraction: None,
            percent: None,
            status_label: if destination.is_none() {
                "Rendering preview…"
            } else {
                "Encoding clip…"
            }
            .into(),
        });
    }
    let progress_inbox = Arc::clone(&inbox);
    let progress_notify = Arc::clone(&notify);
    let requested_duration = plan.selection.duration_seconds();
    let encode_outcome = plan.encode(
        input,
        &ffmpeg_path,
        &staging_path,
        destination.is_none(),
        &control,
        move |fraction, percent| {
            let label = match percent {
                Some(pct) => format!("Exporting clip… {pct}%"),
                None => "Exporting clip…".to_owned(),
            };
            progress_inbox
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push_back(WorkerUpdate::Progress {
                    job_id,
                    fraction,
                    percent,
                    status_label: label,
                });
            progress_notify();
        },
    );

    match encode_outcome {
        Ok(()) => {}
        Err(WorkerError::Cancelled) => {
            drop(staging_path);
            push(WorkerUpdate::Cancelled { job_id });
            return;
        }
        Err(WorkerError::Failed(message)) => {
            drop(staging_path);
            push(WorkerUpdate::Failed { job_id, message });
            return;
        }
    }

    if control.is_cancelled() || plan.revoked() {
        drop(staging_path);
        push(WorkerUpdate::Cancelled { job_id });
        return;
    }

    let Some(destination) = destination else {
        if fs::metadata(&staging_path).is_ok_and(|meta| meta.len() > 0) {
            push(WorkerUpdate::PreviewReady {
                job_id,
                image: staging_path,
            });
        } else {
            drop(staging_path);
            push(WorkerUpdate::Failed {
                job_id,
                message: "No frame was available at A.".into(),
            });
        }
        return;
    };

    push(WorkerUpdate::Progress {
        job_id,
        fraction: Some(0.98),
        percent: Some(98),
        status_label: "Verifying clip duration…".to_owned(),
    });

    let probe_args = clip_export::build_probe_args(&staging_path);
    let actual_duration = match run_ffmpeg_probe(&ffmpeg_path, &probe_args, &control) {
        Ok(Some(duration)) => duration,
        Ok(None) => {
            drop(staging_path);
            push(WorkerUpdate::Failed {
                job_id,
                message: "Exported clip could not be verified for actual duration.".to_owned(),
            });
            return;
        }
        Err(WorkerError::Cancelled) => {
            drop(staging_path);
            push(WorkerUpdate::Cancelled { job_id });
            return;
        }
        Err(WorkerError::Failed(message)) => {
            drop(staging_path);
            push(WorkerUpdate::Failed { job_id, message });
            return;
        }
    };

    let verification = clip_export::verify_actual_duration(requested_duration, actual_duration);
    if !verification.within_bounds {
        drop(staging_path);
        push(WorkerUpdate::Failed {
            job_id,
            message: format!(
                "Exported clip duration ({actual_duration:.2} s) did not match requested range ({requested_duration:.2} s)."
            ),
        });
        return;
    }

    let output_bytes = match fs::metadata(&staging_path) {
        Ok(meta) if meta.len() > 0 => meta.len(),
        Ok(_) => {
            drop(staging_path);
            push(WorkerUpdate::Failed {
                job_id,
                message: "Exported clip file was empty.".to_owned(),
            });
            return;
        }
        Err(error) => {
            drop(staging_path);
            push(WorkerUpdate::Failed {
                job_id,
                message: format!("Could not inspect exported clip: {error}"),
            });
            return;
        }
    };

    if control.is_cancelled() || plan.revoked() {
        drop(staging_path);
        push(WorkerUpdate::Cancelled { job_id });
        return;
    }

    match staging_path.persist_noclobber(&destination) {
        Ok(()) => {
            push(WorkerUpdate::Completed {
                job_id,
                actual_duration_seconds: actual_duration,
                output_bytes,
            });
        }
        Err(error) => {
            let message = if error.error.kind() == io::ErrorKind::AlreadyExists {
                "A file already exists at that destination; choose another name.".to_owned()
            } else {
                format!("Could not publish exported clip: {}", error.error)
            };
            drop(error.path);
            push(WorkerUpdate::Failed { job_id, message });
        }
    }
}

enum WorkerError {
    Cancelled,
    Failed(String),
}

fn spawn_ffmpeg(ffmpeg_path: &Path, args: &[String], work_dir: Option<&Path>) -> io::Result<Child> {
    let mut cmd = Command::new(ffmpeg_path);
    if let Some(dir) = work_dir {
        cmd.current_dir(dir);
    }
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    cmd.process_group(0);
    okp_core::process_spawn::spawn(&mut cmd)
}

fn run_ffmpeg_encode(
    ffmpeg_path: &Path,
    args: &[String],
    work_dir: Option<&Path>,
    requested_duration: f64,
    control: &Arc<ExportControl>,
    mut on_progress: impl FnMut(Option<f64>, Option<u8>) + Send + 'static,
) -> Result<(), WorkerError> {
    let mut child = spawn_ffmpeg(ffmpeg_path, args, work_dir)
        .map_err(|error| WorkerError::Failed(format!("Could not start FFmpeg: {error}")))?;
    #[cfg(unix)]
    let pid = child.id();
    #[cfg(unix)]
    if let Err(error) = control.register_pid(pid) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(WorkerError::Failed(error.to_string()));
    }

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let progress_thread = stdout.map(|pipe| {
        thread::spawn(move || {
            let mut reader = BufReader::new(pipe);
            let mut line = String::new();
            let mut last_percent: Option<u8> = None;
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if let Some(sample) =
                            clip_export::parse_progress_line(&line, requested_duration)
                            && sample.percent != last_percent
                        {
                            last_percent = sample.percent;
                            on_progress(sample.fraction, sample.percent);
                        }
                    }
                }
            }
        })
    });

    let stderr_thread = stderr.map(|pipe| thread::spawn(move || read_bounded(pipe)));

    let status = wait_with_cancellation(&mut child, control);
    #[cfg(unix)]
    control.clear_pid(pid);

    if let Some(handle) = progress_thread {
        let _ = handle.join();
    }
    let stderr_text = stderr_thread
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();

    if control.is_cancelled() {
        return Err(WorkerError::Cancelled);
    }

    match status {
        Ok(exit) if exit.success() => Ok(()),
        Ok(exit) => Err(WorkerError::Failed(summarize_ffmpeg_failure(
            &stderr_text,
            exit.code(),
        ))),
        Err(error) => Err(WorkerError::Failed(format!(
            "FFmpeg process error: {error}"
        ))),
    }
}

fn run_ffmpeg_probe(
    ffmpeg_path: &Path,
    args: &[String],
    control: &Arc<ExportControl>,
) -> Result<Option<f64>, WorkerError> {
    let (stdout_text, stderr_text) = run_probe(ffmpeg_path, args, control)?;
    Ok(clip_export::parse_probed_duration(
        &stdout_text,
        &stderr_text,
    ))
}

fn run_probe(
    tool: &Path,
    args: &[String],
    control: &Arc<ExportControl>,
) -> Result<(String, String), WorkerError> {
    let mut child = spawn_ffmpeg(tool, args, None)
        .map_err(|error| WorkerError::Failed(format!("Could not run media probe: {error}")))?;
    #[cfg(unix)]
    let pid = child.id();
    #[cfg(unix)]
    if let Err(error) = control.register_pid(pid) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(WorkerError::Failed(error.to_string()));
    }

    let stdout_thread = child
        .stdout
        .take()
        .map(|pipe| thread::spawn(move || read_bounded(pipe)));
    let stderr_thread = child
        .stderr
        .take()
        .map(|pipe| thread::spawn(move || read_bounded(pipe)));

    let status = wait_with_cancellation(&mut child, control);
    #[cfg(unix)]
    control.clear_pid(pid);

    let stdout_text = stdout_thread
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();
    let stderr_text = stderr_thread
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();

    if control.is_cancelled() {
        return Err(WorkerError::Cancelled);
    }

    match status {
        Ok(exit) if exit.success() => Ok((stdout_text, stderr_text)),
        Ok(exit) => Err(WorkerError::Failed(summarize_ffmpeg_failure(
            &stderr_text,
            exit.code(),
        ))),
        Err(error) => Err(WorkerError::Failed(format!(
            "Failed while verifying clip duration: {error}"
        ))),
    }
}

fn wait_with_cancellation(
    child: &mut Child,
    control: &ExportControl,
) -> io::Result<std::process::ExitStatus> {
    let mut term_sent_at: Option<Instant> = None;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if control.is_cancelled() {
            match term_sent_at {
                None => {
                    #[cfg(unix)]
                    control.signal_process_group(libc::SIGTERM);
                    #[cfg(not(unix))]
                    let _ = child.kill();
                    term_sent_at = Some(Instant::now());
                }
                Some(sent_at) if sent_at.elapsed() >= PROCESS_TERM_GRACE => {
                    #[cfg(unix)]
                    control.signal_process_group(libc::SIGKILL);
                    let _ = child.kill();
                    return child.wait();
                }
                Some(_) => {}
            }
        }
        thread::sleep(PROCESS_POLL_INTERVAL);
    }
}

fn read_bounded(mut pipe: impl Read) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        match pipe.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if buf.len() < MAX_DIAGNOSTIC_BYTES {
                    let take = n.min(MAX_DIAGNOSTIC_BYTES - buf.len());
                    buf.extend_from_slice(&chunk[..take]);
                }
            }
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn summarize_ffmpeg_failure(stderr: &str, exit_code: Option<i32>) -> String {
    if let Some(line) = stderr
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
    {
        return line.chars().take(220).collect();
    }
    match exit_code {
        Some(code) => format!("FFmpeg exited with status {code}."),
        None => "FFmpeg terminated unexpectedly.".to_owned(),
    }
}
