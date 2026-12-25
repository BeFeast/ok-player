//! Prepare an upload on the job worker. The player's media, history and stem
//! cache always refer to the original file, never to this short-lived copy.
use super::{KaraokeFailure, KaraokeProgress, KaraokeResponse};
use crate::clip_export::discover_ffmpeg;
use std::{
    fs::File,
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempPath;

// A transfer policy, not a server limit. Small clips can skip the encoder.
// A self-hosted endpoint may have a tighter limit than its upstream proxy.
const COMPACT_AT: u64 = 8 << 20;
const MAX_TEMP_BYTES: u64 = 200 << 20;
const ENCODE_TIMEOUT: Duration = Duration::from_secs(300);
const ENCODE_FAILED: KaraokeFailure =
    KaraokeFailure::Preparation("Could not prepare an AAC copy for karaoke");
const STORAGE: KaraokeFailure =
    KaraokeFailure::Preparation("Could not create a temporary karaoke file. Check free space.");

fn check_cancel(cancel: &AtomicBool) -> Result<(), KaraokeFailure> {
    if cancel.load(Ordering::Acquire) {
        Err(KaraokeFailure::Cancelled)
    } else {
        Ok(())
    }
}

pub(super) fn send(
    media: &Path,
    ffmpeg: Option<&Path>,
    cancel: &AtomicBool,
    progress: &dyn Fn(KaraokeProgress),
    post: impl Fn(&Path) -> Result<KaraokeResponse, KaraokeFailure>,
) -> Result<KaraokeResponse, KaraokeFailure> {
    check_cancel(cancel)?;
    let format = match media.extension().and_then(|ext| ext.to_str()) {
        Some(ext) if ext.eq_ignore_ascii_case("flac") => "flac",
        Some(ext) if ext.eq_ignore_ascii_case("wav") => "wav",
        _ => return post(media),
    };
    let size = media.metadata().map_err(|_| ENCODE_FAILED)?.len();
    let encoder = ffmpeg
        .map(Path::to_owned)
        .or_else(|| discover_ffmpeg(&Default::default()));
    // Preserve native uploads on installations without FFmpeg. Only an explicit
    // 413 permits a second POST. A timeout may already have created a job.
    let retry = size < COMPACT_AT || encoder.is_none();
    if retry {
        let response = post(media)?;
        if response.status != 413 {
            return Ok(response);
        }
    }
    check_cancel(cancel)?;
    let ffmpeg = encoder.ok_or(KaraokeFailure::Preparation(
        "This upload is too large. Install FFmpeg to send a smaller copy.",
    ))?;
    progress(KaraokeProgress::PreparingAudio);
    check_cancel(cancel)?;
    let copy = encode(&ffmpeg, media, format, cancel)?;
    check_cancel(cancel)?;
    if copy.metadata().map_err(|_| STORAGE)?.len() >= size {
        // Silence and low-rate WAVs can be smaller than the AAC version.
        if retry {
            return Err(KaraokeFailure::TooLarge);
        }
        return post(media);
    }
    post(&copy)
}

fn encode(
    ffmpeg: &Path,
    media: &Path,
    format: &str,
    cancel: &AtomicBool,
) -> Result<TempPath, KaraokeFailure> {
    let input = File::open(media).map_err(|_| ENCODE_FAILED)?;
    let copy = tempfile::Builder::new()
        .suffix(".m4a")
        .tempfile()
        .map_err(|_| STORAGE)?
        .into_temp_path();
    let mut command = Command::new(ffmpeg);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    // Use a local descriptor and a fixed demuxer. Keep the song tags used for
    // lyrics lookup, without artwork, chapters, comments or embedded lyrics.
    command
        .args([
            "-v",
            "error",
            "-nostdin",
            "-xerror",
            "-abort_on",
            "empty_output",
            "-y",
            "-protocol_whitelist",
            "pipe",
            "-f",
            format,
            "-i",
            "pipe:0",
        ])
        .args([
            "-map",
            "0:a:0",
            "-map_chapters",
            "-1",
            "-map_metadata",
            "0",
            "-metadata",
            "comment=",
            "-metadata",
            "lyrics=",
            "-metadata",
            "description=",
        ])
        .args([
            "-ac",
            "2",
            "-ar",
            "44100",
            "-c:a",
            "aac",
            "-profile:a",
            "aac_low",
            "-b:a",
            "256k",
            "-f",
            "ipod",
        ])
        .arg(&copy)
        .stdin(input)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = crate::process_spawn::spawn(&mut command).map_err(|_| ENCODE_FAILED)?;
    let started = Instant::now();
    loop {
        let error = match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return Err(ENCODE_FAILED),
            Err(_) => ENCODE_FAILED,
            Ok(None) if cancel.load(Ordering::Acquire) => KaraokeFailure::Cancelled,
            Ok(None) if started.elapsed() >= ENCODE_TIMEOUT => KaraokeFailure::TimedOut,
            Ok(None) if copy.metadata().is_ok_and(|m| m.len() > MAX_TEMP_BYTES) => {
                KaraokeFailure::TooLarge
            }
            Ok(None) => {
                thread::sleep(Duration::from_millis(50));
                continue;
            }
        };
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    match copy.metadata().map_err(|_| STORAGE)?.len() {
        0 => Err(ENCODE_FAILED),
        1..=MAX_TEMP_BYTES => Ok(copy),
        _ => Err(KaraokeFailure::TooLarge),
    }
}
