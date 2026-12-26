//! Portable screenshot naming, staging, validation, and atomic collision-free
//! publication rules shared by every shell.

use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use image::ImageEncoder;
use serde::{Deserialize, Serialize};

use crate::settings::ScreenshotFormat;

/// Natural playback may advance while the shell prepares a saved capture.
/// A larger displacement means the requested frame is no longer the frame the
/// user selected, even when no explicit seek was observed.
pub const SAVED_CAPTURE_POSITION_TOLERANCE_SECONDS: f64 = 1.0;

const MAX_COLLISION_ATTEMPTS: u32 = 1_000;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// Which libmpv screenshot capture plane is requested.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenshotMode {
    /// Clean decoded video frame without subtitles or OSD (`video`).
    Clean,
    /// Decoded video frame with rendered subtitles, no UI chrome (`subtitles`).
    WithSubtitles,
}

impl ScreenshotMode {
    /// libmpv `screenshot-to-file` mode flag.
    pub const fn mpv_mode(self) -> &'static str {
        match self {
            Self::Clean => "video",
            Self::WithSubtitles => "subtitles",
        }
    }

    pub const fn include_subtitles(self) -> bool {
        matches!(self, Self::WithSubtitles)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SavedCaptureContext {
    pub source_generation: u64,
    pub seek_generation: u64,
    pub position: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SavedCaptureValidity {
    Valid,
    SourceChanged,
    Seeked,
    PositionChanged,
}

/// Prepared saved screenshot capture awaiting libmpv write and atomic publication.
#[derive(Debug, Clone)]
pub struct SavedCaptureTarget {
    pub temp_path: PathBuf,
    pub mode: ScreenshotMode,
    pub request_context: SavedCaptureContext,
    pub directory: PathBuf,
    pub media_path: Option<PathBuf>,
    pub timestamp_millis: u128,
    pub format: ScreenshotFormat,
}

/// Compare the click-time capture context with the latest non-blocking player
/// snapshot before dispatching the screenshot command.
pub fn saved_capture_validity(
    requested: SavedCaptureContext,
    current: SavedCaptureContext,
) -> SavedCaptureValidity {
    if requested.source_generation != current.source_generation {
        return SavedCaptureValidity::SourceChanged;
    }
    if requested.seek_generation != current.seek_generation {
        return SavedCaptureValidity::Seeked;
    }

    match (
        finite_position(requested.position),
        finite_position(current.position),
    ) {
        (None, None) => SavedCaptureValidity::Valid,
        (Some(requested), Some(current))
            if (requested - current).abs() <= SAVED_CAPTURE_POSITION_TOLERANCE_SECONDS =>
        {
            SavedCaptureValidity::Valid
        }
        _ => SavedCaptureValidity::PositionChanged,
    }
}

fn finite_position(position: Option<f64>) -> Option<f64> {
    position.filter(|value| value.is_finite() && *value >= 0.0)
}

/// Build a screenshot filename candidate. Filesystem probing and atomic
/// publication remain platform concerns; `collision_suffix` is zero for the
/// preferred name and increments after each collision.
pub fn candidate_filename(
    media_path: Option<&Path>,
    position: Option<f64>,
    timestamp_millis: u128,
    extension: &str,
    collision_suffix: u32,
) -> String {
    let base_name = media_path
        .and_then(Path::file_stem)
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map(sanitize_filename)
        .unwrap_or_else(|| "ok-player".to_owned());
    let position = position
        .filter(|value| value.is_finite() && *value >= 0.0)
        .map(|value| format!("-{}", time_slug(value)))
        .unwrap_or_default();
    let collision = if collision_suffix == 0 {
        String::new()
    } else {
        format!("-{collision_suffix}")
    };

    format!(
        "{base_name}{position}-{timestamp_millis}{collision}.{}",
        normalized_extension(extension)
    )
}

/// Replace filename punctuation that is unsafe on either supported platform.
pub fn sanitize_filename(value: &str) -> String {
    let sanitized = value
        .chars()
        .map(|ch| match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            ch if ch.is_control() => '-',
            ch => ch,
        })
        .collect::<String>();

    let sanitized = sanitized
        .trim_matches(|ch| matches!(ch, ' ' | '.' | '-'))
        .chars()
        .take(80)
        .collect::<String>();
    if sanitized.is_empty() {
        "ok-player".to_owned()
    } else {
        sanitized
    }
}

/// Platform default screenshot destination (`~/Pictures/OK Player`, respecting
/// `XDG_PICTURES_DIR` on Linux and an optional absolute `OKP_PICTURES_DIR`
/// override for isolated verification runs).
pub fn default_screenshot_dir() -> PathBuf {
    if let Some(override_dir) = env::var_os("OKP_PICTURES_DIR") {
        let path = PathBuf::from(override_dir);
        if path.is_absolute() {
            return path.join("OK Player");
        }
    }
    platform_pictures_dir()
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join("Pictures")))
        .unwrap_or_else(env::temp_dir)
        .join("OK Player")
}

/// Resolve the effective screenshot directory from an optional configured
/// absolute path and the platform default.
pub fn resolve_screenshot_dir(configured: Option<&Path>, default_dir: &Path) -> PathBuf {
    configured
        .filter(|path| path.is_absolute())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| default_dir.to_path_buf())
}

/// Prepare a destination directory and a private 0700 staging path for a saved
/// screenshot. Rejects non-directory or unwritable destinations before libmpv
/// runs.
pub fn prepare_saved_capture(
    directory: PathBuf,
    staging_root: Option<&Path>,
    media_path: Option<PathBuf>,
    request_context: SavedCaptureContext,
    format: ScreenshotFormat,
    mode: ScreenshotMode,
) -> io::Result<SavedCaptureTarget> {
    fs::create_dir_all(&directory)?;
    if !directory.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            "screenshot destination is not a directory",
        ));
    }
    verify_directory_writable(&directory)?;

    let timestamp_millis = capture_timestamp_millis();
    let staging_directory = prepare_screenshot_staging_dir(staging_root)?;
    let temp_path = unique_temp_path(&staging_directory, "saved-frame", format.extension())?;
    Ok(SavedCaptureTarget {
        temp_path,
        mode,
        request_context,
        directory,
        media_path,
        timestamp_millis,
        format,
    })
}

/// Prepare a private 0700 staging PNG path for copying a clean frame to the
/// system clipboard.
pub fn prepare_clipboard_capture(staging_root: Option<&Path>) -> io::Result<PathBuf> {
    let staging_directory = prepare_screenshot_staging_dir(staging_root)?;
    unique_temp_path(&staging_directory, "clipboard-frame", "png")
}

/// Validate a staged capture produced by libmpv and publish it atomically into
/// `target.directory` without ever overwriting an existing file. Always cleans
/// up the staged temporary files.
pub fn publish_saved_capture(target: SavedCaptureTarget) -> io::Result<PathBuf> {
    if let Err(error) = validate_capture_output(&target.temp_path) {
        remove_temporary_capture(&target.temp_path);
        return Err(error);
    }

    let destination_stage = match copy_to_destination_stage(
        &target.temp_path,
        &target.directory,
        target.format.extension(),
    ) {
        Ok(path) => path,
        Err(error) => {
            remove_temporary_capture(&target.temp_path);
            return Err(error);
        }
    };

    for suffix in 0..MAX_COLLISION_ATTEMPTS {
        let filename = candidate_filename(
            target.media_path.as_deref(),
            target.request_context.position,
            target.timestamp_millis,
            target.format.extension(),
            suffix,
        );
        let destination = target.directory.join(filename);
        match rename_noreplace(&destination_stage, &destination) {
            Ok(()) => {
                remove_temporary_capture(&target.temp_path);
                return Ok(destination);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                remove_temporary_capture(&destination_stage);
                remove_temporary_capture(&target.temp_path);
                return Err(error);
            }
        }
    }

    remove_temporary_capture(&destination_stage);
    remove_temporary_capture(&target.temp_path);
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a collision-free screenshot filename",
    ))
}

/// Cancel a prepared saved capture and delete its staged file if playback moved
/// away from the requested context.
pub fn cancel_saved_capture_if_stale(
    target: &SavedCaptureTarget,
    current_context: SavedCaptureContext,
) -> Option<SavedCaptureValidity> {
    let validity = saved_capture_validity(target.request_context, current_context);
    if validity == SavedCaptureValidity::Valid {
        return None;
    }

    remove_temporary_capture(&target.temp_path);
    Some(validity)
}

/// Verify that libmpv produced a non-empty, readable regular file.
pub fn validate_capture_output(path: &Path) -> io::Result<()> {
    let metadata = fs::metadata(path)?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "libmpv did not produce a regular screenshot file",
        ));
    }
    if metadata.len() == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "libmpv produced an empty screenshot file",
        ));
    }

    let mut file = fs::File::open(path)?;
    let mut first_byte = [0_u8; 1];
    file.read_exact(&mut first_byte)?;
    Ok(())
}

/// Encode a raw libmpv `bgr0` screenshot buffer (4 bytes/pixel, optional row
/// stride padding) into PNG, JPEG, or lossless WebP entirely in Rust so capture
/// never depends on FFmpeg image encoders compiled into libmpv.
pub fn encode_bgr0_frame(
    width: u32,
    height: u32,
    stride: usize,
    bgr0: &[u8],
    format: ScreenshotFormat,
) -> io::Result<Vec<u8>> {
    let row_bytes = (width as usize)
        .checked_mul(4)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "screenshot width overflow"))?;
    if width == 0 || height == 0 || stride < row_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid screenshot dimensions or stride",
        ));
    }
    let required = stride
        .checked_mul(height as usize)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "screenshot size overflow"))?;
    if bgr0.len() < required {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "raw screenshot buffer was truncated",
        ));
    }

    let rgb_len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(3))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "RGB buffer overflow"))?;
    let mut rgb = Vec::with_capacity(rgb_len);
    for row in 0..(height as usize) {
        let start = row * stride;
        let line = &bgr0[start..start + row_bytes];
        for pixel in line.as_chunks::<4>().0 {
            rgb.push(pixel[2]); // R
            rgb.push(pixel[1]); // G
            rgb.push(pixel[0]); // B
        }
    }

    let mut encoded = Vec::new();
    match format {
        ScreenshotFormat::Png => {
            image::codecs::png::PngEncoder::new(&mut encoded)
                .write_image(&rgb, width, height, image::ExtendedColorType::Rgb8)
                .map_err(|err| io::Error::other(format!("PNG encoding failed: {err}")))?;
        }
        ScreenshotFormat::Jpeg => {
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut encoded, 92)
                .write_image(&rgb, width, height, image::ExtendedColorType::Rgb8)
                .map_err(|err| io::Error::other(format!("JPEG encoding failed: {err}")))?;
        }
        ScreenshotFormat::Webp => {
            image::codecs::webp::WebPEncoder::new_lossless(&mut encoded)
                .write_image(&rgb, width, height, image::ExtendedColorType::Rgb8)
                .map_err(|err| io::Error::other(format!("WebP encoding failed: {err}")))?;
        }
    }
    Ok(encoded)
}

/// Encode a raw `bgr0` frame and write it into the private staged capture file.
pub fn write_encoded_capture(
    temp_path: &Path,
    width: u32,
    height: u32,
    stride: usize,
    bgr0: &[u8],
    format: ScreenshotFormat,
) -> io::Result<()> {
    let bytes = encode_bgr0_frame(width, height, stride, bgr0, format)?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(temp_path)?;
    if let Err(err) = file.write_all(&bytes).and_then(|()| file.flush()) {
        drop(file);
        remove_temporary_capture(temp_path);
        return Err(err);
    }
    Ok(())
}

/// Best-effort deletion of a staged temporary screenshot file.
pub fn remove_temporary_capture(path: &Path) {
    let _ = fs::remove_file(path);
}

/// Format an explicit failure message naming the failing destination directory.
pub fn destination_error(directory: &Path, error: io::Error) -> String {
    format!(
        "Couldn't save screenshot to {}: {error}",
        directory.display()
    )
}

/// Single-line display path for saved screenshot toasts, tooltips, and
/// accessibility labels.
pub fn toast_display_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut flattened = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}') {
            flattened.push(' ');
        } else {
            flattened.push(ch);
        }
    }
    flattened.trim().to_owned()
}

/// Prepare and validate the private staging directory. When `staging_root` is
/// supplied (for example a session's per-profile `cache_dir`), staging lives
/// inside `<staging_root>/screenshots`; otherwise it falls back to
/// `XDG_RUNTIME_DIR/ok-player/screenshots` or a per-user directory in the
/// system temporary directory.
pub fn prepare_screenshot_staging_dir(staging_root: Option<&Path>) -> io::Result<PathBuf> {
    let (root, directory) = if let Some(base) = staging_root {
        fs::create_dir_all(base)?;
        (base.to_path_buf(), base.join("screenshots"))
    } else {
        let (root, relative) = screenshot_staging_layout();
        let directory = root.join(relative);
        (root, directory)
    };
    prepare_staging_dir(&root, &directory)
}

fn screenshot_staging_layout() -> (PathBuf, PathBuf) {
    if let Some(runtime_dir) = env::var_os("XDG_RUNTIME_DIR")
        && !runtime_dir.is_empty()
    {
        return (
            PathBuf::from(runtime_dir),
            PathBuf::from("ok-player").join("screenshots"),
        );
    }
    #[cfg(unix)]
    let folder = format!("ok-player-{}", current_user_id());
    #[cfg(not(unix))]
    let folder = "ok-player".to_owned();
    (env::temp_dir(), PathBuf::from(folder).join("screenshots"))
}

/// Create and validate every level below `root`, one at a time, with 0700
/// permissions on Unix so symlinks or other users' directories are rejected.
pub fn prepare_staging_dir(root: &Path, directory: &Path) -> io::Result<PathBuf> {
    let relative = directory.strip_prefix(root).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "screenshot staging directory is not under its root",
        )
    })?;
    let mut path = root.to_path_buf();
    for component in relative.components() {
        path.push(component);
        create_private_dir(&path)?;
        validate_staging_dir(&path)?;
    }
    Ok(path)
}

#[cfg(unix)]
fn create_private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;

    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(not(unix))]
fn create_private_dir(path: &Path) -> io::Result<()> {
    match fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
fn validate_staging_dir(directory: &Path) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let metadata = fs::symlink_metadata(directory)?;
    if !metadata.file_type().is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            "screenshot staging path is not a directory",
        ));
    }
    if metadata.uid() != current_user_id() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "screenshot staging directory is owned by another user",
        ));
    }
    if metadata.permissions().mode() & 0o077 != 0 {
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
        let tightened = fs::symlink_metadata(directory)?;
        if tightened.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "screenshot staging directory stayed accessible to other users",
            ));
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn validate_staging_dir(directory: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(directory)?;
    if !metadata.file_type().is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            "screenshot staging path is not a directory",
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn current_user_id() -> u32 {
    // SAFETY: geteuid is always safe; it reads process credentials and cannot fail.
    unsafe { libc::geteuid() }
}

fn verify_directory_writable(directory: &Path) -> io::Result<()> {
    let probe = unique_temp_path(directory, "write-test", "tmp")?;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)?;
    fs::remove_file(probe)
}

fn unique_temp_path(directory: &Path, purpose: &str, extension: &str) -> io::Result<PathBuf> {
    let process = std::process::id();
    let timestamp = unix_millis();
    for _ in 0..MAX_COLLISION_ATTEMPTS {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = directory.join(format!(
            ".ok-player-{purpose}-{process}-{timestamp}-{sequence}.{extension}"
        ));
        if !path.exists() {
            return Ok(path);
        }
    }

    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a temporary screenshot path",
    ))
}

fn copy_to_destination_stage(
    source: &Path,
    directory: &Path,
    extension: &str,
) -> io::Result<PathBuf> {
    for _ in 0..MAX_COLLISION_ATTEMPTS {
        let stage = unique_temp_path(directory, "publish", extension)?;
        let mut destination = match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stage)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };

        let result = (|| {
            let mut source = fs::File::open(source)?;
            if io::copy(&mut source, &mut destination)? == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "screenshot staging copy was empty",
                ));
            }
            Ok(())
        })();
        drop(destination);

        match result {
            Ok(()) => return Ok(stage),
            Err(error) => {
                remove_temporary_capture(&stage);
                return Err(error);
            }
        }
    }

    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a destination-local screenshot staging file",
    ))
}

#[cfg(target_os = "linux")]
fn rename_noreplace(source: &Path, destination: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let source_c = CString::new(source.as_os_str().as_bytes())?;
    let destination_c = CString::new(destination.as_os_str().as_bytes())?;

    // SAFETY: both C strings are NUL-terminated and remain alive for the call.
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            source_c.as_ptr(),
            libc::AT_FDCWD,
            destination_c.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        return Ok(());
    }

    let error = io::Error::last_os_error();
    if error.raw_os_error().is_some_and(|code| {
        code == libc::ENOSYS
            || code == libc::EINVAL
            || code == libc::EOPNOTSUPP
            || code == libc::ENOTSUP
    }) {
        fs::hard_link(source, destination)?;
        fs::remove_file(source)?;
        return Ok(());
    }
    Err(error)
}

#[cfg(not(target_os = "linux"))]
fn rename_noreplace(source: &Path, destination: &Path) -> io::Result<()> {
    // Hard-linking onto a non-existent destination is atomic and fails with
    // `AlreadyExists` if anything occupies `destination`, preserving existing files.
    fs::hard_link(source, destination)?;
    fs::remove_file(source)?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn platform_pictures_dir() -> Option<PathBuf> {
    let home = env::var_os("HOME").map(PathBuf::from)?;
    let config_home = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    let user_dirs = fs::read_to_string(config_home.join("user-dirs.dirs")).ok()?;
    for line in user_dirs.lines() {
        let line = line.trim();
        if let Some(value) = line.strip_prefix("XDG_PICTURES_DIR=") {
            let value = value.trim_matches('"');
            let value = value.replace("$HOME", &home.to_string_lossy());
            if !value.is_empty() {
                return Some(PathBuf::from(value));
            }
        }
    }
    None
}

#[cfg(not(target_os = "linux"))]
fn platform_pictures_dir() -> Option<PathBuf> {
    env::var_os("HOME").map(|home| PathBuf::from(home).join("Pictures"))
}

fn capture_timestamp_millis() -> u128 {
    env::var("OKP_SCREENSHOT_TIMESTAMP_MS")
        .ok()
        .and_then(|value| value.trim().parse::<u128>().ok())
        .unwrap_or_else(unix_millis)
}

fn unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or_default()
}

fn normalized_extension(extension: &str) -> &str {
    match extension {
        "jpg" | "jpeg" => "jpg",
        "webp" => "webp",
        _ => "png",
    }
}

fn time_slug(seconds: f64) -> String {
    let total = seconds.round() as u64;
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let seconds = total % 60;

    if hours > 0 {
        format!("{hours:02}h{minutes:02}m{seconds:02}s")
    } else {
        format!("{minutes:02}m{seconds:02}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use okp_test_fixtures::unique_temp_dir;

    #[test]
    fn screenshot_mode_maps_clean_and_subtitled_mpv_modes() {
        assert_eq!(ScreenshotMode::Clean.mpv_mode(), "video");
        assert!(!ScreenshotMode::Clean.include_subtitles());
        assert_eq!(ScreenshotMode::WithSubtitles.mpv_mode(), "subtitles");
        assert!(ScreenshotMode::WithSubtitles.include_subtitles());
    }

    #[test]
    fn sanitizes_cross_platform_filename_punctuation() {
        assert_eq!(
            sanitize_filename("  Movie: Cut/Scene?.mkv  "),
            "Movie- Cut-Scene-.mkv"
        );
        assert_eq!(sanitize_filename("...---"), "ok-player");
        assert_eq!(sanitize_filename("line\nfeed"), "line-feed");
    }

    #[test]
    fn candidates_include_position_format_and_collision_suffix() {
        let media = Path::new("/media/Movie: Final.mkv");

        assert_eq!(
            candidate_filename(Some(media), Some(53.2), 1234, "png", 0),
            "Movie- Final-00m53s-1234.png"
        );
        assert_eq!(
            candidate_filename(Some(media), Some(3222.0), 1234, "png", 0),
            "Movie- Final-53m42s-1234.png"
        );
        assert_eq!(
            candidate_filename(Some(media), Some(3906.0), 1234, "jpeg", 0),
            "Movie- Final-01h05m06s-1234.jpg"
        );
        assert_eq!(
            candidate_filename(Some(media), Some(3906.0), 1234, "jpeg", 2),
            "Movie- Final-01h05m06s-1234-2.jpg"
        );
        assert_eq!(
            candidate_filename(Some(media), Some(10.0), 1234, "webp", 0),
            "Movie- Final-00m10s-1234.webp"
        );
    }

    #[test]
    fn candidates_fall_back_for_missing_media_and_invalid_values() {
        assert_eq!(
            candidate_filename(None, Some(f64::NAN), 55, "invalid", 0),
            "ok-player-55.png"
        );
    }

    #[test]
    fn saved_capture_rejects_a_superseded_media_generation() {
        let requested = SavedCaptureContext {
            source_generation: 4,
            seek_generation: 2,
            position: Some(18.0),
        };
        let current = SavedCaptureContext {
            source_generation: 5,
            ..requested
        };

        assert_eq!(
            saved_capture_validity(requested, current),
            SavedCaptureValidity::SourceChanged
        );
    }

    #[test]
    fn saved_capture_rejects_a_seek_even_before_position_is_republished() {
        let requested = SavedCaptureContext {
            source_generation: 4,
            seek_generation: 2,
            position: Some(18.0),
        };
        let current = SavedCaptureContext {
            seek_generation: 3,
            ..requested
        };

        assert_eq!(
            saved_capture_validity(requested, current),
            SavedCaptureValidity::Seeked
        );
    }

    #[test]
    fn saved_capture_allows_natural_drift_but_rejects_a_position_jump() {
        let requested = SavedCaptureContext {
            source_generation: 4,
            seek_generation: 2,
            position: Some(18.0),
        };
        let natural_playback = SavedCaptureContext {
            position: Some(18.75),
            ..requested
        };
        let position_jump = SavedCaptureContext {
            position: Some(24.0),
            ..requested
        };

        assert_eq!(
            saved_capture_validity(requested, natural_playback),
            SavedCaptureValidity::Valid
        );
        assert_eq!(
            saved_capture_validity(requested, position_jump),
            SavedCaptureValidity::PositionChanged
        );
    }

    #[test]
    fn resolve_screenshot_dir_accepts_absolute_and_ignores_relative() {
        // Windows calls no path absolute without its drive.
        let home = Path::new(if cfg!(windows) {
            r"C:\Users\example"
        } else {
            "/Users/example"
        });
        let default = home.join("Pictures").join("OK Player");
        let captures = home.join("Captures");
        assert_eq!(resolve_screenshot_dir(Some(&captures), &default), captures);
        assert_eq!(
            resolve_screenshot_dir(Some(Path::new("relative/folder")), &default),
            default
        );
        assert_eq!(resolve_screenshot_dir(None, &default), default);
    }

    #[test]
    fn prepare_and_publish_saved_capture_preserves_existing_collisions() {
        let root = unique_temp_dir("okp-core-screenshot-collision");
        let destination = root.path().join("captures");
        let staging = root.path().join("cache");

        let mut target = prepare_saved_capture(
            destination.clone(),
            Some(&staging),
            Some(PathBuf::from("/media/Episode 01.mkv")),
            SavedCaptureContext {
                source_generation: 1,
                seek_generation: 0,
                position: Some(4.0),
            },
            ScreenshotFormat::Png,
            ScreenshotMode::Clean,
        )
        .expect("prepare destination");
        target.timestamp_millis = 9999;

        let existing = destination.join("Episode 01-00m04s-9999.png");
        fs::write(&existing, b"existing-original").expect("plant collision");
        fs::write(&target.temp_path, b"fresh-frame").expect("write staged frame");
        let staged_path = target.temp_path.clone();

        let published = publish_saved_capture(target).expect("publish collision-free");
        assert_eq!(published, destination.join("Episode 01-00m04s-9999-1.png"));
        assert_eq!(fs::read(&existing).unwrap(), b"existing-original");
        assert_eq!(fs::read(&published).unwrap(), b"fresh-frame");
        assert!(!staged_path.exists());
    }

    #[test]
    fn prepare_saved_capture_rejects_file_blocking_destination() {
        let root = unique_temp_dir("okp-core-screenshot-blocked");
        let blocked = root.path().join("not-a-dir");
        fs::write(&blocked, b"file").expect("plant file");
        let result = prepare_saved_capture(
            blocked,
            Some(&root.path().join("cache")),
            None,
            SavedCaptureContext {
                source_generation: 1,
                seek_generation: 0,
                position: Some(1.0),
            },
            ScreenshotFormat::Png,
            ScreenshotMode::Clean,
        );
        assert!(result.is_err());
    }

    #[test]
    fn publish_saved_capture_rejects_empty_output_and_cleans_up() {
        let root = unique_temp_dir("okp-core-screenshot-empty");
        let destination = root.path().join("captures");
        let staging = root.path().join("cache");
        let target = prepare_saved_capture(
            destination.clone(),
            Some(&staging),
            None,
            SavedCaptureContext {
                source_generation: 1,
                seek_generation: 0,
                position: None,
            },
            ScreenshotFormat::Png,
            ScreenshotMode::Clean,
        )
        .expect("prepare");
        fs::write(&target.temp_path, b"").expect("empty staged file");
        let staged = target.temp_path.clone();

        assert!(publish_saved_capture(target).is_err());
        assert!(!staged.exists());
        assert!(fs::read_dir(&destination).unwrap().next().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn staging_directory_rejects_symlink_and_tightens_permissions() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let root = unique_temp_dir("okp-core-screenshot-staging");
        let elsewhere = root.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        let planted = root.path().join("screenshots");
        symlink(&elsewhere, &planted).unwrap();
        assert!(prepare_staging_dir(root.path(), &planted).is_err());

        let open_root = unique_temp_dir("okp-core-screenshot-perms");
        let open_dir = open_root.path().join("screenshots");
        fs::create_dir(&open_dir).unwrap();
        fs::set_permissions(&open_dir, fs::Permissions::from_mode(0o755)).unwrap();
        prepare_staging_dir(open_root.path(), &open_dir).expect("tighten owned staging dir");
        let mode = fs::symlink_metadata(&open_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
    }

    #[test]
    fn toast_display_path_flattens_control_characters() {
        let path = Path::new("/Users/me/Pictures/OK Player/clip\n01\tframe.png");
        assert_eq!(
            toast_display_path(path),
            "/Users/me/Pictures/OK Player/clip 01 frame.png"
        );
    }

    #[test]
    fn encode_bgr0_frame_produces_valid_png_jpeg_and_webp_with_padded_stride() {
        // Orange over blue, and white padding that must not get into the picture.
        const ORANGE: [u8; 3] = [0xe0, 0x80, 0x20];
        const BLUE: [u8; 3] = [0x20, 0x40, 0xe0];
        let (width, height) = (48u32, 32u32);
        let mut bgr0 = Vec::new();
        for y in 0..height {
            let [r, g, b] = if y < height / 2 { ORANGE } else { BLUE };
            bgr0.extend([b, g, r, 0].repeat(width as usize));
            bgr0.extend([0xff; 8]);
        }
        let stride = bgr0.len() / height as usize;

        for (format, encoding, tolerance) in [
            (ScreenshotFormat::Png, image::ImageFormat::Png, 0),
            (ScreenshotFormat::Jpeg, image::ImageFormat::Jpeg, 8),
            (ScreenshotFormat::Webp, image::ImageFormat::WebP, 0),
        ] {
            let bytes = encode_bgr0_frame(width, height, stride, &bgr0, format).unwrap();
            let picture = image::load_from_memory_with_format(&bytes, encoding)
                .unwrap()
                .to_rgb8();
            assert_eq!(picture.dimensions(), (width, height), "{format:?}");
            for (y, expected) in [(0, ORANGE), (height - 1, BLUE)] {
                for x in 0..width {
                    let pixel = picture.get_pixel(x, y).0;
                    assert!(
                        pixel
                            .iter()
                            .zip(expected)
                            .all(|(a, b)| a.abs_diff(b) <= tolerance),
                        "{format:?} at {x}, {y}: {pixel:?}"
                    );
                }
            }
        }
    }
}
