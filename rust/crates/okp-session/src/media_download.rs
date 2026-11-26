//! Shared portable `yt-dlp` subprocess downloader for [`crate::replay_cache`]
//! and [`crate::save_video`].
//!
//! Uses Unix process groups (`setpgid(0, 0)`) so cancellation and session
//! teardown terminate both `yt-dlp` and any `ffmpeg` child processes cleanly
//! on both Linux and macOS.

use std::collections::VecDeque;
use std::fs;
use std::io::{self, BufRead, BufReader, Read};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use okp_core::media_download::{
    DownloadContainer, DownloadJobId, DownloadPurpose, DownloadRejection, DownloadedMedia,
    MediaDownloadEvent, MediaDownloadOutcome, MediaDownloadProgress, MediaDownloadRequest,
};

pub(crate) type Notify = Arc<dyn Fn() + Send + Sync>;

const PROCESS_POLL_INTERVAL: Duration = Duration::from_millis(20);
const PROCESS_TERM_GRACE: Duration = Duration::from_millis(300);
const MAX_PROBE_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
const MAX_DIAGNOSTIC_BYTES: usize = 16 * 1024;
const PROGRESS_PREFIX: &str = "OKP-PROGRESS\t";
const OUTPUT_PREFIX: &str = "OKP-OUTPUT\t";

#[derive(Default)]
pub(crate) struct DownloadControl {
    pub(crate) cancelled: AtomicBool,
    #[cfg(unix)]
    process_group: Mutex<Option<libc::pid_t>>,
}

impl DownloadControl {
    pub(crate) fn cancel(&self) -> bool {
        if self.cancelled.swap(true, Ordering::AcqRel) {
            return false;
        }
        #[cfg(unix)]
        self.signal_process_group(libc::SIGTERM);
        true
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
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

#[derive(Debug, Default)]
struct ProbeResult {
    playlist: bool,
    live: bool,
}

pub(crate) fn run_yt_dlp_download(
    job_id: DownloadJobId,
    request: &MediaDownloadRequest,
    executable: &Path,
    control: &Arc<DownloadControl>,
    events: &Arc<Mutex<VecDeque<MediaDownloadEvent>>>,
    notify: &Notify,
) -> MediaDownloadOutcome {
    if control.is_cancelled() {
        return MediaDownloadOutcome::Cancelled;
    }
    if let Err(rejection) = MediaDownloadRequest::public_vod(
        request.source_url.clone(),
        request.target.clone(),
        request.purpose,
        request.container,
        request.max_bytes,
    ) {
        return MediaDownloadOutcome::Rejected(rejection);
    }

    let limit_message = match request.purpose {
        DownloadPurpose::ReplayCache => "Exceeds replay cache limit",
        DownloadPurpose::UserSave => "The download exceeded its staged byte limit.",
    };

    let probe = match probe_source(executable, request, control) {
        Ok(probe) => probe,
        Err(ProcessFailure::Cancelled) => return MediaDownloadOutcome::Cancelled,
        Err(ProcessFailure::ToolUnavailable) => {
            return MediaDownloadOutcome::Failed {
                message: "yt-dlp could not be started".to_owned(),
            };
        }
        Err(ProcessFailure::OutputLimit) => {
            return MediaDownloadOutcome::Failed {
                message: "yt-dlp metadata exceeded limit".to_owned(),
            };
        }
        Err(ProcessFailure::Io) => {
            return MediaDownloadOutcome::Failed {
                message: "The media metadata probe failed".to_owned(),
            };
        }
        Err(ProcessFailure::Exit(status)) => {
            return MediaDownloadOutcome::Failed {
                message: format!("yt-dlp metadata probe failed with {status}"),
            };
        }
    };
    if probe.playlist {
        return MediaDownloadOutcome::Rejected(DownloadRejection::Playlist);
    }
    if probe.live {
        return MediaDownloadOutcome::Rejected(DownloadRejection::LiveStream);
    }
    if control.is_cancelled() {
        return MediaDownloadOutcome::Cancelled;
    }

    let output_path = match download_with_yt_dlp(
        executable,
        request,
        job_id,
        control,
        events,
        notify,
        &request.target.staging_directory,
    ) {
        Ok(path) => path,
        Err(ProcessFailure::Cancelled) => return MediaDownloadOutcome::Cancelled,
        Err(ProcessFailure::ToolUnavailable) => {
            return MediaDownloadOutcome::Failed {
                message: "yt-dlp could not be started".to_owned(),
            };
        }
        Err(ProcessFailure::OutputLimit) => {
            return MediaDownloadOutcome::Failed {
                message: limit_message.to_owned(),
            };
        }
        Err(ProcessFailure::Io) => {
            return MediaDownloadOutcome::Failed {
                message: "The media download failed".to_owned(),
            };
        }
        Err(ProcessFailure::Exit(status)) => {
            return MediaDownloadOutcome::Failed {
                message: format!("yt-dlp download failed with {status}"),
            };
        }
    };

    let media = match validate_completed_output(
        &request.target.staging_directory,
        &request.target.file_stem,
        output_path.as_deref(),
        request.max_bytes,
    ) {
        Ok(media) => media,
        Err(CompletedOutputError::TooLarge) => {
            return MediaDownloadOutcome::Failed {
                message: limit_message.to_owned(),
            };
        }
        Err(CompletedOutputError::Invalid) => {
            return MediaDownloadOutcome::Failed {
                message: "yt-dlp did not produce one safe completed media file".to_owned(),
            };
        }
    };
    if control.is_cancelled() {
        return MediaDownloadOutcome::Cancelled;
    }
    if let Err(error) = retain_only(&request.target.staging_directory, &media.path) {
        eprintln!("Failed to clean yt-dlp staging intermediates: {error}");
        return MediaDownloadOutcome::Failed {
            message: "The completed download could not be finalized safely".to_owned(),
        };
    }
    MediaDownloadOutcome::Completed(media)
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
        .arg("--no-color");
    command
}

fn probe_source(
    executable: &Path,
    request: &MediaDownloadRequest,
    control: &Arc<DownloadControl>,
) -> Result<ProbeResult, ProcessFailure> {
    let mut command = base_yt_dlp_command(executable);
    command
        .arg("--flat-playlist")
        .arg("--playlist-items")
        .arg("1")
        .arg("--dump-single-json")
        .arg("--skip-download")
        .arg("--")
        .arg(&request.source_url);

    let mut child = spawn_grouped(&mut command, control)?;
    let stdout = child.stdout.take().ok_or(ProcessFailure::Io)?;
    let stderr = child.stderr.take().ok_or(ProcessFailure::Io)?;
    let stdout_reader = thread::spawn(move || read_bounded(stdout, MAX_PROBE_OUTPUT_BYTES));
    let stderr_reader = thread::spawn(move || read_bounded(stderr, MAX_DIAGNOSTIC_BYTES));
    let status = monitor_child(&mut child, control, None);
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
    let value: serde_json::Value =
        serde_json::from_slice(&stdout).map_err(|_| ProcessFailure::Io)?;
    let kind = value
        .get("_type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let playlist = kind.eq_ignore_ascii_case("playlist")
        || value
            .get("entries")
            .is_some_and(serde_json::Value::is_array);
    let live_status = value
        .get("live_status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let live = value
        .get("is_live")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
        || matches!(live_status, "is_live" | "is_upcoming" | "post_live");
    Ok(ProbeResult { playlist, live })
}

fn download_with_yt_dlp(
    executable: &Path,
    request: &MediaDownloadRequest,
    job_id: DownloadJobId,
    control: &Arc<DownloadControl>,
    events: &Arc<Mutex<VecDeque<MediaDownloadEvent>>>,
    notify: &Notify,
    staging: &Path,
) -> Result<Option<PathBuf>, ProcessFailure> {
    let output_template = format!("{}.%(ext)s", request.target.file_stem);
    let mut command = base_yt_dlp_command(executable);
    command
        .arg("--match-filters")
        .arg("!is_live")
        .arg("--abort-on-error")
        .arg("--max-filesize")
        .arg(request.max_bytes.to_string())
        .arg("--format")
        .arg(
            request
                .format_selector
                .as_deref()
                .unwrap_or("bestvideo+bestaudio/best"),
        )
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
        .arg(format!("after_move:{OUTPUT_PREFIX}%(filepath)j"));
    if request.container == DownloadContainer::Matroska {
        command
            .arg("--merge-output-format")
            .arg("mkv")
            .arg("--remux-video")
            .arg("mkv");
    }
    command.arg("--").arg(&request.source_url);

    let mut child = spawn_grouped(&mut command, control)?;
    let stdout = child.stdout.take().ok_or(ProcessFailure::Io)?;
    let stderr = child.stderr.take().ok_or(ProcessFailure::Io)?;
    let output_path = Arc::new(Mutex::new(None));
    let reader_output = Arc::clone(&output_path);
    let reader_events = Arc::clone(events);
    let reader_notify = Arc::clone(notify);
    let stdout_reader = thread::spawn(move || {
        read_download_output(
            stdout,
            job_id,
            &reader_events,
            &reader_notify,
            &reader_output,
        )
    });
    let stderr_reader = thread::spawn(move || read_bounded(stderr, MAX_DIAGNOSTIC_BYTES));
    let status = monitor_child(&mut child, control, Some((staging, request.max_bytes)));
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
    Ok(path)
}

fn spawn_grouped(
    command: &mut Command,
    control: &Arc<DownloadControl>,
) -> Result<Child, ProcessFailure> {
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
    let mut child = command.spawn().map_err(|error| {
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
        let _ = child.kill();
        let _ = child.wait();
        return Err(ProcessFailure::Io);
    }
    Ok(child)
}

fn monitor_child(
    child: &mut Child,
    control: &Arc<DownloadControl>,
    staged_limit: Option<(&Path, u64)>,
) -> Result<ExitStatus, ProcessFailure> {
    #[cfg(unix)]
    let pid = child.id();
    let mut stopping_since = None;
    let mut limit_exceeded = false;
    loop {
        if let Some((directory, limit)) = staged_limit {
            match directory_bytes(directory, limit) {
                Ok(bytes) if bytes > limit => limit_exceeded = true,
                Ok(_) => {}
                Err(_) => limit_exceeded = true,
            }
        }
        if control.is_cancelled() || limit_exceeded {
            let started = stopping_since.get_or_insert_with(|| {
                #[cfg(unix)]
                control.signal_process_group(libc::SIGTERM);
                #[cfg(not(unix))]
                let _ = child.kill();
                Instant::now()
            });
            if started.elapsed() >= PROCESS_TERM_GRACE {
                #[cfg(unix)]
                control.signal_process_group(libc::SIGKILL);
                #[cfg(not(unix))]
                let _ = child.kill();
            }
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if control.is_cancelled() || limit_exceeded || !status.success() {
                    #[cfg(unix)]
                    control.signal_process_group(libc::SIGKILL);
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

fn read_download_output(
    stdout: impl Read,
    job_id: DownloadJobId,
    events: &Arc<Mutex<VecDeque<MediaDownloadEvent>>>,
    notify: &Notify,
    output_path: &Mutex<Option<PathBuf>>,
) -> io::Result<()> {
    let mut last_downloaded_bytes = 0;
    for line in BufReader::new(stdout).lines() {
        let line = line?;
        if let Some(mut progress) = parse_progress_line(job_id, &line) {
            last_downloaded_bytes = last_downloaded_bytes.max(progress.downloaded_bytes);
            progress.downloaded_bytes = last_downloaded_bytes;
            push_event(events, notify, MediaDownloadEvent::Progress(progress));
        } else if let Some(path) = parse_output_line(&line) {
            *output_path
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(path);
        }
    }
    Ok(())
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

fn directory_bytes(root: &Path, stop_after: u64) -> io::Result<u64> {
    let mut total = 0_u64;
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let metadata = fs::symlink_metadata(entry.path())?;
            if metadata.file_type().is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "download staging contains a symlink",
                ));
            }
            if metadata.is_dir() {
                pending.push(entry.path());
            } else if metadata.is_file() {
                total = total.saturating_add(metadata.len());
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

fn validate_completed_output(
    staging: &Path,
    file_stem: &str,
    reported: Option<&Path>,
    max_bytes: u64,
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
    if metadata.len() > max_bytes
        || directory_bytes(staging, max_bytes).map_err(|_| CompletedOutputError::Invalid)?
            > max_bytes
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
        })
        .ok_or(CompletedOutputError::Invalid)?;
    let expected_name = format!("{file_stem}.{extension}");
    if canonical_path.file_name().and_then(|name| name.to_str()) != Some(expected_name.as_str()) {
        return Err(CompletedOutputError::Invalid);
    }
    Ok(DownloadedMedia {
        path: canonical_path,
        byte_len: metadata.len(),
        extension,
    })
}

fn retain_only(staging: &Path, retained: &Path) -> io::Result<()> {
    let canonical_staging = fs::canonicalize(staging)?;
    for entry in fs::read_dir(&canonical_staging)? {
        let entry = entry?;
        if entry.path() == retained {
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
