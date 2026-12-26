//! Portable lifecycle for copying finalized online media to a user-owned path.
//!
//! The downloader/cache layer supplies an immutable, pinned source file. Native
//! shells choose the destination before requesting a new download, run
//! [`export_saved_video`] off their UI thread, and persist [`SavedVideoIndex`]
//! only after this module reports a published file.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::queue_resume::{contains_credential_marker, fully_decoded, sensitive_query_key};
use crate::viewer_file::{self, Found};

pub const SAVED_VIDEO_INDEX_VERSION: u32 = 1;
pub const SAVE_STAGING_MANIFEST_VERSION: u32 = 1;
pub const SAVE_STAGING_MANIFEST_FILENAME: &str = "save-staging.json";
pub const SAVE_DOWNLOAD_STAGING_PREFIX: &str = ".ok-player-save-download-";
pub const MAX_SAVE_STAGING_RECORDS: usize = 64;
pub const UNKNOWN_LIVENESS_STALE_SECS: i64 = 24 * 60 * 60;
const COPY_CHUNK_BYTES: usize = 256 * 1024;

/// Media available when the native destination chooser opens. A cache hit
/// carries its real completed suffix; a new download requests Matroska output.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SaveMediaPlan {
    ReadyCache { source: PathBuf, extension: String },
    DownloadMatroska,
}

impl SaveMediaPlan {
    pub fn required_extension(&self) -> &str {
        match self {
            Self::ReadyCache { extension, .. } => extension,
            Self::DownloadMatroska => "mkv",
        }
    }
}

/// Everything captured at action time. The native callback owns this value, so
/// a later playback/source transition cannot retarget the operation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SaveVideoSnapshot {
    pub original_url: String,
    pub title: String,
    pub format_selector: Option<String>,
    pub private_at_start: bool,
    pub media: SaveMediaPlan,
}

impl SaveVideoSnapshot {
    pub fn suggested_filename(&self) -> String {
        suggested_filename(&self.title, self.media.required_extension())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SavePickerOutcome {
    Selected(PathBuf),
    Cancelled,
    Failed(String),
}

/// Portable post-picker decision. Only the two accepted variants authorize
/// Save-owned background work.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SavePickerDecision {
    NoWork,
    PickerFailed(String),
    ExtensionMismatch {
        target: PathBuf,
        required_extension: String,
    },
    ExportReady {
        request: SaveExportRequest,
        private_at_start: bool,
    },
    DownloadReady {
        original_url: String,
        target: PathBuf,
        format_selector: Option<String>,
        private_at_start: bool,
    },
}

pub fn decide_after_picker(
    snapshot: SaveVideoSnapshot,
    outcome: SavePickerOutcome,
) -> SavePickerDecision {
    let target = match outcome {
        SavePickerOutcome::Cancelled => return SavePickerDecision::NoWork,
        SavePickerOutcome::Failed(error) => return SavePickerDecision::PickerFailed(error),
        SavePickerOutcome::Selected(target) => target,
    };

    let required_extension = normalized_extension(snapshot.media.required_extension());
    if required_extension.is_empty()
        || target
            .extension()
            .and_then(|extension| extension.to_str())
            .map(normalized_extension)
            .as_deref()
            != Some(required_extension.as_str())
    {
        return SavePickerDecision::ExtensionMismatch {
            target,
            required_extension,
        };
    }

    match snapshot.media {
        SaveMediaPlan::ReadyCache { source, .. } => SavePickerDecision::ExportReady {
            request: SaveExportRequest::new(snapshot.original_url, source, target),
            private_at_start: snapshot.private_at_start,
        },
        SaveMediaPlan::DownloadMatroska => SavePickerDecision::DownloadReady {
            original_url: snapshot.original_url,
            target,
            format_selector: snapshot.format_selector,
            private_at_start: snapshot.private_at_start,
        },
    }
}

/// Whether an address names a user, a password, a token or a signature. Such a video is not
/// public, and its address must not reach a tool's command line or the saved-path index.
#[must_use]
pub fn address_has_credentials(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let query = url.split_once('?').map_or("", |(_, query)| query);
    authority.contains('@')
        || contains_credential_marker(url)
        || query.split(['&', ';', '#']).any(|pair| {
            let key = pair.split_once('=').map_or(pair, |(key, _)| key);
            fully_decoded(key).is_none_or(|key| sensitive_query_key(&key))
        })
}

/// Choose the display title for a Save Video operation in priority order:
/// explicit request title, current active media title, stored history title,
/// then `"Online video"`.
pub fn save_video_title(
    requested: Option<String>,
    current: Option<String>,
    history: Option<String>,
) -> String {
    [requested, current, history]
        .into_iter()
        .flatten()
        .find(|title| !title.trim().is_empty())
        .unwrap_or_else(|| "Online video".to_owned())
}

/// Portable progress stage and honest label/fraction formatting shared across shells.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SaveProgressStage {
    Downloading {
        percent: Option<u8>,
    },
    Finalizing,
    Copying {
        fraction: f64,
    },
    /// The page of the video is asked for its chapters.
    ReadingPage,
    /// The video is written together with its chapters. `None` until that has begun.
    AddingChapters {
        fraction: Option<f64>,
    },
    Canceling,
}

impl SaveProgressStage {
    #[must_use]
    pub fn label(self) -> String {
        match self {
            Self::Downloading {
                percent: Some(percent),
            } => format!("Downloading video… {percent}%"),
            Self::Downloading { percent: None } => "Downloading video…".to_owned(),
            Self::Finalizing => "Finalizing video and audio…".to_owned(),
            Self::Copying { fraction } => {
                format!(
                    "Copying to destination… {:.0}%",
                    fraction.clamp(0.0, 1.0) * 100.0
                )
            }
            Self::ReadingPage => "Looking for chapters…".to_owned(),
            Self::AddingChapters {
                fraction: Some(fraction),
            } => format!(
                "Saving with chapters… {:.0}%",
                fraction.clamp(0.0, 1.0) * 100.0
            ),
            Self::AddingChapters { fraction: None } => "Saving with chapters…".to_owned(),
            Self::Canceling => "Canceling save…".to_owned(),
        }
    }

    #[must_use]
    pub fn fraction(self) -> Option<f64> {
        match self {
            Self::Downloading {
                percent: Some(percent),
            } => Some((f64::from(percent) / 100.0).clamp(0.0, 1.0)),
            Self::Copying { fraction }
            | Self::AddingChapters {
                fraction: Some(fraction),
            } => Some(fraction.clamp(0.0, 1.0)),
            Self::Downloading { percent: None }
            | Self::Finalizing
            | Self::ReadingPage
            | Self::AddingChapters { fraction: None }
            | Self::Canceling => None,
        }
    }
}

/// An explicit Save may finish in private mode, but its URL-to-path metadata is
/// suppressible session state. Privacy at either edge wins so a mid-job toggle
/// cannot leak what was saved.
pub const fn should_persist_saved_mapping(
    private_at_start: bool,
    private_at_completion: bool,
) -> bool {
    !private_at_start && !private_at_completion
}

pub fn suggested_filename(title: &str, extension: &str) -> String {
    let mut stem = String::with_capacity(title.len().min(120));
    let mut previous_was_space = false;
    for character in title.trim().chars() {
        if stem.chars().count() >= 120 {
            break;
        }
        let replacement = if character.is_control()
            || matches!(
                character,
                '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'
            ) {
            ' '
        } else {
            character
        };
        if replacement.is_whitespace() {
            if !previous_was_space && !stem.is_empty() {
                stem.push(' ');
            }
            previous_was_space = true;
        } else {
            stem.push(replacement);
            previous_was_space = false;
        }
    }
    let stem = stem.trim_matches([' ', '.']);
    let extension = normalized_extension(extension);
    let stem = strip_same_extension(stem, &extension);
    let stem = if stem.is_empty() { "video" } else { stem };
    if extension.is_empty() {
        stem.to_owned()
    } else {
        format!("{stem}.{extension}")
    }
}

/// A title such as `clip.mp4` saved as MP4 keeps one extension, not `clip.mp4.mp4`.
/// Only the exact same suffix is dropped (case-insensitively); any other suffix is
/// part of the title and stays.
fn strip_same_extension<'a>(stem: &'a str, extension: &str) -> &'a str {
    if extension.is_empty() {
        return stem;
    }
    let Some(dot) = stem.len().checked_sub(extension.len() + 1) else {
        return stem;
    };
    match (stem.get(..dot), stem.get(dot..)) {
        (Some(head), Some(suffix))
            if suffix.starts_with('.') && suffix[1..].eq_ignore_ascii_case(extension) =>
        {
            head.trim_end_matches([' ', '.'])
        }
        _ => stem,
    }
}

fn normalized_extension(extension: &str) -> String {
    extension
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase()
}

/// An owned snapshot of the Save action. Later player source changes cannot
/// alter the original URL, pinned source, or destination carried by a job.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SaveExportRequest {
    pub original_url: String,
    pub source: PathBuf,
    pub target: PathBuf,
}

impl SaveExportRequest {
    pub fn new(
        original_url: impl Into<String>,
        source: impl Into<PathBuf>,
        target: impl Into<PathBuf>,
    ) -> Self {
        Self {
            original_url: original_url.into(),
            source: source.into(),
            target: target.into(),
        }
    }
}

/// Cooperative cancellation shared between a native Cancel action and the
/// copy worker. It owns only the export copy; downloader consumer ownership is
/// deliberately outside this type.
#[derive(Clone, Debug, Default)]
pub struct SaveExportCancellation {
    cancelled: Arc<AtomicBool>,
}

impl SaveExportCancellation {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SaveExportProgress {
    pub copied_bytes: u64,
    pub total_bytes: u64,
}

impl SaveExportProgress {
    pub fn fraction(self) -> f64 {
        if self.total_bytes == 0 {
            1.0
        } else {
            (self.copied_bytes as f64 / self.total_bytes as f64).clamp(0.0, 1.0)
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SavedVideo {
    pub original_url: String,
    pub path: PathBuf,
    pub bytes: u64,
}

#[derive(Debug)]
pub enum SaveExportError {
    InvalidRequest(&'static str),
    SourceOpen(io::Error),
    SourceMetadata(io::Error),
    SourceNotFile,
    DestinationInspect(io::Error),
    DestinationExists,
    StagingCreate(io::Error),
    SourceRead(io::Error),
    DestinationWrite(io::Error),
    DestinationFlush(io::Error),
    DestinationSync(io::Error),
    Publish(io::Error),
    Cancelled,
}

impl SaveExportError {
    pub const fn user_message(&self) -> &'static str {
        match self {
            Self::InvalidRequest(_) => "Choose a valid local destination",
            Self::SourceOpen(_) | Self::SourceMetadata(_) | Self::SourceNotFile => {
                "The completed video is no longer available"
            }
            Self::DestinationInspect(_)
            | Self::StagingCreate(_)
            | Self::DestinationWrite(_)
            | Self::DestinationFlush(_)
            | Self::DestinationSync(_)
            | Self::Publish(_) => "Could not write the saved video",
            Self::DestinationExists => "A file already exists at that destination",
            Self::SourceRead(_) => "Could not read the completed video",
            Self::Cancelled => "Save canceled",
        }
    }
}

impl SaveExportError {
    /// The video itself is fine and only this destination would not take it, so another one may.
    #[must_use]
    pub const fn blames_destination(&self) -> bool {
        match self {
            Self::InvalidRequest(_)
            | Self::DestinationInspect(_)
            | Self::DestinationExists
            | Self::StagingCreate(_)
            | Self::DestinationWrite(_)
            | Self::DestinationFlush(_)
            | Self::DestinationSync(_)
            | Self::Publish(_) => true,
            Self::SourceOpen(_)
            | Self::SourceMetadata(_)
            | Self::SourceNotFile
            | Self::SourceRead(_)
            | Self::Cancelled => false,
        }
    }
}

impl fmt::Display for SaveExportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest(reason) => write!(formatter, "invalid save request: {reason}"),
            Self::SourceOpen(error) => write!(formatter, "could not open source: {error}"),
            Self::SourceMetadata(error) => {
                write!(formatter, "could not inspect source: {error}")
            }
            Self::SourceNotFile => formatter.write_str("source is not a regular file"),
            Self::DestinationInspect(error) => {
                write!(formatter, "could not inspect destination: {error}")
            }
            Self::DestinationExists => formatter.write_str("destination already exists"),
            Self::StagingCreate(error) => {
                write!(formatter, "could not create private staging file: {error}")
            }
            Self::SourceRead(error) => write!(formatter, "could not read source: {error}"),
            Self::DestinationWrite(error) => {
                write!(formatter, "could not write destination: {error}")
            }
            Self::DestinationFlush(error) => {
                write!(formatter, "could not flush destination: {error}")
            }
            Self::DestinationSync(error) => {
                write!(formatter, "could not sync destination: {error}")
            }
            Self::Publish(error) => write!(formatter, "could not publish destination: {error}"),
            Self::Cancelled => formatter.write_str("save cancelled"),
        }
    }
}

impl Error for SaveExportError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::SourceOpen(error)
            | Self::SourceMetadata(error)
            | Self::DestinationInspect(error)
            | Self::StagingCreate(error)
            | Self::SourceRead(error)
            | Self::DestinationWrite(error)
            | Self::DestinationFlush(error)
            | Self::DestinationSync(error)
            | Self::Publish(error) => Some(error),
            Self::InvalidRequest(_)
            | Self::SourceNotFile
            | Self::DestinationExists
            | Self::Cancelled => None,
        }
    }
}

/// Copy a finalized source through one exclusively-created sibling staging
/// file and atomically publish it without replacing an existing target.
///
/// The caller must keep its cache/download pin alive for this call. A native
/// shell should invoke this function on a worker thread and forward progress
/// to its main loop.
pub fn export_saved_video(
    request: SaveExportRequest,
    cancellation: &SaveExportCancellation,
    report_progress: impl FnMut(SaveExportProgress),
) -> Result<SavedVideo, SaveExportError> {
    export_saved_video_with_journal(request, cancellation, None, report_progress)
}

/// Variant of [`export_saved_video`] that records the owned sibling `.partial`
/// staging file in `staging_journal` while the copy is active (non-Private
/// sessions only) so an interrupted exit can recover it on the next startup.
pub fn export_saved_video_with_journal(
    request: SaveExportRequest,
    cancellation: &SaveExportCancellation,
    staging_journal: Option<&SaveStagingJournal>,
    mut report_progress: impl FnMut(SaveExportProgress),
) -> Result<SavedVideo, SaveExportError> {
    validate_request(&request)?;
    if cancellation.is_cancelled() {
        return Err(SaveExportError::Cancelled);
    }

    // Open exactly once. The cache pin supplied by the caller protects this
    // completed inode while the open handle prevents a path retarget during copy.
    let mut source = File::open(&request.source).map_err(SaveExportError::SourceOpen)?;
    let metadata = source.metadata().map_err(SaveExportError::SourceMetadata)?;
    if !metadata.is_file() {
        return Err(SaveExportError::SourceNotFile);
    }

    export_from_reader(
        request,
        &mut source,
        metadata.len(),
        cancellation,
        staging_journal,
        &mut report_progress,
    )
}

struct CopyStagingUnregisterGuard<'a> {
    journal: &'a SaveStagingJournal,
    staging_path: PathBuf,
}

impl Drop for CopyStagingUnregisterGuard<'_> {
    fn drop(&mut self) {
        let _ = self.journal.unregister(&self.staging_path);
    }
}

/// The unfinished copy beside its destination: an empty file of ours that somebody fills and
/// [`StagedExport::publish`] turns into the saved video. Dropping it removes the file.
pub struct StagedExport<'a> {
    request: SaveExportRequest,
    target: PathBuf,
    // Dropped before the guard, so that the file is gone before the journal forgets it.
    staging: tempfile::TempPath,
    _guard: Option<CopyStagingUnregisterGuard<'a>>,
}

impl<'a> StagedExport<'a> {
    /// Create the file. An existing destination is refused.
    pub fn create(
        request: SaveExportRequest,
        staging_journal: Option<&'a SaveStagingJournal>,
    ) -> Result<Self, SaveExportError> {
        Self::create_open(request, staging_journal).map(|(staged, _)| staged)
    }

    fn create_open(
        request: SaveExportRequest,
        staging_journal: Option<&'a SaveStagingJournal>,
    ) -> Result<(Self, File), SaveExportError> {
        validate_request(&request)?;
        reject_existing_destination(&request.target)?;
        let target = working_path(&request.target).map_err(SaveExportError::DestinationInspect)?;
        let (file, staging) = tempfile::Builder::new()
            .prefix(&staging_prefix(&request.target))
            .suffix(".partial")
            .tempfile_in(destination_parent(&target))
            .map_err(SaveExportError::StagingCreate)?
            .into_parts();
        let guard = staging_journal.map(|journal| {
            let staging_path = staging.to_path_buf();
            let _ = journal.register_copy_partial(&staging_path, &request.target);
            CopyStagingUnregisterGuard {
                journal,
                staging_path,
            }
        });
        let staged = Self {
            request,
            target,
            staging,
            _guard: guard,
        };
        Ok((staged, file))
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.staging
    }

    /// Write the finished file through to the disk and give it its name, unless something took
    /// that name meanwhile.
    pub fn publish(
        self,
        cancellation: &SaveExportCancellation,
    ) -> Result<SavedVideo, SaveExportError> {
        // Windows flushes only a file that is open for writing.
        let file = File::options()
            .write(true)
            .open(&self.staging)
            .map_err(SaveExportError::DestinationSync)?;
        self.publish_open(file, cancellation)
    }

    fn publish_open(
        self,
        file: File,
        cancellation: &SaveExportCancellation,
    ) -> Result<SavedVideo, SaveExportError> {
        if cancellation.is_cancelled() {
            return Err(SaveExportError::Cancelled);
        }
        file.sync_all().map_err(SaveExportError::DestinationSync)?;
        let bytes = file
            .metadata()
            .map_err(SaveExportError::DestinationInspect)?
            .len();
        drop(file);
        if cancellation.is_cancelled() {
            return Err(SaveExportError::Cancelled);
        }
        if let Err(tempfile::PathPersistError { error, path }) =
            self.staging.persist_noclobber(&self.target)
        {
            drop(path);
            return if error.kind() == io::ErrorKind::AlreadyExists {
                Err(SaveExportError::DestinationExists)
            } else {
                Err(SaveExportError::Publish(error))
            };
        }
        Ok(SavedVideo {
            original_url: self.request.original_url,
            path: self.request.target,
            bytes,
        })
    }
}

fn export_from_reader(
    request: SaveExportRequest,
    source: &mut impl Read,
    total_bytes: u64,
    cancellation: &SaveExportCancellation,
    staging_journal: Option<&SaveStagingJournal>,
    report_progress: &mut impl FnMut(SaveExportProgress),
) -> Result<SavedVideo, SaveExportError> {
    let (staged, mut file) = StagedExport::create_open(request, staging_journal)?;

    let mut copied_bytes = 0_u64;
    report_progress(SaveExportProgress {
        copied_bytes,
        total_bytes,
    });

    let mut chunk = vec![0_u8; COPY_CHUNK_BYTES];
    loop {
        if cancellation.is_cancelled() {
            return Err(SaveExportError::Cancelled);
        }
        let read = source
            .read(&mut chunk)
            .map_err(SaveExportError::SourceRead)?;
        if read == 0 {
            break;
        }
        file.write_all(&chunk[..read])
            .map_err(SaveExportError::DestinationWrite)?;
        copied_bytes = copied_bytes.saturating_add(read as u64);
        report_progress(SaveExportProgress {
            copied_bytes,
            total_bytes,
        });
    }

    if cancellation.is_cancelled() {
        return Err(SaveExportError::Cancelled);
    }
    file.flush().map_err(SaveExportError::DestinationFlush)?;
    staged.publish_open(file, cancellation)
}

fn validate_request(request: &SaveExportRequest) -> Result<(), SaveExportError> {
    if request.original_url.trim().is_empty() {
        return Err(SaveExportError::InvalidRequest("original URL is empty"));
    }
    if request.source.as_os_str().is_empty() {
        return Err(SaveExportError::InvalidRequest("source path is empty"));
    }
    if request.target.as_os_str().is_empty() || request.target.file_name().is_none() {
        return Err(SaveExportError::InvalidRequest(
            "destination has no file name",
        ));
    }
    Ok(())
}

fn reject_existing_destination(target: &Path) -> Result<(), SaveExportError> {
    match fs::symlink_metadata(target) {
        Ok(_) => Err(SaveExportError::DestinationExists),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(SaveExportError::DestinationInspect(error)),
    }
}

fn destination_parent(target: &Path) -> &Path {
    target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

/// What a staging file adds to the name of its target: `.` + `.ok-player-` + six random
/// characters + `.partial`.
const STAGING_NAME_EXTRA: usize = 26;
/// The longest name of a file, in bytes on Linux and in UTF-16 units, which are never more, on
/// Windows and macOS.
const MAX_FILE_NAME: usize = 255;

fn staging_prefix(target: &Path) -> String {
    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("video");
    // A name that is itself about as long as a name can be is cut.
    let mut end = name.len().min(MAX_FILE_NAME - STAGING_NAME_EXTRA);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    format!(".{}.ok-player-", &name[..end])
}

/// The path as the copy uses it. Windows takes no path beyond 259 characters in its usual form,
/// and the staging file has a longer one than its target.
fn working_path(target: &Path) -> io::Result<PathBuf> {
    #[cfg(windows)]
    {
        let full = std::path::absolute(target)?;
        if let Some(text) = full.to_str()
            && text.encode_utf16().count() + STAGING_NAME_EXTRA >= WINDOWS_LONG_PATH
        {
            return Ok(PathBuf::from(extended_length(text)));
        }
        Ok(target.to_path_buf())
    }
    #[cfg(not(windows))]
    {
        Ok(target.to_path_buf())
    }
}

/// Well below the limit of 259 characters. A folder has to stay below 248.
#[cfg(windows)]
const WINDOWS_LONG_PATH: usize = 240;

/// The form of a full Windows path that has no limit of 259 characters.
#[cfg(any(windows, test))]
fn extended_length(path: &str) -> String {
    if path.starts_with(r"\\?\") || path.starts_with(r"\\.\") {
        path.to_owned()
    } else if let Some(share) = path.strip_prefix(r"\\") {
        format!(r"\\?\UNC\{share}")
    } else {
        format!(r"\\?\{path}")
    }
}

/// Minimal human-readable state linking an original public URL to the latest
/// completed user-owned file. The URL remains the map key; the saved path is
/// never substituted into watch History identity.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SavedVideoIndex {
    pub version: u32,
    #[serde(default)]
    pub videos: BTreeMap<String, SavedVideoRecord>,
}

impl Default for SavedVideoIndex {
    fn default() -> Self {
        Self {
            version: SAVED_VIDEO_INDEX_VERSION,
            videos: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SavedVideoRecord {
    pub path: PathBuf,
    pub saved_at_unix: i64,
}

impl SavedVideoIndex {
    pub fn load(raw: &str) -> Option<Self> {
        let index: Self = serde_json::from_str(raw).ok()?;
        (index.version == SAVED_VIDEO_INDEX_VERSION).then_some(index)
    }

    pub fn record(&mut self, saved: &SavedVideo, saved_at_unix: i64) {
        self.videos.insert(
            saved.original_url.clone(),
            SavedVideoRecord {
                path: saved.path.clone(),
                saved_at_unix,
            },
        );
    }

    pub fn saved_path(&self, original_url: &str) -> Option<&Path> {
        self.videos
            .get(original_url)
            .map(|record| record.path.as_path())
    }
}

/// File-backed [`SavedVideoIndex`] store with atomic persistence, rollback on
/// write failure, and strict Private Session suppression (never creates parent
/// directories or files while private).
#[derive(Debug)]
pub struct SavedVideoStore {
    path: PathBuf,
    index: SavedVideoIndex,
    /// Saved videos that could not be written down yet. They join the next write.
    pending: BTreeMap<String, serde_json::Value>,
}

impl SavedVideoStore {
    /// Open an existing index if present without creating any directories or files. One that cannot
    /// be read or understood gives an empty list and stays where it is.
    #[must_use]
    pub fn open_path(path: PathBuf) -> Self {
        let index = match read_saved_videos(&path) {
            Ok(Found::Known((index, _))) => index,
            _ => SavedVideoIndex::default(),
        };
        Self {
            path,
            index,
            pending: BTreeMap::new(),
        }
    }

    #[must_use]
    pub fn saved_path(&self, original_url: &str) -> Option<&Path> {
        self.index.saved_path(original_url)
    }

    /// Persist a completed URL-to-path mapping when neither edge of the job was
    /// private. Returns `Ok(true)` when persisted, `Ok(false)` when suppressed
    /// by Private Session, and leaves the in-memory index as it was on write failure. The mapping
    /// is then written with the next one.
    pub fn record_completed(
        &mut self,
        saved: &SavedVideo,
        saved_at_unix: i64,
        private_at_start: bool,
        private_at_completion: bool,
    ) -> io::Result<bool> {
        if !should_persist_saved_mapping(private_at_start, private_at_completion) {
            return Ok(false);
        }
        let record = serde_json::to_value(SavedVideoRecord {
            path: saved.path.clone(),
            saved_at_unix,
        })
        .map_err(io::Error::other)?;
        self.pending.insert(saved.original_url.clone(), record);

        // The file as it is now: another player may have added to it, and it may be readable
        // again. What this player does not know in it stays.
        let mut document = match read_saved_videos(&self.path)? {
            Found::Known((_, document)) => document,
            Found::Newer => return Err(viewer_file::written_by_a_newer_player()),
            found @ (Found::Missing | Found::Damaged) => {
                if matches!(found, Found::Damaged) {
                    viewer_file::keep_copy(&self.path)?;
                }
                serde_json::to_value(&self.index).map_err(io::Error::other)?
            }
        };
        for (url, record) in &self.pending {
            let there = &mut document["videos"][url.as_str()];
            // Another player may have saved the same video after an earlier one of these.
            if *url == saved.original_url
                || there["saved_at_unix"].as_i64() <= record["saved_at_unix"].as_i64()
            {
                *there = record.clone();
            }
        }
        self.write(&document)?;
        self.index = known_saved_videos(&document);
        self.pending.clear();
        Ok(true)
    }

    fn write(&self, document: &serde_json::Value) -> io::Result<()> {
        let parent = self
            .path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)?;
        let json = serde_json::to_vec_pretty(document).map_err(io::Error::other)?;
        let mut temp = tempfile::Builder::new()
            .prefix(".saved-videos-")
            .suffix(".tmp")
            .tempfile_in(parent)?;
        temp.as_file_mut().write_all(&json)?;
        temp.as_file_mut().flush()?;
        temp.as_file().sync_all()?;
        temp.persist(&self.path).map_err(|err| err.error)?;
        Ok(())
    }
}

/// The list at `path`: the videos this player knows, and all of the document.
fn read_saved_videos(path: &Path) -> io::Result<Found<(SavedVideoIndex, serde_json::Value)>> {
    viewer_file::read(path, |bytes| {
        let Ok(document) = serde_json::from_slice::<serde_json::Value>(bytes) else {
            return Found::Damaged;
        };
        match document["version"].as_u64() {
            Some(version) if version > SAVED_VIDEO_INDEX_VERSION.into() => Found::Newer,
            Some(1..) if document["videos"].is_object() || document["videos"].is_null() => {
                Found::Known((known_saved_videos(&document), document))
            }
            _ => Found::Damaged,
        }
    })
}

/// The videos of a list, without a record that makes no sense here.
fn known_saved_videos(document: &serde_json::Value) -> SavedVideoIndex {
    let mut index = SavedVideoIndex::default();
    for (url, record) in document["videos"].as_object().into_iter().flatten() {
        if let Ok(record) = serde_json::from_value(record.clone()) {
            index.videos.insert(url.clone(), record);
        }
    }
    index
}

/// Kind of Save-owned staging artifact tracked for post-crash recovery.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SaveStagingKind {
    /// Sibling `.partial` file created by [`export_saved_video_with_journal`].
    CopyPartialFile,
    /// Sibling `.ok-player-save-download-*` temp directory created for explicit Save downloads.
    DownloadTempDir,
}

/// Ownership and liveness record for one active explicit Save staging artifact.
///
/// Only non-Private sessions persist records; Private Session paths are never
/// written to disk.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SaveStagingRecord {
    pub staging_path: PathBuf,
    pub kind: SaveStagingKind,
    pub target_file_name: String,
    pub owner_pid: u32,
    /// When the owner was started, where the system says so. Tells it from a later process
    /// with the same id. Records of older versions have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_started: Option<u64>,
    pub created_at_unix: i64,
}

/// Bounded versioned manifest of active explicit Save staging artifacts.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SaveStagingManifest {
    pub version: u32,
    #[serde(default)]
    pub entries: Vec<SaveStagingRecord>,
}

impl Default for SaveStagingManifest {
    fn default() -> Self {
        Self {
            version: SAVE_STAGING_MANIFEST_VERSION,
            entries: Vec::new(),
        }
    }
}

impl SaveStagingManifest {
    #[must_use]
    pub fn load(raw: &str) -> Option<Self> {
        let manifest: Self = serde_json::from_str(raw).ok()?;
        (manifest.version == SAVE_STAGING_MANIFEST_VERSION).then_some(manifest)
    }
}

/// Result of checking whether a recorded owner PID is still running.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProcessLiveness {
    Alive {
        /// When the process that has this id now was started. `None` where the system does not
        /// say; the id alone counts there.
        started: Option<u64>,
    },
    Dead,
    Unknown,
}

/// Summary of one bounded startup recovery pass.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SaveStagingRecoveryReport {
    pub removed: Vec<PathBuf>,
    pub kept_active: Vec<PathBuf>,
    pub skipped_invalid: Vec<PathBuf>,
    pub already_missing: Vec<PathBuf>,
}

/// Default OS liveness probe for a recorded `owner_pid`.
///
/// Conservative on uncertainty: returns `Alive` on `EPERM` and `Unknown` when
/// the platform cannot probe or the PID is out of range.
#[must_use]
pub fn default_process_liveness(pid: u32) -> ProcessLiveness {
    if pid == 0 {
        return ProcessLiveness::Unknown;
    }
    #[cfg(unix)]
    {
        const ALIVE: ProcessLiveness = ProcessLiveness::Alive { started: None };
        let Ok(raw_pid) = libc::pid_t::try_from(pid) else {
            return ProcessLiveness::Unknown;
        };
        if raw_pid <= 0 {
            return ProcessLiveness::Unknown;
        }
        // SAFETY: `raw_pid > 0` and signal 0 only checks process existence.
        let rc = unsafe { libc::kill(raw_pid, 0) };
        if rc == 0 {
            return ALIVE;
        }
        match io::Error::last_os_error().raw_os_error() {
            Some(libc::ESRCH) => ProcessLiveness::Dead,
            Some(libc::EPERM) => ALIVE,
            _ => ProcessLiveness::Unknown,
        }
    }
    #[cfg(windows)]
    {
        windows_process_liveness(pid)
    }
    #[cfg(not(any(unix, windows)))]
    {
        ProcessLiveness::Unknown
    }
}

#[cfg(windows)]
fn windows_process_liveness(pid: u32) -> ProcessLiveness {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_INVALID_PARAMETER, FILETIME, STILL_ACTIVE,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    const NEVER: FILETIME = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    // SAFETY: plain values; the handle is checked and closed below.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        // The system's answer for an id that no process has.
        return if io::Error::last_os_error().raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32)
        {
            ProcessLiveness::Dead
        } else {
            ProcessLiveness::Unknown
        };
    }
    let mut exit_code = 0_u32;
    let (mut created, mut exited, mut kernel, mut user) = (NEVER, NEVER, NEVER, NEVER);
    // SAFETY: `process` is an open handle, and every pointer is to a live local.
    let (has_code, has_times) = unsafe {
        let answers = (
            GetExitCodeProcess(process, &mut exit_code) != 0,
            GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) != 0,
        );
        CloseHandle(process);
        answers
    };
    // An id stays taken after the end while somebody still has a handle.
    if has_code && exit_code != STILL_ACTIVE as u32 {
        return ProcessLiveness::Dead;
    }
    if !has_times {
        return ProcessLiveness::Unknown;
    }
    ProcessLiveness::Alive {
        started: Some((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime)),
    }
}

/// When this process was started, as [`default_process_liveness`] tells it.
fn own_start() -> Option<u64> {
    match default_process_liveness(std::process::id()) {
        ProcessLiveness::Alive { started } => started,
        ProcessLiveness::Dead | ProcessLiveness::Unknown => None,
    }
}

/// Whether nobody works on a recorded artifact any more. In doubt it has to be a day old.
fn is_orphan(record: &SaveStagingRecord, owner: ProcessLiveness, now_unix: i64) -> bool {
    match (owner, record.owner_started) {
        (ProcessLiveness::Dead, _) => true,
        (ProcessLiveness::Alive { started: None }, _) => false,
        // Windows gives an id out again soon, so another process may have it by now.
        (ProcessLiveness::Alive { started: Some(now) }, Some(then)) => now != then,
        (ProcessLiveness::Alive { started: Some(_) }, None) | (ProcessLiveness::Unknown, _) => {
            now_unix.saturating_sub(record.created_at_unix) >= UNKNOWN_LIVENESS_STALE_SECS
        }
    }
}

fn is_plain_file_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
}

/// Verify that `record` names a strictly Save-owned staging artifact path,
/// never a final user file, relative path, or parent-directory traversal.
#[must_use]
pub fn is_valid_staging_record(record: &SaveStagingRecord) -> bool {
    if !record.staging_path.is_absolute() {
        return false;
    }
    if record
        .staging_path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return false;
    }
    let Some(file_name) = record.staging_path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    match record.kind {
        SaveStagingKind::CopyPartialFile => {
            if !is_plain_file_name(&record.target_file_name) {
                return false;
            }
            let expected_prefix = staging_prefix(Path::new(&record.target_file_name));
            file_name.starts_with(&expected_prefix)
                && file_name.ends_with(".partial")
                && file_name.len() > expected_prefix.len() + ".partial".len()
        }
        SaveStagingKind::DownloadTempDir => {
            file_name.starts_with(SAVE_DOWNLOAD_STAGING_PREFIX)
                && file_name.len() > SAVE_DOWNLOAD_STAGING_PREFIX.len()
        }
    }
}

/// Thread-safe, file-backed journal of active explicit Save staging artifacts.
///
/// Only non-Private sessions register entries here. Startup recovery inspects
/// only exact paths recorded in this manifest — never scanning user folders.
#[derive(Debug)]
pub struct SaveStagingJournal {
    path: PathBuf,
    lock: Mutex<()>,
}

impl SaveStagingJournal {
    /// Open a journal at `path` without creating any directories or files.
    #[must_use]
    pub fn open_path(path: PathBuf) -> Self {
        Self {
            path,
            lock: Mutex::new(()),
        }
    }

    pub fn register_copy_partial(&self, staging_path: &Path, target: &Path) -> io::Result<()> {
        let target_file_name = target
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("")
            .to_owned();
        self.register_record(SaveStagingRecord {
            staging_path: staging_path.to_path_buf(),
            kind: SaveStagingKind::CopyPartialFile,
            target_file_name,
            owner_pid: std::process::id(),
            owner_started: own_start(),
            created_at_unix: unix_now_i64(),
        })
    }

    pub fn register_download_dir(&self, staging_path: &Path, target: &Path) -> io::Result<()> {
        let target_file_name = target
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("")
            .to_owned();
        self.register_record(SaveStagingRecord {
            staging_path: staging_path.to_path_buf(),
            kind: SaveStagingKind::DownloadTempDir,
            target_file_name,
            owner_pid: std::process::id(),
            owner_started: own_start(),
            created_at_unix: unix_now_i64(),
        })
    }

    pub fn register_record(&self, record: SaveStagingRecord) -> io::Result<()> {
        if !is_valid_staging_record(&record) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid save staging record",
            ));
        }
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut manifest = self.load_manifest_unlocked().unwrap_or_default();
        manifest
            .entries
            .retain(|entry| entry.staging_path != record.staging_path);
        if manifest.entries.len() >= MAX_SAVE_STAGING_RECORDS {
            let excess = manifest.entries.len() + 1 - MAX_SAVE_STAGING_RECORDS;
            manifest.entries.drain(0..excess);
        }
        manifest.entries.push(record);
        self.save_manifest_unlocked(&manifest)
    }

    pub fn unregister(&self, staging_path: &Path) -> io::Result<()> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut manifest) = self.load_manifest_unlocked() else {
            return Ok(());
        };
        let before = manifest.entries.len();
        manifest
            .entries
            .retain(|entry| entry.staging_path != staging_path);
        if manifest.entries.len() == before {
            return Ok(());
        }
        if manifest.entries.is_empty() {
            match fs::remove_file(&self.path) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(err),
            }
        } else {
            self.save_manifest_unlocked(&manifest)
        }
    }

    /// Run bounded startup recovery using the current wall clock and OS PID probe.
    pub fn recover_orphaned(&self) -> SaveStagingRecoveryReport {
        self.recover_orphaned_with(unix_now_i64(), default_process_liveness)
    }

    /// Run bounded recovery with explicit clock and PID liveness probe.
    pub fn recover_orphaned_with(
        &self,
        now_unix: i64,
        liveness: impl Fn(u32) -> ProcessLiveness,
    ) -> SaveStagingRecoveryReport {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut report = SaveStagingRecoveryReport::default();
        let Some(manifest) = self.load_manifest_unlocked() else {
            return report;
        };
        if manifest.entries.is_empty() {
            let _ = fs::remove_file(&self.path);
            return report;
        }

        let mut remaining = Vec::new();
        for (idx, record) in manifest.entries.into_iter().enumerate() {
            if idx >= MAX_SAVE_STAGING_RECORDS {
                remaining.push(record);
                continue;
            }
            if !is_valid_staging_record(&record) {
                report.skipped_invalid.push(record.staging_path);
                continue;
            }

            let meta = match fs::symlink_metadata(&record.staging_path) {
                Ok(meta) => meta,
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    report.already_missing.push(record.staging_path);
                    continue;
                }
                Err(_) => {
                    report.skipped_invalid.push(record.staging_path);
                    continue;
                }
            };

            let file_type = meta.file_type();
            if file_type.is_symlink() {
                report.skipped_invalid.push(record.staging_path);
                continue;
            }
            let type_matches = match record.kind {
                SaveStagingKind::CopyPartialFile => file_type.is_file(),
                SaveStagingKind::DownloadTempDir => file_type.is_dir(),
            };
            if !type_matches {
                report.skipped_invalid.push(record.staging_path);
                continue;
            }

            if !is_orphan(&record, liveness(record.owner_pid), now_unix) {
                report.kept_active.push(record.staging_path.clone());
                remaining.push(record);
                continue;
            }

            let remove_result = match record.kind {
                SaveStagingKind::CopyPartialFile => fs::remove_file(&record.staging_path),
                SaveStagingKind::DownloadTempDir => fs::remove_dir_all(&record.staging_path),
            };
            match remove_result {
                Ok(()) => report.removed.push(record.staging_path),
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    report.already_missing.push(record.staging_path);
                }
                Err(_) => {
                    report.skipped_invalid.push(record.staging_path);
                }
            }
        }

        if remaining.is_empty() {
            let _ = fs::remove_file(&self.path);
        } else {
            let _ = self.save_manifest_unlocked(&SaveStagingManifest {
                version: SAVE_STAGING_MANIFEST_VERSION,
                entries: remaining,
            });
        }
        report
    }

    fn load_manifest_unlocked(&self) -> Option<SaveStagingManifest> {
        let raw = fs::read_to_string(&self.path).ok()?;
        SaveStagingManifest::load(&raw)
    }

    fn save_manifest_unlocked(&self, manifest: &SaveStagingManifest) -> io::Result<()> {
        let parent = self
            .path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)?;
        let json = serde_json::to_vec_pretty(manifest).map_err(io::Error::other)?;
        let mut temp = tempfile::Builder::new()
            .prefix(".save-staging-")
            .suffix(".tmp")
            .tempfile_in(parent)?;
        temp.as_file_mut().write_all(&json)?;
        temp.as_file_mut().flush()?;
        temp.as_file().sync_all()?;
        temp.persist(&self.path).map_err(|err| err.error)?;
        Ok(())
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

    #[test]
    fn an_address_with_a_password_or_a_token_is_recognized() {
        for url in [
            "https://viewer:secret@example.test/film",
            "https://viewer@example.test/film",
            "https://example.test/film?access_token=abc",
            "https://example.test/film?a=1&X-Amz-Signature=abc",
            "https://example.test/film?api%5Fkey=abc",
            "https://example.test/film?api%255Fkey=abc",
            "https://example.test/film#token=abc",
        ] {
            assert!(address_has_credentials(url), "{url}");
        }
        for url in [
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://example.test/@channel/film?page=2&lang=en",
            "https://example.test/film.mp4",
        ] {
            assert!(!address_has_credentials(url), "{url}");
        }
    }

    fn partials(parent: &Path) -> Vec<PathBuf> {
        fs::read_dir(parent)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.ends_with(".partial"))
            })
            .collect()
    }

    #[test]
    fn completed_copy_is_independent_of_cache_source_and_records_original_url() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("cache-ready.webm");
        let target = root.path().join("chosen.webm");
        let payload = vec![0x5a; COPY_CHUNK_BYTES + 31];
        fs::write(&source, &payload).unwrap();
        let original_url = "https://video.example.test/watch/794";
        let request = SaveExportRequest::new(original_url, &source, &target);
        let mut progress = Vec::new();

        let saved = export_saved_video(request, &SaveExportCancellation::default(), |sample| {
            progress.push(sample)
        })
        .unwrap();
        fs::remove_file(&source).unwrap();

        assert_eq!(fs::read(&target).unwrap(), payload);
        assert_eq!(saved.original_url, original_url);
        assert_eq!(saved.path, target);
        assert_eq!(saved.bytes, (COPY_CHUNK_BYTES + 31) as u64);
        assert_eq!(progress.first().unwrap().copied_bytes, 0);
        assert_eq!(progress.last().unwrap().fraction(), 1.0);

        let mut index = SavedVideoIndex::default();
        index.record(&saved, 1_700_000_794);
        let json = serde_json::to_string_pretty(&index).unwrap();
        let loaded = SavedVideoIndex::load(&json).unwrap();
        assert_eq!(loaded.saved_path(original_url), Some(target.as_path()));
        assert!(!loaded.videos.contains_key(target.to_str().unwrap()));
    }

    #[test]
    fn cancellation_removes_only_the_jobs_private_staging_file() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("cache-ready.mkv");
        let target = root.path().join("chosen.mkv");
        let unrelated = root.path().join(".chosen.mkv.other.partial");
        fs::write(&source, vec![7; COPY_CHUNK_BYTES * 2]).unwrap();
        fs::write(&unrelated, b"keep me").unwrap();
        let cancellation = SaveExportCancellation::default();
        let cancel_from_progress = cancellation.clone();

        let result = export_saved_video(
            SaveExportRequest::new("https://example.test/video", &source, &target),
            &cancellation,
            move |sample| {
                if sample.copied_bytes > 0 {
                    cancel_from_progress.cancel();
                }
            },
        );

        assert!(matches!(result, Err(SaveExportError::Cancelled)));
        assert!(!target.exists());
        assert_eq!(fs::read(&unrelated).unwrap(), b"keep me");
        assert_eq!(partials(root.path()), vec![unrelated]);
        assert!(source.exists());
    }

    #[test]
    fn existing_destination_is_never_replaced_or_removed() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("cache.mp4");
        let target = root.path().join("movie.mp4");
        fs::write(&source, b"new video").unwrap();
        fs::write(&target, b"original file").unwrap();

        let result = export_saved_video(
            SaveExportRequest::new("https://example.test/video", &source, &target),
            &SaveExportCancellation::default(),
            |_| {},
        );

        assert!(matches!(result, Err(SaveExportError::DestinationExists)));
        assert_eq!(fs::read(&target).unwrap(), b"original file");
        assert!(partials(root.path()).is_empty());
    }

    #[test]
    fn destination_appearing_after_copy_wins_without_being_replaced() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("cache.mp4");
        let target = root.path().join("movie.mp4");
        fs::write(&source, b"new video").unwrap();
        let racing_target = target.clone();

        let result = export_saved_video(
            SaveExportRequest::new("https://example.test/video", &source, &target),
            &SaveExportCancellation::default(),
            move |sample| {
                if sample.total_bytes > 0
                    && sample.copied_bytes == sample.total_bytes
                    && !racing_target.exists()
                {
                    fs::write(&racing_target, b"racing file").unwrap();
                }
            },
        );

        assert!(matches!(result, Err(SaveExportError::DestinationExists)));
        assert_eq!(fs::read(&target).unwrap(), b"racing file");
        assert!(partials(root.path()).is_empty());
        assert!(source.exists());
    }

    #[test]
    fn source_directory_is_rejected_without_touching_other_files() {
        let root = tempfile::tempdir().unwrap();
        let source_directory = root.path().join("not-media");
        let target = root.path().join("movie.mkv");
        let unrelated = root.path().join("notes.txt");
        fs::create_dir(&source_directory).unwrap();
        fs::write(&unrelated, b"keep me").unwrap();

        let result = export_saved_video(
            SaveExportRequest::new("https://example.test/video", &source_directory, &target),
            &SaveExportCancellation::default(),
            |_| {},
        );

        // Windows does not even open a folder as a file.
        assert!(
            matches!(result, Err(SaveExportError::SourceNotFile))
                || cfg!(windows) && matches!(result, Err(SaveExportError::SourceOpen(_)))
        );
        assert!(!target.exists());
        assert_eq!(fs::read(&unrelated).unwrap(), b"keep me");
        assert!(partials(root.path()).is_empty());
    }

    #[test]
    fn copy_read_failure_cleans_owned_staging_and_keeps_unrelated_files() {
        struct FailingReader {
            delivered_first_chunk: bool,
        }

        impl Read for FailingReader {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                if self.delivered_first_chunk {
                    return Err(io::Error::other("injected read failure"));
                }
                self.delivered_first_chunk = true;
                buffer[..4].copy_from_slice(b"data");
                Ok(4)
            }
        }

        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("movie.webm");
        let unrelated = root.path().join("notes.txt");
        fs::write(&unrelated, b"keep me").unwrap();
        let mut reader = FailingReader {
            delivered_first_chunk: false,
        };
        let mut ignore_progress = |_| {};

        let result = export_from_reader(
            SaveExportRequest::new("https://example.test/video", "pinned.webm", &target),
            &mut reader,
            8,
            &SaveExportCancellation::default(),
            None,
            &mut ignore_progress,
        );

        assert!(matches!(result, Err(SaveExportError::SourceRead(_))));
        assert!(!target.exists());
        assert_eq!(fs::read(&unrelated).unwrap(), b"keep me");
        assert!(partials(root.path()).is_empty());
    }

    #[test]
    fn saved_index_rejects_unknown_versions() {
        assert!(SavedVideoIndex::load(r#"{"version":99,"videos":{}}"#).is_none());
    }

    #[test]
    fn suggested_filename_keeps_one_matching_extension() {
        assert_eq!(suggested_filename("clip.mp4", "mp4"), "clip.mp4");
        assert_eq!(suggested_filename("Clip.MP4", ".mp4"), "Clip.mp4");
        assert_eq!(suggested_filename("Trip .mkv", "MKV"), "Trip.mkv");
        // A different suffix belongs to the title.
        assert_eq!(suggested_filename("clip.mp4", "mkv"), "clip.mp4.mkv");
        assert_eq!(
            suggested_filename("Release v1.2", "mp4"),
            "Release v1.2.mp4"
        );
        assert_eq!(suggested_filename("notmp4", "mp4"), "notmp4.mp4");
        // A title that is only the extension keeps it as its name.
        assert_eq!(suggested_filename(".mp4", "mp4"), "mp4.mp4");
        assert_eq!(suggested_filename("a.mp4", "mp4"), "a.mp4");
        assert_eq!(suggested_filename("видео.webm", "webm"), "видео.webm");
        assert_eq!(suggested_filename("ж.webm", "mp4"), "ж.webm.mp4");
        assert_eq!(suggested_filename("clip.mp4", ""), "clip.mp4");
    }

    #[test]
    fn picker_cancel_and_failure_authorize_no_save_work() {
        let snapshot = SaveVideoSnapshot {
            original_url: "https://example.test/video".to_owned(),
            title: "Video".to_owned(),
            format_selector: None,
            private_at_start: false,
            media: SaveMediaPlan::DownloadMatroska,
        };

        assert_eq!(
            decide_after_picker(snapshot.clone(), SavePickerOutcome::Cancelled),
            SavePickerDecision::NoWork
        );
        assert_eq!(
            decide_after_picker(
                snapshot,
                SavePickerOutcome::Failed("portal unavailable".to_owned())
            ),
            SavePickerDecision::PickerFailed("portal unavailable".to_owned())
        );
    }

    #[test]
    fn ready_cache_is_exported_without_authorizing_a_download() {
        let snapshot = SaveVideoSnapshot {
            original_url: "https://example.test/video".to_owned(),
            title: "A / B".to_owned(),
            format_selector: Some("best[height<=1080]".to_owned()),
            private_at_start: false,
            media: SaveMediaPlan::ReadyCache {
                source: PathBuf::from("/cache/ready.webm"),
                extension: "WEBM".to_owned(),
            },
        };
        assert_eq!(snapshot.suggested_filename(), "A B.webm");

        assert_eq!(
            decide_after_picker(
                snapshot,
                SavePickerOutcome::Selected(PathBuf::from("/videos/chosen.WeBm"))
            ),
            SavePickerDecision::ExportReady {
                request: SaveExportRequest::new(
                    "https://example.test/video",
                    "/cache/ready.webm",
                    "/videos/chosen.WeBm"
                ),
                private_at_start: false
            }
        );
    }

    #[test]
    fn uncached_save_requests_matroska_only_after_picker_accepts() {
        let snapshot = SaveVideoSnapshot {
            original_url: "https://example.test/video".to_owned(),
            title: "Public: video?".to_owned(),
            format_selector: Some("bestvideo*+bestaudio/best".to_owned()),
            private_at_start: true,
            media: SaveMediaPlan::DownloadMatroska,
        };
        assert_eq!(snapshot.suggested_filename(), "Public video.mkv");

        assert_eq!(
            decide_after_picker(
                snapshot,
                SavePickerOutcome::Selected(PathBuf::from("/videos/public.mkv"))
            ),
            SavePickerDecision::DownloadReady {
                original_url: "https://example.test/video".to_owned(),
                target: PathBuf::from("/videos/public.mkv"),
                format_selector: Some("bestvideo*+bestaudio/best".to_owned()),
                private_at_start: true
            }
        );
    }

    #[test]
    fn picker_extension_must_match_the_finalized_container() {
        let snapshot = SaveVideoSnapshot {
            original_url: "https://example.test/video".to_owned(),
            title: "Video".to_owned(),
            format_selector: None,
            private_at_start: false,
            media: SaveMediaPlan::DownloadMatroska,
        };

        assert_eq!(
            decide_after_picker(
                snapshot,
                SavePickerOutcome::Selected(PathBuf::from("/videos/not-really.mp4"))
            ),
            SavePickerDecision::ExtensionMismatch {
                target: PathBuf::from("/videos/not-really.mp4"),
                required_extension: "mkv".to_owned()
            }
        );
    }

    #[test]
    fn privacy_at_either_job_edge_suppresses_only_saved_path_metadata() {
        assert!(should_persist_saved_mapping(false, false));
        assert!(!should_persist_saved_mapping(true, false));
        assert!(!should_persist_saved_mapping(false, true));
        assert!(!should_persist_saved_mapping(true, true));
    }

    #[test]
    fn progress_stages_and_title_precedence_are_honest() {
        assert_eq!(
            save_video_title(None, Some("Current title".into()), Some("Old title".into())),
            "Current title"
        );
        assert_eq!(
            save_video_title(
                Some("Selected row".into()),
                Some("Current".into()),
                Some("Stored".into())
            ),
            "Selected row"
        );
        assert_eq!(
            save_video_title(None, Some("   ".into()), None),
            "Online video"
        );
        assert_eq!(
            SaveProgressStage::Downloading { percent: Some(37) }.label(),
            "Downloading video… 37%"
        );
        assert_eq!(
            SaveProgressStage::Finalizing.label(),
            "Finalizing video and audio…"
        );
        assert_eq!(
            SaveProgressStage::Copying { fraction: 0.625 }.label(),
            "Copying to destination… 62%"
        );
        assert_eq!(SaveProgressStage::Canceling.fraction(), None);
    }

    #[test]
    fn saved_video_store_persists_atomically_rolls_back_and_honors_privacy() {
        let root = tempfile::tempdir().unwrap();
        let state_path = root.path().join("state/saved-videos.json");
        let url = "https://example.test/watch/946";
        let saved = SavedVideo {
            original_url: url.to_owned(),
            path: root.path().join("chosen/video.mkv"),
            bytes: 128,
        };

        let mut store = SavedVideoStore::open_path(state_path.clone());
        assert!(!state_path.exists());
        assert!(
            !store
                .record_completed(&saved, 1_700_000_001, true, false)
                .unwrap()
        );
        assert!(
            !store
                .record_completed(&saved, 1_700_000_002, false, true)
                .unwrap()
        );
        assert!(!state_path.exists());
        assert_eq!(store.saved_path(url), None);

        assert!(
            store
                .record_completed(&saved, 1_700_000_003, false, false)
                .unwrap()
        );
        // The next save puts a new file in place and never writes into the old one, which
        // a crash would leave half written.
        let old = root.path().join("old.json");
        fs::hard_link(&state_path, &old).unwrap();
        let before = fs::read(&old).unwrap();
        store
            .record_completed(&saved, 1_700_000_004, false, false)
            .unwrap();
        assert_ne!(fs::read(&state_path).unwrap(), before);
        assert_eq!(fs::read(&old).unwrap(), before);

        let reopened = SavedVideoStore::open_path(state_path);
        assert_eq!(reopened.saved_path(url), Some(saved.path.as_path()));
        assert_eq!(reopened.saved_path(saved.path.to_str().unwrap()), None);

        let blocked = root.path().join("not-a-dir");
        fs::write(&blocked, b"blocker").unwrap();
        let mut failing = SavedVideoStore::open_path(blocked.join("saved-videos.json"));
        assert!(failing.record_completed(&saved, 1, false, false).is_err());
        assert_eq!(failing.saved_path(url), None);
    }

    fn a_saved_video(name: &str) -> SavedVideo {
        SavedVideo {
            original_url: format!("https://example.test/{name}"),
            path: PathBuf::from(format!("/videos/{name}.mkv")),
            bytes: 128,
        }
    }

    #[test]
    fn a_damaged_list_of_saved_videos_is_copied_before_it_is_replaced() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("saved-videos.json");
        fs::write(&path, "{ half").unwrap();
        let mut store = SavedVideoStore::open_path(path.clone());
        let saved = a_saved_video("new");
        let files = || fs::read_dir(root.path()).unwrap().count();

        assert!(!store.record_completed(&saved, 1, true, true).unwrap());
        assert_eq!(files(), 1, "a private session leaves nothing");
        assert!(store.record_completed(&saved, 1, false, false).unwrap());

        assert_eq!(files(), 2);
        let copy = fs::read_dir(root.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|file| *file != path)
            .unwrap();
        assert_eq!(fs::read_to_string(copy).unwrap(), "{ half");
        let reopened = SavedVideoStore::open_path(path);
        assert!(reopened.saved_path(&saved.original_url).is_some());
    }

    #[test]
    fn videos_saved_while_the_list_cannot_be_read_join_it_later() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("saved-videos.json");
        fs::create_dir(&path).unwrap(); // no user can read a folder as a file
        let mut store = SavedVideoStore::open_path(path.clone());
        let (first, second) = (a_saved_video("first"), a_saved_video("second"));
        let again = a_saved_video("again");
        assert!(store.record_completed(&first, 1, false, false).is_err());
        assert!(store.record_completed(&again, 1, false, false).is_err());
        assert!(path.is_dir());

        fs::remove_dir(&path).unwrap();
        let old = serde_json::json!({
            "version": 1,
            "later": true,
            "videos": {
                "https://example.test/old":
                    { "path": "/videos/old.mkv", "saved_at_unix": 7, "size": 5 },
                "https://example.test/odd": { "disc": 2 },
                // Saved by another player since.
                "https://example.test/again":
                    { "path": "/elsewhere/again.mkv", "saved_at_unix": 9 },
            },
        });
        fs::write(&path, old.to_string()).unwrap();
        assert!(store.record_completed(&second, 2, false, false).unwrap());

        let list: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let mut expected = old;
        expected["videos"][&first.original_url] =
            serde_json::json!({ "path": first.path, "saved_at_unix": 1 });
        expected["videos"][&second.original_url] =
            serde_json::json!({ "path": second.path, "saved_at_unix": 2 });
        assert_eq!(list, expected);
        assert!(store.saved_path("https://example.test/old").is_some());
        assert!(store.saved_path(&first.original_url).is_some());

        // The video saved now counts, whatever the clock said before.
        assert!(store.record_completed(&again, 3, false, false).unwrap());
        assert_eq!(
            store.saved_path(&again.original_url),
            Some(again.path.as_path())
        );
    }

    #[test]
    fn a_list_of_saved_videos_of_a_newer_player_stays_as_it_is() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("saved-videos.json");
        let newer = r#"{"version":2,"videos":{},"discs":[1]}"#;
        fs::write(&path, newer).unwrap();
        let mut store = SavedVideoStore::open_path(path.clone());
        let saved = a_saved_video("new");
        assert!(store.record_completed(&saved, 1, false, false).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), newer);
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    fn dead_os_pid() -> u32 {
        let mut child = std::process::Command::new("true")
            .spawn()
            .expect("spawning `true` to obtain a reaped dead PID");
        let pid = child.id();
        let _ = child.wait();
        assert_eq!(default_process_liveness(pid), ProcessLiveness::Dead);
        pid
    }

    #[test]
    fn staging_journal_recovers_only_orphaned_copy_and_download_artifacts() {
        let root = tempfile::tempdir().unwrap();
        let state_dir = root.path().join("state");
        let dest_dir = root.path().join("videos");
        fs::create_dir_all(&dest_dir).unwrap();

        let orphan_copy = dest_dir.join(".movie.mkv.ok-player-orphan1.partial");
        fs::write(&orphan_copy, b"partial copy bytes").unwrap();

        let orphan_download_dir = dest_dir.join(".ok-player-save-download-orphan2");
        fs::create_dir_all(&orphan_download_dir).unwrap();
        fs::write(orphan_download_dir.join("media.mkv.part"), b"partial dl").unwrap();

        // User-owned final files and unrelated siblings that must NEVER be touched.
        let final_file = dest_dir.join("movie.mkv");
        fs::write(&final_file, b"user final video").unwrap();
        let sibling_note = dest_dir.join("notes.txt");
        fs::write(&sibling_note, b"user notes").unwrap();
        let unrelated_partial = dest_dir.join(".movie.mkv.other.partial");
        fs::write(&unrelated_partial, b"other tool partial").unwrap();
        let untracked_okp_partial = dest_dir.join(".other.mkv.ok-player-untracked.partial");
        fs::write(&untracked_okp_partial, b"not in manifest").unwrap();

        // Wrong-type entries with staging-like names.
        let dir_named_like_partial = dest_dir.join(".movie.mkv.ok-player-isdir.partial");
        fs::create_dir_all(&dir_named_like_partial).unwrap();
        let file_named_like_dl_dir = dest_dir.join(".ok-player-save-download-isfile");
        fs::write(&file_named_like_dl_dir, b"not a dir").unwrap();

        // Symlinks masquerading as Save-owned staging artifacts.
        let symlink_target_file = dest_dir.join("important.mkv");
        fs::write(&symlink_target_file, b"keep important").unwrap();
        let symlink_target_dir = dest_dir.join("user-folder");
        fs::create_dir_all(&symlink_target_dir).unwrap();
        fs::write(symlink_target_dir.join("keep.txt"), b"keep folder").unwrap();

        #[cfg(unix)]
        let (symlink_copy, symlink_dl) = {
            let sym_copy = dest_dir.join(".movie.mkv.ok-player-sym1.partial");
            std::os::unix::fs::symlink(&symlink_target_file, &sym_copy).unwrap();
            let sym_dl = dest_dir.join(".ok-player-save-download-sym2");
            std::os::unix::fs::symlink(&symlink_target_dir, &sym_dl).unwrap();
            (sym_copy, sym_dl)
        };

        #[cfg(unix)]
        let dead_pid = dead_os_pid();
        #[cfg(not(unix))]
        let dead_pid = 999_999_u32;

        #[cfg_attr(not(unix), expect(unused_mut))]
        let mut entries = vec![
            SaveStagingRecord {
                staging_path: orphan_copy.clone(),
                kind: SaveStagingKind::CopyPartialFile,
                target_file_name: "movie.mkv".to_owned(),
                owner_pid: dead_pid,
                owner_started: None,
                created_at_unix: 1_700_000_000,
            },
            SaveStagingRecord {
                staging_path: orphan_download_dir.clone(),
                kind: SaveStagingKind::DownloadTempDir,
                target_file_name: "movie.mkv".to_owned(),
                owner_pid: dead_pid,
                owner_started: None,
                created_at_unix: 1_700_000_000,
            },
            // Tampered record pointing directly at user-owned final file.
            SaveStagingRecord {
                staging_path: final_file.clone(),
                kind: SaveStagingKind::CopyPartialFile,
                target_file_name: "movie.mkv".to_owned(),
                owner_pid: dead_pid,
                owner_started: None,
                created_at_unix: 1_700_000_000,
            },
            // Tampered wrong-type records.
            SaveStagingRecord {
                staging_path: dir_named_like_partial.clone(),
                kind: SaveStagingKind::CopyPartialFile,
                target_file_name: "movie.mkv".to_owned(),
                owner_pid: dead_pid,
                owner_started: None,
                created_at_unix: 1_700_000_000,
            },
            SaveStagingRecord {
                staging_path: file_named_like_dl_dir.clone(),
                kind: SaveStagingKind::DownloadTempDir,
                target_file_name: "movie.mkv".to_owned(),
                owner_pid: dead_pid,
                owner_started: None,
                created_at_unix: 1_700_000_000,
            },
            // Tampered parent-traversal path.
            SaveStagingRecord {
                staging_path: dest_dir
                    .join("sub")
                    .join("..")
                    .join(".movie.mkv.ok-player-trav.partial"),
                kind: SaveStagingKind::CopyPartialFile,
                target_file_name: "movie.mkv".to_owned(),
                owner_pid: dead_pid,
                owner_started: None,
                created_at_unix: 1_700_000_000,
            },
        ];

        #[cfg(unix)]
        {
            entries.push(SaveStagingRecord {
                staging_path: symlink_copy.clone(),
                kind: SaveStagingKind::CopyPartialFile,
                target_file_name: "movie.mkv".to_owned(),
                owner_pid: dead_pid,
                owner_started: None,
                created_at_unix: 1_700_000_000,
            });
            entries.push(SaveStagingRecord {
                staging_path: symlink_dl.clone(),
                kind: SaveStagingKind::DownloadTempDir,
                target_file_name: "movie.mkv".to_owned(),
                owner_pid: dead_pid,
                owner_started: None,
                created_at_unix: 1_700_000_000,
            });
        }

        let journal_path = state_dir.join(SAVE_STAGING_MANIFEST_FILENAME);
        fs::create_dir_all(&state_dir).unwrap();
        let manifest = SaveStagingManifest {
            version: SAVE_STAGING_MANIFEST_VERSION,
            entries,
        };
        fs::write(&journal_path, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();

        let journal = SaveStagingJournal::open_path(journal_path.clone());
        #[cfg(unix)]
        let report = journal.recover_orphaned();
        #[cfg(not(unix))]
        let report = journal.recover_orphaned_with(1_700_000_100, |_| ProcessLiveness::Dead);

        assert_eq!(
            report.removed,
            vec![orphan_copy.clone(), orphan_download_dir.clone()]
        );
        assert!(!orphan_copy.exists());
        assert!(!orphan_download_dir.exists());

        // All user-owned files, siblings, wrong-type entries, and symlinks must be preserved.
        assert_eq!(fs::read(&final_file).unwrap(), b"user final video");
        assert_eq!(fs::read(&sibling_note).unwrap(), b"user notes");
        assert_eq!(fs::read(&unrelated_partial).unwrap(), b"other tool partial");
        assert_eq!(
            fs::read(&untracked_okp_partial).unwrap(),
            b"not in manifest"
        );
        assert!(dir_named_like_partial.is_dir());
        assert_eq!(fs::read(&file_named_like_dl_dir).unwrap(), b"not a dir");
        assert_eq!(fs::read(&symlink_target_file).unwrap(), b"keep important");
        assert_eq!(
            fs::read(symlink_target_dir.join("keep.txt")).unwrap(),
            b"keep folder"
        );
        #[cfg(unix)]
        {
            assert!(
                fs::symlink_metadata(&symlink_copy)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            assert!(
                fs::symlink_metadata(&symlink_dl)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
        }

        // Manifest is removed once all entries are resolved.
        assert!(!journal_path.exists());
    }

    #[test]
    fn a_name_as_long_as_a_name_can_be_is_saved_and_its_staging_file_is_recognized() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source.mkv");
        fs::write(&source, b"film").unwrap();
        let journal = SaveStagingJournal::open_path(root.path().join("state.json"));
        for stem in [
            "x".repeat(226),
            "x".repeat(236),
            "x".repeat(251),
            "я".repeat(125),
        ] {
            let target = root.path().join(format!("{stem}.mkv"));
            let mut registered = 0;
            export_saved_video_with_journal(
                SaveExportRequest::new("https://example.test/film", &source, &target),
                &SaveExportCancellation::default(),
                Some(&journal),
                |_| registered = journal.load_manifest_unlocked().unwrap().entries.len(),
            )
            .unwrap();
            assert_eq!(registered, 1);
            assert_eq!(fs::read(&target).unwrap(), b"film");
            assert_eq!(partials(root.path()), Vec::<PathBuf>::new());
        }
    }

    #[test]
    fn a_long_windows_path_gets_the_form_without_a_limit() {
        for (path, extended) in [
            (r"C:\Videos\film.mkv", r"\\?\C:\Videos\film.mkv"),
            (r"\\nas\films\film.mkv", r"\\?\UNC\nas\films\film.mkv"),
            (r"\\?\C:\film.mkv", r"\\?\C:\film.mkv"),
            (r"\\.\C:\film.mkv", r"\\.\C:\film.mkv"),
        ] {
            assert_eq!(extended_length(path), extended);
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_path_just_below_the_windows_limit_is_saved() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source.mkv");
        fs::write(&source, b"film").unwrap();
        let folder = root
            .path()
            .join("f".repeat(200 - root.path().as_os_str().len()));
        fs::create_dir(&folder).unwrap();
        for length in 230..=259 {
            let stem = "x".repeat(length - folder.as_os_str().len() - ".mkv".len() - 1);
            let target = folder.join(format!("{stem}.mkv"));
            assert_eq!(target.as_os_str().len(), length);
            let saved = export_saved_video(
                SaveExportRequest::new("https://example.test/film", &source, &target),
                &SaveExportCancellation::default(),
                |_| {},
            )
            .unwrap();
            assert_eq!(saved.path, target);
            assert_eq!(fs::read(&target).unwrap(), b"film");
        }
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 30);
    }

    /// One fresh record of process 4242, started at `recorded`. Whether it is removed when
    /// `owner` is what the system says about that process.
    fn removes(recorded: Option<u64>, owner: ProcessLiveness) -> bool {
        let root = tempfile::tempdir().unwrap();
        let staging = root.path().join(".film.mkv.ok-player-abc123.partial");
        fs::write(&staging, b"part").unwrap();
        let journal = SaveStagingJournal::open_path(root.path().join("state.json"));
        journal
            .register_record(SaveStagingRecord {
                staging_path: staging.clone(),
                kind: SaveStagingKind::CopyPartialFile,
                target_file_name: "film.mkv".to_owned(),
                owner_pid: 4242,
                owner_started: recorded,
                created_at_unix: 1_700_000_000,
            })
            .unwrap();
        journal.recover_orphaned_with(1_700_000_060, |_| owner);
        !staging.exists()
    }

    #[test]
    fn a_later_process_with_the_same_id_is_not_the_owner() {
        let started = |at| ProcessLiveness::Alive { started: Some(at) };
        assert!(removes(Some(100), started(200)));
        assert!(!removes(Some(100), started(100)));
        assert!(!removes(None, started(200))); // of an older version: not known, so it waits a day
        assert!(!removes(None, ProcessLiveness::Alive { started: None }));
        assert!(removes(Some(100), ProcessLiveness::Dead));
    }

    #[cfg(windows)]
    #[test]
    fn windows_tells_a_running_process_from_an_ended_one() {
        let mut child = std::process::Command::new("cmd")
            .args(["/c", "exit 0"])
            .spawn()
            .unwrap();
        child.wait().unwrap();
        // `child` still has a handle, so the id is not free yet.
        assert_eq!(default_process_liveness(child.id()), ProcessLiveness::Dead);
        assert!(own_start().is_some_and(|started| started > 0));
        assert_eq!(own_start(), own_start());
    }

    #[test]
    fn staging_journal_preserves_live_pid_and_uses_age_fallback_when_liveness_unknown() {
        let root = tempfile::tempdir().unwrap();
        let dest_dir = root.path().join("videos");
        fs::create_dir_all(&dest_dir).unwrap();
        let journal_path = root
            .path()
            .join("state")
            .join(SAVE_STAGING_MANIFEST_FILENAME);
        let journal = SaveStagingJournal::open_path(journal_path.clone());

        let live_staging = dest_dir.join(".live.mkv.ok-player-abc123.partial");
        fs::write(&live_staging, b"in progress").unwrap();
        journal
            .register_copy_partial(&live_staging, &dest_dir.join("live.mkv"))
            .unwrap();

        let report = journal.recover_orphaned();
        assert!(report.removed.is_empty());
        assert_eq!(report.kept_active, vec![live_staging.clone()]);
        assert_eq!(fs::read(&live_staging).unwrap(), b"in progress");
        assert!(journal_path.exists());

        // Unknown liveness: recent artifact is preserved, stale (>= 24h) artifact is removed.
        let young_unknown = dest_dir.join(".young.mkv.ok-player-u1.partial");
        let stale_unknown = dest_dir.join(".stale.mkv.ok-player-u2.partial");
        fs::write(&young_unknown, b"young").unwrap();
        fs::write(&stale_unknown, b"stale").unwrap();
        let now = 1_700_100_000_i64;
        journal
            .register_record(SaveStagingRecord {
                staging_path: young_unknown.clone(),
                kind: SaveStagingKind::CopyPartialFile,
                target_file_name: "young.mkv".to_owned(),
                owner_pid: 4242,
                owner_started: None,
                created_at_unix: now - 60,
            })
            .unwrap();
        journal
            .register_record(SaveStagingRecord {
                staging_path: stale_unknown.clone(),
                kind: SaveStagingKind::CopyPartialFile,
                target_file_name: "stale.mkv".to_owned(),
                owner_pid: 4243,
                owner_started: None,
                created_at_unix: now - UNKNOWN_LIVENESS_STALE_SECS - 1,
            })
            .unwrap();

        let report2 = journal.recover_orphaned_with(now, |pid| {
            if pid == std::process::id() {
                ProcessLiveness::Alive { started: None }
            } else {
                ProcessLiveness::Unknown
            }
        });
        assert_eq!(report2.removed, vec![stale_unknown.clone()]);
        assert!(!stale_unknown.exists());
        assert!(live_staging.exists());
        assert!(young_unknown.exists());
    }

    #[test]
    fn export_with_journal_tracks_active_staging_and_cleans_manifest_on_finish_and_cancel() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source.mkv");
        let target = root.path().join("saved.mkv");
        let journal_path = root
            .path()
            .join("state")
            .join(SAVE_STAGING_MANIFEST_FILENAME);
        fs::write(&source, vec![0x33; COPY_CHUNK_BYTES * 2]).unwrap();

        let journal = SaveStagingJournal::open_path(journal_path.clone());
        let saw_manifest_during_copy = Arc::new(AtomicBool::new(false));
        let saw_flag = Arc::clone(&saw_manifest_during_copy);
        let check_path = journal_path.clone();

        let saved = export_saved_video_with_journal(
            SaveExportRequest::new("https://example.test/watch/820", &source, &target),
            &SaveExportCancellation::default(),
            Some(&journal),
            move |progress| {
                if progress.copied_bytes > 0 && check_path.exists() {
                    saw_flag.store(true, Ordering::Release);
                }
            },
        )
        .unwrap();
        assert_eq!(saved.path, target);
        assert!(saw_manifest_during_copy.load(Ordering::Acquire));
        assert!(
            !journal_path.exists(),
            "manifest must be cleared after normal save completion"
        );

        // Cancellation also removes both the partial file and the manifest entry.
        let target2 = root.path().join("cancelled.mkv");
        let cancellation = SaveExportCancellation::default();
        let cancel_trigger = cancellation.clone();
        let err = export_saved_video_with_journal(
            SaveExportRequest::new("https://example.test/watch/820b", &source, &target2),
            &cancellation,
            Some(&journal),
            move |progress| {
                if progress.copied_bytes > 0 {
                    cancel_trigger.cancel();
                }
            },
        )
        .unwrap_err();
        assert!(matches!(err, SaveExportError::Cancelled));
        assert!(!target2.exists());
        assert!(partials(root.path()).is_empty());
        assert!(!journal_path.exists());
    }

    #[test]
    fn staging_journal_ignores_corrupt_manifest_and_bounds_recovery_work() {
        let root = tempfile::tempdir().unwrap();
        let journal_path = root
            .path()
            .join("state")
            .join(SAVE_STAGING_MANIFEST_FILENAME);
        fs::create_dir_all(journal_path.parent().unwrap()).unwrap();
        fs::write(&journal_path, b"{not valid json").unwrap();

        let journal = SaveStagingJournal::open_path(journal_path.clone());
        let report = journal.recover_orphaned();
        assert_eq!(report, SaveStagingRecoveryReport::default());

        // Bounded recovery: when more than MAX_SAVE_STAGING_RECORDS exist, one pass
        // processes at most MAX_SAVE_STAGING_RECORDS and retains the remainder.
        let dest_dir = root.path().join("many");
        fs::create_dir_all(&dest_dir).unwrap();
        let mut entries = Vec::new();
        for i in 0..(MAX_SAVE_STAGING_RECORDS + 3) {
            let p = dest_dir.join(format!(".clip.mkv.ok-player-{i:04}.partial"));
            fs::write(&p, b"x").unwrap();
            entries.push(SaveStagingRecord {
                staging_path: p,
                kind: SaveStagingKind::CopyPartialFile,
                target_file_name: "clip.mkv".to_owned(),
                owner_pid: 999_999,
                owner_started: None,
                created_at_unix: 1_700_000_000,
            });
        }
        let manifest = SaveStagingManifest {
            version: SAVE_STAGING_MANIFEST_VERSION,
            entries,
        };
        fs::write(&journal_path, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();

        let pass1 = journal.recover_orphaned_with(1_700_000_100, |_| ProcessLiveness::Dead);
        assert_eq!(pass1.removed.len(), MAX_SAVE_STAGING_RECORDS);
        assert!(journal_path.exists());

        let pass2 = journal.recover_orphaned_with(1_700_000_100, |_| ProcessLiveness::Dead);
        assert_eq!(pass2.removed.len(), 3);
        assert!(!journal_path.exists());
    }
}
