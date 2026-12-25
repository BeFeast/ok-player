//! Extract a Scribe input from the active edition. Authorization stays with
//! the existing Jellyfin client. Only the bounded audio reaches local FFmpeg.
use super::subtitles::{has_subtitle_audio, open_audio};
use crate::clip_export::{ClipExporterConfig, discover_ffmpeg};
use std::{
    fs::File,
    io::{BufReader, BufWriter, Read, Seek, Write},
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempPath;

type Result<T> = std::result::Result<T, &'static str>;
const CLOSED: &str = "Playback changed. Reopen Get Subtitles.";
const STORAGE: &str = "Could not prepare a private audio file. Check available space.";
const INCOMPLETE: &str = "Jellyfin did not return the entire audio selection.";
const FORMAT: &str = "Jellyfin did not return the requested AAC audio.";
const CONVERSION: &str = "FFmpeg could not prepare the Jellyfin audio for Scribe.";
const FRAME_SECONDS: f64 = 1024.0 / 24_000.0;
const LIMIT: u64 = 240 << 20;

struct Interval {
    ticks: u64,
    skip: usize,
    stop: usize,
}

impl Interval {
    fn new(start: f64, end: f64) -> Result<Self> {
        if !(0.0..=359_999.0).contains(&start) || !(1.0..=14_400.0).contains(&(end - start)) {
            return Err("Choose an audio range from one second to four hours.");
        }
        // Jellyfin clamps seeks within the last five seconds of a movie.
        // Seek early for a short selection and discard the extra frames here.
        let seek = start.min((end - 5.0).max(0.0));
        Ok(Self {
            ticks: (seek * 10_000_000.0).round() as u64,
            skip: ((start - seek) / FRAME_SECONDS).ceil() as usize,
            stop: ((end - seek) / FRAME_SECONDS).floor() as usize,
        })
    }
}

/// Consume complete 24 kHz AAC-LC mono ADTS frames only. Bound bytes as well
/// as duration and close the response at the end of the selected interval.
/// No server metadata, tags or arbitrary containers enter the M4A.
fn collect(
    body: impl Read,
    output: impl Write,
    range: &Interval,
    current: impl Fn() -> bool,
) -> Result<()> {
    let mut reader = BufReader::with_capacity(64 << 10, body);
    let mut writer = BufWriter::new(output);
    let mut frame = [0; 8192];
    let mut total = 0_u64;
    for index in 0..range.stop {
        if !current() {
            return Err(CLOSED);
        }
        if reader.read(&mut frame[..1]).map_err(|_| INCOMPLETE)? == 0 {
            // Audio can end a fraction of a second before the last video frame.
            let tolerance = ((range.stop - range.skip) / 100).min(23);
            if index + tolerance >= range.stop {
                break;
            }
            return Err(INCOMPLETE);
        }
        reader
            .read_exact(&mut frame[1..7])
            .map_err(|_| INCOMPLETE)?;
        // sync, MPEG-4, layer 0, no CRC, LC, sampling_frequency_index=6,
        // channel_configuration=1, one raw data block (1024 samples).
        if frame[..2] != [0xff, 0xf1]
            || frame[2] & 0xfd != 0x58
            || frame[3] >> 6 != 1
            || frame[6] & 3 != 0
        {
            return Err(FORMAT);
        }
        let size = (usize::from(frame[3] & 3) << 11)
            | (usize::from(frame[4]) << 3)
            | usize::from(frame[5] >> 5);
        if size <= 7 {
            return Err(FORMAT);
        }
        total += size as u64;
        if total > LIMIT {
            return Err("The audio selection is too large. Choose a shorter interval.");
        }
        reader
            .read_exact(&mut frame[7..size])
            .map_err(|_| INCOMPLETE)?;
        if index >= range.skip {
            writer.write_all(&frame[..size]).map_err(|_| STORAGE)?;
        }
    }
    if !current() {
        return Err(CLOSED);
    }
    writer.flush().map_err(|_| STORAGE)
}

fn remux(ffmpeg: &Path, input: File, current: impl Fn() -> bool) -> Result<TempPath> {
    let path = tempfile::Builder::new()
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
    command
        .args([
            "-v",
            "error",
            "-xerror",
            "-nostdin",
            "-y",
            "-protocol_whitelist",
            "pipe",
            "-f",
            "aac",
            "-i",
            "pipe:0",
            "-map",
            "0:a:0",
            "-vn",
            "-sn",
            "-dn",
            "-map_metadata",
            "-1",
            "-map_chapters",
            "-1",
            "-c:a",
            "copy",
            "-bsf:a",
            "aac_adtstoasc",
            "-f",
            "ipod",
        ])
        .arg(&path)
        .stdin(input)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = crate::process_spawn::spawn(&mut command).map_err(|_| CONVERSION)?;
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let active = current();
        match child.try_wait() {
            Ok(Some(status)) if active && status.success() => break,
            Ok(None) if active && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(50))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(if active { CONVERSION } else { CLOSED });
            }
        }
    }
    if !(1..=256 << 20).contains(&path.metadata().map_err(|_| STORAGE)?.len()) {
        return Err(CONVERSION);
    }
    Ok(path)
}

/// Run off the UI thread after explicit user confirmation. Only the signed-in
/// server's default audio is available. The returned file is deleted on drop.
/// Re-check playback and privacy before a separate Scribe upload.
pub fn subtitle_audio(location: &str, start: f64, end: f64) -> Result<TempPath> {
    let range = Interval::new(start, end)?;
    if !has_subtitle_audio(location) {
        return Err("Play the main Jellyfin edition to generate subtitles.");
    }
    let ffmpeg = discover_ffmpeg(&ClipExporterConfig::default())
        .ok_or("FFmpeg is required to prepare Jellyfin audio for Scribe.")?;
    let mut audio = tempfile::tempfile().map_err(|_| STORAGE)?;
    let body = open_audio(location, range.ticks)?;
    let current = || has_subtitle_audio(location);
    collect(body, &mut audio, &range, current)?;
    audio.rewind().map_err(|_| STORAGE)?;
    remux(&ffmpeg, audio, current)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn frames(count: usize) -> Vec<u8> {
        (0..count)
            .flat_map(|n| [0xff, 0xf1, 0x58, 0x40, 1, 0x1f, 0xfc, n as u8])
            .collect()
    }

    #[test]
    fn audio_stops_on_whole_frames_and_skips_short_seek_preroll() {
        let data = frames(180);
        let mut out = Vec::new();
        let range = Interval::new(6.5, 11.5).unwrap();
        assert_eq!(range.ticks, 65_000_000);
        collect(&data[..], &mut out, &range, || true).unwrap();
        assert_eq!(out, data[..117 * 8]);
        let short = Interval::new(9.5, 11.5).unwrap();
        assert_eq!(short.ticks, 65_000_000);
        out.clear();
        collect(&data[..], &mut out, &short, || true).unwrap();
        assert_eq!(out, data[71 * 8..117 * 8]);
    }

    #[test]
    fn rejects_missing_frames_non_audio_wrong_rate_channel_or_size_and_revocation() {
        let range = Interval::new(0.0, 1.0).unwrap();
        for length in [0, 1, 22 * 8, 23 * 8 - 1] {
            assert_eq!(
                collect(&frames(23)[..length], Vec::new(), &range, || true),
                Err(INCOMPLETE)
            );
        }
        for (i, byte) in [
            (0, b'<'),
            (1, 0xf0),
            (2, 0x50),
            (3, 0x80),
            (4, 0),
            (6, 0xfd),
        ] {
            let mut invalid = frames(23);
            invalid[8 + i] = byte;
            assert_eq!(
                collect(&invalid[..], Vec::new(), &range, || true),
                Err(FORMAT)
            );
        }
        let open = Cell::new(true);
        assert_eq!(
            collect(&frames(23)[..], Vec::new(), &range, || open.replace(false)),
            Err(CLOSED)
        );
    }

    #[test]
    fn validates_interval_before_io() {
        assert!(Interval::new(0., 14_400.).is_ok());
        for (a, b) in [
            (-1., 1.),
            (5., 5.99),
            (0., 14_401.),
            (f64::NAN, 1.),
            (0., f64::INFINITY),
        ] {
            assert!(Interval::new(a, b).is_err());
        }
    }
}
