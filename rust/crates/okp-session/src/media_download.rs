//! Shared portable `yt-dlp` subprocess downloader for [`crate::replay_cache`]
//! and [`crate::save_video`], and for shells that drive their own engine
//! ([`MediaDownloadJob`]).
//!
//! The caller owns the staging directory: the worker writes into it, keeps only
//! the completed file there, and never removes it.
//!
//! Uses Unix process groups (`setpgid(0, 0)`) so cancellation and session
//! teardown terminate both `yt-dlp` and any `ffmpeg` child processes cleanly
//! on both Linux and macOS. On Windows a job object does the same.

use std::collections::VecDeque;
use std::fs;
use std::io::{self, BufRead, BufReader, Read};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use okp_core::media_download::{
    DownloadContainer, DownloadJobId, DownloadPurpose, DownloadRejection, DownloadedMedia,
    MediaDownloadEvent, MediaDownloadOutcome, MediaDownloadProgress, MediaDownloadRequest,
};
use okp_core::replay_cache::{StagedCompanionTrack, StagedCompanionTracks};
use okp_core::replay_handoff::{
    CachedMediaMetadata, ContainerVerifyError,
    compute_content_fingerprint_and_revision_cancellable, compute_content_fingerprint_cancellable,
    durations_compatible, is_transient_verify_io_error, open_regular_nofollow,
    verify_media_container_detailed,
};
use okp_core::youtube_access::{alternative_clients_args, youtube_video_id};
use okp_core::youtube_open::is_youtube_url;
use serde_json::Value;

#[cfg(feature = "engine")]
use crate::local_handoff::{LocalPreProbeError, probe_local_media_with_mpv_detailed};

/// Called from a download worker whenever it has queued an event.
pub type Notify = Arc<dyn Fn() + Send + Sync>;

const PROCESS_POLL_INTERVAL: Duration = Duration::from_millis(20);
const PROCESS_TERM_GRACE: Duration = Duration::from_millis(300);
/// Same bound as the playback resolver: long YouTube videos exceed 8 MiB of metadata.
const MAX_PROBE_OUTPUT_BYTES: usize = 64 * 1024 * 1024;
const MAX_DIAGNOSTIC_BYTES: usize = 16 * 1024;
const PROGRESS_PREFIX: &str = "OKP-PROGRESS\t";
const OUTPUT_PREFIX: &str = "OKP-OUTPUT\t";
const META_PREFIX: &str = "OKP-META\t";
const TRACKS_PREFIX: &str = "OKP-TRACKS\t";
const PLAN_PREFIX: &str = "OKP-PLAN\t";
pub(crate) const TOOL_UNAVAILABLE: &str =
    "yt-dlp could not be started; install it and ensure it is executable.";
/// Starts every failure message of the metadata probe that ran and exited.
pub(crate) const PROBE_FAILED_PREFIX: &str = "yt-dlp metadata probe failed";
/// The replay-cache message for a download over its staged byte limit.
pub(crate) const REPLAY_LIMIT_MESSAGE: &str = "Exceeds replay cache limit";
pub(crate) const PRIVATE_UNAVAILABLE_MESSAGE: &str =
    "This video requires sign-in or is not publicly available.";
pub(crate) const DRM_UNSUPPORTED_MESSAGE: &str = "DRM-protected media cannot be downloaded.";
pub(crate) const VIDEO_ID_MISMATCH_MESSAGE: &str =
    "yt-dlp returned metadata for a different video.";
pub(crate) const INCOMPLETE_MEDIA_MESSAGE: &str =
    "yt-dlp produced an incomplete or invalid media file.";
/// The download ended well and left no file, as `yt-dlp` does with one over `--max-filesize`.
const NO_MEDIA_MESSAGE: &str = "yt-dlp did not produce one safe completed media file.";
/// The format a request without its own selector downloads, and probes.
const DEFAULT_FORMAT: &str = "bestvideo+bestaudio/best";
/// Same per-request network bound as the playback resolver.
const SOCKET_TIMEOUT_SECONDS: &str = "15";

pub(crate) fn is_non_transient_failure(message: &str) -> bool {
    message == TOOL_UNAVAILABLE
        || message == REPLAY_LIMIT_MESSAGE
        || message.starts_with(PROBE_FAILED_PREFIX)
        || message == PRIVATE_UNAVAILABLE_MESSAGE
        || message == DRM_UNSUPPORTED_MESSAGE
        || message == VIDEO_ID_MISMATCH_MESSAGE
        || message == INCOMPLETE_MEDIA_MESSAGE
}

/// Whether a rule that binds only a replay-cache download may have caused this failure: its
/// size limit, or its stricter checks of the page and of the file. A Save of the same video
/// may still succeed.
pub(crate) fn is_replay_only_failure(message: &str) -> bool {
    matches!(
        message,
        REPLAY_LIMIT_MESSAGE
            | NO_MEDIA_MESSAGE
            | PRIVATE_UNAVAILABLE_MESSAGE
            | VIDEO_ID_MISMATCH_MESSAGE
            | INCOMPLETE_MEDIA_MESSAGE
    )
}

#[derive(Default)]
pub(crate) struct DownloadControl {
    pub(crate) cancelled: AtomicBool,
    pub(crate) hard_cancelled: AtomicBool,
    #[cfg(unix)]
    process_group: Mutex<Option<libc::pid_t>>,
}

impl DownloadControl {
    pub(crate) fn cancel(&self) -> bool {
        let was_hard = self.hard_cancelled.swap(true, Ordering::AcqRel);
        let was_any = self.cancelled.swap(true, Ordering::AcqRel);
        if !was_any {
            #[cfg(unix)]
            self.signal_process_group(libc::SIGTERM);
        }
        !was_hard
    }

    pub(crate) fn yield_network(&self) -> bool {
        let was_any = self.cancelled.swap(true, Ordering::AcqRel);
        if was_any {
            return false;
        }
        #[cfg(unix)]
        self.signal_process_group(libc::SIGTERM);
        true
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub(crate) fn is_hard_cancelled(&self) -> bool {
        self.hard_cancelled.load(Ordering::Acquire)
    }

    pub(crate) fn hard_cancel_flag(&self) -> &AtomicBool {
        &self.hard_cancelled
    }

    #[cfg(unix)]
    fn register(&self, pid: u32) -> io::Result<()> {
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
    fn clear(&self, pid: u32) {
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
            unsafe {
                libc::kill(-pid, signal);
            }
        }
    }
}

pub(crate) fn push_event(
    events: &Arc<Mutex<VecDeque<MediaDownloadEvent>>>,
    notify: &Notify,
    event: MediaDownloadEvent,
) {
    events
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push_back(event);
    notify();
}

#[derive(Debug)]
enum ProcessFailure {
    Cancelled,
    ToolUnavailable,
    OutputLimit,
    Io,
    Exit(ExitStatus),
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ProbeResult {
    playlist: bool,
    live: bool,
    video_id: Option<String>,
    availability: Option<String>,
    has_drm: bool,
    duration: Option<f64>,
    video_height: Option<u64>,
    has_audio: Option<bool>,
    video_codec: Option<String>,
    fps: Option<f64>,
}

#[derive(Clone, Debug)]
pub(crate) struct CachedReplayProbe {
    pub(crate) probe: ProbeResult,
    pub(crate) access: Vec<String>,
}

impl CachedReplayProbe {
    /// The duration the page gave for its video, in seconds.
    pub(crate) fn duration(&self) -> Option<f64> {
        self.probe.duration
    }

    /// The probe of a page that says its video is this long.
    #[cfg(test)]
    pub(crate) fn of_duration(duration: Option<f64>) -> Self {
        Self {
            probe: ProbeResult {
                duration,
                ..ProbeResult::default()
            },
            access: Vec::new(),
        }
    }
}

#[derive(Debug, Default, Clone)]
struct DownloadPrintMeta {
    video_id: Option<String>,
    duration: Option<f64>,
    video_height: Option<u64>,
    #[cfg_attr(not(test), allow(dead_code))]
    has_video: Option<bool>,
    has_audio: Option<bool>,
    video_codec: Option<String>,
    fps: Option<f64>,
    availability: Option<String>,
    is_live: Option<bool>,
    live_status: Option<String>,
    has_drm: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DownloadTrackSpec {
    video: (String, String),
    audio: (String, String),
}

#[derive(Debug, Clone)]
struct CompanionCandidate {
    path: PathBuf,
    extension: String,
    byte_len: u64,
}

struct DownloadInnerResult {
    media: DownloadedMedia,
    probe: ProbeResult,
    print_meta: Option<DownloadPrintMeta>,
    companions: Option<(CompanionCandidate, CompanionCandidate)>,
}

#[derive(Debug, Clone)]
pub(crate) struct CompletedReplayDownload {
    pub(crate) media: DownloadedMedia,
    pub(crate) content_fingerprint: Option<String>,
    pub(crate) metadata: CachedMediaMetadata,
    pub(crate) companions: Option<StagedCompanionTracks>,
}

/// The `yt-dlp` options for the YouTube cookies chosen in Settings; empty without them.
pub(crate) fn youtube_cookie_args(
    cookies: Option<&okp_core::youtube_access::ExternalCookies>,
) -> Vec<String> {
    use okp_core::youtube_access::ExternalCookies;
    match cookies {
        Some(ExternalCookies::File(path)) if path.is_file() => {
            vec!["--cookies".to_owned(), path.to_string_lossy().into_owned()]
        }
        Some(ExternalCookies::Browser(spec)) if !spec.trim().is_empty() => {
            vec!["--cookies-from-browser".to_owned(), spec.trim().to_owned()]
        }
        _ => Vec::new(),
    }
}

/// The `yt-dlp` options each probe attempt adds: for YouTube with a configured
/// JavaScript runtime (`js_runtime`), start directly with `js_runtime`, then
/// `js_runtime` plus alternative player clients, and finally the plain run as a
/// last fallback. Without `js_runtime`, try the plain run then alternative
/// clients. Non-YouTube URLs probe once with no extra steps. No step uses
/// cookies, a sign-in or a web-view token: a replay is a public copy.
#[cfg(test)]
fn probe_attempts(url: &str, js_runtime: &[String]) -> Vec<Vec<String>> {
    probe_attempts_with_cookies(url, js_runtime, &[])
}

fn probe_attempts_with_cookies(
    url: &str,
    js_runtime: &[String],
    cookie_args: &[String],
) -> Vec<Vec<String>> {
    if !is_youtube_url(url) {
        return vec![Vec::new()];
    }
    let mut attempts = if js_runtime.is_empty() {
        vec![Vec::new(), alternative_clients_args()]
    } else {
        vec![
            js_runtime.to_vec(),
            js_runtime
                .iter()
                .cloned()
                .chain(alternative_clients_args())
                .collect(),
            Vec::new(),
        ]
    };
    if !cookie_args.is_empty() {
        // Fallback when YouTube gates the viewer's IP behind a bot-check wall:
        // availability is still checked strictly after the probe so non-public,
        // unlisted, private, or members-only videos are never cached.
        attempts.push(
            js_runtime
                .iter()
                .cloned()
                .chain(cookie_args.iter().cloned())
                .collect(),
        );
    }
    attempts
}

/// Probe `request` through [`probe_attempts_with_cookies`] and return the classification
/// with the options of the attempt that answered, which the download reuses.
fn probe_with_access_steps(
    executable: &Path,
    request: &MediaDownloadRequest,
    js_runtime: &[String],
    cookie_args: &[String],
    control: &Arc<DownloadControl>,
) -> Result<(ProbeResult, Vec<String>), MediaDownloadOutcome> {
    let is_youtube = is_youtube_url(&request.source_url);
    let attempts = probe_attempts_with_cookies(&request.source_url, js_runtime, cookie_args);
    let count = attempts.len();
    let mut last_exit = None;
    let mut fallback_without_availability: Option<(ProbeResult, Vec<String>)> = None;
    for extra in attempts {
        match probe_source(executable, request, &extra, control) {
            Ok(probe) => {
                // Alternative YouTube player clients (e.g. embedded/TV clients) can return
                // metadata without an `availability` field; keep walking remaining steps
                // (such as configured YouTube cookies) so a public video still resolves
                // `availability: "public"` instead of being falsely rejected as private.
                if is_youtube
                    && request.purpose == DownloadPurpose::ReplayCache
                    && !probe.playlist
                    && !probe.live
                    && probe.availability.is_none()
                {
                    if fallback_without_availability.is_none() {
                        fallback_without_availability = Some((probe, extra));
                    }
                    continue;
                }
                return Ok((probe, extra));
            }
            Err(ProcessFailure::Cancelled) => return Err(MediaDownloadOutcome::Cancelled),
            Err(ProcessFailure::ToolUnavailable) => {
                return Err(MediaDownloadOutcome::Failed {
                    message: TOOL_UNAVAILABLE.to_owned(),
                });
            }
            Err(ProcessFailure::OutputLimit) => {
                return Err(MediaDownloadOutcome::Failed {
                    message: format!(
                        "{PROBE_FAILED_PREFIX}: yt-dlp returned more metadata than the downloader can safely inspect."
                    ),
                });
            }
            Err(ProcessFailure::Io) => {
                return Err(MediaDownloadOutcome::Failed {
                    message: format!("{PROBE_FAILED_PREFIX}: its output could not be read."),
                });
            }
            Err(ProcessFailure::Exit(status)) => {
                if control.is_cancelled() {
                    return Err(MediaDownloadOutcome::Cancelled);
                }
                last_exit = Some(status);
            }
        }
    }
    if let Some(fallback) = fallback_without_availability {
        return Ok(fallback);
    }
    let status = last_exit.map_or_else(|| "no result".to_owned(), |status| status.to_string());
    Err(MediaDownloadOutcome::Failed {
        message: format!("{PROBE_FAILED_PREFIX} with {status} after {count} access step(s)."),
    })
}

/// Probe and download `request`. `js_runtime` are the `yt-dlp` options that point
/// it at the player's own JavaScript runtime, the same the playback resolver
/// uses; empty when there is none. `cookie_args` are the last access step, tried only
/// when YouTube refuses every step without them; empty for a cookie-free download.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_yt_dlp_download(
    job_id: DownloadJobId,
    request: &MediaDownloadRequest,
    executable: &Path,
    js_runtime: &[String],
    cookie_args: &[String],
    control: &Arc<DownloadControl>,
    events: &Arc<Mutex<VecDeque<MediaDownloadEvent>>>,
    notify: &Notify,
) -> MediaDownloadOutcome {
    match run_yt_dlp_download_inner(
        job_id,
        request,
        executable,
        js_runtime,
        cookie_args,
        control,
        events,
        notify,
        None,
        None,
    ) {
        Ok(inner) => MediaDownloadOutcome::Completed(inner.media),
        Err(outcome) => outcome,
    }
}

/// Probe, download, structurally verify, and fingerprint a Replay Cache item
/// off the session thread. When `cached_probe` is `Some`, reuses the saved
/// probe and access steps without re-running `--dump-single-json`.
#[cfg(feature = "engine")]
#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_yt_dlp_replay_download(
    job_id: DownloadJobId,
    request: &MediaDownloadRequest,
    executable: &Path,
    js_runtime: &[String],
    control: &Arc<DownloadControl>,
    events: &Arc<Mutex<VecDeque<MediaDownloadEvent>>>,
    notify: &Notify,
    cached_probe: Option<&CachedReplayProbe>,
    probe_out: &Arc<Mutex<Option<CachedReplayProbe>>>,
) -> Result<CompletedReplayDownload, MediaDownloadOutcome> {
    run_yt_dlp_replay_download_with_cookies(
        job_id,
        request,
        executable,
        js_runtime,
        &[],
        control,
        events,
        notify,
        cached_probe,
        probe_out,
    )
}

#[cfg(feature = "engine")]
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_yt_dlp_replay_download_with_cookies(
    job_id: DownloadJobId,
    request: &MediaDownloadRequest,
    executable: &Path,
    js_runtime: &[String],
    cookie_args: &[String],
    control: &Arc<DownloadControl>,
    events: &Arc<Mutex<VecDeque<MediaDownloadEvent>>>,
    notify: &Notify,
    cached_probe: Option<&CachedReplayProbe>,
    probe_out: &Arc<Mutex<Option<CachedReplayProbe>>>,
) -> Result<CompletedReplayDownload, MediaDownloadOutcome> {
    okp_core::open_trace::mark("replay download started");
    let DownloadInnerResult {
        media,
        probe,
        print_meta,
        companions: companion_candidates,
    } = run_yt_dlp_download_inner(
        job_id,
        request,
        executable,
        js_runtime,
        cookie_args,
        control,
        events,
        notify,
        cached_probe,
        Some(probe_out),
    )?;

    if control.is_hard_cancelled() {
        return Err(MediaDownloadOutcome::Cancelled);
    }
    let container_verified = match verify_media_container_detailed(&media.path) {
        Ok(_kind) => true,
        Err(ContainerVerifyError::Io(err))
            if err.kind() == io::ErrorKind::Interrupted && control.is_hard_cancelled() =>
        {
            return Err(MediaDownloadOutcome::Cancelled);
        }
        Err(ContainerVerifyError::Io(err)) if is_transient_verify_io_error(&err) => {
            okp_core::open_trace::mark("replay download failed");
            return Err(MediaDownloadOutcome::Failed {
                message: "The media download failed.".to_owned(),
            });
        }
        Err(ContainerVerifyError::Io(_) | ContainerVerifyError::Structural(_)) => {
            okp_core::open_trace::mark("replay download failed");
            return Err(MediaDownloadOutcome::Failed {
                message: INCOMPLETE_MEDIA_MESSAGE.to_owned(),
            });
        }
    };

    let expected_video_id = youtube_video_id(&request.source_url);
    let resolved_video_id = print_meta
        .as_ref()
        .and_then(|meta| meta.video_id.clone())
        .or_else(|| probe.video_id.clone());
    if let Some(expected_id) = expected_video_id.as_deref() {
        let pm_mismatch = print_meta
            .as_ref()
            .and_then(|meta| meta.video_id.as_deref())
            .is_some_and(|actual| actual != expected_id);
        if pm_mismatch || resolved_video_id.as_deref() != Some(expected_id) {
            okp_core::open_trace::mark("replay download rejected");
            return Err(MediaDownloadOutcome::Failed {
                message: VIDEO_ID_MISMATCH_MESSAGE.to_owned(),
            });
        }
    }

    if control.is_hard_cancelled() {
        return Err(MediaDownloadOutcome::Cancelled);
    }
    let probed = match probe_local_media_with_mpv_detailed(&media.path, control.hard_cancel_flag())
    {
        Ok(probed) => probed,
        Err(LocalPreProbeError::Cancelled) => return Err(MediaDownloadOutcome::Cancelled),
        Err(LocalPreProbeError::Transient(_)) => {
            okp_core::open_trace::mark("replay download failed");
            return Err(MediaDownloadOutcome::Failed {
                message: "The media download failed.".to_owned(),
            });
        }
        Err(LocalPreProbeError::InvalidMedia(_)) => {
            okp_core::open_trace::mark("replay download failed");
            return Err(MediaDownloadOutcome::Failed {
                message: INCOMPLETE_MEDIA_MESSAGE.to_owned(),
            });
        }
    };
    if !probed.has_video && !probed.has_audio {
        okp_core::open_trace::mark("replay download failed");
        return Err(MediaDownloadOutcome::Failed {
            message: INCOMPLETE_MEDIA_MESSAGE.to_owned(),
        });
    }
    let expected_audio = print_meta
        .as_ref()
        .and_then(|meta| meta.has_audio)
        .or(probe.has_audio);
    if expected_audio == Some(true) && !probed.has_audio {
        okp_core::open_trace::mark("replay download failed");
        return Err(MediaDownloadOutcome::Failed {
            message: INCOMPLETE_MEDIA_MESSAGE.to_owned(),
        });
    }
    let duration_secs = print_meta
        .as_ref()
        .and_then(|meta| meta.duration)
        .or(probe.duration)
        .filter(|secs| secs.is_finite() && *secs > 0.0);
    let probed_duration_secs = probed
        .duration_secs
        .filter(|secs| secs.is_finite() && *secs > 0.0);
    let (Some(declared_secs), Some(actual_secs)) = (duration_secs, probed_duration_secs) else {
        okp_core::open_trace::mark("replay download failed");
        return Err(MediaDownloadOutcome::Failed {
            message: INCOMPLETE_MEDIA_MESSAGE.to_owned(),
        });
    };
    if !durations_compatible(declared_secs, actual_secs) {
        okp_core::open_trace::mark("replay download failed");
        return Err(MediaDownloadOutcome::Failed {
            message: INCOMPLETE_MEDIA_MESSAGE.to_owned(),
        });
    }

    if control.is_hard_cancelled() {
        return Err(MediaDownloadOutcome::Cancelled);
    }
    let content_fingerprint =
        match compute_content_fingerprint_cancellable(&media.path, control.hard_cancel_flag()) {
            Ok(fingerprint) => Some(fingerprint),
            Err(err) if err.kind() == io::ErrorKind::Interrupted && control.is_hard_cancelled() => {
                return Err(MediaDownloadOutcome::Cancelled);
            }
            Err(err) if is_transient_verify_io_error(&err) => {
                okp_core::open_trace::mark("replay download failed");
                return Err(MediaDownloadOutcome::Failed {
                    message: "The media download failed.".to_owned(),
                });
            }
            Err(_) => {
                okp_core::open_trace::mark("replay download failed");
                return Err(MediaDownloadOutcome::Failed {
                    message: INCOMPLETE_MEDIA_MESSAGE.to_owned(),
                });
            }
        };

    let declared_height = print_meta
        .as_ref()
        .and_then(|meta| meta.video_height)
        .or(probe.video_height);
    let declared_codec = print_meta
        .as_ref()
        .and_then(|meta| meta.video_codec.clone())
        .or(probe.video_codec);
    let declared_fps = print_meta.as_ref().and_then(|meta| meta.fps).or(probe.fps);
    let effective_fps = if probed.has_video {
        probed
            .container_fps
            .filter(|value| value.is_finite() && *value > 0.0)
            .or(declared_fps)
    } else {
        None
    };
    let fps_milli = effective_fps
        .filter(|value| value.is_finite() && *value > 0.0)
        .map(|value| (value * 1000.0).round() as u64)
        .filter(|&milli| milli > 0);
    let effective_availability = print_meta
        .as_ref()
        .and_then(|meta| meta.availability.as_deref())
        .or(probe.availability.as_deref())
        .map(|value| value.trim().to_ascii_lowercase());
    let metadata = CachedMediaMetadata {
        video_id: expected_video_id.and(resolved_video_id),
        duration_ms: Some((declared_secs * 1000.0).round() as u64),
        verified_duration_ms: Some((actual_secs * 1000.0).round() as u64),
        video_height: if probed.has_video {
            probed.video_height.filter(|&h| h > 0).or(declared_height)
        } else {
            None
        },
        has_video: Some(probed.has_video),
        has_audio: Some(probed.has_audio),
        container_verified,
        video_codec: if probed.has_video {
            probed.video_codec.or(declared_codec)
        } else {
            None
        },
        fps_milli,
        audio_tracks: probed.audio_tracks,
        subtitle_tracks: probed.subtitle_tracks,
        availability: effective_availability,
    };

    let companions = match companion_candidates {
        Some((video_candidate, audio_candidate)) => {
            verify_companion_pair(video_candidate, audio_candidate, control)?
        }
        None => None,
    };

    okp_core::open_trace::mark("replay download completed");
    Ok(CompletedReplayDownload {
        media,
        content_fingerprint,
        metadata,
        companions,
    })
}

enum CompanionVerifyFailure {
    Cancelled,
    Rejected,
}

fn verify_staged_companion(
    candidate: &CompanionCandidate,
    control: &DownloadControl,
) -> Result<StagedCompanionTrack, CompanionVerifyFailure> {
    if control.is_hard_cancelled() {
        return Err(CompanionVerifyFailure::Cancelled);
    }
    match verify_media_container_detailed(&candidate.path) {
        Ok(_kind) => {}
        Err(ContainerVerifyError::Io(err))
            if err.kind() == io::ErrorKind::Interrupted && control.is_hard_cancelled() =>
        {
            return Err(CompanionVerifyFailure::Cancelled);
        }
        Err(ContainerVerifyError::Io(_) | ContainerVerifyError::Structural(_)) => {
            return Err(CompanionVerifyFailure::Rejected);
        }
    }
    if control.is_hard_cancelled() {
        return Err(CompanionVerifyFailure::Cancelled);
    }
    match compute_content_fingerprint_and_revision_cancellable(
        &candidate.path,
        control.hard_cancel_flag(),
    ) {
        Ok((content_fingerprint, file_revision))
            if file_revision.len > 0 && file_revision.len == candidate.byte_len =>
        {
            Ok(StagedCompanionTrack {
                path: candidate.path.clone(),
                extension: candidate.extension.clone(),
                byte_len: file_revision.len,
                content_fingerprint,
                file_revision,
            })
        }
        Ok(_) => Err(CompanionVerifyFailure::Rejected),
        Err(err) if err.kind() == io::ErrorKind::Interrupted && control.is_hard_cancelled() => {
            Err(CompanionVerifyFailure::Cancelled)
        }
        Err(_) => Err(CompanionVerifyFailure::Rejected),
    }
}

fn verify_companion_pair(
    video_candidate: CompanionCandidate,
    audio_candidate: CompanionCandidate,
    control: &DownloadControl,
) -> Result<Option<StagedCompanionTracks>, MediaDownloadOutcome> {
    if control.is_hard_cancelled() {
        return Err(MediaDownloadOutcome::Cancelled);
    }
    let video = match verify_staged_companion(&video_candidate, control) {
        Ok(track) => Some(track),
        Err(CompanionVerifyFailure::Cancelled) => return Err(MediaDownloadOutcome::Cancelled),
        Err(CompanionVerifyFailure::Rejected) => None,
    };
    let audio = match video {
        Some(_) => match verify_staged_companion(&audio_candidate, control) {
            Ok(track) => Some(track),
            Err(CompanionVerifyFailure::Cancelled) => return Err(MediaDownloadOutcome::Cancelled),
            Err(CompanionVerifyFailure::Rejected) => None,
        },
        None => None,
    };
    if let (Some(video), Some(audio)) = (video, audio) {
        return Ok(Some(StagedCompanionTracks { video, audio }));
    }
    let _ = fs::remove_file(&video_candidate.path);
    let _ = fs::remove_file(&audio_candidate.path);
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
fn run_yt_dlp_download_inner(
    job_id: DownloadJobId,
    request: &MediaDownloadRequest,
    executable: &Path,
    js_runtime: &[String],
    cookie_args: &[String],
    control: &Arc<DownloadControl>,
    events: &Arc<Mutex<VecDeque<MediaDownloadEvent>>>,
    notify: &Notify,
    cached_probe: Option<&CachedReplayProbe>,
    probe_out: Option<&Arc<Mutex<Option<CachedReplayProbe>>>>,
) -> Result<DownloadInnerResult, MediaDownloadOutcome> {
    if control.is_cancelled() {
        return Err(MediaDownloadOutcome::Cancelled);
    }
    if let Err(rejection) = MediaDownloadRequest::public_vod(
        request.source_url.clone(),
        request.target.clone(),
        request.purpose,
        request.container,
        request.max_bytes,
    ) {
        return Err(MediaDownloadOutcome::Rejected(rejection));
    }

    let limit_message = match request.purpose {
        DownloadPurpose::ReplayCache => REPLAY_LIMIT_MESSAGE,
        DownloadPurpose::UserSave => "The download exceeded its staged byte limit.",
    };

    let is_replay = request.purpose == DownloadPurpose::ReplayCache;
    let expected_video_id = youtube_video_id(&request.source_url);
    let is_youtube = expected_video_id.is_some();

    let (probe, access) = match cached_probe {
        Some(cached) => (cached.probe.clone(), cached.access.clone()),
        None => {
            let (probe, access) = match probe_with_access_steps(
                executable,
                request,
                js_runtime,
                cookie_args,
                control,
            ) {
                Ok(result) => {
                    if is_replay {
                        okp_core::open_trace::mark("replay download probe ok");
                    }
                    result
                }
                Err(outcome) => {
                    if is_replay && !matches!(outcome, MediaDownloadOutcome::Cancelled) {
                        okp_core::open_trace::mark("replay download probe failed");
                    }
                    return Err(outcome);
                }
            };
            if let Some(slot) = probe_out {
                *slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) =
                    Some(CachedReplayProbe {
                        probe: probe.clone(),
                        access: access.clone(),
                    });
            }
            (probe, access)
        }
    };
    if probe.playlist {
        if is_replay {
            okp_core::open_trace::mark("replay download rejected");
        }
        return Err(MediaDownloadOutcome::Rejected(DownloadRejection::Playlist));
    }
    if probe.live {
        if is_replay {
            okp_core::open_trace::mark("replay download rejected");
        }
        return Err(MediaDownloadOutcome::Rejected(
            DownloadRejection::LiveStream,
        ));
    }
    let disallowed_availability = if is_replay {
        !is_allowed_replay_availability(is_youtube, probe.availability.as_deref())
    } else {
        // Without cookies whatever answers is open to anyone. With them the account may
        // have opened a members-only video, so an unknown availability is not public.
        let signed_in = !cookie_args.is_empty() && access.ends_with(cookie_args);
        is_disallowed_user_save_availability(probe.availability.as_deref())
            || (signed_in && probe.availability.is_none())
    };
    if disallowed_availability {
        if is_replay {
            okp_core::open_trace::mark("replay download rejected");
        }
        return Err(MediaDownloadOutcome::Failed {
            message: PRIVATE_UNAVAILABLE_MESSAGE.to_owned(),
        });
    }
    if probe.has_drm {
        if is_replay {
            okp_core::open_trace::mark("replay download rejected");
        }
        return Err(MediaDownloadOutcome::Failed {
            message: DRM_UNSUPPORTED_MESSAGE.to_owned(),
        });
    }
    if let Some(expected_id) = expected_video_id.as_deref() {
        let id_invalid = match probe.video_id.as_deref() {
            Some(probed_id) => probed_id != expected_id,
            None => is_replay,
        };
        if id_invalid {
            if is_replay {
                okp_core::open_trace::mark("replay download rejected");
            }
            return Err(MediaDownloadOutcome::Failed {
                message: VIDEO_ID_MISMATCH_MESSAGE.to_owned(),
            });
        }
    }
    if control.is_cancelled() {
        return Err(MediaDownloadOutcome::Cancelled);
    }

    let (output_path, print_meta, track_spec) = match download_with_yt_dlp(
        executable, request, &access, job_id, control, events, notify,
    ) {
        Ok(result) => result,
        Err(ProcessFailure::Cancelled) => return Err(MediaDownloadOutcome::Cancelled),
        Err(ProcessFailure::ToolUnavailable) => {
            if is_replay {
                okp_core::open_trace::mark("replay download failed");
            }
            return Err(MediaDownloadOutcome::Failed {
                message: TOOL_UNAVAILABLE.to_owned(),
            });
        }
        Err(ProcessFailure::OutputLimit) => {
            if is_replay {
                okp_core::open_trace::mark("replay download failed");
            }
            return Err(MediaDownloadOutcome::Failed {
                message: limit_message.to_owned(),
            });
        }
        Err(ProcessFailure::Io) => {
            if is_replay {
                okp_core::open_trace::mark("replay download failed");
            }
            return Err(MediaDownloadOutcome::Failed {
                message: "The media download failed.".to_owned(),
            });
        }
        Err(ProcessFailure::Exit(status)) => {
            if is_replay {
                okp_core::open_trace::mark("replay download failed");
            }
            return Err(MediaDownloadOutcome::Failed {
                message: format!("yt-dlp download failed with {status}."),
            });
        }
    };

    // `--keep-video` keeps video+audio intermediates alongside the muxed output during staging.
    let staging_limit = if is_replay {
        request.max_bytes.saturating_mul(3)
    } else {
        request.max_bytes
    };
    let media = match validate_completed_output_with_limits(
        &request.target.staging_directory,
        &request.target.file_stem,
        output_path.as_deref(),
        request.max_bytes,
        staging_limit,
    ) {
        Ok(media) => media,
        Err(CompletedOutputError::TooLarge) => {
            if is_replay {
                okp_core::open_trace::mark("replay download failed");
            }
            return Err(MediaDownloadOutcome::Failed {
                message: limit_message.to_owned(),
            });
        }
        Err(CompletedOutputError::Invalid) => {
            if is_replay {
                okp_core::open_trace::mark("replay download failed");
            }
            return Err(MediaDownloadOutcome::Failed {
                message: NO_MEDIA_MESSAGE.to_owned(),
            });
        }
    };
    if is_replay {
        if print_meta.as_ref().and_then(|meta| meta.is_live) == Some(true)
            || is_restricted_live_status(
                print_meta
                    .as_ref()
                    .and_then(|meta| meta.live_status.as_deref()),
            )
        {
            okp_core::open_trace::mark("replay download rejected");
            return Err(MediaDownloadOutcome::Rejected(
                DownloadRejection::LiveStream,
            ));
        }
        if print_meta.as_ref().and_then(|meta| meta.has_drm) == Some(true) {
            okp_core::open_trace::mark("replay download rejected");
            return Err(MediaDownloadOutcome::Failed {
                message: DRM_UNSUPPORTED_MESSAGE.to_owned(),
            });
        }
        let explicit_pm_avail = print_meta
            .as_ref()
            .and_then(|meta| meta.availability.as_deref());
        if explicit_pm_avail.is_some_and(|avail| !avail.trim().eq_ignore_ascii_case("public")) {
            okp_core::open_trace::mark("replay download rejected");
            return Err(MediaDownloadOutcome::Failed {
                message: PRIVATE_UNAVAILABLE_MESSAGE.to_owned(),
            });
        }
        let effective_avail = explicit_pm_avail.or(probe.availability.as_deref());
        if !is_allowed_replay_availability(is_youtube, effective_avail) {
            okp_core::open_trace::mark("replay download rejected");
            return Err(MediaDownloadOutcome::Failed {
                message: PRIVATE_UNAVAILABLE_MESSAGE.to_owned(),
            });
        }
    }
    if let Some(expected_id) = expected_video_id.as_deref() {
        let pm_id = print_meta
            .as_ref()
            .and_then(|meta| meta.video_id.as_deref());
        let effective_id = pm_id.or(probe.video_id.as_deref());
        let id_invalid = pm_id.is_some_and(|actual| actual != expected_id)
            || (is_replay && effective_id != Some(expected_id));
        if id_invalid {
            if is_replay {
                okp_core::open_trace::mark("replay download rejected");
            }
            return Err(MediaDownloadOutcome::Failed {
                message: VIDEO_ID_MISMATCH_MESSAGE.to_owned(),
            });
        }
    }
    if control.is_hard_cancelled() {
        return Err(MediaDownloadOutcome::Cancelled);
    }
    let companions = if is_replay {
        resolve_companion_candidates(
            &request.target.staging_directory,
            &request.target.file_stem,
            &media,
            track_spec.as_ref(),
            request.max_bytes,
        )
    } else {
        None
    };
    let retain_result = match companions.as_ref() {
        Some((video, audio)) => retain_only_paths(
            &request.target.staging_directory,
            &[
                media.path.as_path(),
                video.path.as_path(),
                audio.path.as_path(),
            ],
        ),
        None => retain_only_paths(&request.target.staging_directory, &[media.path.as_path()]),
    };
    if let Err(error) = retain_result {
        eprintln!("Failed to clean yt-dlp staging intermediates: {error}");
        if is_replay {
            okp_core::open_trace::mark("replay download failed");
        }
        return Err(MediaDownloadOutcome::Failed {
            message: "The completed download could not be finalized safely.".to_owned(),
        });
    }
    if control.is_hard_cancelled() {
        return Err(MediaDownloadOutcome::Cancelled);
    }
    Ok(DownloadInnerResult {
        media,
        probe,
        print_meta,
        companions,
    })
}

fn open_safe_companion_candidate(
    staging_dir: &Path,
    canonical_staging: &Path,
    file_stem: &str,
    format_id: &str,
    ext: &str,
    media_path: &Path,
) -> Option<CompanionCandidate> {
    let expected_name = format!("{file_stem}.f{format_id}.{ext}");
    let raw_path = staging_dir.join(&expected_name);
    let file = open_regular_nofollow(&raw_path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.file_type().is_file() || meta.len() == 0 {
        return None;
    }
    let canonical_path = fs::canonicalize(&raw_path).ok()?;
    if canonical_path.parent() != Some(canonical_staging) {
        return None;
    }
    if canonical_path.file_name().and_then(|name| name.to_str()) != Some(expected_name.as_str()) {
        return None;
    }
    if canonical_path == media_path {
        return None;
    }
    Some(CompanionCandidate {
        path: canonical_path,
        extension: ext.to_ascii_lowercase(),
        byte_len: meta.len(),
    })
}

fn resolve_companion_candidates(
    staging_dir: &Path,
    file_stem: &str,
    media: &DownloadedMedia,
    track_spec: Option<&DownloadTrackSpec>,
    max_bytes: u64,
) -> Option<(CompanionCandidate, CompanionCandidate)> {
    let spec = track_spec?;
    let canonical_staging = fs::canonicalize(staging_dir).ok()?;
    let video = open_safe_companion_candidate(
        staging_dir,
        &canonical_staging,
        file_stem,
        &spec.video.0,
        &spec.video.1,
        &media.path,
    )?;
    let audio = open_safe_companion_candidate(
        staging_dir,
        &canonical_staging,
        file_stem,
        &spec.audio.0,
        &spec.audio.1,
        &media.path,
    )?;
    if video.path == audio.path {
        return None;
    }
    let total_bytes = media
        .byte_len
        .saturating_add(video.byte_len)
        .saturating_add(audio.byte_len);
    if total_bytes > max_bytes {
        return None;
    }
    Some((video, audio))
}

/// One `yt-dlp` download on its own thread: [`MediaDownloadEvent::Started`] first,
/// then progress, then exactly one terminal outcome. Dropping it cancels the
/// download and waits for the worker.
pub struct MediaDownloadJob {
    job_id: DownloadJobId,
    control: Arc<DownloadControl>,
    events: Arc<Mutex<VecDeque<MediaDownloadEvent>>>,
    worker: Option<JoinHandle<()>>,
}

impl MediaDownloadJob {
    /// Start downloading `request` with `executable` (a path, or a bare name looked
    /// up on `PATH`). `notify` runs on the worker thread after each queued event.
    pub fn start(
        job_id: DownloadJobId,
        request: MediaDownloadRequest,
        executable: PathBuf,
        notify: Notify,
    ) -> io::Result<Self> {
        Self::start_with_js_runtime(job_id, request, executable, Vec::new(), notify)
    }

    /// [`Self::start`] with the `yt-dlp` options of the player's own JavaScript
    /// runtime, which the probe tries as the playback resolver does.
    pub fn start_with_js_runtime(
        job_id: DownloadJobId,
        request: MediaDownloadRequest,
        executable: PathBuf,
        js_runtime: Vec<String>,
        notify: Notify,
    ) -> io::Result<Self> {
        Self::start_with_access(job_id, request, executable, js_runtime, Vec::new(), notify)
    }

    /// [`Self::start_with_js_runtime`] with the user's own YouTube cookies as the last
    /// step, for a public video YouTube serves only to a signed-in address.
    pub(crate) fn start_with_access(
        job_id: DownloadJobId,
        request: MediaDownloadRequest,
        executable: PathBuf,
        js_runtime: Vec<String>,
        cookie_args: Vec<String>,
        notify: Notify,
    ) -> io::Result<Self> {
        let control = Arc::new(DownloadControl::default());
        let events = Arc::new(Mutex::new(VecDeque::new()));
        events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back(MediaDownloadEvent::Started { job_id });
        let worker_control = Arc::clone(&control);
        let worker_events = Arc::clone(&events);
        let worker = thread::Builder::new()
            .name(format!("okp-media-download-{}", job_id.0))
            .spawn(move || {
                let outcome = run_yt_dlp_download(
                    job_id,
                    &request,
                    &executable,
                    &js_runtime,
                    &cookie_args,
                    &worker_control,
                    &worker_events,
                    &notify,
                );
                push_event(
                    &worker_events,
                    &notify,
                    MediaDownloadEvent::Terminal { job_id, outcome },
                );
            })?;
        Ok(Self {
            job_id,
            control,
            events,
            worker: Some(worker),
        })
    }

    #[must_use]
    pub fn job_id(&self) -> DownloadJobId {
        self.job_id
    }

    /// Ask the worker to stop; `yt-dlp` and its `ffmpeg` children get SIGTERM.
    /// Returns false when the job was already canceled.
    pub fn cancel(&self) -> bool {
        self.control.cancel()
    }

    /// The events queued since the last drain, oldest first.
    pub fn drain_events(&self) -> Vec<MediaDownloadEvent> {
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .drain(..)
            .collect()
    }

    /// The worker has returned (its terminal event is queued).
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.worker.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Cancel the download if it still runs and wait for the worker.
    pub fn shutdown(&mut self) {
        if let Some(worker) = self.worker.take() {
            if !worker.is_finished() {
                self.control.cancel();
            }
            if worker.thread().id() != thread::current().id() {
                let _ = worker.join();
            }
        }
    }
}

impl Drop for MediaDownloadJob {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn base_yt_dlp_command(executable: &Path) -> Command {
    let mut command = Command::new(executable);
    command
        .arg("--ignore-config")
        .arg("--no-config-locations")
        .arg("--no-cookies")
        .arg("--no-cookies-from-browser")
        .arg("--no-cache-dir")
        .arg("--no-playlist")
        .arg("--no-mark-watched")
        .arg("--no-color")
        .arg("--no-warnings")
        .arg("--socket-timeout")
        .arg(SOCKET_TIMEOUT_SECONDS);
    // On Windows yt-dlp writes to a pipe in the legacy code page of the system.
    #[cfg(windows)]
    command.args(["--encoding", "utf-8"]);
    command
}

/// One metadata probe. It asks for the format the download will ask for, so a
/// probe that answers means the same options can also download.
fn probe_source(
    executable: &Path,
    request: &MediaDownloadRequest,
    extra: &[String],
    control: &Arc<DownloadControl>,
) -> Result<ProbeResult, ProcessFailure> {
    let mut command = base_yt_dlp_command(executable);
    command
        .arg("--flat-playlist")
        .arg("--playlist-items")
        .arg("1")
        .arg("--dump-single-json")
        .arg("--skip-download")
        .arg("--format")
        .arg(request.format_selector.as_deref().unwrap_or(DEFAULT_FORMAT))
        .args(extra)
        .arg("--")
        .arg(&request.source_url);

    let mut tool = spawn_grouped(&mut command, control)?;
    let stdout = tool.child.stdout.take().ok_or(ProcessFailure::Io)?;
    let stderr = tool.child.stderr.take().ok_or(ProcessFailure::Io)?;
    let stdout_reader = thread::spawn(move || read_bounded(stdout, MAX_PROBE_OUTPUT_BYTES));
    let stderr_reader = thread::spawn(move || read_bounded(stderr, MAX_DIAGNOSTIC_BYTES));
    let status = monitor_child(&mut tool, control, None);
    let stdout = stdout_reader
        .join()
        .map_err(|_| ProcessFailure::Io)?
        .map_err(|error| match error.kind() {
            io::ErrorKind::FileTooLarge => ProcessFailure::OutputLimit,
            _ => ProcessFailure::Io,
        })?;
    let _ = stderr_reader.join();
    let status = status?;
    if !status.success() {
        return Err(ProcessFailure::Exit(status));
    }
    let value: Value = serde_json::from_slice(&stdout).map_err(|_| ProcessFailure::Io)?;
    Ok(parse_probe_json(&value))
}

fn parse_probe_json(value: &Value) -> ProbeResult {
    let kind = value
        .get("_type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let playlist =
        kind.eq_ignore_ascii_case("playlist") || value.get("entries").is_some_and(Value::is_array);
    let live_status = value
        .get("live_status")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let live = value
        .get("is_live")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || matches!(live_status, "is_live" | "is_upcoming" | "post_live");
    let video_id = value
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let availability = value
        .get("availability")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let has_drm = entry_has_drm(value)
        || value
            .get("formats")
            .and_then(Value::as_array)
            .is_some_and(|formats| formats.iter().any(entry_has_drm))
        || value
            .get("requested_formats")
            .and_then(Value::as_array)
            .is_some_and(|formats| formats.iter().any(entry_has_drm));
    let duration = value
        .get("duration")
        .and_then(Value::as_f64)
        .filter(|d| d.is_finite() && *d > 0.0);
    let video_height = value
        .get("height")
        .and_then(parse_json_height)
        .or_else(|| max_requested_height(value));
    let (_has_video, has_audio) = probe_track_presence(value);
    let (video_codec, fps) = probe_video_codec_and_fps(value);
    ProbeResult {
        playlist,
        live,
        video_id,
        availability,
        has_drm,
        duration,
        video_height,
        has_audio,
        video_codec,
        fps,
    }
}

#[cfg(test)]
pub(crate) fn is_public_replay_availability(is_youtube: bool, availability: Option<&str>) -> bool {
    is_allowed_replay_availability(is_youtube, availability)
}

fn is_allowed_replay_availability(is_youtube: bool, availability: Option<&str>) -> bool {
    match availability {
        None => !is_youtube,
        Some(value) => {
            let trimmed = value.trim();
            !trimmed.is_empty() && trimmed.eq_ignore_ascii_case("public")
        }
    }
}

fn is_disallowed_user_save_availability(availability: Option<&str>) -> bool {
    availability.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "private" | "needs_auth" | "subscriber_only" | "premium_only"
        )
    })
}

fn is_restricted_live_status(live_status: Option<&str>) -> bool {
    live_status.is_some_and(|status| {
        matches!(
            status.trim().to_ascii_lowercase().as_str(),
            "is_live" | "is_upcoming" | "post_live"
        )
    })
}

fn value_is_drm(value: &Value) -> bool {
    match value {
        Value::Bool(flag) => *flag,
        Value::Null => false,
        Value::String(s) => {
            let trimmed = s.trim();
            !trimmed.is_empty()
                && !trimmed.eq_ignore_ascii_case("false")
                && !trimmed.eq_ignore_ascii_case("none")
        }
        _ => true,
    }
}

fn entry_has_drm(entry: &Value) -> bool {
    entry.get("drm").is_some_and(value_is_drm)
        || entry.get("_has_drm").and_then(Value::as_bool) == Some(true)
        || entry.get("has_drm").and_then(Value::as_bool) == Some(true)
}

fn parse_json_height(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| {
            value
                .as_f64()
                .filter(|h| h.is_finite() && *h > 0.0)
                .map(|h| h.round() as u64)
        })
        .filter(|h| *h > 0)
}

fn max_requested_height(value: &Value) -> Option<u64> {
    value
        .get("requested_formats")
        .and_then(Value::as_array)?
        .iter()
        .filter(|fmt| {
            fmt.get("vcodec")
                .and_then(Value::as_str)
                .is_none_or(|codec| !codec.trim().eq_ignore_ascii_case("none"))
        })
        .filter_map(|fmt| fmt.get("height").and_then(parse_json_height))
        .max()
}

fn codec_is_present(value: Option<&Value>) -> Option<bool> {
    let raw = value?.as_str()?.trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case("na") {
        None
    } else if raw.eq_ignore_ascii_case("none") {
        Some(false)
    } else {
        Some(true)
    }
}

fn valid_codec_name(value: Option<&Value>) -> Option<String> {
    let raw = value?.as_str()?.trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case("na") || raw.eq_ignore_ascii_case("none") {
        None
    } else {
        Some(raw.to_owned())
    }
}

fn parse_positive_f64(value: Option<&Value>) -> Option<f64> {
    value
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
}

fn probe_video_codec_and_fps(value: &Value) -> (Option<String>, Option<f64>) {
    if let Some(requested) = value.get("requested_formats").and_then(Value::as_array) {
        for fmt in requested {
            if let Some(vcodec) = valid_codec_name(fmt.get("vcodec")) {
                let fps = parse_positive_f64(fmt.get("fps"))
                    .or_else(|| parse_positive_f64(value.get("fps")));
                return (Some(vcodec), fps);
            }
        }
    }
    (
        valid_codec_name(value.get("vcodec")),
        parse_positive_f64(value.get("fps")),
    )
}

fn probe_track_presence(value: &Value) -> (Option<bool>, Option<bool>) {
    if let Some(requested) = value.get("requested_formats").and_then(Value::as_array) {
        let mut saw_video_field = false;
        let mut any_video = false;
        let mut saw_audio_field = false;
        let mut any_audio = false;
        for fmt in requested {
            if let Some(present) = codec_is_present(fmt.get("vcodec")) {
                saw_video_field = true;
                any_video |= present;
            }
            if let Some(present) = codec_is_present(fmt.get("acodec")) {
                saw_audio_field = true;
                any_audio |= present;
            }
        }
        let has_video = if saw_video_field {
            Some(any_video)
        } else {
            codec_is_present(value.get("vcodec"))
        };
        let has_audio = if saw_audio_field {
            Some(any_audio)
        } else {
            codec_is_present(value.get("acodec"))
        };
        return (has_video, has_audio);
    }
    (
        codec_is_present(value.get("vcodec")),
        codec_is_present(value.get("acodec")),
    )
}

type DownloadChildOutput = (
    Option<PathBuf>,
    Option<DownloadPrintMeta>,
    Option<DownloadTrackSpec>,
);

/// The same selection with the audio of every `video+audio` pair named first.
///
/// `yt-dlp` downloads the tracks of a pair in the order they are named. The audio is a
/// hundredth of the download; named first it is whole on disk within seconds, and a
/// partial copy needs it whole. Every other selection is returned as it is.
fn audio_first_format(selector: &str) -> String {
    if selector.contains(['(', ')']) {
        return selector.to_owned();
    }
    // Only a pair that is plainly one video-only and one audio-only selection. A name
    // with `*` may carry sound, `best` does, and a format id says nothing: with the
    // audio first `yt-dlp` would drop such a format and keep the sound alone.
    let one_of = |part: &str, names: &[&str]| {
        names.iter().any(|name| {
            part.strip_prefix(*name)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(['[', '.']))
        })
    };
    let video = |part: &str| one_of(part, &["bestvideo", "worstvideo", "bv", "wv"]);
    let audio = |part: &str| one_of(part, &["bestaudio", "worstaudio", "ba", "wa"]);
    split_outside_filters(selector, '/')
        .into_iter()
        .map(
            |alternative| match split_outside_filters(alternative, '+').as_slice() {
                [first, second] if video(first.trim()) && audio(second.trim()) => {
                    format!("{second}+{first}")
                }
                _ => alternative.to_owned(),
            },
        )
        .collect::<Vec<_>>()
        .join("/")
}

/// Split at `separator` wherever it is not inside a `[filter]`.
fn split_outside_filters(text: &str, separator: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0_usize;
    let mut start = 0;
    for (index, character) in text.char_indices() {
        match character {
            '[' => depth += 1,
            ']' => depth = depth.saturating_sub(1),
            found if found == separator && depth == 0 => {
                parts.push(&text[start..index]);
                start = index + found.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&text[start..]);
    parts
}

/// The selection `yt-dlp` downloads. A replay names the audio of a pair first: that
/// track is small and whole within seconds, and a copy that is still downloading plays
/// from disk only beside its whole audio (#1130). A saved video keeps the order asked.
fn download_format(request: &MediaDownloadRequest) -> String {
    let selector = request.format_selector.as_deref().unwrap_or(DEFAULT_FORMAT);
    match request.purpose {
        DownloadPurpose::ReplayCache => audio_first_format(selector),
        DownloadPurpose::UserSave => selector.to_owned(),
    }
}

fn download_with_yt_dlp(
    executable: &Path,
    request: &MediaDownloadRequest,
    access: &[String],
    job_id: DownloadJobId,
    control: &Arc<DownloadControl>,
    events: &Arc<Mutex<VecDeque<MediaDownloadEvent>>>,
    notify: &Notify,
) -> Result<DownloadChildOutput, ProcessFailure> {
    let staging = request.target.staging_directory.as_path();
    let output_template = format!("{}.%(ext)s", request.target.file_stem);
    let is_replay = request.purpose == DownloadPurpose::ReplayCache;
    let is_youtube_replay = is_replay && youtube_video_id(&request.source_url).is_some();
    let match_filter = if is_youtube_replay {
        "!is_live & availability=public"
    } else {
        "!is_live"
    };
    let mut command = base_yt_dlp_command(executable);
    command
        .arg("--continue")
        .arg("--match-filters")
        .arg(match_filter)
        .arg("--abort-on-error")
        .arg("--max-filesize")
        .arg(request.max_bytes.to_string())
        .arg("--format")
        .arg(download_format(request))
        .arg("--paths")
        .arg(staging)
        .arg("--output")
        .arg(output_template)
        .arg("--newline")
        .arg("--progress")
        .arg("--progress-delta")
        .arg("0.1")
        .arg("--progress-template")
        .arg(format!(
            "download:{PROGRESS_PREFIX}%(progress.downloaded_bytes)s\t%(progress.total_bytes)s\t%(progress.total_bytes_estimate)s"
        ))
        .arg("--print")
        .arg(format!("after_move:{OUTPUT_PREFIX}%(filepath)j"))
        .arg("--print")
        .arg(format!(
            "after_move:{META_PREFIX}%(id)s\t%(duration)s\t%(height)s\t%(vcodec)s\t%(acodec)s\t%(fps)s\t%(availability)s\t%(is_live)s\t%(live_status)s\t%(drm)s"
        ));
    let selector = request.format_selector.as_deref().unwrap_or(DEFAULT_FORMAT);
    let audio_first = is_replay && download_format(request) != selector;
    if audio_first {
        // What is about to be downloaded, so the progress of a small audio that
        // comes first is not shown as the progress of the whole.
        command.arg("--print").arg(format!(
            "before_dl:{PLAN_PREFIX}%(requested_formats.:.format_id)j"
        ));
    }
    if is_replay {
        command.arg("--keep-video").arg("--print").arg(format!(
            "after_move:{TRACKS_PREFIX}%(requested_formats.:.format_id)j\t%(requested_formats.:.ext)j\t%(requested_formats.:.vcodec)j\t%(requested_formats.:.acodec)j"
        ));
    }
    if request.container == DownloadContainer::Matroska {
        command
            .arg("--merge-output-format")
            .arg("mkv")
            .arg("--remux-video")
            .arg("mkv");
    }
    if let Some(ffmpeg) = request.ffmpeg_location.as_deref() {
        command.arg("--ffmpeg-location").arg(ffmpeg);
    }
    command.args(access).arg("--").arg(&request.source_url);

    let mut tool = spawn_grouped(&mut command, control)?;
    let stdout = tool.child.stdout.take().ok_or(ProcessFailure::Io)?;
    let stderr = tool.child.stderr.take().ok_or(ProcessFailure::Io)?;
    let output_path = Arc::new(Mutex::new(None));
    let print_meta = Arc::new(Mutex::new(None));
    let track_spec = Arc::new(Mutex::new(None));
    let reader_output = Arc::clone(&output_path);
    let reader_meta = Arc::clone(&print_meta);
    let reader_tracks = Arc::clone(&track_spec);
    let reader_events = Arc::clone(events);
    let reader_notify = Arc::clone(notify);
    let stdout_reader = thread::spawn(move || {
        read_download_output(
            stdout,
            job_id,
            &reader_events,
            &reader_notify,
            &reader_output,
            &reader_meta,
            &reader_tracks,
            audio_first,
        )
    });
    let stderr_reader = thread::spawn(move || read_bounded(stderr, MAX_DIAGNOSTIC_BYTES));
    let staging_limit = if is_replay {
        request.max_bytes.saturating_mul(3)
    } else {
        request.max_bytes
    };
    // Windows refuses to look at a file that is just being removed, and the measurement would
    // take that for a folder over its limit. Without a limit there is nothing to measure.
    let unlimited = cfg!(windows) && staging_limit == u64::MAX;
    let status = monitor_child(
        &mut tool,
        control,
        (!unlimited).then_some((staging, request.max_bytes, staging_limit)),
    );
    let reader = stdout_reader
        .join()
        .map_err(|_| ProcessFailure::Io)?
        .map_err(|_| ProcessFailure::Io);
    let _ = stderr_reader.join();
    let status = status?;
    reader?;
    if !status.success() {
        return Err(ProcessFailure::Exit(status));
    }
    let path = output_path
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let meta = print_meta
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let tracks = track_spec
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    Ok((path, meta, tracks))
}

/// A started tool with everything it starts itself.
struct ToolProcess {
    child: Child,
    #[cfg(windows)]
    job: okp_core::windows_job::ToolJob,
}

fn spawn_grouped(
    command: &mut Command,
    control: &Arc<DownloadControl>,
) -> Result<ToolProcess, ProcessFailure> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    unsafe {
        command.pre_exec(|| {
            if libc::setpgid(0, 0) != 0 {
                return Err(io::Error::last_os_error());
            }
            let _ = libc::nice(10);
            #[cfg(target_os = "linux")]
            {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::getppid() == 1 {
                    libc::raise(libc::SIGKILL);
                }
            }
            Ok(())
        });
    }
    #[cfg(windows)]
    let job =
        okp_core::windows_job::ToolJob::prepare(command, true).map_err(|_| ProcessFailure::Io)?;
    let child = okp_core::process_spawn::spawn(command).map_err(|error| {
        if matches!(
            error.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
        ) {
            ProcessFailure::ToolUnavailable
        } else {
            ProcessFailure::Io
        }
    })?;
    #[cfg(unix)]
    if control.register(child.id()).is_err() {
        let mut child = child;
        let _ = child.kill();
        let _ = child.wait();
        return Err(ProcessFailure::Io);
    }
    #[cfg(windows)]
    {
        // `monitor_child` sees a cancellation and stops the job.
        let _ = control;
        if job.adopt(&child).is_err() {
            let mut child = child;
            let _ = child.kill();
            let _ = child.wait();
            return Err(ProcessFailure::Io);
        }
    }
    Ok(ToolProcess {
        child,
        #[cfg(windows)]
        job,
    })
}

fn monitor_child(
    tool: &mut ToolProcess,
    control: &Arc<DownloadControl>,
    staged_limit: Option<(&Path, u64, u64)>,
) -> Result<ExitStatus, ProcessFailure> {
    let child = &mut tool.child;
    #[cfg(unix)]
    let pid = child.id();
    let mut stopping_since = None;
    let mut limit_exceeded = false;
    loop {
        if let Some((directory, max_file_bytes, limit)) = staged_limit {
            match directory_bytes(directory, max_file_bytes, limit) {
                Ok(bytes) if bytes > limit => limit_exceeded = true,
                Ok(_) => {}
                Err(_) => limit_exceeded = true,
            }
        }
        if control.is_cancelled() || limit_exceeded {
            let started = stopping_since.get_or_insert_with(|| {
                #[cfg(unix)]
                control.signal_process_group(libc::SIGTERM);
                #[cfg(windows)]
                tool.job.stop();
                Instant::now()
            });
            if started.elapsed() >= PROCESS_TERM_GRACE {
                #[cfg(unix)]
                control.signal_process_group(libc::SIGKILL);
                #[cfg(windows)]
                tool.job.stop();
            }
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if control.is_cancelled() || limit_exceeded || !status.success() {
                    #[cfg(unix)]
                    control.signal_process_group(libc::SIGKILL);
                    #[cfg(windows)]
                    tool.job.stop();
                }
                #[cfg(unix)]
                control.clear(pid);
                if control.is_cancelled() {
                    return Err(ProcessFailure::Cancelled);
                }
                if limit_exceeded {
                    return Err(ProcessFailure::OutputLimit);
                }
                return Ok(status);
            }
            Ok(None) => thread::sleep(PROCESS_POLL_INTERVAL),
            Err(_) => {
                #[cfg(unix)]
                control.signal_process_group(libc::SIGKILL);
                #[cfg(windows)]
                tool.job.stop();
                let _ = child.wait();
                #[cfg(unix)]
                control.clear(pid);
                return if control.is_cancelled() {
                    Err(ProcessFailure::Cancelled)
                } else {
                    Err(ProcessFailure::Io)
                };
            }
        }
    }
}

fn read_bounded(mut reader: impl Read, limit: usize) -> io::Result<Vec<u8>> {
    let mut output = Vec::new();
    let mut buffer = [0_u8; 8192];
    let mut overflow = false;
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        if output.len().saturating_add(read) <= limit {
            output.extend_from_slice(&buffer[..read]);
        } else {
            overflow = true;
        }
    }
    if overflow {
        Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            "process output exceeded limit",
        ))
    } else {
        Ok(output)
    }
}

#[allow(clippy::too_many_arguments)]
fn read_download_output(
    stdout: impl Read,
    job_id: DownloadJobId,
    events: &Arc<Mutex<VecDeque<MediaDownloadEvent>>>,
    notify: &Notify,
    output_path: &Mutex<Option<PathBuf>>,
    print_meta: &Mutex<Option<DownloadPrintMeta>>,
    track_spec: &Mutex<Option<DownloadTrackSpec>>,
    audio_first: bool,
) -> io::Result<()> {
    let mut last_downloaded_bytes = 0;
    // `yt-dlp` reports each file by itself. The audio of a pair that comes first is a
    // hundredth of the download: shown as a percentage it would run to 100 and fall
    // back to 1 when the video starts. Until then the progress has no total.
    let mut in_leading_audio = false;
    for line in BufReader::new(stdout).split(b'\n') {
        // An odd byte in a line for information must not fail a finished download.
        let line = line?;
        let line = String::from_utf8_lossy(&line);
        let line = line.trim_end_matches('\r');
        if audio_first && let Some(plan) = line.strip_prefix(PLAN_PREFIX) {
            in_leading_audio =
                serde_json::from_str::<Vec<String>>(plan).is_ok_and(|formats| formats.len() == 2);
        } else if in_leading_audio && leading_file_was_on_disk(line) {
            // A download taken up again: the audio is there, and the video counts
            // on from what it has, so its count never starts again.
            in_leading_audio = false;
        } else if let Some(mut progress) = parse_progress_line(job_id, line) {
            if in_leading_audio {
                if progress.downloaded_bytes < last_downloaded_bytes {
                    // The count starts again: the video has begun.
                    in_leading_audio = false;
                    last_downloaded_bytes = 0;
                } else {
                    progress.total_bytes = None;
                }
            }
            last_downloaded_bytes = last_downloaded_bytes.max(progress.downloaded_bytes);
            progress.downloaded_bytes = last_downloaded_bytes;
            push_event(events, notify, MediaDownloadEvent::Progress(progress));
        } else if let Some(path) = parse_output_line(line) {
            *output_path
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(path);
        } else if let Some(meta) = parse_meta_line(line) {
            *print_meta
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(meta);
        } else if line.starts_with(TRACKS_PREFIX) {
            *track_spec
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = parse_tracks_line(line);
        }
    }
    Ok(())
}

fn is_safe_track_token(token: &str, max_len: usize) -> bool {
    !token.is_empty()
        && token.len() <= max_len
        && token != "."
        && !token.contains("..")
        && !token.starts_with('.')
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn parse_tracks_line(line: &str) -> Option<DownloadTrackSpec> {
    let fields: Vec<&str> = line.strip_prefix(TRACKS_PREFIX)?.split('\t').collect();
    if fields.len() != 4 {
        return None;
    }
    let ids: Vec<String> = serde_json::from_str(fields[0]).ok()?;
    let exts: Vec<String> = serde_json::from_str(fields[1]).ok()?;
    let vcodecs: Vec<String> = serde_json::from_str(fields[2]).ok()?;
    let acodecs: Vec<String> = serde_json::from_str(fields[3]).ok()?;
    if ids.len() != 2 || exts.len() != 2 || vcodecs.len() != 2 || acodecs.len() != 2 {
        return None;
    }

    let has_codec = |raw: &str| {
        let trimmed = raw.trim();
        !trimmed.is_empty()
            && !trimmed.eq_ignore_ascii_case("none")
            && !trimmed.eq_ignore_ascii_case("na")
    };
    let is_none_codec = |raw: &str| raw.trim().eq_ignore_ascii_case("none");

    let mut video: Option<(String, String)> = None;
    let mut audio: Option<(String, String)> = None;
    for idx in 0..2 {
        let id = &ids[idx];
        let ext = &exts[idx];
        if !is_safe_track_token(id, 128)
            || !is_safe_track_token(ext, 16)
            || matches!(
                ext.to_ascii_lowercase().as_str(),
                "part" | "ytdl" | "temp" | "tmp"
            )
        {
            return None;
        }
        let v_ok = has_codec(&vcodecs[idx]);
        let a_ok = has_codec(&acodecs[idx]);
        let v_none = is_none_codec(&vcodecs[idx]);
        let a_none = is_none_codec(&acodecs[idx]);
        if v_ok && a_none {
            if video.is_some() {
                return None;
            }
            video = Some((id.clone(), ext.clone()));
        } else if a_ok && v_none {
            if audio.is_some() {
                return None;
            }
            audio = Some((id.clone(), ext.clone()));
        } else {
            return None;
        }
    }

    Some(DownloadTrackSpec {
        video: video?,
        audio: audio?,
    })
}

fn parse_meta_line(line: &str) -> Option<DownloadPrintMeta> {
    let fields: Vec<&str> = line.strip_prefix(META_PREFIX)?.split('\t').collect();
    if !(5..=10).contains(&fields.len()) {
        return None;
    }
    let parse_str = |raw: &str| {
        let trimmed = raw.trim();
        (!trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("na") && trimmed != "None")
            .then(|| trimmed.to_owned())
    };
    let parse_duration = |raw: &str| {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("na")
            || trimmed.eq_ignore_ascii_case("none")
        {
            return None;
        }
        trimmed
            .parse::<f64>()
            .ok()
            .filter(|secs| secs.is_finite() && *secs > 0.0)
    };
    let parse_height = |raw: &str| {
        parse_optional_u64(raw).or_else(|| {
            let trimmed = raw.trim();
            trimmed
                .parse::<f64>()
                .ok()
                .filter(|h| h.is_finite() && *h > 0.0)
                .map(|h| h.round() as u64)
        })
    };
    let parse_codec = |raw: &str| {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("na")
            || trimmed.eq_ignore_ascii_case("none")
        {
            if trimmed.eq_ignore_ascii_case("none") && trimmed == "none" {
                Some(false)
            } else {
                None
            }
        } else {
            Some(true)
        }
    };
    let parse_video_codec = |raw: &str| {
        let trimmed = raw.trim();
        (!trimmed.is_empty()
            && !trimmed.eq_ignore_ascii_case("na")
            && !trimmed.eq_ignore_ascii_case("none"))
        .then(|| trimmed.to_owned())
    };
    let parse_opt_bool = |raw: &str| {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("true") {
            Some(true)
        } else if trimmed.eq_ignore_ascii_case("false") {
            Some(false)
        } else {
            None
        }
    };
    let parse_drm = |raw: &str| {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("na")
            || trimmed.eq_ignore_ascii_case("none")
            || trimmed.eq_ignore_ascii_case("false")
        {
            Some(false)
        } else {
            Some(true)
        }
    };
    Some(DownloadPrintMeta {
        video_id: parse_str(fields[0]),
        duration: parse_duration(fields[1]),
        video_height: parse_height(fields[2]).filter(|h| *h > 0),
        has_video: parse_codec(fields[3]),
        has_audio: parse_codec(fields[4]),
        video_codec: parse_video_codec(fields[3]),
        fps: fields.get(5).and_then(|raw| parse_duration(raw)),
        availability: fields.get(6).and_then(|raw| parse_str(raw)),
        is_live: fields.get(7).and_then(|raw| parse_opt_bool(raw)),
        live_status: fields.get(8).and_then(|raw| parse_str(raw)),
        has_drm: fields.get(9).and_then(|raw| parse_drm(raw)),
    })
}

fn parse_progress_line(job_id: DownloadJobId, line: &str) -> Option<MediaDownloadProgress> {
    let fields: Vec<&str> = line.strip_prefix(PROGRESS_PREFIX)?.split('\t').collect();
    if fields.len() != 3 {
        return None;
    }
    let downloaded_bytes = parse_optional_u64(fields[0])?;
    let total_bytes = parse_optional_u64(fields[1]).or_else(|| parse_optional_u64(fields[2]));
    Some(MediaDownloadProgress {
        job_id,
        downloaded_bytes,
        total_bytes,
    })
}

/// A file that was whole before this run is reported once, with its size and no count
/// of bytes downloaded.
fn leading_file_was_on_disk(line: &str) -> bool {
    line.strip_prefix(PROGRESS_PREFIX).is_some_and(|rest| {
        let mut fields = rest.split('\t');
        fields
            .next()
            .is_some_and(|count| parse_optional_u64(count).is_none())
            && fields.next().and_then(parse_optional_u64).is_some()
    })
}

fn parse_optional_u64(value: &str) -> Option<u64> {
    let value = value.trim();
    if value.is_empty() || value.eq_ignore_ascii_case("na") || value.eq_ignore_ascii_case("none") {
        None
    } else {
        value.parse().ok()
    }
}

fn parse_output_line(line: &str) -> Option<PathBuf> {
    let encoded = line.strip_prefix(OUTPUT_PREFIX)?;
    serde_json::from_str::<String>(encoded)
        .ok()
        .map(PathBuf::from)
}

fn directory_bytes(root: &Path, max_file_bytes: u64, stop_after: u64) -> io::Result<u64> {
    let mut total = 0_u64;
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        // The extractor renames and removes its part files while they are measured. What is
        // gone by now takes no space; only the staging directory itself has to be there.
        let entries = match fs::read_dir(&directory) {
            Err(error) if error.kind() == io::ErrorKind::NotFound && directory != root => continue,
            entries => entries?,
        };
        for entry in entries {
            let entry = match entry {
                // macOS tells only here that the folder was removed after it was opened.
                Err(error) if error.kind() == io::ErrorKind::NotFound && directory != root => break,
                entry => entry?,
            };
            let metadata = match fs::symlink_metadata(entry.path()) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                metadata => metadata?,
            };
            if metadata.file_type().is_symlink() {
                // Never traverse or inspect symlink targets while measuring staged size.
                continue;
            }
            if metadata.is_dir() {
                pending.push(entry.path());
            } else if metadata.is_file() {
                let len = metadata.len();
                if len > max_file_bytes {
                    return Ok(stop_after.saturating_add(1));
                }
                total = total.saturating_add(len);
                if total > stop_after {
                    return Ok(total);
                }
            }
        }
    }
    Ok(total)
}

enum CompletedOutputError {
    Invalid,
    TooLarge,
}

#[cfg_attr(not(test), allow(dead_code))]
fn validate_completed_output(
    staging: &Path,
    file_stem: &str,
    reported: Option<&Path>,
    max_bytes: u64,
) -> Result<DownloadedMedia, CompletedOutputError> {
    validate_completed_output_with_limits(staging, file_stem, reported, max_bytes, max_bytes)
}

fn validate_completed_output_with_limits(
    staging: &Path,
    file_stem: &str,
    reported: Option<&Path>,
    max_file_bytes: u64,
    max_staging_bytes: u64,
) -> Result<DownloadedMedia, CompletedOutputError> {
    let reported = reported.ok_or(CompletedOutputError::Invalid)?;
    let path = if reported.is_absolute() {
        reported.to_path_buf()
    } else {
        staging.join(reported)
    };
    let metadata = fs::symlink_metadata(&path).map_err(|_| CompletedOutputError::Invalid)?;
    if !metadata.file_type().is_file() || metadata.len() == 0 {
        return Err(CompletedOutputError::Invalid);
    }
    if metadata.len() > max_file_bytes
        || directory_bytes(staging, max_file_bytes, max_staging_bytes)
            .map_err(|_| CompletedOutputError::Invalid)?
            > max_staging_bytes
    {
        return Err(CompletedOutputError::TooLarge);
    }
    let canonical_staging = fs::canonicalize(staging).map_err(|_| CompletedOutputError::Invalid)?;
    let canonical_path = fs::canonicalize(&path).map_err(|_| CompletedOutputError::Invalid)?;
    if canonical_path.parent() != Some(canonical_staging.as_path()) {
        return Err(CompletedOutputError::Invalid);
    }
    let extension = canonical_path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .filter(|extension| {
            !extension.is_empty()
                && extension.len() <= 16
                && extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
                && !matches!(extension.as_str(), "part" | "ytdl" | "temp" | "tmp")
        })
        .ok_or(CompletedOutputError::Invalid)?;
    let expected_name = format!("{file_stem}.{extension}");
    if canonical_path.file_name().and_then(|name| name.to_str()) != Some(expected_name.as_str()) {
        return Err(CompletedOutputError::Invalid);
    }
    if looks_like_text_payload(&canonical_path) {
        return Err(CompletedOutputError::Invalid);
    }
    Ok(DownloadedMedia {
        path: canonical_path,
        byte_len: metadata.len(),
        extension,
    })
}

fn looks_like_text_payload(path: &Path) -> bool {
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut buf = [0u8; 512];
    let Ok(n) = file.read(&mut buf) else {
        return false;
    };
    let head = &buf[..n];
    let without_bom = head.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(head);
    let mut start = 0;
    while start < without_bom.len() && matches!(without_bom[start], b' ' | b'\t' | b'\r' | b'\n') {
        start += 1;
    }
    let trimmed = &without_bom[start..];
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed[..trimmed.len().min(64)].to_ascii_lowercase();
    const PREFIXES: &[&[u8]] = &[
        b"<!",
        b"<html",
        b"<?xml",
        b"{",
        b"#extm3u",
        b"# mpv edl",
        b"#mpv edl",
        b"[playlist]",
    ];
    PREFIXES.iter().any(|prefix| lower.starts_with(prefix))
}

fn retain_only_paths(directory: &Path, keep: &[&Path]) -> io::Result<()> {
    let canonical_staging = fs::canonicalize(directory)?;
    let keep_names: Vec<_> = keep
        .iter()
        .filter_map(|path| {
            if path.parent() == Some(canonical_staging.as_path()) {
                path.file_name().map(std::ffi::OsStr::to_os_string)
            } else {
                fs::canonicalize(path)
                    .ok()
                    .filter(|canon| canon.parent() == Some(canonical_staging.as_path()))
                    .and_then(|canon| canon.file_name().map(std::ffi::OsStr::to_os_string))
            }
        })
        .collect();
    for entry in fs::read_dir(&canonical_staging)? {
        let entry = entry?;
        if keep_names.iter().any(|name| name == &entry.file_name()) {
            continue;
        }
        let metadata = fs::symlink_metadata(entry.path())?;
        if metadata.file_type().is_dir() {
            fs::remove_dir_all(entry.path())?;
        } else {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

/// What needs no shell script in place of yt-dlp, so that it runs on Windows too.
#[cfg(test)]
mod output_tests {
    use super::*;

    #[test]
    fn audio_first_format_names_the_audio_of_each_pair_first() {
        for (selector, expected) in [
            ("bestvideo+bestaudio/best", "bestaudio+bestvideo/best"),
            (
                "bestvideo[height<=2160][vcodec^=av01]+bestaudio[acodec=opus]/best[height<=2160]",
                "bestaudio[acodec=opus]+bestvideo[height<=2160][vcodec^=av01]/best[height<=2160]",
            ),
            // A pair whose first part may carry sound, or says nothing of what it is:
            // with the audio first the download would keep the sound alone.
            ("bestvideo*+bestaudio/best", "bestvideo*+bestaudio/best"),
            ("bv*+ba/b", "bv*+ba/b"),
            ("best+bestaudio", "best+bestaudio"),
            ("401+251", "401+251"),
            ("bestvideo+251", "bestvideo+251"),
            ("bestvideo+bestaudio*", "bestvideo+bestaudio*"),
            ("wv.2+wa[abr<64]", "wa[abr<64]+wv.2"),
            // A filter may hold the separators.
            (
                "bv[format_note!*=a/b+c]+ba/b",
                "ba+bv[format_note!*=a/b+c]/b",
            ),
            // Already audio first, not a pair, or not safe to read: unchanged.
            ("bestaudio+bestvideo", "bestaudio+bestvideo"),
            ("ba[acodec=opus]+bv", "ba[acodec=opus]+bv"),
            ("best", "best"),
            ("bv+ba+ba", "bv+ba+ba"),
            ("(bv+ba)/b", "(bv+ba)/b"),
            ("", ""),
        ] {
            assert_eq!(audio_first_format(selector), expected, "{selector}");
        }
    }

    #[test]
    fn a_line_in_another_encoding_does_not_fail_a_finished_download() {
        let notify: Notify = Arc::new(|| {});
        let (output, meta) = (Mutex::new(None), Mutex::new(None));
        // What yt-dlp says about "Фильм.mp4" in the Russian code page of Windows.
        let mut said =
            b"OKP-META\t\xd4\xe8\xeb\xfc\xec\t24.0\t1080\tavc1\tmp4a\t29.97\r\n".to_vec();
        said.extend_from_slice(b"OKP-OUTPUT\t\"/stage/media.mkv\"\r\n");
        read_download_output(
            said.as_slice(),
            DownloadJobId(7),
            &Arc::new(Mutex::new(VecDeque::new())),
            &notify,
            &output,
            &meta,
            &Mutex::new(None),
            false,
        )
        .expect("the download is finished");
        assert_eq!(
            output.into_inner().unwrap().as_deref(),
            Some(Path::new("/stage/media.mkv"))
        );
        assert_eq!(meta.into_inner().unwrap().unwrap().video_height, Some(1080));
    }

    /// The percentages shown while `yt-dlp` says this.
    fn percentages(said: &str, audio_first: bool) -> Vec<u8> {
        let notify: Notify = Arc::new(|| {});
        let events = Arc::new(Mutex::new(VecDeque::new()));
        read_download_output(
            said.as_bytes(),
            DownloadJobId(7),
            &events,
            &notify,
            &Mutex::new(None),
            &Mutex::new(None),
            &Mutex::new(None),
            audio_first,
        )
        .expect("the output is read");
        let events = events.lock().unwrap();
        events
            .iter()
            .filter_map(|event| match event {
                MediaDownloadEvent::Progress(progress) => progress.percent(),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_percentage_of_a_replay_whose_audio_comes_first_never_falls_back() {
        // A five megabyte audio, then a five hundred megabyte video.
        let mut said = String::from("OKP-PLAN\t[\"251\", \"401\"]\n");
        for megabytes in [0, 2, 5] {
            said.push_str(&format!(
                "OKP-PROGRESS\t{}\t5000000\tNA\n",
                megabytes * 1_000_000
            ));
        }
        for megabytes in [0, 5, 250, 500] {
            said.push_str(&format!(
                "OKP-PROGRESS\t{}\t500000000\tNA\n",
                megabytes * 1_000_000
            ));
        }
        let shown = percentages(&said, true);
        assert_eq!(shown, vec![0, 1, 50, 100], "the video alone is counted");

        // Taken up again after it was set aside: the audio is on disk and the video
        // counts on from the two hundred megabytes it has.
        let mut resumed = String::from("OKP-PLAN\t[\"251\", \"401\"]\n");
        resumed.push_str("OKP-PROGRESS\tNA\t5000000\tNA\n");
        for megabytes in [200, 350, 500] {
            resumed.push_str(&format!(
                "OKP-PROGRESS\t{}\t500000000\tNA\n",
                megabytes * 1_000_000
            ));
        }
        assert_eq!(percentages(&resumed, true), vec![40, 70, 100]);

        // A download that is one file has its percentage from the start.
        let single = said.replace("[\"251\", \"401\"]", "NA");
        assert_eq!(percentages(&single, true)[..3], [0, 40, 100]);
        // A saved video comes video first and is counted as before.
        assert_eq!(percentages(&said, false)[..3], [0, 40, 100]);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    use okp_core::media_download::{DownloadPurpose, DownloadTarget};
    use tempfile::TempDir;

    fn executable(root: &Path, body: &str) -> PathBuf {
        let path = root.join("fake-yt-dlp");
        okp_test_fixtures::write_executable(
            &path,
            format!("#!/usr/bin/env bash\nset -eu\n{body}\n"),
        );
        path
    }

    /// A request into `root/staging`, which the caller (this test) creates and owns.
    fn request(root: &Path, container: DownloadContainer, max_bytes: u64) -> MediaDownloadRequest {
        let staging = root.join("staging");
        fs::create_dir(&staging).expect("staging directory");
        MediaDownloadRequest::public_vod(
            "https://video.example.test/watch?v=public",
            DownloadTarget::new(&staging, "media").expect("safe staging target"),
            DownloadPurpose::UserSave,
            container,
            max_bytes,
        )
        .expect("public VOD request")
    }

    fn start(request: MediaDownloadRequest, program: PathBuf) -> MediaDownloadJob {
        MediaDownloadJob::start(DownloadJobId(7), request, program, Arc::new(|| {}))
            .expect("worker should start")
    }

    fn wait_for_terminal(job: &MediaDownloadJob) -> Vec<MediaDownloadEvent> {
        let deadline = Instant::now() + crate::WAIT_LIMIT;
        let mut received = Vec::new();
        loop {
            received.extend(job.drain_events());
            if received
                .iter()
                .any(|event| matches!(event, MediaDownloadEvent::Terminal { .. }))
            {
                return received;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for the job: {received:?}"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn terminal_outcome(events: &[MediaDownloadEvent]) -> &MediaDownloadOutcome {
        events
            .iter()
            .find_map(|event| match event {
                MediaDownloadEvent::Terminal { job_id, outcome } => {
                    assert_eq!(*job_id, DownloadJobId(7));
                    Some(outcome)
                }
                _ => None,
            })
            .expect("terminal outcome")
    }

    fn entries(path: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(path)
            .expect("directory")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }

    #[cfg(target_os = "linux")]
    fn process_exists(pid: libc::pid_t) -> bool {
        match fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => stat
                .rsplit_once(") ")
                .and_then(|(_, suffix)| suffix.chars().next())
                .is_some_and(|state| state != 'Z'),
            Err(_) => false,
        }
    }

    const STAGE_FROM_ARGS: &str = r#"
stage=''
previous=''
for argument in "$@"; do
  if [ "$previous" = "--paths" ]; then stage="$argument"; fi
  previous="$argument"
done"#;

    #[test]
    fn completed_job_reports_progress_and_real_suffix_under_isolated_policy() {
        let root = TempDir::new().expect("temp root");
        let arguments = root.path().join("arguments.txt");
        let program = executable(
            root.path(),
            &format!(
                r#"
printf '%s\n' "$@" >> '{}'
for argument in "$@"; do
  if [ "$argument" = "--no-netrc" ]; then exit 2; fi
  if [ "$argument" = "--dump-single-json" ]; then
    printf '%s\n' '{{"_type":"video","is_live":false,"live_status":"not_live"}}'
    exit 0
  fi
done
{STAGE_FROM_ARGS}
printf 'complete-media' > "$stage/media.mp4"
printf 'temporary' > "$stage/media.f137.mp4"
printf 'OKP-PROGRESS\t7\t14\tNA\n'
printf 'OKP-OUTPUT\t"%s"\n' "$stage/media.mp4"
"#,
                arguments.display()
            ),
        );
        let mut selected = request(root.path(), DownloadContainer::Preserve, 1024);
        selected.format_selector = Some("best[height<=1080]".into());
        let job = start(selected, program);
        let events = wait_for_terminal(&job);

        assert!(matches!(
            events.first(),
            Some(MediaDownloadEvent::Started { job_id }) if *job_id == DownloadJobId(7)
        ));
        assert!(events.iter().any(|event| matches!(
            event,
            MediaDownloadEvent::Progress(MediaDownloadProgress {
                job_id: DownloadJobId(7),
                downloaded_bytes: 7,
                total_bytes: Some(14),
            })
        )));
        let MediaDownloadOutcome::Completed(media) = terminal_outcome(&events) else {
            panic!("job did not complete: {events:?}");
        };
        assert_eq!(media.extension, "mp4");
        assert_eq!(media.byte_len, 14);
        assert_eq!(
            fs::read(&media.path).expect("completed bytes"),
            b"complete-media"
        );
        assert_eq!(
            entries(&root.path().join("staging")),
            ["media.mp4"],
            "finalization keeps only the completed file"
        );

        let arguments = fs::read_to_string(arguments).expect("recorded arguments");
        let lines: Vec<&str> = arguments.lines().collect();
        for required in [
            "--ignore-config",
            "--no-config-locations",
            "--no-playlist",
            "--no-cookies",
            "--no-cookies-from-browser",
            "--no-cache-dir",
            "--match-filters",
            "!is_live",
            "--max-filesize",
            "1024",
            "best[height<=1080]",
            "--progress-template",
            "--print",
        ] {
            assert!(lines.contains(&required), "missing argument {required:?}");
        }
        assert!(!lines.contains(&"--cookies"));
        assert!(!lines.contains(&"--cookies-from-browser"));
        assert_eq!(
            lines
                .iter()
                .filter(|argument| **argument == "https://video.example.test/watch?v=public")
                .count(),
            2,
            "the probe and the download each get exactly one source"
        );
    }

    #[test]
    fn a_shell_can_name_its_own_ffmpeg() {
        let root = TempDir::new().expect("temp root");
        let arguments = root.path().join("arguments.txt");
        let program = executable(
            root.path(),
            &format!(
                r#"
case " $* " in
  *" --dump-single-json "*) printf '%s\n' '{{"_type":"video","is_live":false}}'; exit 0 ;;
esac
printf '%s\n' "$@" > '{}'
{STAGE_FROM_ARGS}
printf 'mkv' > "$stage/media.mkv"
printf 'OKP-OUTPUT\t"%s"\n' "$stage/media.mkv"
"#,
                arguments.display()
            ),
        );
        let mut request = request(root.path(), DownloadContainer::Matroska, 1024);
        request.ffmpeg_location = Some(PathBuf::from("/player/ffmpeg"));
        let events = wait_for_terminal(&start(request, program));
        assert!(matches!(
            terminal_outcome(&events),
            MediaDownloadOutcome::Completed(_)
        ));
        let arguments = fs::read_to_string(arguments).expect("recorded arguments");
        assert!(arguments.contains("--ffmpeg-location\n/player/ffmpeg\n"));
    }

    #[test]
    fn matroska_request_is_truthful_about_the_post_move_file() {
        let root = TempDir::new().expect("temp root");
        let arguments = root.path().join("arguments.txt");
        let program = executable(
            root.path(),
            &format!(
                r#"
printf '%s\n' "$@" >> '{}'
case " $* " in
  *" --dump-single-json "*) printf '%s\n' '{{"_type":"video","is_live":false}}'; exit 0 ;;
esac
{STAGE_FROM_ARGS}
printf 'mkv' > "$stage/media.mkv"
printf 'OKP-OUTPUT\t"%s"\n' "$stage/media.mkv"
"#,
                arguments.display()
            ),
        );
        let job = start(
            request(root.path(), DownloadContainer::Matroska, 1024),
            program,
        );
        let events = wait_for_terminal(&job);
        let MediaDownloadOutcome::Completed(media) = terminal_outcome(&events) else {
            panic!("job did not complete: {events:?}");
        };
        assert_eq!(
            media.path.file_name().and_then(|name| name.to_str()),
            Some("media.mkv")
        );
        assert_eq!(media.extension, "mkv");
        let arguments = fs::read_to_string(arguments).expect("recorded arguments");
        let lines: Vec<&str> = arguments.lines().collect();
        assert!(lines.contains(&"--merge-output-format"));
        assert!(lines.contains(&"--remux-video"));
        assert!(lines.iter().filter(|value| **value == "mkv").count() >= 2);
    }

    #[test]
    fn playlist_and_live_probe_results_are_terminal_rejections_without_download() {
        for (name, metadata, expected) in [
            (
                "playlist",
                r#"{"_type":"playlist","entries":[{"id":"one"}]}"#,
                DownloadRejection::Playlist,
            ),
            (
                "live",
                r#"{"_type":"video","is_live":true,"live_status":"is_live"}"#,
                DownloadRejection::LiveStream,
            ),
        ] {
            let root = TempDir::new().expect("temp root");
            let downloaded = root.path().join("download-ran");
            let program = executable(
                root.path(),
                &format!(
                    r#"
case " $* " in
  *" --dump-single-json "*) printf '%s\n' '{}'; exit 0 ;;
esac
touch '{}'
exit 9
"#,
                    metadata,
                    downloaded.display()
                ),
            );
            let job = start(
                request(root.path(), DownloadContainer::Preserve, 1024),
                program,
            );
            let events = wait_for_terminal(&job);

            assert_eq!(
                terminal_outcome(&events),
                &MediaDownloadOutcome::Rejected(expected),
                "wrong rejection for {name}"
            );
            assert!(!downloaded.exists(), "download ran for rejected {name}");
            assert!(entries(&root.path().join("staging")).is_empty());
        }
    }

    #[test]
    fn missing_tool_fails_with_the_install_hint() {
        let root = TempDir::new().expect("temp root");
        let job = start(
            request(root.path(), DownloadContainer::Preserve, 1024),
            root.path().join("no-such-yt-dlp"),
        );
        let events = wait_for_terminal(&job);
        assert_eq!(
            terminal_outcome(&events),
            &MediaDownloadOutcome::Failed {
                message: "yt-dlp could not be started; install it and ensure it is executable."
                    .to_owned(),
            }
        );
    }

    // Reads `/proc` to see the descendant die.
    #[cfg(target_os = "linux")]
    #[test]
    fn cancellation_kills_the_process_group_and_leaves_siblings_alone() {
        let root = TempDir::new().expect("temp root");
        let unrelated = root.path().join("keep.txt");
        let descendant_pid = root.path().join("descendant.pid");
        fs::write(&unrelated, b"keep").expect("unrelated fixture");
        let program = executable(
            root.path(),
            &format!(
                r#"
case " $* " in
  *" --dump-single-json "*) printf '%s\n' '{{"_type":"video","is_live":false}}'; exit 0 ;;
esac
{STAGE_FROM_ARGS}
printf 'partial' > "$stage/media.mp4.part"
(trap '' TERM; exec sleep 600) &
printf '%s\n' "$!" > '{}'
trap '' TERM
while :; do sleep 1; done
"#,
                descendant_pid.display()
            ),
        );
        let job = start(
            request(root.path(), DownloadContainer::Preserve, 1024),
            program,
        );

        // The shell creates the pid file before it writes the pid: wait for a number.
        let deadline = Instant::now() + crate::WAIT_LIMIT;
        let pid: libc::pid_t = loop {
            if let Some(pid) = fs::read_to_string(&descendant_pid)
                .ok()
                .filter(|text| text.ends_with('\n'))
                .and_then(|text| text.trim().parse().ok())
            {
                break pid;
            }
            assert!(Instant::now() < deadline, "fake descendant never started");
            thread::sleep(Duration::from_millis(10));
        };
        assert!(process_exists(pid));

        assert!(job.cancel());
        assert!(!job.cancel(), "cancel is idempotent");
        let events = wait_for_terminal(&job);
        assert_eq!(terminal_outcome(&events), &MediaDownloadOutcome::Cancelled);
        assert_eq!(fs::read(&unrelated).expect("unrelated file"), b"keep");
        let deadline = Instant::now() + crate::WAIT_LIMIT;
        while process_exists(pid) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !process_exists(pid),
            "ffmpeg-like descendant survived cancel"
        );
    }

    #[test]
    fn files_that_vanish_while_they_are_measured_do_not_fail_the_download() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("media.mp4"), b"12345").unwrap();
        let measured = AtomicBool::new(false);
        let failure = thread::scope(|scope| {
            scope.spawn(|| {
                // As an extractor joins fragments: write, rename, remove, and the folder too.
                let parts = root.path().join("parts");
                let joined = root.path().join("joined");
                while !measured.load(Ordering::Acquire) {
                    fs::create_dir(&parts).unwrap();
                    fs::write(parts.join("1.part"), b"").unwrap();
                    fs::rename(parts.join("1.part"), &joined).unwrap();
                    fs::remove_file(&joined).unwrap();
                    fs::remove_dir(&parts).unwrap();
                }
            });
            let failure = (0..20_000).find_map(|_| match directory_bytes(root.path(), 10, 10) {
                Ok(5) => None,
                other => Some(format!("{other:?}")),
            });
            measured.store(true, Ordering::Release);
            failure
        });
        assert_eq!(failure, None);
        assert!(directory_bytes(&root.path().join("missing"), 10, 10).is_err());
    }

    #[test]
    fn size_failure_and_process_failure_fail_and_leave_siblings_alone() {
        for (name, body, limit, message) in [
            (
                "size",
                r#"dd if=/dev/zero of="$stage/media.mp4.part" bs=64 count=1 2>/dev/null
trap '' TERM
while :; do sleep 1; done"#,
                16,
                "The download exceeded its staged byte limit.",
            ),
            (
                "exit",
                r#"printf 'partial' > "$stage/media.mp4.part"
exit 7"#,
                1024,
                "yt-dlp download failed with exit status: 7.",
            ),
        ] {
            let root = TempDir::new().expect("temp root");
            let unrelated = root.path().join("keep.txt");
            fs::write(&unrelated, b"keep").expect("unrelated fixture");
            let program = executable(
                root.path(),
                &format!(
                    r#"
case " $* " in
  *" --dump-single-json "*) printf '%s\n' '{{"_type":"video","is_live":false}}'; exit 0 ;;
esac
{STAGE_FROM_ARGS}
{body}
"#
                ),
            );
            let job = start(
                request(root.path(), DownloadContainer::Preserve, limit),
                program,
            );
            let events = wait_for_terminal(&job);

            assert_eq!(
                terminal_outcome(&events),
                &MediaDownloadOutcome::Failed {
                    message: message.to_owned()
                },
                "{name}"
            );
            assert_eq!(fs::read(&unrelated).expect("unrelated file"), b"keep");
        }
    }

    #[test]
    fn shutdown_cancels_and_reaps_the_running_job_before_returning() {
        let root = TempDir::new().expect("temp root");
        let started = root.path().join("started");
        let program = executable(
            root.path(),
            &format!(
                r#"
case " $* " in
  *" --dump-single-json "*) printf '%s\n' '{{"_type":"video","is_live":false}}'; exit 0 ;;
esac
touch '{}'
trap '' TERM
while :; do sleep 1; done
"#,
                started.display()
            ),
        );
        let mut job = start(
            request(root.path(), DownloadContainer::Preserve, 1024),
            program,
        );
        let deadline = Instant::now() + crate::WAIT_LIMIT;
        while !started.exists() {
            assert!(Instant::now() < deadline, "fake download never started");
            thread::sleep(Duration::from_millis(10));
        }

        job.shutdown();

        assert!(job.is_finished());
        let events = job.drain_events();
        assert!(events.iter().any(|event| matches!(
            event,
            MediaDownloadEvent::Terminal {
                outcome: MediaDownloadOutcome::Cancelled,
                ..
            }
        )));
    }

    fn youtube_request(root: &Path) -> MediaDownloadRequest {
        let staging = root.join("staging");
        fs::create_dir(&staging).expect("staging directory");
        MediaDownloadRequest::public_vod(
            "https://www.youtube.com/watch?v=fixture0001",
            DownloadTarget::new(&staging, "media").expect("safe staging target"),
            DownloadPurpose::ReplayCache,
            DownloadContainer::Preserve,
            1024,
        )
        .expect("public VOD request")
    }

    /// Each run's arguments on one line, so a test can tell the runs apart.
    fn runs(path: &Path) -> Vec<String> {
        fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn a_youtube_probe_walks_the_resolvers_public_steps_and_the_download_reuses_the_answer() {
        let root = TempDir::new().expect("temp root");
        let log = root.path().join("runs.txt");
        // Like a YouTube page that only the alternative clients serve (#1239): the
        // plain run and the JavaScript runtime alone fail with exit status 1.
        let program = executable(
            root.path(),
            &format!(
                r#"
printf '%s\n' "$*" >> '{log}'
case " $* " in
  *" --dump-single-json "*)
    case " $* " in
      *"player_client="*) printf '%s\n' '{{"_type":"video","id":"fixture0001","availability":"public","is_live":false}}'; exit 0 ;;
    esac
    echo 'ERROR: [youtube] fixture0001: Requested format is not available' >&2
    exit 1 ;;
esac
{STAGE_FROM_ARGS}
printf 'complete-media' > "$stage/media.mp4"
printf 'OKP-OUTPUT\t"%s"\n' "$stage/media.mp4"
"#,
                log = log.display()
            ),
        );
        let request = youtube_request(root.path());
        let job = MediaDownloadJob::start_with_js_runtime(
            DownloadJobId(7),
            request,
            program,
            vec!["--js-runtimes".into(), "deno:/fixture/deno".into()],
            Arc::new(|| {}),
        )
        .expect("worker should start");
        let events = wait_for_terminal(&job);
        assert!(
            matches!(
                terminal_outcome(&events),
                MediaDownloadOutcome::Completed(_)
            ),
            "{events:?}"
        );

        let runs = runs(&log);
        assert_eq!(runs.len(), 3, "two probes and one download: {runs:?}");
        let probes = &runs[..2];
        for probe in probes {
            assert!(probe.contains("--dump-single-json"));
            assert!(
                probe.contains("--format bestvideo+bestaudio/best"),
                "the probe asks for the download's format: {probe}"
            );
            assert!(probe.contains("--no-cookies"));
            assert!(!probe.contains("--cookies "));
        }
        assert!(probes[0].contains("--js-runtimes deno:/fixture/deno"));
        assert!(!probes[0].contains("player_client="));
        assert!(probes[1].contains("--js-runtimes deno:/fixture/deno"));
        assert!(probes[1].contains("--extractor-args youtube:player_client="));
        let download = &runs[2];
        assert!(download.contains("--paths"));
        assert!(
            download.contains("--js-runtimes deno:/fixture/deno")
                && download.contains("--extractor-args youtube:player_client="),
            "the download reuses the options the probe answered with: {download}"
        );
    }

    #[test]
    fn probe_attempts_puts_js_runtime_first_and_plain_last_for_youtube() {
        let js = vec!["--js-runtimes".to_owned(), "deno:/bin/deno".to_owned()];
        let yt_attempts = probe_attempts("https://www.youtube.com/watch?v=fixture0001", &js);
        assert_eq!(yt_attempts.len(), 3);
        assert_eq!(yt_attempts[0], js);
        assert!(yt_attempts[1].starts_with(&js));
        assert!(yt_attempts[1].len() > js.len());
        assert!(yt_attempts[2].is_empty());

        let yt_no_js = probe_attempts("https://www.youtube.com/watch?v=fixture0001", &[]);
        assert_eq!(yt_no_js.len(), 2);
        assert!(yt_no_js[0].is_empty());
        assert!(!yt_no_js[1].is_empty());

        let non_yt = probe_attempts("https://cdn.example.test/clip.mp4", &js);
        assert_eq!(non_yt, vec![Vec::<String>::new()]);

        let cookies = vec!["--cookies".to_owned(), "/tmp/cookies.txt".to_owned()];
        let yt_with_cookies = probe_attempts_with_cookies(
            "https://www.youtube.com/watch?v=fixture0001",
            &js,
            &cookies,
        );
        assert_eq!(yt_with_cookies.len(), 4);
        assert_eq!(
            yt_with_cookies[3],
            [js.as_slice(), cookies.as_slice()].concat()
        );
        let non_yt_with_cookies =
            probe_attempts_with_cookies("https://cdn.example.test/clip.mp4", &js, &cookies);
        assert_eq!(non_yt_with_cookies, vec![Vec::<String>::new()]);
    }

    #[test]
    fn a_probe_that_fails_every_step_reports_a_sanitized_failure_and_never_downloads() {
        let root = TempDir::new().expect("temp root");
        let log = root.path().join("runs.txt");
        let program = executable(
            root.path(),
            &format!(
                r#"
printf '%s\n' "$*" >> '{log}'
case " $* " in
  *" --dump-single-json "*)
    echo 'ERROR: Private Fixture Title https://private.example.test/?token=secret' >&2
    exit 1 ;;
esac
printf 'download\n' >> '{log}'
exit 0
"#,
                log = log.display()
            ),
        );
        let job = start(youtube_request(root.path()), program);
        let events = wait_for_terminal(&job);
        let MediaDownloadOutcome::Failed { message } = terminal_outcome(&events) else {
            panic!("the probe must fail: {events:?}");
        };
        assert!(message.starts_with(PROBE_FAILED_PREFIX), "{message}");
        assert!(message.contains("after 2 access step(s)"), "{message}");
        for leak in [
            "youtube.com",
            "fixture0001",
            "Private",
            "token",
            "secret",
            "ERROR",
        ] {
            assert!(!message.contains(leak), "{leak:?} leaked into {message:?}");
        }
        let runs = runs(&log);
        assert_eq!(
            runs.len(),
            2,
            "no JavaScript runtime: plain and alternative clients"
        );
        assert!(runs.iter().all(|run| run.contains("--dump-single-json")));
        assert!(
            entries(&root.path().join("staging")).is_empty(),
            "a failed probe leaves nothing staged"
        );
    }

    #[test]
    fn a_non_youtube_probe_runs_once_without_youtube_options() {
        let root = TempDir::new().expect("temp root");
        let log = root.path().join("runs.txt");
        let program = executable(
            root.path(),
            &format!(
                r#"
printf '%s\n' "$*" >> '{log}'
exit 1
"#,
                log = log.display()
            ),
        );
        let job = start(
            request(root.path(), DownloadContainer::Preserve, 1024),
            program,
        );
        let events = wait_for_terminal(&job);
        let MediaDownloadOutcome::Failed { message } = terminal_outcome(&events) else {
            panic!("the probe must fail: {events:?}");
        };
        assert!(message.contains("after 1 access step(s)"), "{message}");
        let runs = runs(&log);
        assert_eq!(runs.len(), 1, "{runs:?}");
        assert!(!runs[0].contains("player_client="));
    }

    fn bmff_box(tag: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let len = (8 + payload.len()) as u32;
        let mut out = Vec::with_capacity(len as usize);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(tag);
        out.extend_from_slice(payload);
        out
    }

    fn minimal_valid_mp4() -> Vec<u8> {
        let mut out = bmff_box(b"ftyp", b"isom\x00\x00\x02\x00isommp41");
        out.extend_from_slice(&bmff_box(b"moov", &bmff_box(b"mvhd", &[0u8; 16])));
        out.extend_from_slice(&bmff_box(b"mdat", b"video-samples"));
        out
    }

    #[test]
    fn probe_rejects_disallowed_availability_drm_and_foreign_youtube_id_without_downloading() {
        for (case, json, url) in [
            (
                "private",
                r#"{"_type":"video","id":"dQw4w9WgXcQ","availability":"private","is_live":false}"#,
                "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            ),
            (
                "needs_auth",
                r#"{"_type":"video","id":"dQw4w9WgXcQ","availability":"needs_auth","is_live":false}"#,
                "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            ),
            (
                "subscriber_only",
                r#"{"_type":"video","id":"dQw4w9WgXcQ","availability":"subscriber_only","is_live":false}"#,
                "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            ),
            (
                "premium_only",
                r#"{"_type":"video","id":"dQw4w9WgXcQ","availability":"premium_only","is_live":false}"#,
                "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            ),
            (
                "drm_flag",
                r#"{"_type":"video","id":"dQw4w9WgXcQ","drm":true,"is_live":false}"#,
                "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            ),
            (
                "underscore_has_drm",
                r#"{"_type":"video","id":"dQw4w9WgXcQ","_has_drm":true,"is_live":false}"#,
                "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            ),
            (
                "format_drm_object",
                r#"{"_type":"video","id":"dQw4w9WgXcQ","is_live":false,"formats":[{"format_id":"1","drm":{"type":"widevine"}}]}"#,
                "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            ),
            (
                "foreign_video_id",
                r#"{"_type":"video","id":"otherVideo1","is_live":false}"#,
                "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            ),
        ] {
            let root = TempDir::new().expect("temp root");
            let download_ran = root.path().join("download-ran");
            let program = executable(
                root.path(),
                &format!(
                    r#"
case " $* " in
  *" --dump-single-json "*) printf '%s\n' '{json}'; exit 0 ;;
esac
touch '{}'
exit 9
"#,
                    download_ran.display()
                ),
            );
            let staging = root.path().join("staging");
            fs::create_dir(&staging).expect("staging dir");
            let req = MediaDownloadRequest::public_vod(
                url,
                DownloadTarget::new(&staging, "media").unwrap(),
                DownloadPurpose::ReplayCache,
                DownloadContainer::Preserve,
                1024 * 1024,
            )
            .unwrap();
            let job = start(req, program);
            let events = wait_for_terminal(&job);
            let MediaDownloadOutcome::Failed { message } = terminal_outcome(&events) else {
                panic!("case {case} must fail cleanly: {events:?}");
            };
            assert!(is_non_transient_failure(message), "{case}: {message}");
            assert!(!download_ran.exists(), "{case} downloaded unexpectedly");
            assert!(entries(&staging).is_empty());
        }
    }

    #[test]
    fn validate_completed_output_rejects_partial_extensions_and_text_payloads() {
        let root = TempDir::new().expect("temp root");
        let staging = root.path().join("staging");
        fs::create_dir(&staging).unwrap();

        for ext in ["part", "ytdl", "temp", "tmp"] {
            let file = staging.join(format!("media.{ext}"));
            fs::write(&file, b"not-ready").unwrap();
            assert!(
                validate_completed_output(&staging, "media", Some(&file), 1024).is_err(),
                "{ext} must be rejected"
            );
            fs::remove_file(&file).unwrap();
        }

        for (idx, payload) in [
            b"\xEF\xBB\xBF  <!DOCTYPE html><html>denied</html>".as_slice(),
            b"  <html>oops</html>",
            b"<?xml version=\"1.0\"?><MPD/>",
            b"{\"error\":true}",
            b"#EXTM3U\n#EXT-X-VERSION:3\n",
            b"# mpv EDL v0\n%3%abc",
            b"#mpv EDL v0\n%3%abc",
            b"[playlist]\nFile1=http://x",
        ]
        .into_iter()
        .enumerate()
        {
            let file = staging.join("media.mp4");
            fs::write(&file, payload).unwrap();
            assert!(
                validate_completed_output(&staging, "media", Some(&file), 1024).is_err(),
                "text payload #{idx} must be rejected"
            );
        }

        let dummy = staging.join("media.mp4");
        fs::write(&dummy, b"fixture-vod-bytes").unwrap();
        assert!(validate_completed_output(&staging, "media", Some(&dummy), 1024).is_ok());
    }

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

    #[test]
    fn replay_download_verifies_containers_parses_okp_meta_and_rejects_missing_moov() {
        let root = TempDir::new().expect("temp root");
        let valid_wav = valid_1s_wav();
        let valid_path = root.path().join("valid.wav");
        fs::write(&valid_path, &valid_wav).unwrap();

        let mut no_moov = bmff_box(b"ftyp", b"isom\x00\x00\x02\x00");
        no_moov.extend_from_slice(&bmff_box(b"mdat", b"samples"));
        let bad_path = root.path().join("bad.mp4");
        fs::write(&bad_path, &no_moov).unwrap();

        let args_log = root.path().join("args.log");
        let program = executable(
            root.path(),
            &format!(
                r#"
printf '%s\n' "$*" >> '{}'
url="${{@: -1}}"
case " $* " in
  *" --dump-single-json "*)
    printf '%s\n' '{{"_type":"video","id":"dQw4w9WgXcQ","duration":1.0,"availability":"public","is_live":false,"requested_formats":[{{"vcodec":"none","acodec":"mp4a"}}]}}'
    exit 0 ;;
esac
{STAGE_FROM_ARGS}
if [[ "$url" == *"bad"* ]]; then
  cp '{}' "$stage/media.mp4"
  printf 'OKP-OUTPUT\t"%s"\n' "$stage/media.mp4"
else
  cp '{}' "$stage/media.wav"
  printf 'OKP-OUTPUT\t"%s"\n' "$stage/media.wav"
fi
printf 'OKP-META\tdQw4w9WgXcQ\t1.0\tNA\tnone\tpcm_s16le\tNA\tpublic\tfalse\tnot_live\tnone\n'
"#,
                args_log.display(),
                bad_path.display(),
                valid_path.display()
            ),
        );

        let staging_good = root.path().join("staging-good");
        fs::create_dir(&staging_good).unwrap();
        let req_good = MediaDownloadRequest::public_vod(
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            DownloadTarget::new(&staging_good, "media").unwrap(),
            DownloadPurpose::ReplayCache,
            DownloadContainer::Preserve,
            1024 * 1024,
        )
        .unwrap();
        let events = Arc::new(Mutex::new(VecDeque::new()));
        let control = Arc::new(DownloadControl::default());
        let notify: Notify = Arc::new(|| {});
        let probe_slot = Arc::new(Mutex::new(None));
        let completed = run_yt_dlp_replay_download(
            DownloadJobId(11),
            &req_good,
            &program,
            &[],
            &control,
            &events,
            &notify,
            None,
            &probe_slot,
        )
        .expect("valid WAV should pass verification");
        assert!(completed.metadata.container_verified);
        assert_eq!(completed.metadata.video_id.as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(completed.metadata.duration_ms, Some(1_000));
        assert_eq!(completed.metadata.verified_duration_ms, Some(1_000));
        assert_eq!(completed.metadata.has_video, Some(false));
        assert_eq!(completed.metadata.has_audio, Some(true));
        assert!(!completed.metadata.audio_tracks.is_empty());
        assert_eq!(completed.metadata.availability.as_deref(), Some("public"));
        assert!(completed.content_fingerprint.is_some());
        assert!(
            probe_slot.lock().unwrap().is_some(),
            "probe_out must capture CachedReplayProbe"
        );

        let logged = fs::read_to_string(&args_log).unwrap();
        assert!(logged.contains("--continue"));
        assert!(logged.contains("!is_live & availability=public"));
        assert!(logged.contains("OKP-META"));

        // Truncated missing-moov MP4 fails container verification cleanly.
        let staging_bad = root.path().join("staging-bad");
        fs::create_dir(&staging_bad).unwrap();
        let req_bad = MediaDownloadRequest::public_vod(
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=bad",
            DownloadTarget::new(&staging_bad, "media").unwrap(),
            DownloadPurpose::ReplayCache,
            DownloadContainer::Preserve,
            1024 * 1024,
        )
        .unwrap();
        let bad_probe_slot = Arc::new(Mutex::new(None));
        let err = run_yt_dlp_replay_download(
            DownloadJobId(12),
            &req_bad,
            &program,
            &[],
            &control,
            &events,
            &notify,
            None,
            &bad_probe_slot,
        )
        .expect_err("missing moov must fail promotion");
        assert_eq!(
            err,
            MediaDownloadOutcome::Failed {
                message: INCOMPLETE_MEDIA_MESSAGE.to_owned(),
            }
        );
    }

    #[test]
    fn replay_download_skips_probe_when_cached_probe_is_supplied() {
        let root = TempDir::new().expect("temp root");
        let valid_path = root.path().join("valid.wav");
        fs::write(&valid_path, valid_1s_wav()).unwrap();
        let args_log = root.path().join("resume_args.log");
        let program = executable(
            root.path(),
            &format!(
                r#"
printf '%s\n' "$*" >> '{}'
case " $* " in
  *" --dump-single-json "*)
    printf '%s\n' '{{"_type":"video","id":"dQw4w9WgXcQ","duration":1.0,"availability":"public","is_live":false,"acodec":"pcm_s16le"}}'
    exit 0 ;;
esac
{STAGE_FROM_ARGS}
cp '{}' "$stage/media.wav"
printf 'OKP-OUTPUT\t"%s"\n' "$stage/media.wav"
printf 'OKP-META\tdQw4w9WgXcQ\t1.0\tNA\tnone\tpcm_s16le\tNA\tpublic\tfalse\tnot_live\tnone\n'
"#,
                args_log.display(),
                valid_path.display()
            ),
        );

        let staging_first = root.path().join("staging-first");
        fs::create_dir(&staging_first).unwrap();
        let req_first = MediaDownloadRequest::public_vod(
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            DownloadTarget::new(&staging_first, "media").unwrap(),
            DownloadPurpose::ReplayCache,
            DownloadContainer::Preserve,
            1024 * 1024,
        )
        .unwrap();
        let events = Arc::new(Mutex::new(VecDeque::new()));
        let control = Arc::new(DownloadControl::default());
        let notify: Notify = Arc::new(|| {});
        let probe_slot = Arc::new(Mutex::new(None));
        let first = run_yt_dlp_replay_download(
            DownloadJobId(21),
            &req_first,
            &program,
            &[],
            &control,
            &events,
            &notify,
            None,
            &probe_slot,
        )
        .expect("initial download passes");
        assert_eq!(first.metadata.verified_duration_ms, Some(1_000));
        assert_eq!(first.metadata.availability.as_deref(), Some("public"));
        let cached_probe = probe_slot
            .lock()
            .unwrap()
            .clone()
            .expect("captured CachedReplayProbe");

        let staging_resume = root.path().join("staging-resume");
        fs::create_dir(&staging_resume).unwrap();
        let req_resume = MediaDownloadRequest::public_vod(
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            DownloadTarget::new(&staging_resume, "media").unwrap(),
            DownloadPurpose::ReplayCache,
            DownloadContainer::Preserve,
            1024 * 1024,
        )
        .unwrap();
        let probe_slot_resume = Arc::new(Mutex::new(None));
        let resumed = run_yt_dlp_replay_download(
            DownloadJobId(22),
            &req_resume,
            &program,
            &[],
            &control,
            &events,
            &notify,
            Some(&cached_probe),
            &probe_slot_resume,
        )
        .expect("resumed download passes");
        assert_eq!(resumed.metadata.verified_duration_ms, Some(1_000));
        assert_eq!(resumed.metadata.availability.as_deref(), Some("public"));

        let logged = fs::read_to_string(&args_log).unwrap();
        let lines: Vec<&str> = logged.lines().collect();
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.contains("--dump-single-json"))
                .count(),
            1,
            "second run with cached_probe must NOT invoke --dump-single-json: {lines:?}"
        );
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.contains("--continue"))
                .count(),
            2
        );
    }

    #[test]
    fn v3_red_replay_download_rejects_unlisted_missing_availability_missing_id_and_unknown_format()
    {
        let root = TempDir::new().expect("temp root");
        let valid_path = root.path().join("valid.mp4");
        fs::write(&valid_path, minimal_valid_mp4()).unwrap();
        let raw_blob = root.path().join("opaque.bin");
        fs::write(&raw_blob, vec![0xAAu8; 4096]).unwrap();

        for (case, probe_json, file_path, meta_line) in [
            (
                "missing_availability",
                r#"{"_type":"video","id":"dQw4w9WgXcQ","duration":24.0,"height":1080,"is_live":false}"#,
                &valid_path,
                "OKP-META\tdQw4w9WgXcQ\t24.0\t1080\tavc1\tmp4a\t24.0",
            ),
            (
                "unlisted_availability",
                r#"{"_type":"video","id":"dQw4w9WgXcQ","duration":24.0,"height":1080,"availability":"unlisted","is_live":false}"#,
                &valid_path,
                "OKP-META\tdQw4w9WgXcQ\t24.0\t1080\tavc1\tmp4a\t24.0",
            ),
            (
                "missing_video_id",
                r#"{"_type":"video","duration":24.0,"height":1080,"availability":"public","is_live":false}"#,
                &valid_path,
                "OKP-META\tNA\t24.0\t1080\tavc1\tmp4a\t24.0",
            ),
            (
                "unknown_format_container",
                r#"{"_type":"video","id":"dQw4w9WgXcQ","duration":24.0,"height":1080,"availability":"public","is_live":false}"#,
                &raw_blob,
                "OKP-META\tdQw4w9WgXcQ\t24.0\t1080\tavc1\tmp4a\t24.0",
            ),
        ] {
            let sub = root.path().join(case);
            fs::create_dir(&sub).unwrap();
            let program = executable(
                &sub,
                &format!(
                    r#"
case " $* " in
  *" --dump-single-json "*)
    printf '%s\n' '{probe_json}'
    exit 0 ;;
esac
{STAGE_FROM_ARGS}
cp '{src}' "$stage/media.mp4"
printf 'OKP-OUTPUT\t"%s"\n' "$stage/media.mp4"
printf '%s\n' '{meta_line}'
"#,
                    src = file_path.display(),
                ),
            );
            let staging = sub.join("staging");
            fs::create_dir(&staging).unwrap();
            let req = MediaDownloadRequest::public_vod(
                "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
                DownloadTarget::new(&staging, "media").unwrap(),
                DownloadPurpose::ReplayCache,
                DownloadContainer::Preserve,
                1024 * 1024,
            )
            .unwrap();
            let events = Arc::new(Mutex::new(VecDeque::new()));
            let control = Arc::new(DownloadControl::default());
            let notify: Notify = Arc::new(|| {});
            let probe_slot = Arc::new(Mutex::new(None));
            let res = run_yt_dlp_replay_download(
                DownloadJobId(91),
                &req,
                &program,
                &[],
                &control,
                &events,
                &notify,
                None,
                &probe_slot,
            );
            assert!(
                res.is_err(),
                "ReplayCache download case `{case}` must be rejected fail-closed"
            );
        }
    }

    #[test]
    fn parse_meta_line_supports_legacy_and_extended_fields() {
        let legacy = parse_meta_line("OKP-META\tdQw4w9WgXcQ\t24.0\t1080\tavc1\tmp4a\t29.97")
            .expect("6-field legacy meta");
        assert_eq!(legacy.video_id.as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(legacy.duration, Some(24.0));
        assert_eq!(legacy.video_height, Some(1080));
        assert_eq!(legacy.has_video, Some(true));
        assert_eq!(legacy.has_audio, Some(true));
        assert_eq!(legacy.fps, Some(29.97));
        assert_eq!(legacy.availability, None);
        assert_eq!(legacy.is_live, None);
        assert_eq!(legacy.live_status, None);
        assert_eq!(legacy.has_drm, None);

        let full = parse_meta_line(
            "OKP-META\tdQw4w9WgXcQ\t10.5\t720\tavc1\tmp4a\t24.0\tpublic\tFalse\tnot_live\tNone",
        )
        .expect("10-field meta");
        assert_eq!(full.availability.as_deref(), Some("public"));
        assert_eq!(full.is_live, Some(false));
        assert_eq!(full.live_status.as_deref(), Some("not_live"));
        assert_eq!(full.has_drm, Some(false));

        let drm = parse_meta_line(
            "OKP-META\tdQw4w9WgXcQ\t10.5\t720\tavc1\tmp4a\t24.0\tunlisted\tTrue\tis_live\twidevine",
        )
        .expect("10-field restricted meta");
        assert_eq!(drm.availability.as_deref(), Some("unlisted"));
        assert_eq!(drm.is_live, Some(true));
        assert_eq!(drm.live_status.as_deref(), Some("is_live"));
        assert_eq!(drm.has_drm, Some(true));
    }

    #[test]
    fn public_replay_availability_allows_only_public_on_youtube_and_none_or_public_elsewhere() {
        assert!(is_public_replay_availability(true, Some("public")));
        assert!(is_public_replay_availability(true, Some(" public ")));
        for rejected in [
            None,
            Some(""),
            Some("unlisted"),
            Some("private"),
            Some("needs_auth"),
            Some("subscriber_only"),
            Some("premium_only"),
            Some("unknown"),
        ] {
            assert!(
                !is_public_replay_availability(true, rejected),
                "youtube must reject {rejected:?}"
            );
        }

        assert!(is_public_replay_availability(false, None));
        assert!(is_public_replay_availability(false, Some("public")));
        for rejected in [
            Some(""),
            Some("unlisted"),
            Some("private"),
            Some("needs_auth"),
            Some("subscriber_only"),
            Some("premium_only"),
            Some("unknown"),
        ] {
            assert!(
                !is_public_replay_availability(false, rejected),
                "non-youtube must reject {rejected:?}"
            );
        }
    }

    #[test]
    fn replay_download_rejects_duration_mismatch_and_post_download_unlisted_or_drm() {
        let root = TempDir::new().expect("temp root");
        let wav_path = root.path().join("one_sec.wav");
        fs::write(&wav_path, valid_1s_wav()).unwrap();

        for (case, url, probe_duration, meta_line, expected_msg) in [
            (
                "duration_mismatch",
                "https://www.youtube.com/watch?v=durmism1111",
                "30.0",
                "OKP-META\tdurmism1111\t30.0\tNA\tnone\tpcm_s16le\tNA\tpublic\tfalse\tnot_live\tnone",
                INCOMPLETE_MEDIA_MESSAGE,
            ),
            (
                "post_download_unlisted",
                "https://www.youtube.com/watch?v=unlisted111",
                "1.0",
                "OKP-META\tunlisted111\t1.0\tNA\tnone\tpcm_s16le\tNA\tunlisted\tfalse\tnot_live\tnone",
                PRIVATE_UNAVAILABLE_MESSAGE,
            ),
            (
                "post_download_drm",
                "https://www.youtube.com/watch?v=drmvideo111",
                "1.0",
                "OKP-META\tdrmvideo111\t1.0\tNA\tnone\tpcm_s16le\tNA\tpublic\tfalse\tnot_live\twidevine",
                DRM_UNSUPPORTED_MESSAGE,
            ),
        ] {
            let sub = root.path().join(case);
            fs::create_dir(&sub).unwrap();
            let vid = youtube_video_id(url).unwrap();
            let program = executable(
                &sub,
                &format!(
                    r#"
case " $* " in
  *" --dump-single-json "*)
    printf '%s\n' '{{"_type":"video","id":"{vid}","duration":{probe_duration},"availability":"public","is_live":false}}'
    exit 0 ;;
esac
{STAGE_FROM_ARGS}
cp '{wav}' "$stage/media.wav"
printf 'OKP-OUTPUT\t"%s"\n' "$stage/media.wav"
printf '%s\n' '{meta_line}'
"#,
                    wav = wav_path.display(),
                ),
            );
            let staging = sub.join("staging");
            fs::create_dir(&staging).unwrap();
            let req = MediaDownloadRequest::public_vod(
                url,
                DownloadTarget::new(&staging, "media").unwrap(),
                DownloadPurpose::ReplayCache,
                DownloadContainer::Preserve,
                1024 * 1024,
            )
            .unwrap();
            let events = Arc::new(Mutex::new(VecDeque::new()));
            let control = Arc::new(DownloadControl::default());
            let notify: Notify = Arc::new(|| {});
            let probe_slot = Arc::new(Mutex::new(None));
            let err = run_yt_dlp_replay_download(
                DownloadJobId(99),
                &req,
                &program,
                &[],
                &control,
                &events,
                &notify,
                None,
                &probe_slot,
            )
            .expect_err("invalid replay download must reject fail-closed");
            assert_eq!(
                err,
                MediaDownloadOutcome::Failed {
                    message: expected_msg.to_owned(),
                },
                "wrong error for {case}"
            );
        }
    }

    #[test]
    fn parse_tracks_line_validates_split_av_and_rejects_traversal_or_non_split() {
        assert_eq!(
            parse_tracks_line(
                "OKP-TRACKS\t[\"137\",\"140\"]\t[\"mp4\",\"m4a\"]\t[\"avc1.640028\",\"none\"]\t[\"none\",\"mp4a.40.2\"]"
            ),
            Some(DownloadTrackSpec {
                video: ("137".to_owned(), "mp4".to_owned()),
                audio: ("140".to_owned(), "m4a".to_owned()),
            })
        );
        // Reversed order (audio first, video second) still maps cleanly.
        assert_eq!(
            parse_tracks_line(
                "OKP-TRACKS\t[\"251-drc\",\"248\"]\t[\"webm\",\"webm\"]\t[\"none\",\"vp9\"]\t[\"opus\",\"none\"]"
            ),
            Some(DownloadTrackSpec {
                video: ("248".to_owned(), "webm".to_owned()),
                audio: ("251-drc".to_owned(), "webm".to_owned()),
            })
        );

        for invalid in [
            // Non-split / NA / single / >2
            "OKP-META\tdQw4w9WgXcQ\t1.0\tNA\tnone\tpcm_s16le\tNA",
            "OKP-TRACKS\t[\"137\"]\t[\"mp4\"]\t[\"avc1\"]\t[\"none\"]",
            "OKP-TRACKS\tNA\tNA\tNA\tNA",
            "OKP-TRACKS\tnull\tnull\tnull\tnull",
            "OKP-TRACKS\t[\"1\",\"2\",\"3\"]\t[\"mp4\",\"m4a\",\"m4a\"]\t[\"avc1\",\"none\",\"none\"]\t[\"none\",\"mp4a\",\"mp4a\"]",
            // Muxed / duplicate track roles / missing codecs
            "OKP-TRACKS\t[\"18\",\"140\"]\t[\"mp4\",\"m4a\"]\t[\"avc1\",\"none\"]\t[\"mp4a\",\"mp4a\"]",
            "OKP-TRACKS\t[\"137\",\"136\"]\t[\"mp4\",\"mp4\"]\t[\"avc1\",\"avc1\"]\t[\"none\",\"none\"]",
            "OKP-TRACKS\t[\"140\",\"251\"]\t[\"m4a\",\"webm\"]\t[\"none\",\"none\"]\t[\"mp4a\",\"opus\"]",
            "OKP-TRACKS\t[\"137\",\"140\"]\t[\"mp4\",\"m4a\"]\t[\"na\",\"none\"]\t[\"none\",\"mp4a\"]",
            // Path traversal / control chars / partial ext
            "OKP-TRACKS\t[\"../137\",\"140\"]\t[\"mp4\",\"m4a\"]\t[\"avc1\",\"none\"]\t[\"none\",\"mp4a\"]",
            "OKP-TRACKS\t[\"137/bad\",\"140\"]\t[\"mp4\",\"m4a\"]\t[\"avc1\",\"none\"]\t[\"none\",\"mp4a\"]",
            "OKP-TRACKS\t[\"137\\\\bad\",\"140\"]\t[\"mp4\",\"m4a\"]\t[\"avc1\",\"none\"]\t[\"none\",\"mp4a\"]",
            "OKP-TRACKS\t[\"137\\u0000\",\"140\"]\t[\"mp4\",\"m4a\"]\t[\"avc1\",\"none\"]\t[\"none\",\"mp4a\"]",
            "OKP-TRACKS\t[\"137\",\"140\"]\t[\"mp..4\",\"m4a\"]\t[\"avc1\",\"none\"]\t[\"none\",\"mp4a\"]",
            "OKP-TRACKS\t[\".hidden\",\"140\"]\t[\"mp4\",\"m4a\"]\t[\"avc1\",\"none\"]\t[\"none\",\"mp4a\"]",
            "OKP-TRACKS\t[\"137\",\"140\"]\t[\"part\",\"m4a\"]\t[\"avc1\",\"none\"]\t[\"none\",\"mp4a\"]",
        ] {
            assert_eq!(parse_tracks_line(invalid), None, "must reject {invalid}");
        }
    }

    #[test]
    fn replay_download_preserves_companions_drops_over_budget_and_ignores_unsafe_intermediates() {
        let root = TempDir::new().expect("temp root");
        let wav = valid_1s_wav();
        let wav_path = root.path().join("valid.wav");
        fs::write(&wav_path, &wav).unwrap();
        let corrupt_path = root.path().join("corrupt.bin");
        fs::write(&corrupt_path, vec![0xABu8; 512]).unwrap();
        let outside_target = root.path().join("outside-secret.wav");
        fs::write(&outside_target, &wav).unwrap();

        let make_program = |sub: &Path, args_log: &Path, body: &str| {
            executable(
                sub,
                &format!(
                    r#"
printf '%s\n' "$*" >> '{log}'
case " $* " in
  *" --dump-single-json "*)
    printf '%s\n' '{{"_type":"video","id":"dQw4w9WgXcQ","duration":1.0,"availability":"public","is_live":false,"acodec":"pcm_s16le"}}'
    exit 0 ;;
esac
{STAGE_FROM_ARGS}
{body}
"#,
                    log = args_log.display(),
                ),
            )
        };

        // 1. Happy path: budget fits merged + video + audio companions; stray junk is cleaned.
        let sub_ok = root.path().join("ok");
        fs::create_dir(&sub_ok).unwrap();
        let ok_log = sub_ok.join("args.log");
        let prog_ok = make_program(
            &sub_ok,
            &ok_log,
            &format!(
                r#"
cp '{wav}' "$stage/media.wav"
cp '{wav}' "$stage/media.f137.wav"
cp '{wav}' "$stage/media.f140.wav"
printf 'junk' > "$stage/media.wav.tmp"
printf 'OKP-OUTPUT\t"%s"\n' "$stage/media.wav"
printf 'OKP-META\tdQw4w9WgXcQ\t1.0\tNA\tnone\tpcm_s16le\tNA\tpublic\tfalse\tnot_live\tnone\n'
printf 'OKP-TRACKS\t["137","140"]\t["wav","wav"]\t["avc1","none"]\t["none","pcm_s16le"]\n'
"#,
                wav = wav_path.display(),
            ),
        );
        let staging_ok = sub_ok.join("staging");
        fs::create_dir(&staging_ok).unwrap();
        let req_ok = MediaDownloadRequest::public_vod(
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            DownloadTarget::new(&staging_ok, "media").unwrap(),
            DownloadPurpose::ReplayCache,
            DownloadContainer::Preserve,
            256 * 1024,
        )
        .unwrap();
        let events = Arc::new(Mutex::new(VecDeque::new()));
        let control = Arc::new(DownloadControl::default());
        let notify: Notify = Arc::new(|| {});
        let probe_slot = Arc::new(Mutex::new(None));
        let completed_ok = run_yt_dlp_replay_download(
            DownloadJobId(101),
            &req_ok,
            &prog_ok,
            &[],
            &control,
            &events,
            &notify,
            None,
            &probe_slot,
        )
        .expect("verified companions must succeed");
        let companions = completed_ok.companions.expect("companions populated");
        assert_eq!(companions.video.extension, "wav");
        assert_eq!(companions.audio.extension, "wav");
        assert_eq!(companions.video.byte_len, wav.len() as u64);
        assert_eq!(companions.audio.byte_len, wav.len() as u64);
        assert_eq!(
            companions.video.byte_len,
            companions.video.file_revision.len
        );
        assert_eq!(
            companions.audio.byte_len,
            companions.audio.file_revision.len
        );
        assert!(!companions.video.content_fingerprint.is_empty());
        assert!(!companions.audio.content_fingerprint.is_empty());
        assert_eq!(
            entries(&staging_ok),
            vec!["media.f137.wav", "media.f140.wav", "media.wav"]
        );
        let logged = fs::read_to_string(&ok_log).unwrap();
        assert!(logged.contains("--keep-video"));
        assert!(logged.contains("OKP-TRACKS"));

        // 2. Tight budget: merged wav fits max_bytes, but merged + v + a exceeds max_bytes -> drops companions cleanly.
        let sub_tight = root.path().join("tight");
        fs::create_dir(&sub_tight).unwrap();
        let tight_log = sub_tight.join("args.log");
        let staging_tight = sub_tight.join("staging");
        fs::create_dir(&staging_tight).unwrap();
        let tight_budget = (wav.len() as u64) + 1024;
        let req_tight = MediaDownloadRequest::public_vod(
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            DownloadTarget::new(&staging_tight, "media").unwrap(),
            DownloadPurpose::ReplayCache,
            DownloadContainer::Preserve,
            tight_budget,
        )
        .unwrap();
        let tight_res = run_yt_dlp_replay_download(
            DownloadJobId(102),
            &req_tight,
            &make_program(
                &sub_tight,
                &tight_log,
                &format!(
                    r#"
cp '{wav}' "$stage/media.wav"
cp '{wav}' "$stage/media.f137.wav"
cp '{wav}' "$stage/media.f140.wav"
printf 'OKP-OUTPUT\t"%s"\n' "$stage/media.wav"
printf 'OKP-META\tdQw4w9WgXcQ\t1.0\tNA\tnone\tpcm_s16le\tNA\tpublic\tfalse\tnot_live\tnone\n'
printf 'OKP-TRACKS\t["137","140"]\t["wav","wav"]\t["avc1","none"]\t["none","pcm_s16le"]\n'
"#,
                    wav = wav_path.display(),
                ),
            ),
            &[],
            &control,
            &events,
            &notify,
            None,
            &Arc::new(Mutex::new(None)),
        )
        .expect("tight budget must drop companions and succeed with merged replay");
        assert!(tight_res.companions.is_none());
        assert_eq!(entries(&staging_tight), vec!["media.wav"]);

        // 3. Symlinked companion intermediate -> ignored cleanly without following or failing replay.
        let sub_symlink = root.path().join("symlink");
        fs::create_dir(&sub_symlink).unwrap();
        let symlink_log = sub_symlink.join("args.log");
        let staging_symlink = sub_symlink.join("staging");
        fs::create_dir(&staging_symlink).unwrap();
        let req_symlink = MediaDownloadRequest::public_vod(
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            DownloadTarget::new(&staging_symlink, "media").unwrap(),
            DownloadPurpose::ReplayCache,
            DownloadContainer::Preserve,
            256 * 1024,
        )
        .unwrap();
        let symlink_res = run_yt_dlp_replay_download(
            DownloadJobId(103),
            &req_symlink,
            &make_program(
                &sub_symlink,
                &symlink_log,
                &format!(
                    r#"
cp '{wav}' "$stage/media.wav"
ln -s '{outside}' "$stage/media.f137.wav"
cp '{wav}' "$stage/media.f140.wav"
printf 'OKP-OUTPUT\t"%s"\n' "$stage/media.wav"
printf 'OKP-META\tdQw4w9WgXcQ\t1.0\tNA\tnone\tpcm_s16le\tNA\tpublic\tfalse\tnot_live\tnone\n'
printf 'OKP-TRACKS\t["137","140"]\t["wav","wav"]\t["avc1","none"]\t["none","pcm_s16le"]\n'
"#,
                    wav = wav_path.display(),
                    outside = outside_target.display(),
                ),
            ),
            &[],
            &control,
            &events,
            &notify,
            None,
            &Arc::new(Mutex::new(None)),
        )
        .expect("symlinked companion must be ignored without failing merged replay");
        assert!(symlink_res.companions.is_none());
        assert_eq!(entries(&staging_symlink), vec!["media.wav"]);
        assert_eq!(fs::read(&outside_target).unwrap(), wav);

        // 4. Corrupt companion intermediate -> removed from staging, merged replay still succeeds.
        let sub_corrupt = root.path().join("corrupt");
        fs::create_dir(&sub_corrupt).unwrap();
        let corrupt_log = sub_corrupt.join("args.log");
        let staging_corrupt = sub_corrupt.join("staging");
        fs::create_dir(&staging_corrupt).unwrap();
        let req_corrupt = MediaDownloadRequest::public_vod(
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            DownloadTarget::new(&staging_corrupt, "media").unwrap(),
            DownloadPurpose::ReplayCache,
            DownloadContainer::Preserve,
            256 * 1024,
        )
        .unwrap();
        let corrupt_res = run_yt_dlp_replay_download(
            DownloadJobId(104),
            &req_corrupt,
            &make_program(
                &sub_corrupt,
                &corrupt_log,
                &format!(
                    r#"
cp '{wav}' "$stage/media.wav"
cp '{corrupt}' "$stage/media.f137.mp4"
cp '{wav}' "$stage/media.f140.wav"
printf 'OKP-OUTPUT\t"%s"\n' "$stage/media.wav"
printf 'OKP-META\tdQw4w9WgXcQ\t1.0\tNA\tnone\tpcm_s16le\tNA\tpublic\tfalse\tnot_live\tnone\n'
printf 'OKP-TRACKS\t["137","140"]\t["mp4","wav"]\t["avc1","none"]\t["none","pcm_s16le"]\n'
"#,
                    wav = wav_path.display(),
                    corrupt = corrupt_path.display(),
                ),
            ),
            &[],
            &control,
            &events,
            &notify,
            None,
            &Arc::new(Mutex::new(None)),
        )
        .expect("corrupt companion must be dropped cleanly without failing merged replay");
        assert!(corrupt_res.companions.is_none());
        assert_eq!(entries(&staging_corrupt), vec!["media.wav"]);
    }

    #[test]
    fn yield_network_leaves_hard_cancel_clear_until_explicit_cancel() {
        let control = DownloadControl::default();
        assert!(!control.is_cancelled());
        assert!(!control.is_hard_cancelled());
        assert!(control.yield_network());
        assert!(control.is_cancelled());
        assert!(!control.is_hard_cancelled());
        assert!(!control.hard_cancel_flag().load(Ordering::Acquire));
        assert!(!control.yield_network());
        assert!(control.cancel());
        assert!(control.is_hard_cancelled());
        assert!(control.hard_cancel_flag().load(Ordering::Acquire));
        assert!(!control.cancel());
    }

    #[test]
    fn a_replay_downloads_its_audio_first_and_a_saved_video_keeps_its_order() {
        let root = TempDir::new().expect("temp root");
        let mut download = request(root.path(), DownloadContainer::Preserve, 1024);
        assert_eq!(download_format(&download), "bestvideo+bestaudio/best");
        download.format_selector = Some("bestvideo[height<=1080]+bestaudio/best".into());
        assert_eq!(
            download_format(&download),
            "bestvideo[height<=1080]+bestaudio/best"
        );

        download.purpose = DownloadPurpose::ReplayCache;
        assert_eq!(
            download_format(&download),
            "bestaudio+bestvideo[height<=1080]/best"
        );
        // Format ids say nothing of what they hold: their order is kept.
        download.format_selector = Some("137+140/best".into());
        assert_eq!(download_format(&download), "137+140/best");
        download.format_selector = None;
        assert_eq!(download_format(&download), "bestaudio+bestvideo/best");
    }
}
