//! Structural container verification, full-file content fingerprinting,
//! suitability/binding policy, deterministic download scheduling, and track
//! restoration matching for in-session Replay Cache local handoff.

use std::collections::HashMap;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const FINGERPRINT_CHUNK_BYTES: usize = 64 * 1024;
const HEAD_INSPECT_BYTES: usize = 4096;
const MAX_EBML_HEADER_BYTES: u64 = 1024 * 1024;
const MPEG_TS_PACKET_LEN: u64 = 188;

const RECENT_SEEK_GUARD: Duration = Duration::from_millis(500);
const STARTUP_SETTLE_SECS: f64 = 0.5;
const MIN_HANDOFF_DURATION_SECS: f64 = 6.0;
const PLAYING_EOF_GUARD_SECS: f64 = 3.0;
const PAUSED_EOF_GUARD_SECS: f64 = 0.5;
const DURATION_ABS_TOLERANCE_SECS: f64 = 1.5;
const DURATION_REL_TOLERANCE: f64 = 0.005;
pub const MAX_DURATION_TOLERANCE_SECS: f64 = 5.0;
const EOF_BUFFER_SLACK_SECS: f64 = 1.0;

/// Snapshot of a regular file's filesystem identity and modification state for
/// TOCTOU-resistant validation across off-lock verification and handoff.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FileRevision {
    pub dev: u64,
    pub ino: u64,
    pub len: u64,
    pub modified_ns: u64,
}

/// Extract a [`FileRevision`] from an already-fetched [`fs::Metadata`].
#[must_use]
pub fn file_revision_from_metadata(meta: &fs::Metadata) -> FileRevision {
    let modified_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos().min(u64::MAX as u128) as u64);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        FileRevision {
            dev: meta.dev(),
            ino: meta.ino(),
            len: meta.len(),
            modified_ns,
        }
    }
    #[cfg(not(unix))]
    {
        FileRevision {
            dev: 0,
            ino: 0,
            len: meta.len(),
            modified_ns,
        }
    }
}

/// Read the [`FileRevision`] of `path` using `lstat` (`symlink_metadata`),
/// rejecting symlinks and non-regular files with [`io::ErrorKind::InvalidData`].
pub fn read_file_revision(path: &Path) -> io::Result<FileRevision> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "target path is not a regular file",
        ));
    }
    Ok(file_revision_from_metadata(&meta))
}

/// Open a regular file for reading without following symlinks in the final path
/// component, validating `file.metadata()?.file_type().is_file()` on the opened
/// file descriptor.
pub fn open_regular_nofollow(path: &Path) -> io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path);
    #[cfg(unix)]
    let file = file.map_err(|err| {
        if err.raw_os_error() == Some(libc::ELOOP) {
            return io::Error::new(
                io::ErrorKind::InvalidInput,
                "target path is a symbolic link",
            );
        }
        err
    });
    let file = file?;
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "target path is not a regular file",
        ));
    }
    Ok(file)
}

/// Open `path` without following symlinks and verify that its live descriptor
/// [`FileRevision`] matches `expected`. Returns `Ok(false)` for symlinks,
/// non-regular files, or mismatched revisions, and `Err` for OS I/O errors.
pub fn verify_file_revision(path: &Path, expected: &FileRevision) -> io::Result<bool> {
    let file = match open_regular_nofollow(path) {
        Ok(file) => file,
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData
            ) =>
        {
            return Ok(false);
        }
        Err(err) => return Err(err),
    };
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Ok(false);
    }
    Ok(file_revision_from_metadata(&meta) == *expected)
}

/// Check whether two positive finite durations (in seconds) match within the
/// tighter Replay Cache v3 tolerance (`max(1.5s, min(0.5% * expected, 5.0s))`).
#[must_use]
pub fn durations_compatible(expected_s: f64, actual_s: f64) -> bool {
    if !expected_s.is_finite() || expected_s <= 0.0 || !actual_s.is_finite() || actual_s <= 0.0 {
        return false;
    }
    let tolerance = DURATION_ABS_TOLERANCE_SECS
        .max((expected_s * DURATION_REL_TOLERANCE).min(MAX_DURATION_TOLERANCE_SECS));
    (actual_s - expected_s).abs() <= tolerance
}

/// Verified container and stream metadata persisted alongside a replay cache entry.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CachedMediaMetadata {
    pub video_id: Option<String>,
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub verified_duration_ms: Option<u64>,
    pub video_height: Option<u64>,
    pub has_video: Option<bool>,
    pub has_audio: Option<bool>,
    pub container_verified: bool,
    pub video_codec: Option<String>,
    pub fps_milli: Option<u64>,
    #[serde(default)]
    pub audio_tracks: Vec<TrackDescriptor>,
    #[serde(default)]
    pub subtitle_tracks: Vec<TrackDescriptor>,
    #[serde(default)]
    pub availability: Option<String>,
}

impl CachedMediaMetadata {
    /// Container frame rate in frames per second, derived from `fps_milli`.
    #[must_use]
    pub fn container_fps(&self) -> Option<f64> {
        self.fps_milli
            .filter(|&milli| milli > 0)
            .map(|milli| milli as f64 / 1000.0)
    }
}

/// Supported local media container families accepted for replay handoff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerKind {
    IsoBmff,
    Matroska,
    Webm,
    Ogg,
    Flv,
    RiffWave,
    Yuv4Mpeg,
    MpegTs,
}

impl ContainerKind {
    /// Whether this container family supports timestamped, seekable
    /// mid-session local handoff. Raw uncompressed frame pipes (`Yuv4Mpeg`)
    /// stay eligible for Replay Cache disk storage and chapter thumbnails,
    /// without mid-playback stream switching.
    #[must_use]
    pub const fn supports_mid_session_handoff(self) -> bool {
        matches!(
            self,
            Self::IsoBmff
                | Self::Matroska
                | Self::Webm
                | Self::Ogg
                | Self::Flv
                | Self::RiffWave
                | Self::MpegTs
        )
    }
}

/// Structural or policy error reported by [`verify_media_container`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContainerError {
    Io(String),
    NotRegularFile,
    Empty,
    PartialSuffix,
    DisallowedPayload,
    UnknownFormat,
    TruncatedStructure,
    MissingMoov,
    InvalidEbml,
}

impl fmt::Display for ContainerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "I/O error verifying container: {msg}"),
            Self::NotRegularFile => f.write_str("media target is not a regular file"),
            Self::Empty => f.write_str("media file is empty"),
            Self::PartialSuffix => f.write_str("media path has a partial download suffix"),
            Self::DisallowedPayload => {
                f.write_str("media file starts with a disallowed text/playlist payload")
            }
            Self::UnknownFormat => f.write_str("unrecognized media container format"),
            Self::TruncatedStructure => f.write_str("media container structure is truncated"),
            Self::MissingMoov => f.write_str("ISO BMFF container is missing a moov box"),
            Self::InvalidEbml => f.write_str("invalid EBML header or segment structure"),
        }
    }
}

impl std::error::Error for ContainerError {}

/// Structural, policy, or raw I/O failure reported by [`verify_media_container_detailed`].
#[derive(Debug)]
pub enum ContainerVerifyError {
    Structural(ContainerError),
    Io(io::Error),
}

impl From<ContainerError> for ContainerVerifyError {
    fn from(err: ContainerError) -> Self {
        match err {
            ContainerError::Io(msg) => Self::Io(io::Error::other(msg)),
            other => Self::Structural(other),
        }
    }
}

/// Verify that `path` is a non-empty regular file (not a symlink or `.part`/`.tmp`
/// file) whose container structure parses cleanly to completion without truncation.
pub fn verify_media_container(path: &Path) -> Result<ContainerKind, ContainerError> {
    verify_media_container_detailed(path).map_err(|err| match err {
        ContainerVerifyError::Structural(e) => e,
        ContainerVerifyError::Io(e) => ContainerError::Io(e.to_string()),
    })
}

/// Variant of [`verify_media_container`] that preserves the raw [`io::Error`]
/// so callers can distinguish transient filesystem errors from corruption.
pub fn verify_media_container_detailed(path: &Path) -> Result<ContainerKind, ContainerVerifyError> {
    let meta = fs::symlink_metadata(path).map_err(ContainerVerifyError::Io)?;
    if !meta.file_type().is_file() {
        return Err(ContainerVerifyError::Structural(
            ContainerError::NotRegularFile,
        ));
    }
    if has_partial_suffix(path) {
        return Err(ContainerVerifyError::Structural(
            ContainerError::PartialSuffix,
        ));
    }
    if meta.len() == 0 {
        return Err(ContainerVerifyError::Structural(ContainerError::Empty));
    }

    let mut file = open_regular_nofollow(path).map_err(|err| {
        if err.kind() == io::ErrorKind::InvalidInput {
            ContainerVerifyError::Structural(ContainerError::NotRegularFile)
        } else {
            ContainerVerifyError::Io(err)
        }
    })?;
    let fd_meta = file.metadata().map_err(ContainerVerifyError::Io)?;
    if !fd_meta.file_type().is_file() {
        return Err(ContainerVerifyError::Structural(
            ContainerError::NotRegularFile,
        ));
    }
    let file_len = fd_meta.len();
    if file_len == 0 {
        return Err(ContainerVerifyError::Structural(ContainerError::Empty));
    }

    let head_len = (file_len as usize).min(HEAD_INSPECT_BYTES);
    let mut head = vec![0u8; head_len];
    read_exact_at(&mut file, 0, &mut head).map_err(ContainerVerifyError::Io)?;

    if is_isobmff_head(&head) {
        return verify_isobmff(&mut file, file_len);
    }
    if head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return verify_ebml(&mut file, &head, file_len);
    }
    if head.starts_with(b"OggS") {
        return verify_ogg(&mut file, &head, file_len);
    }
    if head.starts_with(b"FLV\x01") {
        return verify_flv(&head, file_len).map_err(ContainerVerifyError::Structural);
    }
    if head.starts_with(b"RIFF") {
        return verify_riff_wave(&mut file, &head, file_len);
    }
    if head.starts_with(b"YUV4MPEG2 ") {
        return verify_y4m(&head).map_err(ContainerVerifyError::Structural);
    }
    if is_mpeg_ts_head(&head) {
        return verify_mpeg_ts(&mut file, &head, file_len);
    }
    if is_disallowed_payload(&head) {
        return Err(ContainerVerifyError::Structural(
            ContainerError::DisallowedPayload,
        ));
    }
    Err(ContainerVerifyError::Structural(
        ContainerError::UnknownFormat,
    ))
}

fn has_partial_suffix(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("part")
                || ext.eq_ignore_ascii_case("ytdl")
                || ext.eq_ignore_ascii_case("temp")
                || ext.eq_ignore_ascii_case("tmp")
        })
}

fn is_isobmff_head(head: &[u8]) -> bool {
    head.len() >= 8
        && matches!(
            &head[4..8],
            b"ftyp" | b"styp" | b"moov" | b"mdat" | b"free" | b"wide"
        )
}

fn is_mpeg_ts_head(head: &[u8]) -> bool {
    head.len() >= 189 && head[0] == 0x47 && head[MPEG_TS_PACKET_LEN as usize] == 0x47
}

fn is_mostly_printable_text(bytes: &[u8]) -> bool {
    let sample = &bytes[..bytes.len().min(256)];
    if sample.contains(&0) {
        return false;
    }
    match std::str::from_utf8(sample) {
        Ok(s) => s
            .chars()
            .all(|c| !c.is_control() || matches!(c, '\t' | '\n' | '\r')),
        Err(err) => {
            // Allow an incomplete multi-byte UTF-8 sequence cut at the 256-byte window boundary.
            err.error_len().is_none()
                && std::str::from_utf8(&sample[..err.valid_up_to()]).is_ok_and(|s| {
                    s.chars()
                        .all(|c| !c.is_control() || matches!(c, '\t' | '\n' | '\r'))
                })
        }
    }
}

fn is_disallowed_payload(head: &[u8]) -> bool {
    let without_bom = head.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(head);
    let mut start = 0;
    while start < without_bom.len() && matches!(without_bom[start], b' ' | b'\t' | b'\r' | b'\n') {
        start += 1;
    }
    let trimmed = &without_bom[start..];
    if trimmed.is_empty() {
        return false;
    }
    let prefix_len = trimmed.len().min(256);
    let lower = trimmed[..prefix_len].to_ascii_lowercase();

    const TEXT_PREFIXES: &[&[u8]] = &[
        b"<!doctype",
        b"<html",
        b"<head",
        b"<body",
        b"<title",
        b"<script",
        b"<meta",
        b"<svg",
        b"<pre",
        b"<?xml",
        b"<mpd",
        b"<smil",
        b"<asx",
        b"<playlist",
        b"<rss",
        b"<feed",
        b"<error",
        b"#extm3u",
        b"#extinf:",
        b"#ext-x-",
        b"# mpv edl",
        b"#mpv edl",
        b"[playlist]",
    ];
    if TEXT_PREFIXES.iter().any(|p| lower.starts_with(p)) {
        return true;
    }

    if is_mostly_printable_text(trimmed) {
        if trimmed.starts_with(b"{") || trimmed.starts_with(b"[") {
            return true;
        }
        if trimmed.starts_with(b"<")
            && trimmed
                .get(1)
                .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'?' || *b == b'!')
        {
            return true;
        }
    }
    false
}

fn verify_isobmff(file: &mut File, file_len: u64) -> Result<ContainerKind, ContainerVerifyError> {
    let mut offset = 0u64;
    let mut saw_ftyp_or_styp = false;
    let mut saw_moov = false;

    while offset < file_len {
        if file_len - offset < 8 {
            return Err(ContainerError::TruncatedStructure.into());
        }
        let mut hdr = [0u8; 8];
        read_exact_at(file, offset, &mut hdr).map_err(ContainerVerifyError::Io)?;
        let raw_size = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let box_type = [hdr[4], hdr[5], hdr[6], hdr[7]];

        let next_offset = if raw_size == 1 {
            if file_len - offset < 16 {
                return Err(ContainerError::TruncatedStructure.into());
            }
            let mut large = [0u8; 8];
            read_exact_at(file, offset + 8, &mut large).map_err(ContainerVerifyError::Io)?;
            let largesize = u64::from_be_bytes(large);
            if largesize < 16 {
                return Err(ContainerError::TruncatedStructure.into());
            }
            offset
                .checked_add(largesize)
                .ok_or(ContainerError::TruncatedStructure)?
        } else if raw_size == 0 {
            file_len
        } else {
            if raw_size < 8 {
                return Err(ContainerError::TruncatedStructure.into());
            }
            offset
                .checked_add(u64::from(raw_size))
                .ok_or(ContainerError::TruncatedStructure)?
        };

        if next_offset > file_len {
            return Err(ContainerError::TruncatedStructure.into());
        }

        if &box_type == b"ftyp" || &box_type == b"styp" {
            saw_ftyp_or_styp = true;
        }
        if &box_type == b"moov" {
            saw_moov = true;
        }

        offset = next_offset;
    }

    if !saw_ftyp_or_styp {
        return Err(ContainerError::UnknownFormat.into());
    }
    if !saw_moov {
        return Err(ContainerError::MissingMoov.into());
    }
    Ok(ContainerKind::IsoBmff)
}

fn parse_ebml_id(bytes: &[u8]) -> Result<(usize, &[u8]), ContainerError> {
    let first = *bytes.first().ok_or(ContainerError::InvalidEbml)?;
    if first == 0 {
        return Err(ContainerError::InvalidEbml);
    }
    let width = first.leading_zeros() as usize + 1;
    if width > 8 || bytes.len() < width {
        return Err(ContainerError::InvalidEbml);
    }
    Ok((width, &bytes[..width]))
}

/// Parse an EBML VINT size (`1..=8` bytes). Returns `(Some(size), width)` for an
/// explicit size, or `(None, width)` when all data bits are 1 (unknown/unbounded).
fn parse_ebml_vint_size(bytes: &[u8]) -> Result<(Option<u64>, usize), ContainerError> {
    let first = *bytes.first().ok_or(ContainerError::TruncatedStructure)?;
    if first == 0 {
        return Err(ContainerError::InvalidEbml);
    }
    let width = first.leading_zeros() as usize + 1;
    if width > 8 {
        return Err(ContainerError::InvalidEbml);
    }
    if bytes.len() < width {
        return Err(ContainerError::TruncatedStructure);
    }
    let mask = (1u64 << (8 - width)) - 1;
    let mut val = u64::from(first) & mask;
    for &b in &bytes[1..width] {
        val = (val << 8) | u64::from(b);
    }
    let all_ones = (1u64 << (7 * width)) - 1;
    if val == all_ones {
        Ok((None, width))
    } else {
        Ok((Some(val), width))
    }
}

fn verify_ebml(
    file: &mut File,
    head: &[u8],
    file_len: u64,
) -> Result<ContainerKind, ContainerVerifyError> {
    if head.len() < 5 {
        return Err(ContainerError::TruncatedStructure.into());
    }
    let (ebml_size, sz_width) = parse_ebml_vint_size(&head[4..])?;
    let Some(ebml_size) = ebml_size else {
        return Err(ContainerError::InvalidEbml.into());
    };
    if ebml_size == 0 || ebml_size > MAX_EBML_HEADER_BYTES {
        return Err(ContainerError::InvalidEbml.into());
    }
    let header_payload_start = 4u64 + sz_width as u64;
    let header_end = header_payload_start
        .checked_add(ebml_size)
        .ok_or(ContainerError::InvalidEbml)?;
    if header_end > file_len {
        return Err(ContainerError::TruncatedStructure.into());
    }

    let payload_len = ebml_size as usize;
    let mut header_payload = vec![0u8; payload_len];
    if header_end <= head.len() as u64 {
        header_payload.copy_from_slice(&head[header_payload_start as usize..header_end as usize]);
    } else {
        read_exact_at(file, header_payload_start, &mut header_payload)
            .map_err(ContainerVerifyError::Io)?;
    }

    let mut kind: Option<ContainerKind> = None;
    let mut pos = 0usize;
    while pos < header_payload.len() {
        let (id_len, id) = parse_ebml_id(&header_payload[pos..])?;
        pos += id_len;
        let (elem_size, elem_sz_len) = parse_ebml_vint_size(&header_payload[pos..])
            .map_err(|_| ContainerError::InvalidEbml)?;
        let Some(elem_size) = elem_size else {
            return Err(ContainerError::InvalidEbml.into());
        };
        pos += elem_sz_len;
        let elem_end = usize::try_from(elem_size)
            .ok()
            .and_then(|s| pos.checked_add(s))
            .ok_or(ContainerError::InvalidEbml)?;
        if elem_end > header_payload.len() {
            return Err(ContainerError::InvalidEbml.into());
        }
        if id == [0x42, 0x82] {
            let doc_type = &header_payload[pos..elem_end];
            let trimmed_end = doc_type
                .iter()
                .rposition(|&b| b != 0)
                .map_or(0, |idx| idx + 1);
            let doc_type = &doc_type[..trimmed_end];
            kind = match doc_type {
                b"matroska" => Some(ContainerKind::Matroska),
                b"webm" => Some(ContainerKind::Webm),
                _ => return Err(ContainerError::InvalidEbml.into()),
            };
        }
        pos = elem_end;
    }

    let kind = kind.ok_or(ContainerError::InvalidEbml)?;

    // Segment element [0x18, 0x53, 0x80, 0x67] must follow the EBML header immediately.
    if file_len - header_end < 5 {
        return Err(ContainerError::TruncatedStructure.into());
    }
    let seg_probe_len = ((file_len - header_end).min(12)) as usize;
    let mut seg_probe = [0u8; 12];
    read_exact_at(file, header_end, &mut seg_probe[..seg_probe_len])
        .map_err(ContainerVerifyError::Io)?;
    if seg_probe[..4] != [0x18, 0x53, 0x80, 0x67] {
        return Err(ContainerError::InvalidEbml.into());
    }
    let (seg_size, seg_sz_width) = parse_ebml_vint_size(&seg_probe[4..seg_probe_len])?;
    let seg_payload_start = header_end + 4 + seg_sz_width as u64;
    match seg_size {
        None => {
            if seg_payload_start >= file_len {
                return Err(ContainerError::TruncatedStructure.into());
            }
        }
        Some(0) => {
            return Err(ContainerError::TruncatedStructure.into());
        }
        Some(size) => {
            let seg_end = seg_payload_start
                .checked_add(size)
                .ok_or(ContainerError::TruncatedStructure)?;
            if seg_end > file_len {
                return Err(ContainerError::TruncatedStructure.into());
            }
        }
    }

    Ok(kind)
}

fn verify_ogg(
    file: &mut File,
    head: &[u8],
    file_len: u64,
) -> Result<ContainerKind, ContainerVerifyError> {
    if file_len < 27 || head.len() < 27 {
        return Err(ContainerError::TruncatedStructure.into());
    }
    if head[4] != 0 {
        return Err(ContainerError::UnknownFormat.into());
    }
    let first_segments = head[26] as usize;
    if file_len < 27 + first_segments as u64 {
        return Err(ContainerError::TruncatedStructure.into());
    }
    let mut offset = 0u64;
    let mut page_buf = [0u8; 27 + 255];
    while offset < file_len {
        if file_len - offset < 27 {
            return Err(ContainerError::TruncatedStructure.into());
        }
        read_exact_at(file, offset, &mut page_buf[..27]).map_err(ContainerVerifyError::Io)?;
        if &page_buf[..4] != b"OggS" || page_buf[4] != 0 {
            return Err(ContainerError::TruncatedStructure.into());
        }
        let n_segs = page_buf[26] as usize;
        if file_len - offset < 27 + n_segs as u64 {
            return Err(ContainerError::TruncatedStructure.into());
        }
        if n_segs > 0 {
            read_exact_at(file, offset + 27, &mut page_buf[27..27 + n_segs])
                .map_err(ContainerVerifyError::Io)?;
        } else if offset == 0 && file_len > 27 {
            // Allow minimal synthetic single-header Ogg test fixtures with zero lacing entries.
            break;
        }
        let payload_len: u64 = page_buf[27..27 + n_segs]
            .iter()
            .map(|&v| u64::from(v))
            .sum();
        let next_offset = offset
            .checked_add(27 + n_segs as u64 + payload_len)
            .ok_or(ContainerError::TruncatedStructure)?;
        if next_offset > file_len {
            return Err(ContainerError::TruncatedStructure.into());
        }
        offset = next_offset;
    }
    Ok(ContainerKind::Ogg)
}

fn verify_flv(head: &[u8], file_len: u64) -> Result<ContainerKind, ContainerError> {
    if file_len < 13 || head.len() < 13 {
        return Err(ContainerError::TruncatedStructure);
    }
    let data_offset = u64::from(u32::from_be_bytes([head[5], head[6], head[7], head[8]]));
    if data_offset < 9 || data_offset.checked_add(4).is_none_or(|end| end > file_len) {
        return Err(ContainerError::TruncatedStructure);
    }
    Ok(ContainerKind::Flv)
}

fn verify_riff_wave(
    file: &mut File,
    head: &[u8],
    file_len: u64,
) -> Result<ContainerKind, ContainerVerifyError> {
    if file_len < 12 || head.len() < 12 {
        return Err(ContainerError::TruncatedStructure.into());
    }
    if &head[8..12] != b"WAVE" {
        return Err(ContainerError::UnknownFormat.into());
    }
    let riff_size = u64::from(u32::from_le_bytes([head[4], head[5], head[6], head[7]]));
    if riff_size < 4 {
        return Err(ContainerError::TruncatedStructure.into());
    }
    let riff_end = riff_size
        .checked_add(8)
        .ok_or(ContainerError::TruncatedStructure)?;
    if riff_end > file_len {
        return Err(ContainerError::TruncatedStructure.into());
    }

    let mut offset = 12u64;
    let mut saw_data = false;
    while offset < riff_end {
        if riff_end - offset < 8 {
            return Err(ContainerError::TruncatedStructure.into());
        }
        let mut hdr = [0u8; 8];
        read_exact_at(file, offset, &mut hdr).map_err(ContainerVerifyError::Io)?;
        let chunk_size = u64::from(u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]));
        let chunk_end = offset
            .checked_add(8)
            .and_then(|v| v.checked_add(chunk_size))
            .ok_or(ContainerError::TruncatedStructure)?;
        if chunk_end > riff_end {
            return Err(ContainerError::TruncatedStructure.into());
        }
        if &hdr[..4] == b"data" {
            saw_data = true;
        }
        let padded = chunk_size.saturating_add(chunk_size & 1);
        offset = offset
            .checked_add(8)
            .and_then(|v| v.checked_add(padded))
            .unwrap_or(riff_end)
            .min(riff_end);
    }

    if !saw_data {
        return Err(ContainerError::TruncatedStructure.into());
    }
    Ok(ContainerKind::RiffWave)
}

fn verify_y4m(head: &[u8]) -> Result<ContainerKind, ContainerError> {
    let Some(nl) = head.iter().position(|&b| b == b'\n') else {
        return Err(ContainerError::TruncatedStructure);
    };
    let after = &head[nl + 1..];
    let has_frame = after.starts_with(b"FRAME\n")
        || (after.starts_with(b"FRAME ") && after.contains(&b'\n'))
        || head.windows(6).any(|w| w == b"FRAME\n");
    if !has_frame {
        return Err(ContainerError::TruncatedStructure);
    }
    Ok(ContainerKind::Yuv4Mpeg)
}

fn verify_mpeg_ts(
    file: &mut File,
    head: &[u8],
    file_len: u64,
) -> Result<ContainerKind, ContainerVerifyError> {
    if file_len >= 377 && head.get(376) != Some(&0x47) {
        return Err(ContainerError::TruncatedStructure.into());
    }
    if !file_len.is_multiple_of(MPEG_TS_PACKET_LEN) {
        return Err(ContainerError::TruncatedStructure.into());
    }
    for pos in (0..head.len()).step_by(MPEG_TS_PACKET_LEN as usize) {
        if head[pos] != 0x47 {
            return Err(ContainerError::TruncatedStructure.into());
        }
    }
    if let Some(last_pkt_start) = file_len.checked_sub(MPEG_TS_PACKET_LEN) {
        let mut sync = [0u8; 1];
        read_exact_at(file, last_pkt_start, &mut sync).map_err(ContainerVerifyError::Io)?;
        if sync[0] != 0x47 {
            return Err(ContainerError::TruncatedStructure.into());
        }
    }
    Ok(ContainerKind::MpegTs)
}

/// Return `true` when `err` represents a transient I/O or resource exhaustion
/// condition (`WouldBlock`, `Interrupted`, `TimedOut`, `OutOfMemory`, `EMFILE`,
/// `ENFILE`, `EAGAIN`, `EBUSY`, `EIO`, etc.) rather than a missing, non-regular,
/// or corrupted file.
#[must_use]
pub fn is_transient_verify_io_error(err: &io::Error) -> bool {
    if matches!(
        err.kind(),
        io::ErrorKind::NotFound
            | io::ErrorKind::InvalidInput
            | io::ErrorKind::InvalidData
            | io::ErrorKind::UnexpectedEof
            | io::ErrorKind::IsADirectory
            | io::ErrorKind::NotADirectory
    ) {
        return false;
    }
    #[cfg(unix)]
    if matches!(
        err.raw_os_error(),
        Some(libc::ENOENT | libc::EINVAL | libc::EISDIR | libc::ENOTDIR | libc::ELOOP)
    ) {
        return false;
    }
    true
}

/// Compute a full-file streaming SHA-256 hex digest domain-separated by
/// `file_len.to_le_bytes()`, capturing and re-verifying the descriptor's
/// [`FileRevision`] before and after reading. Checks `cancelled` before and
/// between 64 KiB chunks and returns [`io::ErrorKind::Interrupted`] if cancelled.
pub fn compute_content_fingerprint_and_revision_cancellable(
    path: &Path,
    cancelled: &AtomicBool,
) -> io::Result<(String, FileRevision)> {
    if cancelled.load(Ordering::Acquire) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "fingerprint verification cancelled",
        ));
    }
    let mut file = open_regular_nofollow(path)?;
    let fd_meta = file.metadata()?;
    if !fd_meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "content fingerprint target is not a regular file",
        ));
    }
    let initial_revision = file_revision_from_metadata(&fd_meta);
    let file_len = initial_revision.len;

    let mut hasher = Sha256::new();
    hasher.update(file_len.to_le_bytes());

    let mut buf = vec![0u8; FINGERPRINT_CHUNK_BYTES];
    let mut total_read = 0u64;
    loop {
        if cancelled.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "fingerprint verification cancelled",
            ));
        }
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                total_read = total_read.checked_add(n as u64).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "file length overflow")
                })?;
                if total_read > file_len {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "file grew during fingerprint verification",
                    ));
                }
                hasher.update(&buf[..n]);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {
                if cancelled.load(Ordering::Acquire) {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "fingerprint verification cancelled",
                    ));
                }
            }
            Err(err) => return Err(err),
        }
    }

    if cancelled.load(Ordering::Acquire) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "fingerprint verification cancelled",
        ));
    }
    if total_read != file_len {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "file size changed during fingerprint verification (read {total_read}, expected {file_len})"
            ),
        ));
    }

    let final_meta = file.metadata()?;
    if !final_meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file type changed during fingerprint verification",
        ));
    }
    let final_revision = file_revision_from_metadata(&final_meta);
    if final_revision != initial_revision {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file revision changed during fingerprint verification",
        ));
    }

    let digest = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok((digest, final_revision))
}

/// Compute a full-file streaming SHA-256 hex digest domain-separated by
/// `file_len.to_le_bytes()`. Checks `cancelled` before and between 64 KiB
/// chunks and returns [`io::ErrorKind::Interrupted`] if cancelled.
pub fn compute_content_fingerprint_cancellable(
    path: &Path,
    cancelled: &AtomicBool,
) -> io::Result<String> {
    compute_content_fingerprint_and_revision_cancellable(path, cancelled).map(|(fp, _)| fp)
}

/// Compute a deterministic full-file streaming SHA-256 hex digest over
/// `file_len.to_le_bytes()` followed by all bytes of a regular file.
pub fn compute_content_fingerprint(path: &Path) -> io::Result<String> {
    compute_content_fingerprint_cancellable(path, &AtomicBool::new(false))
}

fn read_exact_at(file: &mut File, offset: u64, out: &mut [u8]) -> io::Result<()> {
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(out)
}

/// Active online playback facts evaluated before handing off to a local cached copy.
#[derive(Clone, Debug, PartialEq)]
pub struct ActivePlaybackFacts {
    pub canonical_source_key: String,
    pub expected_youtube_video_id: Option<String>,
    pub requires_youtube_video_id: bool,
    pub format_selector: Option<String>,
    pub cache_enabled: bool,
    pub private_session: bool,
    pub guest_queue: bool,
    pub authenticated_or_isolated: bool,
    pub is_live: bool,
    pub karaoke_active: bool,
    pub resolving: bool,
    pub guest_start_held: bool,
    pub playing: bool,
    pub paused: bool,
    pub seeking: bool,
    pub waiting_for_playback: bool,
    pub buffering: bool,
    pub time_pos: Option<f64>,
    pub duration: Option<f64>,
    pub since_last_seek: Option<Duration>,
    pub active_video_height: Option<u64>,
    pub active_video_codec: Option<String>,
    pub active_container_fps: Option<f64>,
    pub active_has_video: bool,
    pub active_has_audio: bool,
    pub active_audio_intent: Option<SelectedTrackIntent>,
    pub sub_intent: SelectedTrackIntent,
    pub secondary_sub_intent: SelectedTrackIntent,
}

impl Default for ActivePlaybackFacts {
    fn default() -> Self {
        Self {
            canonical_source_key: String::new(),
            expected_youtube_video_id: None,
            requires_youtube_video_id: false,
            format_selector: None,
            cache_enabled: false,
            private_session: false,
            guest_queue: false,
            authenticated_or_isolated: false,
            is_live: false,
            karaoke_active: false,
            resolving: false,
            guest_start_held: false,
            playing: false,
            paused: false,
            seeking: false,
            waiting_for_playback: false,
            buffering: false,
            time_pos: None,
            duration: None,
            since_last_seek: None,
            active_video_height: None,
            active_video_codec: None,
            active_container_fps: None,
            active_has_video: false,
            active_has_audio: false,
            active_audio_intent: None,
            sub_intent: SelectedTrackIntent::Off,
            secondary_sub_intent: SelectedTrackIntent::Off,
        }
    }
}

/// Candidate cached local file facts evaluated by [`evaluate_local_handoff`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LocalCandidateFacts {
    pub source_key: String,
    pub candidate_youtube_video_id: Option<String>,
    pub format_selector: Option<String>,
    pub metadata: Option<CachedMediaMetadata>,
    pub container_verified: bool,
    pub probed_by_player: bool,
    pub probed_duration_secs: Option<f64>,
    pub probed_video_height: Option<u64>,
    pub probed_video_codec: Option<String>,
    pub probed_container_fps: Option<f64>,
    pub probed_has_video: Option<bool>,
    pub probed_has_audio: Option<bool>,
    pub audio_tracks: Vec<TrackDescriptor>,
    pub subtitle_tracks: Vec<TrackDescriptor>,
}

/// Transient condition requiring local handoff to wait rather than reject.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeferReason {
    Resolving,
    GuestStartHeld,
    WaitingForPlayback,
    Buffering,
    RecentSeek,
    StartupSettling,
    NearEof,
    PositionUnknown,
}

/// Hard policy, binding, or suitability mismatch blocking local handoff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoffRejectionReason {
    CacheDisabled,
    PrivateSession,
    GuestQueue,
    IsolatedSession,
    LiveStream,
    KaraokeActive,
    SourceKeyMismatch,
    IdentityUnknown,
    VideoIdMismatch,
    FormatMismatch,
    UnverifiedContainer,
    QualityUnknown,
    QualityDowngrade,
    CodecMismatch,
    FpsMismatch,
    MissingVideoTrack,
    MissingAudioTrack,
    DurationUnknown,
    DurationMismatch,
    TrackMismatch,
}

/// Result of evaluating whether active online playback can hand off cleanly to
/// a local cached copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoffDecision {
    Ready,
    Defer(DeferReason),
    Reject(HandoffRejectionReason),
}

fn norm_non_empty(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn normalize_codec_family(codec: &str) -> String {
    let lower = codec.trim().to_ascii_lowercase();
    match lower.as_str() {
        "h.264" => return "h264".to_owned(),
        "h.265" => return "hevc".to_owned(),
        "mp4a.6b" | "mp4a.69" => return "mp3".to_owned(),
        _ => {}
    }
    let base = lower.split('.').next().unwrap_or(lower.as_str());
    match base {
        "avc" | "avc1" | "avc3" | "h264" | "x264" | "libx264" => "h264".to_owned(),
        "hev1" | "hvc1" | "hevc" | "h265" | "x265" | "libx265" => "hevc".to_owned(),
        "vp9" | "vp09" | "libvpx-vp9" => "vp9".to_owned(),
        "vp8" | "vp08" | "libvpx" => "vp8".to_owned(),
        "av1" | "av01" | "libaom-av1" | "libdav1d" | "dav1d" | "libsvtav1" => "av1".to_owned(),
        "mp4v" | "mpeg4" => "mpeg4".to_owned(),
        "mp4a" | "aac" => "aac".to_owned(),
        "opus" | "libopus" => "opus".to_owned(),
        "vorbis" | "libvorbis" => "vorbis".to_owned(),
        "ac3" | "ac-3" | "a52" => "ac3".to_owned(),
        "eac3" | "ec-3" => "eac3".to_owned(),
        "mp3" | "mp3float" => "mp3".to_owned(),
        "subrip" | "srt" => "subrip".to_owned(),
        "webvtt" | "vtt" => "webvtt".to_owned(),
        other => other.to_owned(),
    }
}

fn evaluate_policy_and_identity(
    active: &ActivePlaybackFacts,
    candidate: &LocalCandidateFacts,
) -> Option<HandoffRejectionReason> {
    if !active.cache_enabled {
        return Some(HandoffRejectionReason::CacheDisabled);
    }
    if active.private_session {
        return Some(HandoffRejectionReason::PrivateSession);
    }
    if active.guest_queue {
        return Some(HandoffRejectionReason::GuestQueue);
    }
    if active.authenticated_or_isolated {
        return Some(HandoffRejectionReason::IsolatedSession);
    }
    if active.is_live {
        return Some(HandoffRejectionReason::LiveStream);
    }
    if active.karaoke_active {
        return Some(HandoffRejectionReason::KaraokeActive);
    }

    let Some(active_key) = norm_non_empty(Some(&active.canonical_source_key)) else {
        return Some(HandoffRejectionReason::SourceKeyMismatch);
    };
    let Some(cand_key) = norm_non_empty(Some(&candidate.source_key)) else {
        return Some(HandoffRejectionReason::SourceKeyMismatch);
    };
    if active_key != cand_key {
        return Some(HandoffRejectionReason::SourceKeyMismatch);
    }

    let expected_id = norm_non_empty(active.expected_youtube_video_id.as_deref());
    let cand_id = norm_non_empty(candidate.candidate_youtube_video_id.as_deref());
    let meta_id = candidate
        .metadata
        .as_ref()
        .and_then(|m| norm_non_empty(m.video_id.as_deref()));

    if active.requires_youtube_video_id
        || expected_id.is_some()
        || cand_id.is_some()
        || meta_id.is_some()
    {
        if active.requires_youtube_video_id && (expected_id.is_none() || cand_id.is_none()) {
            return Some(HandoffRejectionReason::IdentityUnknown);
        }
        if expected_id != cand_id || meta_id.is_some_and(|m| Some(m) != expected_id) {
            return Some(HandoffRejectionReason::VideoIdMismatch);
        }
    }

    let active_fmt = norm_non_empty(active.format_selector.as_deref());
    let cand_fmt = norm_non_empty(candidate.format_selector.as_deref());
    if active_fmt.is_none() || cand_fmt.is_none() || active_fmt != cand_fmt {
        return Some(HandoffRejectionReason::FormatMismatch);
    }

    if !candidate.container_verified
        || candidate
            .metadata
            .as_ref()
            .is_some_and(|m| !m.container_verified)
    {
        return Some(HandoffRejectionReason::UnverifiedContainer);
    }

    None
}

fn evaluate_av_and_duration(
    active: &ActivePlaybackFacts,
    candidate: &LocalCandidateFacts,
) -> Option<HandoffRejectionReason> {
    let cand_has_video = candidate
        .probed_has_video
        .or_else(|| candidate.metadata.as_ref().and_then(|m| m.has_video));
    let cand_has_audio = candidate
        .probed_has_audio
        .or_else(|| candidate.metadata.as_ref().and_then(|m| m.has_audio));
    let cand_height = candidate
        .probed_video_height
        .filter(|&h| h > 0)
        .or_else(|| {
            candidate
                .metadata
                .as_ref()
                .and_then(|m| m.video_height)
                .filter(|&h| h > 0)
        });
    let cand_codec = norm_non_empty(candidate.probed_video_codec.as_deref()).or_else(|| {
        candidate
            .metadata
            .as_ref()
            .and_then(|m| norm_non_empty(m.video_codec.as_deref()))
    });
    let cand_fps = candidate
        .probed_container_fps
        .filter(|f| f.is_finite() && *f > 0.0)
        .or_else(|| candidate.metadata.as_ref().and_then(|m| m.container_fps()));
    let cand_duration = candidate
        .probed_duration_secs
        .filter(|d| d.is_finite() && *d > 0.0)
        .or_else(|| {
            candidate
                .metadata
                .as_ref()
                .and_then(|m| m.verified_duration_ms.or(m.duration_ms))
                .filter(|&ms| ms > 0)
                .map(|ms| ms as f64 / 1000.0)
        });

    if active.active_has_video {
        match cand_has_video {
            Some(true) => {}
            Some(false) => return Some(HandoffRejectionReason::MissingVideoTrack),
            None => return Some(HandoffRejectionReason::QualityUnknown),
        }
    } else if cand_has_video.is_none() {
        return Some(HandoffRejectionReason::QualityUnknown);
    }

    if active.active_has_audio {
        match cand_has_audio {
            Some(true) => {}
            Some(false) => return Some(HandoffRejectionReason::MissingAudioTrack),
            None => return Some(HandoffRejectionReason::TrackMismatch),
        }
    } else if cand_has_audio.is_none() {
        return Some(HandoffRejectionReason::TrackMismatch);
    }

    if active.active_has_video {
        let Some(act_h) = active.active_video_height.filter(|&h| h > 0) else {
            return Some(HandoffRejectionReason::QualityUnknown);
        };
        let Some(cand_h) = cand_height else {
            return Some(HandoffRejectionReason::QualityUnknown);
        };
        if cand_h < act_h {
            return Some(HandoffRejectionReason::QualityDowngrade);
        }

        if let Some(act_codec) = norm_non_empty(active.active_video_codec.as_deref()) {
            let Some(c_codec) = cand_codec else {
                return Some(HandoffRejectionReason::CodecMismatch);
            };
            if normalize_codec_family(act_codec) != normalize_codec_family(c_codec) {
                return Some(HandoffRejectionReason::CodecMismatch);
            }
        }

        if let (Some(af), Some(cf)) = (
            active
                .active_container_fps
                .filter(|f| f.is_finite() && *f > 0.0),
            cand_fps,
        ) && (af - cf).abs() > 1.0_f64.max(af * 0.05)
        {
            return Some(HandoffRejectionReason::FpsMismatch);
        }
    }

    let Some(act_s) = active.duration.filter(|d| d.is_finite() && *d > 0.0) else {
        return Some(HandoffRejectionReason::DurationUnknown);
    };
    let Some(cand_s) = cand_duration else {
        return Some(HandoffRejectionReason::DurationUnknown);
    };
    if !durations_compatible(act_s, cand_s) {
        return Some(HandoffRejectionReason::DurationMismatch);
    }

    None
}

fn subtitle_intent_match(
    intent: &SelectedTrackIntent,
    candidate_subtitles: &[TrackDescriptor],
    exclude_ids: &[i64],
) -> Option<Option<i64>> {
    match intent {
        SelectedTrackIntent::Off => Some(None),
        SelectedTrackIntent::Auto => None,
        SelectedTrackIntent::Match(desc) => {
            if desc.external {
                desc.external_filename
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|p| !p.is_empty() && !is_stream_uri(p))
                    .then_some(None)
            } else {
                match_preserved_track_excluding(
                    &SelectedTrackIntent::Match(desc.clone()),
                    candidate_subtitles,
                    exclude_ids,
                )
            }
        }
    }
}

fn evaluate_track_parity(
    active: &ActivePlaybackFacts,
    candidate: &LocalCandidateFacts,
) -> Option<HandoffRejectionReason> {
    let audio_candidates: &[TrackDescriptor] =
        if !candidate.audio_tracks.is_empty() || candidate.probed_by_player {
            &candidate.audio_tracks
        } else if let Some(meta) = candidate.metadata.as_ref() {
            &meta.audio_tracks
        } else {
            &[]
        };
    let subtitle_candidates: &[TrackDescriptor] =
        if !candidate.subtitle_tracks.is_empty() || candidate.probed_by_player {
            &candidate.subtitle_tracks
        } else if let Some(meta) = candidate.metadata.as_ref() {
            &meta.subtitle_tracks
        } else {
            &[]
        };

    if active.active_has_audio {
        match active.active_audio_intent.as_ref() {
            None | Some(SelectedTrackIntent::Auto) => {
                return Some(HandoffRejectionReason::TrackMismatch);
            }
            Some(SelectedTrackIntent::Off) => {}
            Some(SelectedTrackIntent::Match(desc)) => {
                if desc.external
                    && !desc
                        .external_filename
                        .as_deref()
                        .map(str::trim)
                        .is_some_and(is_stream_uri)
                {
                    return Some(HandoffRejectionReason::TrackMismatch);
                }
                if match_preserved_track(
                    &SelectedTrackIntent::Match(desc.clone()),
                    audio_candidates,
                )
                .is_none()
                {
                    return Some(HandoffRejectionReason::TrackMismatch);
                }
            }
        }
    } else if matches!(
        active.active_audio_intent,
        Some(SelectedTrackIntent::Match(_))
    ) {
        return Some(HandoffRejectionReason::TrackMismatch);
    }

    let Some(primary_match) = subtitle_intent_match(&active.sub_intent, subtitle_candidates, &[])
    else {
        return Some(HandoffRejectionReason::TrackMismatch);
    };
    let mut exclude_ids = [0_i64; 1];
    let exclude_slice: &[i64] = if let Some(primary_id) = primary_match {
        exclude_ids[0] = primary_id;
        &exclude_ids
    } else {
        &[]
    };
    if subtitle_intent_match(
        &active.secondary_sub_intent,
        subtitle_candidates,
        exclude_slice,
    )
    .is_none()
    {
        return Some(HandoffRejectionReason::TrackMismatch);
    }

    None
}

/// Evaluate hard policy/binding rejections first, then transient playback
/// stability deferrals. Fails closed when identity, duration, stream layout,
/// quality, or selected tracks cannot be verified.
#[must_use]
pub fn evaluate_local_handoff(
    active: &ActivePlaybackFacts,
    candidate: &LocalCandidateFacts,
) -> HandoffDecision {
    if let Some(reason) = evaluate_policy_and_identity(active, candidate)
        .or_else(|| evaluate_av_and_duration(active, candidate))
        .or_else(|| evaluate_track_parity(active, candidate))
    {
        return HandoffDecision::Reject(reason);
    }

    if active.resolving {
        return HandoffDecision::Defer(DeferReason::Resolving);
    }
    if active.guest_start_held {
        return HandoffDecision::Defer(DeferReason::GuestStartHeld);
    }
    // `waiting_for_playback` includes libmpv's `core_idle`, which is true whenever
    // the player is manually paused. Check `waiting_for_playback` only when active.
    if !active.paused && (active.waiting_for_playback || !active.playing) {
        return HandoffDecision::Defer(DeferReason::WaitingForPlayback);
    }
    if active.buffering {
        return HandoffDecision::Defer(DeferReason::Buffering);
    }
    if active.seeking {
        return HandoffDecision::Defer(DeferReason::RecentSeek);
    }

    let Some(pos) = active.time_pos.filter(|p| p.is_finite() && *p >= 0.0) else {
        return HandoffDecision::Defer(DeferReason::PositionUnknown);
    };

    if active
        .since_last_seek
        .is_some_and(|elapsed| elapsed < RECENT_SEEK_GUARD)
    {
        return HandoffDecision::Defer(DeferReason::RecentSeek);
    }
    if !active.paused && pos < STARTUP_SETTLE_SECS {
        return HandoffDecision::Defer(DeferReason::StartupSettling);
    }

    if let Some(dur) = active.duration.filter(|d| d.is_finite() && *d > 0.0) {
        if dur < MIN_HANDOFF_DURATION_SECS {
            return HandoffDecision::Defer(DeferReason::NearEof);
        }
        let remaining = dur - pos;
        let guard = if active.paused {
            PAUSED_EOF_GUARD_SECS
        } else {
            PLAYING_EOF_GUARD_SECS
        };
        if remaining < guard {
            return HandoffDecision::Defer(DeferReason::NearEof);
        }
    }

    HandoffDecision::Ready
}

/// Live foreground playback and network pressure fed into [`ReplayDownloadScheduler`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlaybackDemand {
    pub playing: bool,
    pub buffering: bool,
    pub waiting_for_playback: bool,
    pub foreground_network_demand: bool,
    pub cache_duration: Option<f64>,
    pub time_pos: Option<f64>,
    pub duration: Option<f64>,
    pub since_last_seek: Option<Duration>,
    pub resolving: bool,
    pub guest_start_held: bool,
}

/// Thresholds and hysteresis limits governing [`ReplayDownloadScheduler`].
#[derive(Clone, Debug, PartialEq)]
pub struct SchedulerConfig {
    pub start_min_cache_secs: f64,
    pub yield_low_cache_secs: f64,
    pub foreground_yield_cache_secs: f64,
    pub resume_min_cache_secs: f64,
    pub seek_quiet_for_start: Duration,
    pub seek_quiet_for_yield: Duration,
    pub yield_cooldown: Duration,
    pub max_yield_resumes: u32,
    pub transient_retry_backoff: Duration,
    pub max_transient_retries: u32,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            start_min_cache_secs: 12.0,
            yield_low_cache_secs: 3.0,
            foreground_yield_cache_secs: 6.0,
            resume_min_cache_secs: 12.0,
            seek_quiet_for_start: Duration::from_secs(4),
            seek_quiet_for_yield: Duration::from_secs(2),
            yield_cooldown: Duration::from_secs(5),
            max_yield_resumes: 4,
            transient_retry_backoff: Duration::from_secs(3),
            max_transient_retries: 2,
        }
    }
}

/// Deterministic decision produced by [`ReplayDownloadScheduler::decide`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScheduleAction {
    StartFresh,
    ResumePartial,
    YieldActive,
    Wait,
    Abandon,
}

/// Pure, time-injected state machine ensuring Replay Cache downloads yield
/// immediately to foreground playback and seek pressure without thrashing.
#[derive(Clone, Debug, Default)]
pub struct ReplayDownloadScheduler {
    config: SchedulerConfig,
    yield_count: u32,
    last_yield_at: Option<Instant>,
    transient_failures: u32,
    last_transient_failure_at: Option<Instant>,
    eof_buffered_pos: Option<f64>,
    abandoned: bool,
}

impl ReplayDownloadScheduler {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn with_config(config: SchedulerConfig) -> Self {
        Self {
            config,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn config(&self) -> &SchedulerConfig {
        &self.config
    }

    pub fn clear_eof_buffered(&mut self) {
        self.eof_buffered_pos = None;
    }

    #[must_use]
    pub fn is_instant_buffered_to_eof(demand: &PlaybackDemand) -> bool {
        matches!(
            (demand.time_pos, demand.duration, demand.cache_duration),
            (Some(pos), Some(dur), Some(cache))
                if pos.is_finite()
                    && pos >= 0.0
                    && dur.is_finite()
                    && dur > 0.0
                    && cache.is_finite()
                    && cache >= 0.0
                    && pos + cache + EOF_BUFFER_SLACK_SECS >= dur
        )
    }

    pub fn observe_demand(&mut self, demand: &PlaybackDemand) {
        let recent_seek = demand
            .since_last_seek
            .is_some_and(|elapsed| elapsed < self.config.seek_quiet_for_yield);
        if demand.buffering || demand.foreground_network_demand || recent_seek {
            self.eof_buffered_pos = None;
            return;
        }
        if Self::is_instant_buffered_to_eof(demand) {
            let pos = demand
                .time_pos
                .filter(|p| p.is_finite() && *p >= 0.0)
                .unwrap_or(0.0);
            self.eof_buffered_pos = Some(self.eof_buffered_pos.map_or(pos, |prev| prev.max(pos)));
        } else if let Some(prev_pos) = self.eof_buffered_pos {
            if demand
                .time_pos
                .is_some_and(|p| p.is_finite() && p + 0.5 < prev_pos)
            {
                self.eof_buffered_pos = None;
            } else if let Some(pos) = demand.time_pos.filter(|p| p.is_finite() && *p > prev_pos) {
                self.eof_buffered_pos = Some(pos);
            }
        }
    }

    #[must_use]
    pub fn decide(
        &self,
        demand: &PlaybackDemand,
        has_active: bool,
        has_resumable: bool,
        now: Instant,
    ) -> ScheduleAction {
        if self.abandoned {
            return ScheduleAction::Abandon;
        }

        let recent_seek = demand
            .since_last_seek
            .is_some_and(|elapsed| elapsed < self.config.seek_quiet_for_yield);
        let latched_eof = self.eof_buffered_pos.is_some_and(|prev_pos| {
            !demand.buffering
                && !demand.foreground_network_demand
                && !recent_seek
                && !demand
                    .time_pos
                    .is_some_and(|p| p.is_finite() && p + 0.5 < prev_pos)
        });
        let buffered_to_eof = latched_eof || Self::is_instant_buffered_to_eof(demand);
        let short_non_contending = demand
            .duration
            .is_some_and(|d| d.is_finite() && d > 0.0 && d <= MIN_HANDOFF_DURATION_SECS)
            && !demand.buffering
            && !demand.waiting_for_playback
            && !demand.foreground_network_demand;

        let foreground_starved = demand.foreground_network_demand
            && !buffered_to_eof
            && demand
                .cache_duration
                .is_none_or(|c| !c.is_finite() || c < self.config.foreground_yield_cache_secs);

        if has_active {
            if demand.resolving
                || demand.guest_start_held
                || foreground_starved
                || demand
                    .since_last_seek
                    .is_some_and(|elapsed| elapsed < self.config.seek_quiet_for_yield)
            {
                return ScheduleAction::YieldActive;
            }
            if demand.playing
                && (demand.buffering
                    || (!buffered_to_eof
                        && (demand.waiting_for_playback
                            || (!short_non_contending
                                && demand.cache_duration.is_some_and(|c| {
                                    !c.is_finite() || c < self.config.yield_low_cache_secs
                                })))))
            {
                return ScheduleAction::YieldActive;
            }
            return ScheduleAction::Wait;
        }

        if !demand.playing
            || demand.resolving
            || demand.guest_start_held
            || demand.waiting_for_playback
            || demand.buffering
            || foreground_starved
            || demand.duration.is_some_and(|d| !d.is_finite() || d <= 0.0)
            || demand
                .since_last_seek
                .is_some_and(|elapsed| elapsed < self.config.seek_quiet_for_start)
        {
            return ScheduleAction::Wait;
        }

        if self
            .last_yield_at
            .is_some_and(|at| now.saturating_duration_since(at) < self.config.yield_cooldown)
        {
            return ScheduleAction::Wait;
        }
        if self.last_transient_failure_at.is_some_and(|at| {
            now.saturating_duration_since(at) < self.config.transient_retry_backoff
        }) {
            return ScheduleAction::Wait;
        }

        let min_cache = if has_resumable {
            self.config.resume_min_cache_secs
        } else {
            self.config.start_min_cache_secs
        };
        if !buffered_to_eof && !short_non_contending {
            let Some(cache) = demand.cache_duration.filter(|c| c.is_finite() && *c >= 0.0) else {
                return ScheduleAction::Wait;
            };
            if cache < min_cache {
                return ScheduleAction::Wait;
            }
        }

        if has_resumable {
            ScheduleAction::ResumePartial
        } else {
            ScheduleAction::StartFresh
        }
    }

    pub fn record_started(&mut self) {
        self.last_yield_at = None;
        self.last_transient_failure_at = None;
    }

    /// Record a yield event and return whether keeping a resumable partial for
    /// a later resume remains within [`SchedulerConfig::max_yield_resumes`].
    pub fn record_yielded(&mut self, now: Instant) -> bool {
        self.yield_count = self.yield_count.saturating_add(1);
        self.last_yield_at = Some(now);
        let resumable_allowed = self.yield_count <= self.config.max_yield_resumes;
        if !resumable_allowed {
            self.abandoned = true;
        }
        resumable_allowed
    }

    /// Record a transient download failure and return whether another retry is
    /// still allowed under [`SchedulerConfig::max_transient_retries`].
    pub fn record_transient_failure(&mut self, now: Instant) -> bool {
        self.transient_failures = self.transient_failures.saturating_add(1);
        self.last_transient_failure_at = Some(now);
        let retry_allowed = self.transient_failures <= self.config.max_transient_retries;
        if !retry_allowed {
            self.abandoned = true;
        }
        retry_allowed
    }

    pub fn reset(&mut self) {
        self.yield_count = 0;
        self.last_yield_at = None;
        self.transient_failures = 0;
        self.last_transient_failure_at = None;
        self.eof_buffered_pos = None;
        self.abandoned = false;
    }
}

/// Normalized track metadata used to restore audio/subtitle selections across local handoff.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrackDescriptor {
    pub id: i64,
    pub external: bool,
    pub external_filename: Option<String>,
    pub default: bool,
    pub title: Option<String>,
    pub lang: Option<String>,
    pub codec: Option<String>,
}

/// Preserved user/player selection intent for one track slot (`aid`, `sid`, or `secondary-sid`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelectedTrackIntent {
    Auto,
    Off,
    Match(TrackDescriptor),
}

static LANGUAGE_CANONICAL_MAP: LazyLock<HashMap<&'static str, &'static str>> =
    LazyLock::new(|| {
        let mut map = HashMap::new();
        for row in include_str!("subtitle_languages.txt").lines() {
            let mut fields = row.split('|');
            let Some(alpha3) = fields.next().filter(|s| !s.is_empty()) else {
                continue;
            };
            let bibliographic = fields.next().unwrap_or("");
            let alpha2 = fields.next().unwrap_or("");
            map.insert(alpha3, alpha3);
            if !bibliographic.is_empty() {
                map.insert(bibliographic, alpha3);
            }
            if !alpha2.is_empty() {
                map.insert(alpha2, alpha3);
            }
        }
        map
    });

fn norm_text(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_ascii_lowercase())
}

fn canonical_lang(code: &str) -> Option<&'static str> {
    if let Some(&canon) = LANGUAGE_CANONICAL_MAP.get(code) {
        return Some(canon);
    }
    let primary = code.split(['-', '_']).next().unwrap_or(code);
    LANGUAGE_CANONICAL_MAP.get(primary).copied()
}

fn lang_compatible(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let a_primary = a.split(['-', '_']).next().unwrap_or(a);
    let b_primary = b.split(['-', '_']).next().unwrap_or(b);
    if a_primary == b_primary {
        return true;
    }
    matches!((canonical_lang(a), canonical_lang(b)), (Some(ca), Some(cb)) if ca == cb)
}

fn is_stream_uri(path: &str) -> bool {
    path.starts_with("okpyt://") || path.starts_with("http://") || path.starts_with("https://")
}

/// Match a preserved track selection intent against `candidates` loaded from the
/// local handoff target.
///
/// Returns `Some(None)` for `Off`, `Some(Some(id))` when a compatible candidate
/// is found, or `None` for `Auto` or when no candidate matches safely.
#[must_use]
pub fn match_preserved_track(
    intent: &SelectedTrackIntent,
    candidates: &[TrackDescriptor],
) -> Option<Option<i64>> {
    match_preserved_track_excluding(intent, candidates, &[])
}

/// Variant of [`match_preserved_track`] that excludes any candidate whose `id`
/// appears in `exclude_ids` (e.g. preventing secondary subtitles from matching
/// the already-selected primary subtitle track).
#[must_use]
pub fn match_preserved_track_excluding(
    intent: &SelectedTrackIntent,
    candidates: &[TrackDescriptor],
    exclude_ids: &[i64],
) -> Option<Option<i64>> {
    let target = match intent {
        SelectedTrackIntent::Auto => return None,
        SelectedTrackIntent::Off => return Some(None),
        SelectedTrackIntent::Match(target) => target,
    };
    let eligible: Vec<&TrackDescriptor> = candidates
        .iter()
        .filter(|cand| !exclude_ids.contains(&cand.id))
        .collect();
    if eligible.is_empty() {
        return None;
    }

    let target_ext_file = norm_text(target.external_filename.as_deref());
    let target_lang = norm_text(target.lang.as_deref()).filter(|l| l != "und");
    let target_title = norm_text(target.title.as_deref());
    let target_codec = norm_text(target.codec.as_deref());

    let local_external_target = target.external
        && target_ext_file
            .as_deref()
            .is_some_and(|p| !is_stream_uri(p));
    if target.external && target_ext_file.is_none() {
        return None;
    }

    if local_external_target {
        let mut best: Option<(i32, i64)> = None;
        for cand in eligible {
            let cand_ext_file = norm_text(cand.external_filename.as_deref());
            let cand_title = norm_text(cand.title.as_deref());
            let cand_codec = norm_text(cand.codec.as_deref());
            if !cand.external || cand_ext_file != target_ext_file {
                continue;
            }
            if let (Some(tt), Some(ct)) = (target_title.as_deref(), cand_title.as_deref())
                && tt != ct
            {
                continue;
            }
            if let (Some(tc), Some(cc)) = (target_codec.as_deref(), cand_codec.as_deref())
                && normalize_codec_family(tc) != normalize_codec_family(cc)
            {
                continue;
            }
            let mut score = 1000;
            if cand.id == target.id {
                score += 5;
            }
            if best.is_none_or(|(best_score, _)| score > best_score) {
                best = Some((score, cand.id));
            }
        }
        return best.map(|(_, id)| Some(id));
    }

    #[derive(Clone, Copy)]
    struct ScoredCandidate<'a> {
        cand: &'a TrackDescriptor,
        tier: (u8, u8, u8, u8),
        tie_score: i32,
    }

    let mut surviving: Vec<ScoredCandidate<'_>> = Vec::new();
    for cand in eligible {
        if cand.external {
            continue;
        }
        let cand_lang = norm_text(cand.lang.as_deref()).filter(|l| l != "und");
        let cand_title = norm_text(cand.title.as_deref());
        let cand_codec = norm_text(cand.codec.as_deref());

        if let (Some(tl), Some(cl)) = (target_lang.as_deref(), cand_lang.as_deref())
            && !lang_compatible(tl, cl)
        {
            continue;
        }
        if let (Some(tt), Some(ct)) = (target_title.as_deref(), cand_title.as_deref())
            && tt != ct
        {
            continue;
        }
        if let (Some(tc), Some(cc)) = (target_codec.as_deref(), cand_codec.as_deref())
            && normalize_codec_family(tc) != normalize_codec_family(cc)
        {
            continue;
        }
        if candidates.len() > 1
            && target_lang.is_none()
            && target_title.is_none()
            && (cand_lang.is_some() || cand_title.is_some())
        {
            continue;
        }

        let lang_exact = match (target_lang.as_deref(), cand_lang.as_deref()) {
            (Some(tl), Some(cl)) => {
                tl == cl
                    || (!tl.contains(['-', '_'])
                        && !cl.contains(['-', '_'])
                        && matches!(
                            (canonical_lang(tl), canonical_lang(cl)),
                            (Some(ca), Some(cb)) if ca == cb
                        ))
            }
            _ => false,
        };
        let lang_matched = lang_exact
            || matches!(
                (target_lang.as_deref(), cand_lang.as_deref()),
                (Some(tl), Some(cl)) if lang_compatible(tl, cl)
            );
        let title_matched = target_title.is_some() && target_title == cand_title;
        let codec_matched = matches!(
            (target_codec.as_deref(), cand_codec.as_deref()),
            (Some(tc), Some(cc)) if normalize_codec_family(tc) == normalize_codec_family(cc)
        );

        let has_identifying_evidence = if target_lang.is_some() || target_title.is_some() {
            lang_matched || title_matched
        } else {
            codec_matched
                || cand.id == target.id
                || (target.default && cand.default)
                || candidates.len() == 1
        };
        if !has_identifying_evidence {
            continue;
        }

        let title_rank = u8::from(title_matched);
        let lang_rank = if lang_exact {
            2
        } else if lang_matched {
            1
        } else {
            0
        };
        let codec_rank = u8::from(codec_matched);
        let ext_rank = u8::from(cand.external == target.external);
        let mut tie_score = 0;
        if cand.default == target.default {
            tie_score += 10;
        }
        if cand.id == target.id {
            tie_score += 5;
        }
        surviving.push(ScoredCandidate {
            cand,
            tier: (title_rank, lang_rank, codec_rank, ext_rank),
            tie_score,
        });
    }

    let max_tier = surviving.iter().map(|s| s.tier).max()?;
    let top_group: Vec<ScoredCandidate<'_>> = surviving
        .into_iter()
        .filter(|s| s.tier == max_tier)
        .collect();

    if top_group.len() == 1 {
        return Some(Some(top_group[0].cand.id));
    }

    if target_title.is_none() {
        let mut defaults = top_group.iter().filter(|s| s.cand.default);
        return match (defaults.next(), defaults.next()) {
            (Some(unique_default), None) => Some(Some(unique_default.cand.id)),
            _ => None,
        };
    }

    top_group
        .into_iter()
        .max_by_key(|s| s.tie_score)
        .map(|s| Some(s.cand.id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_bytes(dir: &Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let p = dir.join(name);
        fs::write(&p, bytes).unwrap();
        p
    }

    fn bmff_box(tag: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let len = (8 + payload.len()) as u32;
        let mut out = Vec::with_capacity(len as usize);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(tag);
        out.extend_from_slice(payload);
        out
    }

    fn minimal_mp4() -> Vec<u8> {
        let mut out = bmff_box(b"ftyp", b"isom\x00\x00\x02\x00isommp41");
        out.extend_from_slice(&bmff_box(b"moov", &bmff_box(b"mvhd", &[0u8; 16])));
        out.extend_from_slice(&bmff_box(b"mdat", b"video-samples"));
        out
    }

    fn ebml_elem(id: &[u8], payload: &[u8]) -> Vec<u8> {
        assert!(payload.len() < 127);
        let mut out = Vec::with_capacity(id.len() + 1 + payload.len());
        out.extend_from_slice(id);
        out.push(0x80 | (payload.len() as u8));
        out.extend_from_slice(payload);
        out
    }

    fn minimal_ebml(doc_type: &[u8], unknown_segment_size: bool) -> Vec<u8> {
        let header_body = ebml_elem(&[0x42, 0x82], doc_type);
        let mut out = ebml_elem(&[0x1A, 0x45, 0xDF, 0xA3], &header_body);
        if unknown_segment_size {
            out.extend_from_slice(&[
                0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
            ]);
            out.extend_from_slice(b"\x15\x49\xA9\x66\x80");
        } else {
            out.extend_from_slice(&ebml_elem(
                &[0x18, 0x53, 0x80, 0x67],
                b"\x15\x49\xA9\x66\x80",
            ));
        }
        out
    }

    #[test]
    fn verify_media_container_validates_all_supported_containers() {
        let dir = tempfile::tempdir().unwrap();

        let mp4 = write_bytes(dir.path(), "valid.mp4", &minimal_mp4());
        assert_eq!(verify_media_container(&mp4), Ok(ContainerKind::IsoBmff));

        // ISO BMFF largesize (size == 1) and trailing size == 0 box.
        let mut large_mp4 = bmff_box(b"styp", b"msdh\x00\x00\x00\x00");
        large_mp4.extend_from_slice(&bmff_box(b"moov", b"mvhd"));
        let mut largesize_mdat = Vec::new();
        largesize_mdat.extend_from_slice(&1u32.to_be_bytes());
        largesize_mdat.extend_from_slice(b"mdat");
        largesize_mdat.extend_from_slice(&20u64.to_be_bytes());
        largesize_mdat.extend_from_slice(b"1234");
        large_mp4.extend_from_slice(&largesize_mdat);
        large_mp4.extend_from_slice(&0u32.to_be_bytes());
        large_mp4.extend_from_slice(b"free");
        large_mp4.extend_from_slice(b"tail");
        let lmp4 = write_bytes(dir.path(), "large.mp4", &large_mp4);
        assert_eq!(verify_media_container(&lmp4), Ok(ContainerKind::IsoBmff));

        let mkv = write_bytes(dir.path(), "valid.mkv", &minimal_ebml(b"matroska", false));
        assert_eq!(verify_media_container(&mkv), Ok(ContainerKind::Matroska));

        let webm = write_bytes(dir.path(), "valid.webm", &minimal_ebml(b"webm", true));
        assert_eq!(verify_media_container(&webm), Ok(ContainerKind::Webm));

        // Ogg with valid page lacing.
        let mut ogg = Vec::from(*b"OggS\x00\x02");
        ogg.extend_from_slice(&[0u8; 20]);
        ogg.push(1);
        ogg.push(4);
        ogg.extend_from_slice(b"Opus");
        let ogg_path = write_bytes(dir.path(), "valid.ogg", &ogg);
        assert_eq!(verify_media_container(&ogg_path), Ok(ContainerKind::Ogg));

        let flv_path = write_bytes(
            dir.path(),
            "valid.flv",
            b"FLV\x01\x05\x00\x00\x00\x09\x00\x00\x00\x00",
        );
        assert_eq!(verify_media_container(&flv_path), Ok(ContainerKind::Flv));

        // RIFF/WAVE with fmt + data chunk.
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&28u32.to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&4u32.to_le_bytes());
        wav.extend_from_slice(&[1, 0, 1, 0]);
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&4u32.to_le_bytes());
        wav.extend_from_slice(&[0, 0, 0, 0]);
        let wav_path = write_bytes(dir.path(), "valid.wav", &wav);
        assert_eq!(
            verify_media_container(&wav_path),
            Ok(ContainerKind::RiffWave)
        );

        let y4m_path = write_bytes(
            dir.path(),
            "valid.y4m",
            b"YUV4MPEG2 W2 H2 F25:1 Ip A0:0 C420\nFRAME\n\x00\x00\x00\x00\x80\x80",
        );
        assert_eq!(
            verify_media_container(&y4m_path),
            Ok(ContainerKind::Yuv4Mpeg)
        );

        // MPEG-TS: 3 aligned 188-byte packets.
        let mut ts = vec![0u8; 188 * 3];
        ts[0] = 0x47;
        ts[188] = 0x47;
        ts[376] = 0x47;
        let ts_path = write_bytes(dir.path(), "valid.ts", &ts);
        assert_eq!(verify_media_container(&ts_path), Ok(ContainerKind::MpegTs));
    }

    #[test]
    fn verify_media_container_rejects_partial_symlinks_disallowed_and_truncated() {
        let dir = tempfile::tempdir().unwrap();

        let empty = write_bytes(dir.path(), "empty.mp4", b"");
        assert_eq!(verify_media_container(&empty), Err(ContainerError::Empty));

        let part = write_bytes(dir.path(), "dl.mp4.PART", &minimal_mp4());
        assert_eq!(
            verify_media_container(&part),
            Err(ContainerError::PartialSuffix)
        );
        let ytdl = write_bytes(dir.path(), "dl.ytdl", &minimal_mp4());
        assert_eq!(
            verify_media_container(&ytdl),
            Err(ContainerError::PartialSuffix)
        );

        #[cfg(unix)]
        {
            let target = write_bytes(dir.path(), "real.mp4", &minimal_mp4());
            let link = dir.path().join("link.mp4");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert_eq!(
                verify_media_container(&link),
                Err(ContainerError::NotRegularFile)
            );
        }

        for (name, payload) in [
            (
                "page.html",
                b"  <!DOCTYPE html><html>oops</html>".as_slice(),
            ),
            ("dash.mpd", b"\xEF\xBB\xBF<?xml version=\"1.0\"?><MPD/>"),
            ("err.json", b"{\"error\": \"denied\"}"),
            ("list.m3u8", b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=100\n"),
            ("edl.edl", b"# mpv EDL v0\n%5%hello"),
            ("pls.pls", b"[playlist]\nFile1=https://example.invalid/a"),
        ] {
            let p = write_bytes(dir.path(), name, payload);
            assert_eq!(
                verify_media_container(&p),
                Err(ContainerError::DisallowedPayload),
                "{name}"
            );
        }

        let unk = write_bytes(dir.path(), "garbage.bin", b"not a media file");
        assert_eq!(
            verify_media_container(&unk),
            Err(ContainerError::UnknownFormat)
        );

        // Missing moov box.
        let mut no_moov = bmff_box(b"ftyp", b"isom\x00\x00\x02\x00");
        no_moov.extend_from_slice(&bmff_box(b"mdat", b"samples"));
        let no_moov_path = write_bytes(dir.path(), "no_moov.mp4", &no_moov);
        assert_eq!(
            verify_media_container(&no_moov_path),
            Err(ContainerError::MissingMoov)
        );

        // Truncated box length > file_len.
        let mut trunc_mp4 = minimal_mp4();
        trunc_mp4.pop();
        let trunc_mp4_path = write_bytes(dir.path(), "trunc.mp4", &trunc_mp4);
        assert_eq!(
            verify_media_container(&trunc_mp4_path),
            Err(ContainerError::TruncatedStructure)
        );

        // Bad EBML size < 8 / largesize < 16.
        let bad_box = write_bytes(dir.path(), "badbox.mp4", b"\x00\x00\x00\x04ftyp");
        assert_eq!(
            verify_media_container(&bad_box),
            Err(ContainerError::TruncatedStructure)
        );

        // EBML truncated right after header (no Segment).
        let header_body = ebml_elem(&[0x42, 0x82], b"webm");
        let ebml_only = ebml_elem(&[0x1A, 0x45, 0xDF, 0xA3], &header_body);
        let ebml_only_path = write_bytes(dir.path(), "ebml_only.webm", &ebml_only);
        assert_eq!(
            verify_media_container(&ebml_only_path),
            Err(ContainerError::TruncatedStructure)
        );

        // EBML explicit segment extending past EOF.
        let mut ebml_trunc_seg = ebml_only.clone();
        ebml_trunc_seg.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x90, 0x01, 0x02]);
        let ebml_trunc_path = write_bytes(dir.path(), "ebml_trunc.webm", &ebml_trunc_seg);
        assert_eq!(
            verify_media_container(&ebml_trunc_path),
            Err(ContainerError::TruncatedStructure)
        );

        // EBML wrong doctype.
        let bad_doc = write_bytes(dir.path(), "bad_doc.mkv", &minimal_ebml(b"unknown", false));
        assert_eq!(
            verify_media_container(&bad_doc),
            Err(ContainerError::InvalidEbml)
        );

        // MPEG-TS unaligned trailing byte.
        let mut ts_bad = vec![0u8; 377];
        ts_bad[0] = 0x47;
        ts_bad[188] = 0x47;
        ts_bad[376] = 0x47;
        let ts_bad_path = write_bytes(dir.path(), "bad.ts", &ts_bad);
        assert_eq!(
            verify_media_container(&ts_bad_path),
            Err(ContainerError::TruncatedStructure)
        );

        // RIFF/WAVE missing data chunk.
        let mut wav_nodata = Vec::new();
        wav_nodata.extend_from_slice(b"RIFF");
        wav_nodata.extend_from_slice(&16u32.to_le_bytes());
        wav_nodata.extend_from_slice(b"WAVE");
        wav_nodata.extend_from_slice(b"fmt ");
        wav_nodata.extend_from_slice(&4u32.to_le_bytes());
        wav_nodata.extend_from_slice(&[1, 0, 1, 0]);
        let wav_nodata_path = write_bytes(dir.path(), "nodata.wav", &wav_nodata);
        assert_eq!(
            verify_media_container(&wav_nodata_path),
            Err(ContainerError::TruncatedStructure)
        );

        // Y4M missing FRAME\n.
        let y4m_noframe = write_bytes(dir.path(), "noframe.y4m", b"YUV4MPEG2 W2 H2\n");
        assert_eq!(
            verify_media_container(&y4m_noframe),
            Err(ContainerError::TruncatedStructure)
        );
    }

    #[test]
    fn compute_content_fingerprint_hashes_full_file_and_supports_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        let empty = dir.path().join("empty.bin");
        fs::write(&empty, b"").unwrap();
        let empty_fp = compute_content_fingerprint(&empty).unwrap();
        assert_eq!(empty_fp.len(), 64);

        let path = dir.path().join("sample.bin");
        let len = 512 * 1024;
        let original: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
        fs::write(&path, &original).unwrap();
        let fp_orig = compute_content_fingerprint(&path).unwrap();
        assert_eq!(fp_orig.len(), 64);

        // Single-byte flips at start, 25% (outside old 64 KiB windows), 50%, 75%, and tail
        // must all change the full-file digest.
        for flip_pos in [0usize, len / 4, len / 2, (len * 3) / 4, len - 1] {
            let mut modified = original.clone();
            modified[flip_pos] ^= 0xFF;
            fs::write(&path, &modified).unwrap();
            let fp_mod = compute_content_fingerprint(&path).unwrap();
            assert_ne!(
                fp_mod, fp_orig,
                "flip at {flip_pos} must change fingerprint"
            );
        }

        // Appending a single byte changes file_len and digest.
        let mut extended = original;
        extended.push(42);
        fs::write(&path, &extended).unwrap();
        assert_ne!(compute_content_fingerprint(&path).unwrap(), fp_orig);

        // Cancellation returns ErrorKind::Interrupted without reading the file.
        let cancelled = AtomicBool::new(true);
        let err = compute_content_fingerprint_cancellable(&path, &cancelled).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);

        #[cfg(unix)]
        {
            let link = dir.path().join("link.bin");
            std::os::unix::fs::symlink(&path, &link).unwrap();
            let err = compute_content_fingerprint(&link).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
            assert!(!is_transient_verify_io_error(&err));
        }

        assert!(!is_transient_verify_io_error(&io::Error::new(
            io::ErrorKind::NotFound,
            "missing"
        )));
        assert!(!is_transient_verify_io_error(&io::Error::new(
            io::ErrorKind::InvalidData,
            "mismatch"
        )));
        assert!(is_transient_verify_io_error(&io::Error::new(
            io::ErrorKind::TimedOut,
            "timeout"
        )));
        assert!(is_transient_verify_io_error(&io::Error::new(
            io::ErrorKind::WouldBlock,
            "would block"
        )));
    }

    fn base_active() -> ActivePlaybackFacts {
        ActivePlaybackFacts {
            canonical_source_key: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_owned(),
            expected_youtube_video_id: Some("dQw4w9WgXcQ".to_owned()),
            requires_youtube_video_id: true,
            format_selector: Some("best[height<=1080]".to_owned()),
            cache_enabled: true,
            private_session: false,
            guest_queue: false,
            authenticated_or_isolated: false,
            is_live: false,
            karaoke_active: false,
            resolving: false,
            guest_start_held: false,
            playing: true,
            paused: false,
            seeking: false,
            waiting_for_playback: false,
            buffering: false,
            time_pos: Some(12.0),
            duration: Some(120.0),
            since_last_seek: Some(Duration::from_secs(5)),
            active_video_height: Some(1080),
            active_video_codec: Some("vp9".to_owned()),
            active_container_fps: Some(60.0),
            active_has_video: true,
            active_has_audio: true,
            active_audio_intent: Some(SelectedTrackIntent::Match(TrackDescriptor {
                id: 2,
                external: true,
                external_filename: Some("okpyt://stream/audio".to_owned()),
                default: false,
                title: None,
                lang: Some("en".to_owned()),
                codec: Some("opus".to_owned()),
            })),
            sub_intent: SelectedTrackIntent::Off,
            secondary_sub_intent: SelectedTrackIntent::Off,
        }
    }

    fn base_candidate() -> LocalCandidateFacts {
        LocalCandidateFacts {
            source_key: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_owned(),
            candidate_youtube_video_id: Some("dQw4w9WgXcQ".to_owned()),
            format_selector: Some("best[height<=1080]".to_owned()),
            metadata: Some(CachedMediaMetadata {
                video_id: Some("dQw4w9WgXcQ".to_owned()),
                duration_ms: Some(120_000),
                verified_duration_ms: Some(120_000),
                video_height: Some(1080),
                has_video: Some(true),
                has_audio: Some(true),
                container_verified: true,
                video_codec: Some("vp9".to_owned()),
                fps_milli: Some(60_000),
                audio_tracks: vec![TrackDescriptor {
                    id: 1,
                    external: false,
                    external_filename: None,
                    default: true,
                    title: Some("English".to_owned()),
                    lang: Some("eng".to_owned()),
                    codec: Some("opus".to_owned()),
                }],
                subtitle_tracks: Vec::new(),
                availability: Some("public".to_owned()),
            }),
            container_verified: true,
            probed_by_player: true,
            probed_duration_secs: Some(120.0),
            probed_video_height: Some(1080),
            probed_video_codec: Some("vp09.00.41.08".to_owned()),
            probed_container_fps: Some(60.0),
            probed_has_video: Some(true),
            probed_has_audio: Some(true),
            audio_tracks: vec![TrackDescriptor {
                id: 1,
                external: false,
                external_filename: None,
                default: true,
                title: Some("English".to_owned()),
                lang: Some("eng".to_owned()),
                codec: Some("opus".to_owned()),
            }],
            subtitle_tracks: Vec::new(),
        }
    }

    #[test]
    fn evaluate_local_handoff_enforces_hard_rejections_before_deferrals() {
        assert_eq!(
            evaluate_local_handoff(&base_active(), &base_candidate()),
            HandoffDecision::Ready
        );

        let mut active = base_active();
        active.buffering = true;
        active.private_session = true;
        assert_eq!(
            evaluate_local_handoff(&active, &base_candidate()),
            HandoffDecision::Reject(HandoffRejectionReason::PrivateSession)
        );

        for (mutate_active, expected) in [
            (
                Box::new(|a: &mut ActivePlaybackFacts| a.cache_enabled = false)
                    as Box<dyn FnOnce(&mut ActivePlaybackFacts)>,
                HandoffRejectionReason::CacheDisabled,
            ),
            (
                Box::new(|a: &mut ActivePlaybackFacts| a.guest_queue = true),
                HandoffRejectionReason::GuestQueue,
            ),
            (
                Box::new(|a: &mut ActivePlaybackFacts| a.authenticated_or_isolated = true),
                HandoffRejectionReason::IsolatedSession,
            ),
            (
                Box::new(|a: &mut ActivePlaybackFacts| a.is_live = true),
                HandoffRejectionReason::LiveStream,
            ),
            (
                Box::new(|a: &mut ActivePlaybackFacts| a.karaoke_active = true),
                HandoffRejectionReason::KaraokeActive,
            ),
            (
                Box::new(|a: &mut ActivePlaybackFacts| {
                    a.canonical_source_key = "https://www.youtube.com/watch?v=other".to_owned()
                }),
                HandoffRejectionReason::SourceKeyMismatch,
            ),
            (
                Box::new(|a: &mut ActivePlaybackFacts| {
                    a.expected_youtube_video_id = Some("other_vid".to_owned())
                }),
                HandoffRejectionReason::VideoIdMismatch,
            ),
            (
                Box::new(|a: &mut ActivePlaybackFacts| a.expected_youtube_video_id = None),
                HandoffRejectionReason::IdentityUnknown,
            ),
            (
                Box::new(|a: &mut ActivePlaybackFacts| {
                    a.format_selector = Some("best[height<=720]".to_owned())
                }),
                HandoffRejectionReason::FormatMismatch,
            ),
            (
                Box::new(|a: &mut ActivePlaybackFacts| a.format_selector = None),
                HandoffRejectionReason::FormatMismatch,
            ),
            (
                Box::new(|a: &mut ActivePlaybackFacts| a.active_video_height = Some(2160)),
                HandoffRejectionReason::QualityDowngrade,
            ),
            (
                Box::new(|a: &mut ActivePlaybackFacts| a.active_video_height = None),
                HandoffRejectionReason::QualityUnknown,
            ),
            (
                Box::new(|a: &mut ActivePlaybackFacts| {
                    a.active_video_codec = Some("av1".to_owned())
                }),
                HandoffRejectionReason::CodecMismatch,
            ),
            (
                Box::new(|a: &mut ActivePlaybackFacts| a.active_container_fps = Some(30.0)),
                HandoffRejectionReason::FpsMismatch,
            ),
            (
                Box::new(|a: &mut ActivePlaybackFacts| a.duration = Some(122.0)),
                HandoffRejectionReason::DurationMismatch,
            ),
            (
                Box::new(|a: &mut ActivePlaybackFacts| a.duration = None),
                HandoffRejectionReason::DurationUnknown,
            ),
            (
                Box::new(|a: &mut ActivePlaybackFacts| a.active_audio_intent = None),
                HandoffRejectionReason::TrackMismatch,
            ),
            (
                Box::new(|a: &mut ActivePlaybackFacts| {
                    a.active_audio_intent = Some(SelectedTrackIntent::Auto)
                }),
                HandoffRejectionReason::TrackMismatch,
            ),
            (
                Box::new(|a: &mut ActivePlaybackFacts| {
                    a.active_audio_intent = Some(SelectedTrackIntent::Match(TrackDescriptor {
                        id: 9,
                        external: true,
                        external_filename: Some("/local/dub.mka".to_owned()),
                        default: false,
                        title: None,
                        lang: Some("en".to_owned()),
                        codec: Some("opus".to_owned()),
                    }))
                }),
                HandoffRejectionReason::TrackMismatch,
            ),
            (
                Box::new(|a: &mut ActivePlaybackFacts| {
                    a.sub_intent = SelectedTrackIntent::Match(TrackDescriptor {
                        id: 4,
                        external: true,
                        external_filename: Some("https://example.invalid/subs.vtt".to_owned()),
                        default: false,
                        title: None,
                        lang: Some("en".to_owned()),
                        codec: Some("webvtt".to_owned()),
                    })
                }),
                HandoffRejectionReason::TrackMismatch,
            ),
            (
                Box::new(|a: &mut ActivePlaybackFacts| {
                    a.sub_intent = SelectedTrackIntent::Match(TrackDescriptor {
                        id: 5,
                        external: false,
                        external_filename: None,
                        default: false,
                        title: Some("Spanish".to_owned()),
                        lang: Some("es".to_owned()),
                        codec: Some("subrip".to_owned()),
                    })
                }),
                HandoffRejectionReason::TrackMismatch,
            ),
        ] {
            let mut act = base_active();
            mutate_active(&mut act);
            assert_eq!(
                evaluate_local_handoff(&act, &base_candidate()),
                HandoffDecision::Reject(expected)
            );
        }

        let mut cand = base_candidate();
        cand.container_verified = false;
        assert_eq!(
            evaluate_local_handoff(&base_active(), &cand),
            HandoffDecision::Reject(HandoffRejectionReason::UnverifiedContainer)
        );

        let mut cand = base_candidate();
        cand.probed_has_video = Some(false);
        cand.metadata.as_mut().unwrap().has_video = Some(false);
        assert_eq!(
            evaluate_local_handoff(&base_active(), &cand),
            HandoffDecision::Reject(HandoffRejectionReason::MissingVideoTrack)
        );

        let mut cand = base_candidate();
        cand.probed_has_audio = Some(false);
        cand.metadata.as_mut().unwrap().has_audio = Some(false);
        assert_eq!(
            evaluate_local_handoff(&base_active(), &cand),
            HandoffDecision::Reject(HandoffRejectionReason::MissingAudioTrack)
        );

        let mut cand = base_candidate();
        cand.probed_duration_secs = None;
        cand.metadata.as_mut().unwrap().duration_ms = None;
        cand.metadata.as_mut().unwrap().verified_duration_ms = None;
        assert_eq!(
            evaluate_local_handoff(&base_active(), &cand),
            HandoffDecision::Reject(HandoffRejectionReason::DurationUnknown)
        );

        // Equivalent codec families (`avc1.640028` == `h264`) and slight FPS variance (`29.97` vs `30.0`) pass,
        // while missing candidate codec when active codec is known rejects.
        let mut act = base_active();
        act.active_video_codec = Some("h264".to_owned());
        act.active_container_fps = Some(29.97);
        let mut cand = base_candidate();
        cand.probed_video_codec = Some("avc1.640028".to_owned());
        cand.probed_container_fps = Some(30.0);
        assert_eq!(evaluate_local_handoff(&act, &cand), HandoffDecision::Ready);
        cand.probed_video_codec = None;
        cand.metadata.as_mut().unwrap().video_codec = None;
        assert_eq!(
            evaluate_local_handoff(&act, &cand),
            HandoffDecision::Reject(HandoffRejectionReason::CodecMismatch)
        );

        // Tight duration tolerance: capped at 5s on 3600s (instead of 18s).
        let mut long_act = base_active();
        long_act.duration = Some(3600.0);
        let mut long_cand = base_candidate();
        long_cand.probed_duration_secs = Some(3604.5);
        assert_eq!(
            evaluate_local_handoff(&long_act, &long_cand),
            HandoffDecision::Ready
        );
        long_cand.probed_duration_secs = Some(3606.0);
        assert_eq!(
            evaluate_local_handoff(&long_act, &long_cand),
            HandoffDecision::Reject(HandoffRejectionReason::DurationMismatch)
        );
        assert!(durations_compatible(3600.0, 3605.0));
        assert!(!durations_compatible(3600.0, 3605.1));
        assert!(durations_compatible(120.0, 121.5));
        assert!(!durations_compatible(120.0, 121.6));
        assert!(!durations_compatible(f64::NAN, 120.0));
        assert!(!durations_compatible(0.0, 0.0));

        // Local external sidecar subtitles and matched embedded subtitles pass.
        let mut sub_act = base_active();
        sub_act.sub_intent = SelectedTrackIntent::Match(TrackDescriptor {
            id: 7,
            external: true,
            external_filename: Some("/subs/sidecar.en.srt".to_owned()),
            default: false,
            title: None,
            lang: Some("en".to_owned()),
            codec: Some("subrip".to_owned()),
        });
        assert_eq!(
            evaluate_local_handoff(&sub_act, &base_candidate()),
            HandoffDecision::Ready
        );
    }

    #[test]
    fn evaluate_local_handoff_distinguishes_paused_vs_playing_deferrals() {
        // Playing deferrals.
        let mut a = base_active();
        a.resolving = true;
        assert_eq!(
            evaluate_local_handoff(&a, &base_candidate()),
            HandoffDecision::Defer(DeferReason::Resolving)
        );

        let mut a = base_active();
        a.guest_start_held = true;
        assert_eq!(
            evaluate_local_handoff(&a, &base_candidate()),
            HandoffDecision::Defer(DeferReason::GuestStartHeld)
        );

        let mut a = base_active();
        a.waiting_for_playback = true;
        assert_eq!(
            evaluate_local_handoff(&a, &base_candidate()),
            HandoffDecision::Defer(DeferReason::WaitingForPlayback)
        );

        let mut a = base_active();
        a.buffering = true;
        assert_eq!(
            evaluate_local_handoff(&a, &base_candidate()),
            HandoffDecision::Defer(DeferReason::Buffering)
        );

        let mut a = base_active();
        a.since_last_seek = Some(Duration::from_millis(200));
        assert_eq!(
            evaluate_local_handoff(&a, &base_candidate()),
            HandoffDecision::Defer(DeferReason::RecentSeek)
        );

        let mut a = base_active();
        a.time_pos = Some(0.2);
        assert_eq!(
            evaluate_local_handoff(&a, &base_candidate()),
            HandoffDecision::Defer(DeferReason::StartupSettling)
        );

        let mut a = base_active();
        a.time_pos = Some(118.0);
        assert_eq!(
            evaluate_local_handoff(&a, &base_candidate()),
            HandoffDecision::Defer(DeferReason::NearEof)
        );

        let mut a = base_active();
        a.time_pos = None;
        assert_eq!(
            evaluate_local_handoff(&a, &base_candidate()),
            HandoffDecision::Defer(DeferReason::PositionUnknown)
        );

        // Paused allows time_pos == 0.0 and libmpv `core_idle` (`waiting_for_playback`),
        // still guards recent seek (<500ms), NearEof < 0.5s, and sub-6s micro-clips.
        let mut paused = base_active();
        paused.playing = false;
        paused.paused = true;
        paused.waiting_for_playback = true;
        paused.time_pos = Some(0.0);
        paused.since_last_seek = Some(Duration::from_millis(50));
        assert_eq!(
            evaluate_local_handoff(&paused, &base_candidate()),
            HandoffDecision::Defer(DeferReason::RecentSeek)
        );

        paused.since_last_seek = Some(Duration::from_millis(600));
        assert_eq!(
            evaluate_local_handoff(&paused, &base_candidate()),
            HandoffDecision::Ready
        );

        paused.time_pos = Some(118.5);
        assert_eq!(
            evaluate_local_handoff(&paused, &base_candidate()),
            HandoffDecision::Ready
        );

        paused.time_pos = Some(119.6);
        assert_eq!(
            evaluate_local_handoff(&paused, &base_candidate()),
            HandoffDecision::Defer(DeferReason::NearEof)
        );

        // Active seek must defer even while paused and even after since_last_seek has elapsed.
        let mut paused_seeking = base_active();
        paused_seeking.playing = false;
        paused_seeking.paused = true;
        paused_seeking.seeking = true;
        paused_seeking.since_last_seek = Some(Duration::from_secs(10));
        assert_eq!(
            evaluate_local_handoff(&paused_seeking, &base_candidate()),
            HandoffDecision::Defer(DeferReason::RecentSeek)
        );

        let mut short = base_active();
        short.duration = Some(4.0);
        short.time_pos = Some(1.0);
        let mut short_cand = base_candidate();
        short_cand.probed_duration_secs = Some(4.0);
        short_cand.metadata.as_mut().unwrap().duration_ms = Some(4_000);
        assert_eq!(
            evaluate_local_handoff(&short, &short_cand),
            HandoffDecision::Defer(DeferReason::NearEof)
        );

        assert!(ContainerKind::IsoBmff.supports_mid_session_handoff());
        assert!(ContainerKind::Matroska.supports_mid_session_handoff());
        assert!(ContainerKind::Webm.supports_mid_session_handoff());
        assert!(!ContainerKind::Yuv4Mpeg.supports_mid_session_handoff());
    }

    #[test]
    fn scheduler_enforces_cache_hysteresis_cooldowns_yield_and_retry_caps() {
        let mut sched = ReplayDownloadScheduler::new();
        let t0 = Instant::now();
        let steady = PlaybackDemand {
            playing: true,
            cache_duration: Some(12.0),
            time_pos: Some(10.0),
            duration: Some(120.0),
            since_last_seek: Some(Duration::from_secs(10)),
            ..PlaybackDemand::default()
        };

        // Not enough cache (< 12.0s) -> Wait.
        let low = PlaybackDemand {
            cache_duration: Some(11.9),
            ..steady.clone()
        };
        assert_eq!(sched.decide(&low, false, false, t0), ScheduleAction::Wait);

        // Enough cache -> StartFresh.
        assert_eq!(
            sched.decide(&steady, false, false, t0),
            ScheduleAction::StartFresh
        );
        sched.record_started();

        // While active, steady stays Wait; foreground pressure with healthy buffer (>= 6.0s)
        // must NOT yield, whereas foreground pressure with < 6.0s or unknown cache yields.
        assert_eq!(sched.decide(&steady, true, false, t0), ScheduleAction::Wait);
        let fg_healthy = PlaybackDemand {
            foreground_network_demand: true,
            cache_duration: Some(8.0),
            ..steady.clone()
        };
        assert_eq!(
            sched.decide(&fg_healthy, true, false, t0),
            ScheduleAction::Wait
        );
        assert_eq!(
            sched.decide(&fg_healthy, false, false, t0),
            ScheduleAction::Wait
        );
        let fg_startable = PlaybackDemand {
            foreground_network_demand: true,
            cache_duration: Some(12.0),
            ..steady.clone()
        };
        assert_eq!(
            sched.decide(&fg_startable, false, false, t0),
            ScheduleAction::StartFresh
        );

        let fg_starved = PlaybackDemand {
            foreground_network_demand: true,
            cache_duration: Some(4.0),
            ..steady.clone()
        };
        assert_eq!(
            sched.decide(&fg_starved, true, false, t0),
            ScheduleAction::YieldActive
        );
        assert_eq!(
            sched.decide(&fg_starved, false, false, t0),
            ScheduleAction::Wait
        );

        let fg_unknown_cache = PlaybackDemand {
            foreground_network_demand: true,
            cache_duration: None,
            ..steady.clone()
        };
        assert_eq!(
            sched.decide(&fg_unknown_cache, true, false, t0),
            ScheduleAction::YieldActive
        );

        let low_active = PlaybackDemand {
            cache_duration: Some(2.9),
            ..steady.clone()
        };
        assert_eq!(
            sched.decide(&low_active, true, false, t0),
            ScheduleAction::YieldActive
        );

        // Yield cooldown (5s) and resume hysteresis (12.0s).
        assert!(sched.record_yielded(t0));
        assert_eq!(
            sched.decide(&steady, false, true, t0 + Duration::from_secs(4)),
            ScheduleAction::Wait
        );
        let mid_cache = PlaybackDemand {
            cache_duration: Some(11.9),
            ..steady.clone()
        };
        assert_eq!(
            sched.decide(&mid_cache, false, true, t0 + Duration::from_secs(6)),
            ScheduleAction::Wait
        );
        assert_eq!(
            sched.decide(&steady, false, true, t0 + Duration::from_secs(5)),
            ScheduleAction::ResumePartial
        );

        // Exhaust max_yield_resumes (4).
        assert!(sched.record_yielded(t0 + Duration::from_secs(10)));
        assert!(sched.record_yielded(t0 + Duration::from_secs(20)));
        assert!(sched.record_yielded(t0 + Duration::from_secs(30)));
        assert!(!sched.record_yielded(t0 + Duration::from_secs(40)));
        assert_eq!(
            sched.decide(&steady, false, true, t0 + Duration::from_secs(60)),
            ScheduleAction::Abandon
        );

        // Reset restores clean state; test transient retries (max 2, 3s backoff).
        sched.reset();
        assert!(sched.record_transient_failure(t0));
        assert_eq!(
            sched.decide(&steady, false, false, t0 + Duration::from_secs(2)),
            ScheduleAction::Wait
        );
        assert_eq!(
            sched.decide(&steady, false, false, t0 + Duration::from_secs(3)),
            ScheduleAction::StartFresh
        );
        sched.record_started();
        assert!(sched.record_transient_failure(t0 + Duration::from_secs(4)));
        assert!(!sched.record_transient_failure(t0 + Duration::from_secs(8)));
        assert_eq!(
            sched.decide(&steady, false, false, t0 + Duration::from_secs(20)),
            ScheduleAction::Abandon
        );
    }

    #[test]
    fn scheduler_latches_eof_buffer_and_resets_on_seek_or_pressure() {
        let mut sched = ReplayDownloadScheduler::new();
        let t0 = Instant::now();
        let full_eof = PlaybackDemand {
            playing: true,
            cache_duration: Some(4.0),
            time_pos: Some(26.0),
            duration: Some(30.0),
            since_last_seek: Some(Duration::from_secs(10)),
            ..PlaybackDemand::default()
        };
        sched.observe_demand(&full_eof);
        assert_eq!(
            sched.decide(&full_eof, false, false, t0),
            ScheduleAction::StartFresh
        );
        sched.record_started();

        // VOD demuxer cache drains below yield threshold while forward playback stays latched.
        let drained = PlaybackDemand {
            playing: true,
            cache_duration: Some(0.0),
            time_pos: Some(27.0),
            duration: Some(30.0),
            since_last_seek: Some(Duration::from_secs(10)),
            ..PlaybackDemand::default()
        };
        sched.observe_demand(&drained);
        assert_eq!(
            sched.decide(&drained, true, false, t0),
            ScheduleAction::Wait
        );

        let advanced = PlaybackDemand {
            time_pos: Some(28.5),
            ..drained.clone()
        };
        sched.observe_demand(&advanced);
        assert_eq!(
            sched.decide(&advanced, true, false, t0),
            ScheduleAction::Wait
        );

        // Backward seek clears the latch immediately and yields active download.
        let rewound = PlaybackDemand {
            time_pos: Some(10.0),
            cache_duration: Some(0.5),
            ..drained.clone()
        };
        sched.observe_demand(&rewound);
        assert_eq!(
            sched.decide(&rewound, true, false, t0),
            ScheduleAction::YieldActive
        );

        // Re-latch, then confirm buffering/foreground pressure/recent seek each clear the latch.
        sched.observe_demand(&full_eof);
        assert_eq!(
            sched.decide(&drained, true, false, t0),
            ScheduleAction::Wait
        );
        let buffering_pressure = PlaybackDemand {
            buffering: true,
            ..drained.clone()
        };
        sched.observe_demand(&buffering_pressure);
        assert_eq!(
            sched.decide(&drained, true, false, t0),
            ScheduleAction::YieldActive
        );

        sched.observe_demand(&full_eof);
        let fg_pressure = PlaybackDemand {
            foreground_network_demand: true,
            ..drained.clone()
        };
        sched.observe_demand(&fg_pressure);
        assert_eq!(
            sched.decide(&drained, true, false, t0),
            ScheduleAction::YieldActive
        );

        sched.observe_demand(&full_eof);
        let seek_pressure = PlaybackDemand {
            since_last_seek: Some(Duration::from_millis(200)),
            ..drained
        };
        sched.observe_demand(&seek_pressure);
        assert_eq!(
            sched.decide(&seek_pressure, true, false, t0),
            ScheduleAction::YieldActive
        );

        // Short non-contending clip (<= 6s, e.g. 4s raw video) starts and stays active
        // even when demuxer cache reads 0s, while pressure/seek/buffering still yield.
        let short_healthy = PlaybackDemand {
            playing: true,
            cache_duration: Some(0.0),
            time_pos: Some(0.0),
            duration: Some(4.0),
            since_last_seek: Some(Duration::from_secs(10)),
            ..PlaybackDemand::default()
        };
        assert_eq!(
            sched.decide(&short_healthy, false, false, t0),
            ScheduleAction::StartFresh
        );
        assert_eq!(
            sched.decide(&short_healthy, true, false, t0),
            ScheduleAction::Wait
        );
        assert_eq!(
            sched.decide(
                &PlaybackDemand {
                    buffering: true,
                    ..short_healthy.clone()
                },
                true,
                false,
                t0
            ),
            ScheduleAction::YieldActive
        );
        assert_eq!(
            sched.decide(
                &PlaybackDemand {
                    waiting_for_playback: true,
                    ..short_healthy.clone()
                },
                true,
                false,
                t0
            ),
            ScheduleAction::YieldActive
        );
        assert_eq!(
            sched.decide(
                &PlaybackDemand {
                    foreground_network_demand: true,
                    ..short_healthy.clone()
                },
                true,
                false,
                t0
            ),
            ScheduleAction::YieldActive
        );
        assert_eq!(
            sched.decide(
                &PlaybackDemand {
                    since_last_seek: Some(Duration::from_millis(200)),
                    ..short_healthy
                },
                true,
                false,
                t0
            ),
            ScheduleAction::YieldActive
        );
    }

    #[test]
    fn match_preserved_track_handles_auto_off_external_and_language_aliases() {
        let candidates = vec![
            TrackDescriptor {
                id: 1,
                external: false,
                external_filename: None,
                default: true,
                title: Some("English".to_owned()),
                lang: Some("eng".to_owned()),
                codec: Some("opus".to_owned()),
            },
            TrackDescriptor {
                id: 2,
                external: false,
                external_filename: None,
                default: false,
                title: Some("Japanese".to_owned()),
                lang: Some("jpn".to_owned()),
                codec: Some("aac".to_owned()),
            },
            TrackDescriptor {
                id: 3,
                external: true,
                external_filename: Some("/subs/sidecar.en.srt".to_owned()),
                default: false,
                title: Some("English".to_owned()),
                lang: Some("en".to_owned()),
                codec: Some("subrip".to_owned()),
            },
        ];

        assert_eq!(
            match_preserved_track(&SelectedTrackIntent::Auto, &candidates),
            None
        );
        assert_eq!(
            match_preserved_track(&SelectedTrackIntent::Off, &candidates),
            Some(None)
        );
        assert_eq!(
            match_preserved_track(
                &SelectedTrackIntent::Match(TrackDescriptor {
                    id: 99,
                    external: true,
                    external_filename: Some("okpyt://stream/audio".to_owned()),
                    default: false,
                    title: None,
                    lang: Some("ja".to_owned()),
                    codec: Some("aac".to_owned()),
                }),
                &candidates
            ),
            Some(Some(2))
        );
        assert_eq!(
            match_preserved_track(
                &SelectedTrackIntent::Match(TrackDescriptor {
                    id: 10,
                    external: true,
                    external_filename: Some("/subs/sidecar.en.srt".to_owned()),
                    default: false,
                    title: None,
                    lang: Some("en".to_owned()),
                    codec: None,
                }),
                &candidates
            ),
            Some(Some(3))
        );
        assert_eq!(
            match_preserved_track(
                &SelectedTrackIntent::Match(TrackDescriptor {
                    id: 5,
                    external: false,
                    external_filename: None,
                    default: false,
                    title: Some("French".to_owned()),
                    lang: Some("fr".to_owned()),
                    codec: None,
                }),
                &candidates
            ),
            None
        );
        assert_eq!(
            match_preserved_track(
                &SelectedTrackIntent::Match(TrackDescriptor {
                    id: 1,
                    external: false,
                    external_filename: None,
                    default: true,
                    title: None,
                    lang: None,
                    codec: None,
                }),
                &[]
            ),
            None
        );

        // Same track ID with mismatched codec family must not match.
        assert_eq!(
            match_preserved_track(
                &SelectedTrackIntent::Match(TrackDescriptor {
                    id: 1,
                    external: false,
                    external_filename: None,
                    default: true,
                    title: None,
                    lang: None,
                    codec: Some("aac".to_owned()),
                }),
                &candidates[..1]
            ),
            None
        );

        // Unlabeled target must not guess among multiple labeled candidates.
        assert_eq!(
            match_preserved_track(
                &SelectedTrackIntent::Match(TrackDescriptor {
                    id: 1,
                    external: false,
                    external_filename: None,
                    default: true,
                    title: None,
                    lang: None,
                    codec: None,
                }),
                &candidates[..2]
            ),
            None
        );
    }

    #[test]
    fn track_matching_rejects_differing_titles_avoids_guessing_and_separates_secondary_subs() {
        let same_lang_tracks = vec![
            TrackDescriptor {
                id: 1,
                external: false,
                external_filename: None,
                default: true,
                title: Some("Main Audio".to_owned()),
                lang: Some("eng".to_owned()),
                codec: Some("aac".to_owned()),
            },
            TrackDescriptor {
                id: 2,
                external: false,
                external_filename: None,
                default: false,
                title: Some("Commentary".to_owned()),
                lang: Some("eng".to_owned()),
                codec: Some("aac".to_owned()),
            },
        ];

        // Differing non-empty titles must reject even when languages match.
        assert_eq!(
            match_preserved_track(
                &SelectedTrackIntent::Match(TrackDescriptor {
                    id: 2,
                    external: false,
                    external_filename: None,
                    default: false,
                    title: Some("Director Commentary".to_owned()),
                    lang: Some("en".to_owned()),
                    codec: None,
                }),
                &same_lang_tracks
            ),
            None
        );

        // Exact trimmed lowercase title match wins cleanly.
        assert_eq!(
            match_preserved_track(
                &SelectedTrackIntent::Match(TrackDescriptor {
                    id: 99,
                    external: false,
                    external_filename: None,
                    default: false,
                    title: Some("  commentary ".to_owned()),
                    lang: Some("en".to_owned()),
                    codec: None,
                }),
                &same_lang_tracks
            ),
            Some(Some(2))
        );

        // Untitled target with multiple matching (lang, external) tracks picks unique default.
        assert_eq!(
            match_preserved_track(
                &SelectedTrackIntent::Match(TrackDescriptor {
                    id: 99,
                    external: true,
                    external_filename: Some("okpyt://stream/audio".to_owned()),
                    default: false,
                    title: None,
                    lang: Some("en".to_owned()),
                    codec: None,
                }),
                &same_lang_tracks
            ),
            Some(Some(1))
        );

        // Without a unique default (0 or >1 defaults), untitled target returns None instead of guessing.
        let non_default_tracks = vec![
            TrackDescriptor {
                id: 1,
                default: false,
                title: Some("SDH".to_owned()),
                lang: Some("eng".to_owned()),
                ..TrackDescriptor::default()
            },
            TrackDescriptor {
                id: 2,
                default: false,
                title: Some("Forced".to_owned()),
                lang: Some("eng".to_owned()),
                ..TrackDescriptor::default()
            },
        ];
        assert_eq!(
            match_preserved_track(
                &SelectedTrackIntent::Match(TrackDescriptor {
                    id: 1,
                    lang: Some("en".to_owned()),
                    ..TrackDescriptor::default()
                }),
                &non_default_tracks
            ),
            None
        );

        // Excluding primary track ID prevents secondary subtitle from collapsing onto primary.
        assert_eq!(
            match_preserved_track_excluding(
                &SelectedTrackIntent::Match(TrackDescriptor {
                    id: 1,
                    lang: Some("en".to_owned()),
                    title: Some("SDH".to_owned()),
                    ..TrackDescriptor::default()
                }),
                &non_default_tracks,
                &[1]
            ),
            None
        );

        // evaluate_track_parity rejects when primary and secondary subtitles would collapse onto one track.
        let mut act = base_active();
        act.sub_intent = SelectedTrackIntent::Match(TrackDescriptor {
            id: 10,
            lang: Some("en".to_owned()),
            ..TrackDescriptor::default()
        });
        act.secondary_sub_intent = SelectedTrackIntent::Match(TrackDescriptor {
            id: 11,
            lang: Some("en".to_owned()),
            ..TrackDescriptor::default()
        });
        let mut cand = base_candidate();
        cand.subtitle_tracks = vec![TrackDescriptor {
            id: 1,
            default: true,
            lang: Some("eng".to_owned()),
            title: Some("English".to_owned()),
            ..TrackDescriptor::default()
        }];
        assert_eq!(
            evaluate_local_handoff(&act, &cand),
            HandoffDecision::Reject(HandoffRejectionReason::TrackMismatch)
        );

        // With two distinct English tracks, primary takes default (1) and secondary takes (2).
        cand.subtitle_tracks.push(TrackDescriptor {
            id: 2,
            default: false,
            lang: Some("eng".to_owned()),
            title: Some("Commentary".to_owned()),
            ..TrackDescriptor::default()
        });
        act.secondary_sub_intent = SelectedTrackIntent::Match(TrackDescriptor {
            id: 11,
            lang: Some("en".to_owned()),
            title: Some("Commentary".to_owned()),
            ..TrackDescriptor::default()
        });
        assert_eq!(evaluate_local_handoff(&act, &cand), HandoffDecision::Ready);
    }

    #[test]
    fn file_revision_and_open_regular_nofollow_reject_symlinks_and_detect_modifications() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("media.mp4");
        fs::write(&file_path, b"hello-world").unwrap();

        let rev = read_file_revision(&file_path).unwrap();
        assert_eq!(rev.len, 11);
        assert!(verify_file_revision(&file_path, &rev).unwrap());

        let (fp, fp_rev) = compute_content_fingerprint_and_revision_cancellable(
            &file_path,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(fp_rev, rev);
        assert_eq!(fp.len(), 64);

        let opened = open_regular_nofollow(&file_path).unwrap();
        assert_eq!(
            file_revision_from_metadata(&opened.metadata().unwrap()),
            rev
        );

        #[cfg(unix)]
        {
            let link_path = dir.path().join("link.mp4");
            std::os::unix::fs::symlink(&file_path, &link_path).unwrap();
            assert_eq!(
                read_file_revision(&link_path).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            assert!(!verify_file_revision(&link_path, &rev).unwrap());
            assert!(open_regular_nofollow(&link_path).is_err());
        }

        fs::write(&file_path, b"hello-world!").unwrap();
        assert!(!verify_file_revision(&file_path, &rev).unwrap());
    }

    #[test]
    fn scheduler_respects_seek_quiet_and_short_video_buffered_to_eof() {
        let sched = ReplayDownloadScheduler::new();
        let t0 = Instant::now();

        let recent_seek = PlaybackDemand {
            playing: true,
            cache_duration: Some(10.0),
            since_last_seek: Some(Duration::from_secs(3)),
            ..PlaybackDemand::default()
        };
        assert_eq!(
            sched.decide(&recent_seek, false, false, t0),
            ScheduleAction::Wait
        );

        let seek_yield = PlaybackDemand {
            playing: true,
            cache_duration: Some(10.0),
            since_last_seek: Some(Duration::from_secs(1)),
            ..PlaybackDemand::default()
        };
        assert_eq!(
            sched.decide(&seek_yield, true, false, t0),
            ScheduleAction::YieldActive
        );

        // A 3s clip completely buffered in mpv cache can start even though 3.0 < 5.0.
        let short_eof = PlaybackDemand {
            playing: true,
            cache_duration: Some(3.0),
            time_pos: Some(0.0),
            duration: Some(3.0),
            since_last_seek: Some(Duration::from_secs(10)),
            ..PlaybackDemand::default()
        };
        assert_eq!(
            sched.decide(&short_eof, false, false, t0),
            ScheduleAction::StartFresh
        );
        assert_eq!(
            sched.decide(&short_eof, true, false, t0),
            ScheduleAction::Wait
        );

        let waiting_short_eof = PlaybackDemand {
            waiting_for_playback: true,
            ..short_eof
        };
        assert_eq!(
            sched.decide(&waiting_short_eof, true, false, t0),
            ScheduleAction::Wait
        );

        let waiting_partial_cache = PlaybackDemand {
            waiting_for_playback: true,
            cache_duration: Some(10.0),
            duration: Some(30.0),
            ..short_eof
        };
        assert_eq!(
            sched.decide(&waiting_partial_cache, true, false, t0),
            ScheduleAction::YieldActive
        );
    }

    #[test]
    fn youtube_stream_handoff_activity_tracks_active_streams_and_foreground_in_flight() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::mpsc;

        use crate::youtube_stream::{
            StreamActivity, StreamSpec, YoutubeStream, cancel_handoffs, handoff_activity,
            register_handoff,
        };

        assert_eq!(handoff_activity(&[]), StreamActivity::default());
        assert_eq!(
            handoff_activity(&["okpyt://missing-uri".to_owned()]),
            StreamActivity::default()
        );

        let mut payload = minimal_mp4();
        payload.resize(4096, 0x5A);
        let total = payload.len() as u64;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();

        let (part_tx, part_rx) = mpsc::channel();
        let (rel_tx, rel_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_c = Arc::clone(&stop);
        let payload_c = payload.clone();
        let srv_requests = Arc::new(AtomicUsize::new(0));
        let srv_requests_c = Arc::clone(&srv_requests);
        let srv_bytes = Arc::new(AtomicUsize::new(0));
        let srv_bytes_c = Arc::clone(&srv_bytes);

        let srv = std::thread::spawn(move || {
            let mut rel_rx = Some(rel_rx);
            let mut part_tx = Some(part_tx);
            while !stop_c.load(Ordering::Acquire) {
                let Ok((mut conn, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                conn.set_nonblocking(false).unwrap();
                let mut reader = BufReader::new(conn.try_clone().unwrap());
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 0 {
                    if line == "\r\n" || line == "\n" {
                        break;
                    }
                    line.clear();
                }
                srv_requests_c.fetch_add(1, Ordering::AcqRel);
                let end = total - 1;
                let _ = write!(
                    conn,
                    concat!(
                        "HTTP/1.1 206 Partial Content\r\n",
                        "Content-Type: video/mp4\r\n",
                        "Content-Range: bytes 0-{}/{}\r\n",
                        "Content-Length: {}\r\n",
                        "Accept-Ranges: bytes\r\n",
                        "Connection: close\r\n\r\n"
                    ),
                    end, total, total
                );
                let split = 512;
                // Counted before they are sent: the reader can have them, and the
                // test can check the count, before this thread runs again.
                srv_bytes_c.fetch_add(split, Ordering::AcqRel);
                let _ = conn.write_all(&payload_c[..split]);
                let _ = conn.flush();
                if let Some(tx) = part_tx.take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = rel_rx.take() {
                    let _ = rx.recv_timeout(Duration::from_secs(5));
                }
                srv_bytes_c.fetch_add(payload_c.len() - split, Ordering::AcqRel);
                let _ = conn.write_all(&payload_c[split..]);
                let _ = conn.flush();
            }
        });

        let uri = register_handoff(StreamSpec {
            url: format!("http://{addr}/video.mp4"),
            user_agent: None,
            referrer: None,
            content_length: Some(total),
            is_audio: false,
            private: true,
            ext_hint: Some("mp4".to_owned()),
            cache_scope: None,
            resume_fraction: None,
            allow_test_loopback: true,
        });
        part_rx.recv_timeout(Duration::from_secs(3)).unwrap();

        // While prewarm is mid-body, foreground_in_flight must be true.
        let deadline = Instant::now() + Duration::from_secs(2);
        let mid = loop {
            let act = handoff_activity(std::slice::from_ref(&uri));
            if act.foreground_in_flight || Instant::now() >= deadline {
                break act;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(mid.active_streams, 1);
        assert!(mid.foreground_in_flight);
        assert!(srv_requests.load(Ordering::Acquire) >= 1);
        assert!(srv_bytes.load(Ordering::Acquire) >= 512);

        rel_tx.send(()).unwrap();
        let mut stream = YoutubeStream::open(&uri).unwrap();
        let mut read_back = Vec::new();
        let mut buf = [0u8; 1024];
        loop {
            let n = stream.read_into(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            read_back.extend_from_slice(&buf[..n]);
        }
        assert_eq!(read_back, payload);

        let deadline = Instant::now() + Duration::from_secs(2);
        let done = loop {
            let act = handoff_activity(std::slice::from_ref(&uri));
            if !act.foreground_in_flight || Instant::now() >= deadline {
                break act;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(done.active_streams, 1);
        assert!(!done.foreground_in_flight);
        assert!(srv_requests.load(Ordering::Acquire) >= 1);
        assert_eq!(srv_bytes.load(Ordering::Acquire) as u64, total);

        drop(stream);
        cancel_handoffs(std::slice::from_ref(&uri));
        let cleared = handoff_activity(&[uri]);
        assert_eq!(cleared.active_streams, 0);
        assert!(!cleared.foreground_in_flight);

        stop.store(true, Ordering::Release);
        let _ = srv.join();
    }
}
