//! Complete, bounded replay files keyed by the original page URL.
//!
//! Only a successful native download can be promoted. Pins protect files used by
//! playback or export; filenames and partial directories remain cache-owned.
//!
//! A download that is still running can already play from disk when the rule of
//! [`ReplayCacheStaging::partial_copy`] allows it; it stays in staging until promoted.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::media_download::{
    DownloadJobId, DownloadTarget, DownloadedMedia, validate_public_http_url,
};
use crate::replay_handoff::{
    CachedMediaMetadata, ContainerVerifyError, FileRevision,
    compute_content_fingerprint_and_revision_cancellable, durations_compatible,
    file_revision_from_metadata, is_transient_verify_io_error, open_regular_nofollow,
    verify_media_container_detailed,
};
use crate::url_resolver;
use crate::youtube_access::youtube_video_id;

pub const DEFAULT_REPLAY_CACHE_CAPACITY_BYTES: u64 = 5 * 1024 * 1024 * 1024;
pub const MIN_REPLAY_CACHE_CAPACITY_BYTES: u64 = 1;
pub const MAX_REPLAY_CACHE_CAPACITY_BYTES: u64 = 50 * 1024 * 1024 * 1024;

const MAX_QUARANTINED_RECORDS: usize = 256;

const GIB: u64 = 1024 * 1024 * 1024;
const MIB: u64 = 1024 * 1024;
const KIB: u64 = 1024;

/// A selectable replay-cache capacity preset for Settings → Integration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayCacheLimitOption {
    pub bytes: u64,
    pub label: String,
}

/// Standard capacity presets offered by Settings → Integration.
#[must_use]
pub fn replay_cache_limit_options() -> Vec<ReplayCacheLimitOption> {
    [1, 2, 5, 10]
        .into_iter()
        .map(|gib| ReplayCacheLimitOption {
            bytes: gib * GIB,
            label: format!("{gib} GiB"),
        })
        .collect()
}

/// Deterministic human-readable byte size formatting shared across shells.
#[must_use]
pub fn format_byte_size(bytes: u64) -> String {
    if bytes >= GIB {
        if bytes.is_multiple_of(GIB) {
            format!("{} GiB", bytes / GIB)
        } else {
            format!("{:.1} GiB", bytes as f64 / GIB as f64)
        }
    } else if bytes >= MIB {
        if bytes.is_multiple_of(MIB) {
            format!("{} MiB", bytes / MIB)
        } else {
            format!("{:.1} MiB", bytes as f64 / MIB as f64)
        }
    } else if bytes >= KIB {
        if bytes.is_multiple_of(KIB) {
            format!("{} KiB", bytes / KIB)
        } else {
            format!("{:.1} KiB", bytes as f64 / KIB as f64)
        }
    } else {
        format!("{bytes} B")
    }
}

/// Point-in-time storage and pin accounting for a replay cache.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayCacheStats {
    pub entry_count: u64,
    pub pinned_count: u64,
    pub used_bytes: u64,
    pub staged_bytes: u64,
    pub capacity_bytes: u64,
}

/// Monotonic version identity of one committed replay file, used to scope
/// persistent quarantine tombstones without blocking newer re-downloads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct QuarantineVersion {
    pub generation: u64,
    pub bytes: u64,
    pub modified_ns: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompanionTrackRecord {
    pub file: String,
    pub extension: String,
    pub byte_len: u64,
    pub modified_ns: u64,
    pub content_fingerprint: String,
    pub file_revision: FileRevision,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompanionTracks {
    pub video: CompanionTrackRecord,
    pub audio: CompanionTrackRecord,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedCompanionTrack {
    pub path: PathBuf,
    pub extension: String,
    pub byte_len: u64,
    pub content_fingerprint: String,
    pub file_revision: FileRevision,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedCompanionTracks {
    pub video: StagedCompanionTrack,
    pub audio: StagedCompanionTrack,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinnedCompanionTrack {
    pub path: PathBuf,
    pub byte_len: u64,
    pub content_fingerprint: String,
    pub file_revision: FileRevision,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinnedCompanionTracks {
    pub video: PinnedCompanionTrack,
    pub audio: PinnedCompanionTrack,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Entry {
    file: String,
    extension: String,
    byte_len: u64,
    modified_ns: u64,
    last_used: i64,
    #[serde(default)]
    generation: u64,
    #[serde(default)]
    format_selector: Option<String>,
    #[serde(default)]
    content_fingerprint: Option<String>,
    #[serde(default)]
    media_meta: Option<CachedMediaMetadata>,
    #[serde(default)]
    quarantined: bool,
    #[serde(default)]
    file_revision: Option<FileRevision>,
    #[serde(default)]
    companion_tracks: Option<CompanionTracks>,
    #[serde(default)]
    public_download: bool,
}

impl Entry {
    fn version(&self) -> QuarantineVersion {
        QuarantineVersion {
            generation: self.generation,
            bytes: self.byte_len,
            modified_ns: self.modified_ns,
        }
    }

    fn total_bytes(&self) -> u64 {
        let companion_bytes = self
            .companion_tracks
            .as_ref()
            .map_or(0, |c| c.video.byte_len.saturating_add(c.audio.byte_len));
        self.byte_len.saturating_add(companion_bytes)
    }

    fn all_files(&self) -> Vec<&str> {
        let mut files = Vec::with_capacity(if self.companion_tracks.is_some() {
            3
        } else {
            1
        });
        files.push(self.file.as_str());
        if let Some(companions) = &self.companion_tracks {
            files.push(companions.video.file.as_str());
            files.push(companions.audio.file.as_str());
        }
        files
    }

    fn has_valid_file_names(&self) -> bool {
        valid_name(&self.file)
            && self.companion_tracks.as_ref().is_none_or(|c| {
                valid_name(&c.video.file)
                    && valid_name(&c.audio.file)
                    && c.video.file != self.file
                    && c.audio.file != self.file
                    && c.video.file != c.audio.file
            })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct QuarantinedRecord {
    canonical_source_key: String,
    #[serde(default)]
    format_selector: Option<String>,
    version: QuarantineVersion,
    #[serde(default)]
    quarantined_at_unix: i64,
    #[serde(default)]
    reason: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Index {
    version: u32,
    entries: BTreeMap<String, Entry>,
    #[serde(default)]
    next_generation: u64,
    #[serde(default)]
    quarantined: Vec<QuarantinedRecord>,
}

impl Default for Index {
    fn default() -> Self {
        Self {
            version: 1,
            entries: BTreeMap::new(),
            next_generation: 0,
            quarantined: Vec::new(),
        }
    }
}

struct Inner {
    root: PathBuf,
    capacity: u64,
    index: Index,
    pins: BTreeMap<String, usize>,
    retired_quarantined_files: BTreeSet<String>,
}

#[derive(Clone)]
pub struct ReplayCache {
    inner: Arc<Mutex<Inner>>,
}

pub struct ReplayCachePin {
    inner: Arc<Mutex<Inner>>,
    file: String,
    extra_files: Vec<String>,
    released: bool,
}

impl ReplayCachePin {
    fn release_under_lock(&mut self, inner: &mut Inner) {
        if self.released {
            return;
        }
        self.released = true;
        let mut zeroed_files = Vec::new();
        for name in std::iter::once(&self.file).chain(self.extra_files.iter()) {
            if let Some(count) = inner.pins.get_mut(name) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    inner.pins.remove(name);
                    zeroed_files.push(name.clone());
                }
            }
        }
        if zeroed_files.is_empty() {
            return;
        }
        let doomed_keys: Vec<String> = inner
            .index
            .entries
            .iter()
            .filter(|(_, e)| {
                e.quarantined
                    && !is_entry_pinned(inner, e)
                    && e.all_files()
                        .into_iter()
                        .any(|f| zeroed_files.iter().any(|z| z == f))
            })
            .map(|(k, _)| k.clone())
            .collect();
        let retired_files: Vec<String> = zeroed_files
            .iter()
            .filter(|f| inner.retired_quarantined_files.contains(f.as_str()))
            .cloned()
            .collect();
        if !doomed_keys.is_empty() || !retired_files.is_empty() {
            let previous_index = inner.index.clone();
            let mut files_to_remove = Vec::new();
            for key in &doomed_keys {
                if let Some(removed) = inner.index.entries.remove(key) {
                    for f in removed.all_files() {
                        if !files_to_remove.iter().any(|existing| existing == f) {
                            files_to_remove.push(f.to_owned());
                        }
                    }
                }
            }
            if !doomed_keys.is_empty() && persist(inner).is_err() {
                inner.index = previous_index;
                return;
            }
            for retired in retired_files {
                inner.retired_quarantined_files.remove(&retired);
                if !files_to_remove.iter().any(|existing| existing == &retired) {
                    files_to_remove.push(retired);
                }
            }
            for file in files_to_remove {
                let _ = fs::remove_file(inner.root.join("files").join(file));
            }
        }
    }
}

impl fmt::Debug for ReplayCachePin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReplayCachePin")
            .field("file", &self.file)
            .field("extra_files", &self.extra_files)
            .field("released", &self.released)
            .finish()
    }
}

impl Drop for ReplayCachePin {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        let inner_arc = Arc::clone(&self.inner);
        let mut inner = inner_arc.lock().unwrap_or_else(|e| e.into_inner());
        self.release_under_lock(&mut inner);
    }
}

pub struct AcquiredReplay {
    pub source_url: String,
    pub path: PathBuf,
    pub extension: String,
    pub byte_len: u64,
    pub public_download: bool,
    pub pin: ReplayCachePin,
}

pub struct VerifiedReplay {
    pub acquired: AcquiredReplay,
    pub metadata: Option<CachedMediaMetadata>,
    pub content_fingerprint: Option<String>,
}

/// O(1) pinned replay cache candidate ready for off-lock full-file integrity
/// verification and player pre-probing without holding the cache mutex.
#[derive(Debug)]
pub struct PinnedReplayCandidate {
    pub entry_key: String,
    pub canonical_source_key: String,
    pub path: PathBuf,
    pub extension: String,
    pub format_selector: Option<String>,
    pub bytes: u64,
    pub modified_ns: u64,
    pub file_revision: FileRevision,
    pub version: QuarantineVersion,
    pub content_fingerprint: Option<String>,
    pub metadata: Option<CachedMediaMetadata>,
    pub public_download: bool,
    pub companion_tracks: Option<PinnedCompanionTracks>,
    pub pin: ReplayCachePin,
}

impl PinnedReplayCandidate {
    /// Return the version key identifying this committed cache entry.
    #[must_use]
    pub fn version(&self) -> QuarantineVersion {
        self.version
    }

    /// Convert an already-verified candidate into [`VerifiedReplay`] while
    /// retaining its active [`ReplayCachePin`].
    #[must_use]
    pub fn into_verified(self) -> VerifiedReplay {
        VerifiedReplay {
            acquired: AcquiredReplay {
                source_url: self.entry_key,
                path: self.path,
                extension: self.extension,
                byte_len: self.bytes,
                public_download: self.public_download,
                pin: self.pin,
            },
            metadata: self.metadata,
            content_fingerprint: self.content_fingerprint,
        }
    }
}

/// Outcome of verifying a pinned replay candidate outside the cache mutex.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayIntegrityVerdict {
    Verified,
    Cancelled,
    CorruptOrInvalid(String),
    TransientIo(String),
}

fn validate_candidate_metadata_policy(
    entry_key: &str,
    canonical_source_key: &str,
    content_fingerprint: Option<&str>,
    metadata: Option<&CachedMediaMetadata>,
) -> Result<(), &'static str> {
    let expected_youtube_id =
        youtube_video_id(entry_key).or_else(|| youtube_video_id(canonical_source_key));
    if let Some(expected_id) = expected_youtube_id {
        if content_fingerprint.is_none_or(|fp| fp.is_empty()) {
            return Err("YouTube cached replay is missing content fingerprint");
        }
        let Some(meta) = metadata else {
            return Err("YouTube cached replay is missing metadata");
        };
        if !meta.container_verified {
            return Err("YouTube cached replay container is not verified");
        }
        if meta.video_id.as_deref() != Some(expected_id.as_str()) {
            return Err("YouTube cached replay video_id mismatch");
        }
        if meta.availability.as_deref() != Some("public") {
            return Err("YouTube cached replay availability is not public");
        }
        let Some(verified_ms) = meta.verified_duration_ms.filter(|&ms| ms > 0) else {
            return Err("YouTube cached replay is missing verified duration");
        };
        if let Some(declared_ms) = meta.duration_ms.filter(|&ms| ms > 0)
            && !durations_compatible(declared_ms as f64 / 1000.0, verified_ms as f64 / 1000.0)
        {
            return Err("YouTube cached replay verified duration mismatches declared duration");
        }
        if meta.has_video != Some(true) && meta.has_audio != Some(true) {
            return Err("YouTube cached replay has no verified audio or video streams");
        }
        if meta.has_audio != Some(false) && meta.audio_tracks.is_empty() {
            return Err("YouTube cached replay is missing verified audio track descriptors");
        }
        return Ok(());
    }

    if let Some(meta) = metadata {
        if let Some(avail) = meta.availability.as_deref()
            && avail != "public"
        {
            return Err("cached replay availability is not public");
        }
        if let (Some(declared_ms), Some(verified_ms)) = (
            meta.duration_ms.filter(|&ms| ms > 0),
            meta.verified_duration_ms.filter(|&ms| ms > 0),
        ) && !durations_compatible(declared_ms as f64 / 1000.0, verified_ms as f64 / 1000.0)
        {
            return Err("cached replay verified duration mismatches declared duration");
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn verify_track_file_integrity(
    path: &Path,
    expected_revision: FileRevision,
    expected_bytes: u64,
    expected_modified_ns: u64,
    expected_fingerprint: Option<&str>,
    require_container_verification: bool,
    label: &str,
    cancelled: &AtomicBool,
) -> Option<ReplayIntegrityVerdict> {
    if cancelled.load(Ordering::Acquire) {
        return Some(ReplayIntegrityVerdict::Cancelled);
    }

    let file = match open_regular_nofollow(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Some(ReplayIntegrityVerdict::CorruptOrInvalid(format!(
                "{label} file is missing"
            )));
        }
        Err(err) if is_transient_verify_io_error(&err) => {
            return Some(ReplayIntegrityVerdict::TransientIo(err.to_string()));
        }
        Err(err) => {
            return Some(ReplayIntegrityVerdict::CorruptOrInvalid(err.to_string()));
        }
    };
    let meta = match file.metadata() {
        Ok(meta) => meta,
        Err(err) if is_transient_verify_io_error(&err) => {
            return Some(ReplayIntegrityVerdict::TransientIo(err.to_string()));
        }
        Err(err) => {
            return Some(ReplayIntegrityVerdict::CorruptOrInvalid(err.to_string()));
        }
    };

    if !meta.file_type().is_file() {
        return Some(ReplayIntegrityVerdict::CorruptOrInvalid(format!(
            "{label} target is not a regular file"
        )));
    }
    if file_revision_from_metadata(&meta) != expected_revision
        || meta.len() != expected_bytes
        || modified_ns(&meta) != expected_modified_ns
    {
        return Some(ReplayIntegrityVerdict::CorruptOrInvalid(format!(
            "{label} file revision changed"
        )));
    }
    drop(file);

    if let Some(expected_fp) = expected_fingerprint {
        if expected_fp.is_empty() {
            return Some(ReplayIntegrityVerdict::CorruptOrInvalid(format!(
                "{label} is missing content fingerprint"
            )));
        }
        match compute_content_fingerprint_and_revision_cancellable(path, cancelled) {
            Ok((actual_fp, read_rev)) => {
                if actual_fp != expected_fp || read_rev != expected_revision {
                    return Some(ReplayIntegrityVerdict::CorruptOrInvalid(format!(
                        "{label} content fingerprint or revision mismatch"
                    )));
                }
            }
            Err(err)
                if err.kind() == io::ErrorKind::Interrupted
                    && cancelled.load(Ordering::Acquire) =>
            {
                return Some(ReplayIntegrityVerdict::Cancelled);
            }
            Err(err) if is_transient_verify_io_error(&err) => {
                return Some(ReplayIntegrityVerdict::TransientIo(err.to_string()));
            }
            Err(err) => {
                return Some(ReplayIntegrityVerdict::CorruptOrInvalid(err.to_string()));
            }
        }
    }

    if cancelled.load(Ordering::Acquire) {
        return Some(ReplayIntegrityVerdict::Cancelled);
    }

    if require_container_verification {
        match verify_media_container_detailed(path) {
            Ok(kind) => {
                if !kind.supports_mid_session_handoff() {
                    return Some(ReplayIntegrityVerdict::CorruptOrInvalid(format!(
                        "{label} container does not support mid-session handoff"
                    )));
                }
            }
            Err(ContainerVerifyError::Io(err))
                if err.kind() == io::ErrorKind::Interrupted
                    && cancelled.load(Ordering::Acquire) =>
            {
                return Some(ReplayIntegrityVerdict::Cancelled);
            }
            Err(ContainerVerifyError::Io(err)) if is_transient_verify_io_error(&err) => {
                return Some(ReplayIntegrityVerdict::TransientIo(err.to_string()));
            }
            Err(ContainerVerifyError::Io(err)) => {
                return Some(ReplayIntegrityVerdict::CorruptOrInvalid(err.to_string()));
            }
            Err(ContainerVerifyError::Structural(err)) => {
                return Some(ReplayIntegrityVerdict::CorruptOrInvalid(err.to_string()));
            }
        }
    }

    None
}

/// Verify a [`PinnedReplayCandidate`] off-lock using non-following open, live
/// descriptor [`FileRevision`], metadata policy checks, full-file streaming
/// SHA-256 (when `content_fingerprint` is present), and structural container
/// parsing (when `metadata.container_verified` is true).
///
/// Distinguishes genuine missing/tampered/corrupt media from cancellation and
/// transient OS/I/O errors so valid entries are never evicted on transient
/// resource or filesystem hiccups.
#[must_use]
pub fn verify_pinned_candidate(
    candidate: &PinnedReplayCandidate,
    cancelled: &AtomicBool,
) -> ReplayIntegrityVerdict {
    if cancelled.load(Ordering::Acquire) {
        return ReplayIntegrityVerdict::Cancelled;
    }

    if let Err(reason) = validate_candidate_metadata_policy(
        &candidate.entry_key,
        &candidate.canonical_source_key,
        candidate.content_fingerprint.as_deref(),
        candidate.metadata.as_ref(),
    ) {
        return ReplayIntegrityVerdict::CorruptOrInvalid(reason.to_owned());
    }

    if let Some(err_verdict) = verify_track_file_integrity(
        &candidate.path,
        candidate.file_revision,
        candidate.bytes,
        candidate.modified_ns,
        candidate.content_fingerprint.as_deref(),
        candidate
            .metadata
            .as_ref()
            .is_some_and(|m| m.container_verified),
        "cached replay",
        cancelled,
    ) {
        return err_verdict;
    }

    if let Some(companions) = &candidate.companion_tracks {
        for (label, track) in [
            ("cached companion video", &companions.video),
            ("cached companion audio", &companions.audio),
        ] {
            if let Some(err_verdict) = verify_track_file_integrity(
                &track.path,
                track.file_revision,
                track.byte_len,
                track.file_revision.modified_ns,
                Some(track.content_fingerprint.as_str()),
                true,
                label,
                cancelled,
            ) {
                return err_verdict;
            }
        }
    }

    if cancelled.load(Ordering::Acquire) {
        return ReplayIntegrityVerdict::Cancelled;
    }

    ReplayIntegrityVerdict::Verified
}

pub struct ReplayCacheStaging {
    root: PathBuf,
    directory: PathBuf,
    source_url: String,
    format_selector: Option<String>,
    max_bytes: u64,
    public_download: bool,
}

impl ReplayCacheStaging {
    pub fn record_public_download(&mut self, public: bool) {
        self.public_download = public;
    }

    pub fn download_target(&self) -> DownloadTarget {
        DownloadTarget {
            staging_directory: self.directory.clone(),
            file_stem: "media".into(),
        }
    }
    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }
}

impl Drop for ReplayCacheStaging {
    fn drop(&mut self) {
        // This path is created exclusively by begin_download; it is never a
        // user-supplied media/save directory.
        if self.directory.parent() == Some(self.root.join("staging").as_path()) {
            let _ = fs::remove_dir_all(&self.directory);
        }
    }
}

pub struct ReplayCacheCommit {
    pub path: PathBuf,
    pub evicted: usize,
}

pub struct ReplayCacheClear {
    pub removed: usize,
    pub retained_pinned: usize,
}

impl ReplayCache {
    pub fn open(root: impl Into<PathBuf>, capacity_bytes: u64) -> io::Result<Self> {
        if capacity_bytes == 0 {
            return Err(invalid("cache capacity is zero"));
        }
        let root = root.into();
        fs::create_dir_all(&root)?;
        let root = fs::canonicalize(root)?;
        set_unix_mode(&root, 0o700)?;
        let files_dir = root.join("files");
        fs::create_dir_all(&files_dir)?;
        set_unix_mode(&files_dir, 0o700)?;
        let staging_dir = root.join("staging");
        fs::create_dir_all(&staging_dir)?;
        set_unix_mode(&staging_dir, 0o700)?;
        let index_path = root.join("index.json");
        let index = match fs::read(&index_path) {
            Ok(bytes) => {
                set_unix_mode(&index_path, 0o600)?;
                serde_json::from_slice::<Index>(&bytes)
                    .ok()
                    .filter(|i| i.version == 1)
                    .unwrap_or_default()
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Index::default(),
            Err(e) => return Err(e),
        };
        let mut inner = Inner {
            root,
            capacity: capacity_bytes,
            index,
            pins: BTreeMap::new(),
            retired_quarantined_files: BTreeSet::new(),
        };
        inner
            .index
            .entries
            .retain(|_, entry| entry.has_valid_file_names());
        let max_gen = max_known_generation(&inner.index);
        if inner.index.next_generation < max_gen {
            inner.index.next_generation = max_gen;
        }
        Ok(Self {
            inner: Arc::new(Mutex::new(inner)),
        })
    }

    pub fn begin_download(
        &self,
        source_url: &str,
        job_id: DownloadJobId,
    ) -> io::Result<ReplayCacheStaging> {
        self.begin_download_for_format(source_url, job_id, None)
    }

    pub fn begin_download_for_format(
        &self,
        source_url: &str,
        job_id: DownloadJobId,
        format_selector: Option<&str>,
    ) -> io::Result<ReplayCacheStaging> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        // Retain completed replays while downloading. One staging job is bounded
        // separately; promotion reclaims oldest unused files before committing.
        let pinned = inner
            .index
            .entries
            .values()
            .filter(|e| is_entry_pinned(&inner, e))
            .map(Entry::total_bytes)
            .sum::<u64>();
        let staged = owned_bytes(&inner.root.join("staging"))?;
        let available = inner.capacity.saturating_sub(pinned).saturating_sub(staged);
        if available == 0 {
            return Err(io::Error::other(
                "cache is full with active or staged files",
            ));
        }
        let key = Sha256::digest(source_url.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let directory = inner.root.join("staging").join(format!(
            "job-{}-{}-{}",
            std::process::id(),
            job_id.0,
            &key[..16]
        ));
        fs::create_dir(&directory)?;
        if let Err(err) = set_unix_mode(&directory, 0o700) {
            let _ = fs::remove_dir_all(&directory);
            return Err(err);
        }
        Ok(ReplayCacheStaging {
            root: inner.root.clone(),
            directory,
            source_url: source_url.into(),
            format_selector: format_selector.map(str::to_owned),
            max_bytes: available,
            public_download: false,
        })
    }

    pub fn complete_download(
        &self,
        staging: ReplayCacheStaging,
        media: DownloadedMedia,
        now_unix: i64,
    ) -> io::Result<ReplayCacheCommit> {
        self.complete_download_with_metadata(staging, media, now_unix, None, None)
    }

    pub fn complete_download_with_metadata(
        &self,
        staging: ReplayCacheStaging,
        media: DownloadedMedia,
        now_unix: i64,
        content_fingerprint: Option<String>,
        media_meta: Option<CachedMediaMetadata>,
    ) -> io::Result<ReplayCacheCommit> {
        self.commit_with_metadata_and_companions(
            staging,
            media,
            now_unix,
            content_fingerprint,
            media_meta,
            None,
        )
    }

    pub fn commit_with_metadata(
        &self,
        staging: ReplayCacheStaging,
        media: DownloadedMedia,
        now_unix: i64,
        content_fingerprint: Option<String>,
        media_meta: Option<CachedMediaMetadata>,
    ) -> io::Result<ReplayCacheCommit> {
        self.commit_with_metadata_and_companions(
            staging,
            media,
            now_unix,
            content_fingerprint,
            media_meta,
            None,
        )
    }

    pub fn commit_with_metadata_and_companions(
        &self,
        staging: ReplayCacheStaging,
        media: DownloadedMedia,
        now_unix: i64,
        content_fingerprint: Option<String>,
        media_meta: Option<CachedMediaMetadata>,
        companions: Option<StagedCompanionTracks>,
    ) -> io::Result<ReplayCacheCommit> {
        media.validate().map_err(|e| invalid(&e.to_string()))?;
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if staging.root != inner.root {
            return Err(invalid("staging belongs to another cache"));
        }
        let metadata = fs::symlink_metadata(&media.path)?;
        if !metadata.file_type().is_file()
            || metadata.len() != media.byte_len
            || metadata.len() > staging.max_bytes
        {
            return Err(invalid("completed media size is invalid"));
        }
        let source = fs::canonicalize(&media.path)?;
        if source.parent() != Some(staging.directory.as_path()) {
            return Err(invalid("completed media is outside staging"));
        }

        let validated_companions = if let Some(staged) = companions {
            let v_source = validate_staged_companion(&staged.video, &staging.directory)?;
            let a_source = validate_staged_companion(&staged.audio, &staging.directory)?;
            if v_source == source || a_source == source || v_source == a_source {
                return Err(invalid("staged companion paths must be distinct"));
            }
            let combined_len = media
                .byte_len
                .saturating_add(staged.video.byte_len)
                .saturating_add(staged.audio.byte_len);
            if combined_len > staging.max_bytes {
                return Err(invalid("completed media size is invalid"));
            }
            Some((staged, v_source, a_source))
        } else {
            None
        };

        let mut eviction_urls = Vec::new();
        let total = owned_bytes(&inner.root.join("files"))?
            .saturating_add(owned_bytes(&inner.root.join("staging"))?);
        let mut required = total.saturating_sub(inner.capacity);
        for url in eviction_order(&inner) {
            if required == 0 {
                break;
            }
            let bytes = inner.index.entries.get(&url).map_or(0, Entry::total_bytes);
            eviction_urls.push(url);
            required = required.saturating_sub(bytes);
        }
        if required != 0 {
            return Err(io::Error::other("cache capacity is exhausted"));
        }
        if let Some(old) = inner.index.entries.get(&staging.source_url)
            && !is_entry_quarantined(&inner, &staging.source_url, old)
            && is_entry_pinned(&inner, old)
        {
            return Err(io::Error::other("existing replay is in use"));
        }

        let stem = staging
            .directory
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let files_dir = inner.root.join("files");
        let name = format!("{stem}.{}", media.extension);
        if !valid_name(&name) {
            return Err(invalid("cache output filename is invalid"));
        }
        let destination = files_dir.join(&name);
        if destination.exists() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "cache output exists",
            ));
        }

        let companion_plan = if let Some((staged, v_source, a_source)) = validated_companions {
            let v_name = format!("{stem}.video.{}", staged.video.extension);
            let a_name = format!("{stem}.audio.{}", staged.audio.extension);
            if !valid_name(&v_name)
                || !valid_name(&a_name)
                || v_name == name
                || a_name == name
                || v_name == a_name
            {
                return Err(invalid("companion output filename is invalid"));
            }
            let v_dest = files_dir.join(&v_name);
            let a_dest = files_dir.join(&a_name);
            if v_dest.exists() || a_dest.exists() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "companion cache output exists",
                ));
            }
            Some((staged, v_source, v_name, v_dest, a_source, a_name, a_dest))
        } else {
            None
        };

        let mut promoted_paths = Vec::new();
        let committed_rev = match promote_staged_file(&source, &destination, &mut promoted_paths) {
            Ok(rev) => rev,
            Err(err) => {
                rollback_promoted_files(promoted_paths);
                return Err(err);
            }
        };

        let companion_records =
            if let Some((staged, v_source, v_name, v_dest, a_source, a_name, a_dest)) =
                companion_plan
            {
                let v_rev = match promote_staged_file(&v_source, &v_dest, &mut promoted_paths) {
                    Ok(rev) if rev == staged.video.file_revision => rev,
                    Ok(_) => {
                        rollback_promoted_files(promoted_paths);
                        return Err(invalid("video companion revision changed during commit"));
                    }
                    Err(err) => {
                        rollback_promoted_files(promoted_paths);
                        return Err(err);
                    }
                };
                let a_rev = match promote_staged_file(&a_source, &a_dest, &mut promoted_paths) {
                    Ok(rev) if rev == staged.audio.file_revision => rev,
                    Ok(_) => {
                        rollback_promoted_files(promoted_paths);
                        return Err(invalid("audio companion revision changed during commit"));
                    }
                    Err(err) => {
                        rollback_promoted_files(promoted_paths);
                        return Err(err);
                    }
                };
                Some(CompanionTracks {
                    video: CompanionTrackRecord {
                        file: v_name,
                        extension: staged.video.extension,
                        byte_len: v_rev.len,
                        modified_ns: v_rev.modified_ns,
                        content_fingerprint: staged.video.content_fingerprint,
                        file_revision: v_rev,
                    },
                    audio: CompanionTrackRecord {
                        file: a_name,
                        extension: staged.audio.extension,
                        byte_len: a_rev.len,
                        modified_ns: a_rev.modified_ns,
                        content_fingerprint: staged.audio.content_fingerprint,
                        file_revision: a_rev,
                    },
                })
            } else {
                None
            };

        let next_gen = inner
            .index
            .next_generation
            .max(max_known_generation(&inner.index))
            .saturating_add(1);
        let entry = Entry {
            file: name,
            extension: media.extension,
            byte_len: committed_rev.len,
            modified_ns: committed_rev.modified_ns,
            last_used: now_unix,
            generation: next_gen,
            format_selector: staging.format_selector.clone(),
            content_fingerprint,
            media_meta,
            quarantined: false,
            file_revision: Some(committed_rev),
            companion_tracks: companion_records,
            public_download: staging.public_download,
        };
        let new_version = entry.version();
        let canonical_key = replay_source_key(&staging.source_url);
        // Persist the complete replacement index before reclaiming old media.
        // A failed promotion must leave previously usable replays intact.
        let previous_index = inner.index.clone();
        inner.index.next_generation = next_gen;
        inner.index.quarantined.retain(|rec| {
            !(rec.canonical_source_key == canonical_key
                && (staging.format_selector.is_none()
                    || rec.format_selector.is_none()
                    || rec.format_selector.as_deref() == staging.format_selector.as_deref())
                && rec.version != new_version)
        });
        let evicted = eviction_urls.len();
        let mut retired = eviction_urls
            .into_iter()
            .filter_map(|url| inner.index.entries.remove(&url))
            .collect::<Vec<_>>();
        if let Some(old) = inner
            .index
            .entries
            .insert(staging.source_url.clone(), entry)
        {
            retired.push(old);
        }
        if let Err(error) = persist(&inner) {
            inner.index = previous_index;
            rollback_promoted_files(promoted_paths);
            return Err(error);
        }
        for old in retired {
            for old_file in old.all_files() {
                if inner.pins.contains_key(old_file) {
                    inner.retired_quarantined_files.insert(old_file.to_owned());
                } else {
                    let _ = fs::remove_file(inner.root.join("files").join(old_file));
                }
            }
        }
        Ok(ReplayCacheCommit {
            path: destination,
            evicted,
        })
    }

    pub fn abandon_download(&self, staging: ReplayCacheStaging) -> io::Result<()> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if staging.root != inner.root {
            return Err(invalid("staging belongs to another cache"));
        }
        drop(staging);
        Ok(())
    }

    /// Acquire an O(1) active [`ReplayCachePin`] for `(source_url, format_selector)`
    /// after verifying entry presence, quarantine status, metadata policy,
    /// format selector, regular-file `lstat`, and [`FileRevision`], without reading
    /// file contents or computing SHA-256 under lock.
    ///
    /// Transient `lstat` I/O errors return `Err` without removing the cache entry.
    pub fn pin_for_verification(
        &self,
        source_url: &str,
        format_selector: Option<&str>,
    ) -> io::Result<Option<PinnedReplayCandidate>> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry_key) = lookup_entry_key(&inner, source_url) else {
            return Ok(None);
        };
        let Some(entry) = inner.index.entries.get(&entry_key).cloned() else {
            return Ok(None);
        };
        if entry.format_selector.as_deref() != format_selector {
            return Ok(None);
        }
        if is_entry_quarantined(&inner, &entry_key, &entry) {
            return Ok(None);
        }
        let canonical_source_key = replay_source_key(&entry_key);
        if validate_candidate_metadata_policy(
            &entry_key,
            &canonical_source_key,
            entry.content_fingerprint.as_deref(),
            entry.media_meta.as_ref(),
        )
        .is_err()
        {
            return Ok(None);
        }
        let files_dir = inner.root.join("files");
        let Some((path, live_rev)) = entry_file_matches_lstat(
            &files_dir,
            &entry.file,
            entry.byte_len,
            entry.modified_ns,
            entry.file_revision,
        )?
        else {
            if !is_entry_pinned(&inner, &entry) {
                remove_entry(&mut inner, &entry_key)?;
                persist(&inner)?;
            }
            return Ok(None);
        };

        let mut extra_files = Vec::new();
        let companion_tracks = if let Some(companions) = &entry.companion_tracks {
            if !entry.has_valid_file_names()
                || companions.video.content_fingerprint.is_empty()
                || companions.audio.content_fingerprint.is_empty()
            {
                if !is_entry_pinned(&inner, &entry) {
                    remove_entry(&mut inner, &entry_key)?;
                    persist(&inner)?;
                }
                return Ok(None);
            }
            let Some((v_path, v_rev)) = entry_file_matches_lstat(
                &files_dir,
                &companions.video.file,
                companions.video.byte_len,
                companions.video.modified_ns,
                Some(companions.video.file_revision),
            )?
            else {
                if !is_entry_pinned(&inner, &entry) {
                    remove_entry(&mut inner, &entry_key)?;
                    persist(&inner)?;
                }
                return Ok(None);
            };
            let Some((a_path, a_rev)) = entry_file_matches_lstat(
                &files_dir,
                &companions.audio.file,
                companions.audio.byte_len,
                companions.audio.modified_ns,
                Some(companions.audio.file_revision),
            )?
            else {
                if !is_entry_pinned(&inner, &entry) {
                    remove_entry(&mut inner, &entry_key)?;
                    persist(&inner)?;
                }
                return Ok(None);
            };
            extra_files.push(companions.video.file.clone());
            extra_files.push(companions.audio.file.clone());
            Some(PinnedCompanionTracks {
                video: PinnedCompanionTrack {
                    path: v_path,
                    byte_len: companions.video.byte_len,
                    content_fingerprint: companions.video.content_fingerprint.clone(),
                    file_revision: v_rev,
                },
                audio: PinnedCompanionTrack {
                    path: a_path,
                    byte_len: companions.audio.byte_len,
                    content_fingerprint: companions.audio.content_fingerprint.clone(),
                    file_revision: a_rev,
                },
            })
        } else {
            None
        };

        let version = entry.version();
        for pinned_file in std::iter::once(&entry.file).chain(extra_files.iter()) {
            *inner.pins.entry(pinned_file.clone()).or_default() += 1;
        }
        Ok(Some(PinnedReplayCandidate {
            entry_key,
            canonical_source_key,
            path,
            extension: entry.extension,
            format_selector: entry.format_selector,
            bytes: entry.byte_len,
            modified_ns: entry.modified_ns,
            file_revision: live_rev,
            version,
            content_fingerprint: entry.content_fingerprint,
            metadata: entry.media_meta,
            public_download: entry.public_download,
            companion_tracks,
            pin: ReplayCachePin {
                inner: Arc::clone(&self.inner),
                file: entry.file,
                extra_files,
                released: false,
            },
        }))
    }

    /// Open a pinned candidate's backing file without following symlinks and
    /// validate its live descriptor [`FileRevision`] against `candidate.file_revision`.
    pub fn open_pinned_for_read(&self, candidate: &PinnedReplayCandidate) -> io::Result<File> {
        {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if candidate.pin.released
                || !inner.pins.contains_key(&candidate.pin.file)
                || candidate
                    .pin
                    .extra_files
                    .iter()
                    .any(|f| !inner.pins.contains_key(f))
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "replay candidate is not pinned",
                ));
            }
            if let Some(entry) = inner.index.entries.get(&candidate.entry_key)
                && is_entry_quarantined(&inner, &candidate.entry_key, entry)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "pinned replay candidate is quarantined",
                ));
            }
        }
        let file = open_regular_nofollow(&candidate.path)?;
        let meta = file.metadata()?;
        if !meta.file_type().is_file()
            || file_revision_from_metadata(&meta) != candidate.file_revision
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "pinned replay file revision mismatch",
            ));
        }
        Ok(file)
    }

    /// O(1) convenience wrapper for [`Self::pin_for_verification`] with `None` format selector.
    pub fn acquire_pinned(&self, source_url: &str) -> io::Result<Option<PinnedReplayCandidate>> {
        self.pin_for_verification(source_url, None)
    }

    /// O(1) convenience wrapper for [`Self::pin_for_verification`].
    pub fn acquire_pinned_for_format(
        &self,
        source_url: &str,
        format_selector: Option<&str>,
    ) -> io::Result<Option<PinnedReplayCandidate>> {
        self.pin_for_verification(source_url, format_selector)
    }

    /// Record LRU `last_used` for a verified [`PinnedReplayCandidate`] and convert
    /// it into [`VerifiedReplay`] while keeping its active cache pin.
    pub fn confirm_verified(
        &self,
        candidate: PinnedReplayCandidate,
        now_unix: i64,
    ) -> io::Result<VerifiedReplay> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        {
            let Some(entry) = inner.index.entries.get(&candidate.entry_key) else {
                return Err(invalid("pinned replay entry is missing from index"));
            };
            if entry.file != candidate.pin.file
                || entry.byte_len != candidate.bytes
                || entry.modified_ns != candidate.modified_ns
                || entry.content_fingerprint != candidate.content_fingerprint
                || entry.version() != candidate.version
                || !companions_match_entry(&entry.companion_tracks, &candidate.companion_tracks)
            {
                return Err(invalid("pinned replay entry changed before confirmation"));
            }
            if entry.quarantined
                || is_quarantined_version_in_index(
                    &inner.index,
                    &candidate.entry_key,
                    entry.format_selector.as_deref(),
                    &entry.version(),
                )
            {
                return Err(invalid("pinned replay entry was quarantined"));
            }
        }
        if let Some(entry) = inner.index.entries.get_mut(&candidate.entry_key) {
            entry.last_used = now_unix;
            if entry.file_revision.is_none() {
                entry.file_revision = Some(candidate.file_revision);
            }
        }
        persist(&inner)?;
        Ok(candidate.into_verified())
    }

    /// Persist a versioned quarantine tombstone (when `permanently_unusable`)
    /// and invalidate only matching `version` entries, deferring file unlink
    /// when another pin still holds the file.
    pub fn quarantine_versioned(
        &self,
        canonical_source_key: &str,
        format_selector: Option<&str>,
        version: QuarantineVersion,
        permanently_unusable: bool,
        reason: &str,
    ) -> io::Result<()> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let _ = quarantine_versioned_locked(
            &mut inner,
            canonical_source_key,
            format_selector,
            Some(version),
            permanently_unusable,
            reason,
            unix_now_i64(),
        )?;
        Ok(())
    }

    /// Check whether `(source_url, format_selector, version)` has a persisted
    /// quarantine tombstone.
    #[must_use]
    pub fn is_quarantined_version(
        &self,
        source_url: &str,
        format_selector: Option<&str>,
        version: &QuarantineVersion,
    ) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        is_quarantined_version_in_index(&inner.index, source_url, format_selector, version)
    }

    /// Release `candidate`'s pin, persistently quarantine `candidate.version()`,
    /// and remove the entry from disk and `index.json` once the final pin drops.
    pub fn invalidate_corrupt_candidate(
        &self,
        mut candidate: PinnedReplayCandidate,
    ) -> io::Result<bool> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let version = candidate.version;
        candidate.pin.release_under_lock(&mut inner);
        quarantine_versioned_locked(
            &mut inner,
            &candidate.entry_key,
            candidate.format_selector.as_deref(),
            Some(version),
            true,
            "corrupt or invalid cached replay",
            unix_now_i64(),
        )
    }

    /// Remove the cached entry for `source_url` only if it is unpinned and still
    /// matches `(expected_fingerprint, expected_bytes, expected_modified_ns)`,
    /// preventing stale off-thread verification from deleting a newer entry.
    pub fn invalidate_entry_if_unchanged(
        &self,
        source_url: &str,
        expected_fingerprint: Option<&str>,
        expected_bytes: u64,
        expected_modified_ns: u64,
    ) -> io::Result<bool> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry_key) = lookup_entry_key(&inner, source_url) else {
            return Ok(false);
        };
        let matches = inner.index.entries.get(&entry_key).is_some_and(|e| {
            e.byte_len == expected_bytes
                && e.modified_ns == expected_modified_ns
                && e.content_fingerprint.as_deref() == expected_fingerprint
                && !is_entry_pinned(&inner, e)
        });
        if !matches {
            return Ok(false);
        }
        let changed = remove_entry(&mut inner, &entry_key)?;
        if changed {
            persist(&inner)?;
        }
        Ok(changed)
    }

    pub fn acquire(&self, source_url: &str, now_unix: i64) -> io::Result<Option<AcquiredReplay>> {
        self.acquire_for_format(source_url, None, now_unix)
    }

    pub fn acquire_for_format(
        &self,
        source_url: &str,
        format_selector: Option<&str>,
        now_unix: i64,
    ) -> io::Result<Option<AcquiredReplay>> {
        Ok(self
            .acquire_verified_for_format(source_url, format_selector, now_unix)?
            .map(|verified| verified.acquired))
    }

    pub fn acquire_verified_for_format(
        &self,
        source_url: &str,
        format_selector: Option<&str>,
        now_unix: i64,
    ) -> io::Result<Option<VerifiedReplay>> {
        self.acquire_verified_with(source_url, format_selector, now_unix, |candidate| {
            verify_pinned_candidate(candidate, &AtomicBool::new(false))
        })
    }

    fn acquire_verified_with(
        &self,
        source_url: &str,
        format_selector: Option<&str>,
        now_unix: i64,
        verify: impl FnOnce(&PinnedReplayCandidate) -> ReplayIntegrityVerdict,
    ) -> io::Result<Option<VerifiedReplay>> {
        let Some(candidate) = self.pin_for_verification(source_url, format_selector)? else {
            return Ok(None);
        };
        match verify(&candidate) {
            ReplayIntegrityVerdict::Verified => {
                self.confirm_verified(candidate, now_unix).map(Some)
            }
            ReplayIntegrityVerdict::CorruptOrInvalid(_) => {
                let _ = self.invalidate_corrupt_candidate(candidate);
                Ok(None)
            }
            ReplayIntegrityVerdict::Cancelled => Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "replay verification cancelled",
            )),
            ReplayIntegrityVerdict::TransientIo(msg) => Err(io::Error::other(msg)),
        }
    }

    pub fn invalidate(&self, source_url: &str) -> io::Result<bool> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner
            .index
            .entries
            .get(source_url)
            .is_some_and(|e| is_entry_pinned(&inner, e))
        {
            return Ok(false);
        }
        let changed = remove_entry(&mut inner, source_url)?;
        if changed {
            persist(&inner)?;
        }
        Ok(changed)
    }

    /// Reclaim only artifacts from terminated owners. The native adapter supplies
    /// process liveness, keeping platform/process APIs out of the cache policy.
    pub fn recover_abandoned(&self, owner_alive: impl Fn(u32) -> bool) -> io::Result<usize> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut removed = 0;
        for directory in ["staging", "files"] {
            for item in fs::read_dir(inner.root.join(directory))? {
                let item = item?;
                let name = item.file_name();
                let Some(name) = name.to_str() else {
                    continue;
                };
                let Some(owner) = artifact_owner(name) else {
                    continue;
                };
                if owner_alive(owner)
                    || (directory == "files"
                        && (inner
                            .index
                            .entries
                            .values()
                            .any(|entry| entry.all_files().contains(&name))
                            || inner.pins.contains_key(name)
                            || inner.retired_quarantined_files.contains(name)))
                {
                    continue;
                }
                if item.file_type()?.is_dir() {
                    fs::remove_dir_all(item.path())?;
                } else {
                    fs::remove_file(item.path())?;
                }
                removed += 1;
            }
        }
        Ok(removed)
    }

    pub fn clear_unpinned(&self) -> io::Result<ReplayCacheClear> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let candidates = eviction_order(&inner);
        let removed = candidates.len();
        for url in candidates {
            remove_entry(&mut inner, &url)?;
        }
        persist(&inner)?;
        Ok(ReplayCacheClear {
            removed,
            retained_pinned: inner.index.entries.len(),
        })
    }

    /// Clear when no film plays from the cache.
    ///
    /// Whatever still pins an entry then is background work that winds down, such as the
    /// check of a copy whose film was just closed. [`Self::clear_unpinned`] would skip that
    /// entry, and nobody would clear it later. It leaves the cache now, and its files go when
    /// the last pin does.
    pub fn clear_all(&self) -> io::Result<ReplayCacheClear> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entries = std::mem::take(&mut inner.index.entries);
        if let Err(error) = persist(&inner) {
            inner.index.entries = entries;
            return Err(error);
        }
        for file in entries.values().flat_map(Entry::all_files) {
            if inner.pins.contains_key(file) {
                inner.retired_quarantined_files.insert(file.to_owned());
            } else {
                let _ = fs::remove_file(inner.root.join("files").join(file));
            }
        }
        Ok(ReplayCacheClear {
            removed: entries.len(),
            retained_pinned: 0,
        })
    }

    /// Configured byte budget for completed cached replays.
    #[must_use]
    pub fn capacity_bytes(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .capacity
    }

    /// Update the byte budget and immediately evict oldest unpinned entries
    /// until retained owned files fit within the new limit.
    pub fn set_capacity(&self, capacity_bytes: u64) -> io::Result<usize> {
        if !(MIN_REPLAY_CACHE_CAPACITY_BYTES..=MAX_REPLAY_CACHE_CAPACITY_BYTES)
            .contains(&capacity_bytes)
        {
            return Err(invalid("cache capacity is out of bounds"));
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.capacity = capacity_bytes;
        let used: u64 = inner
            .index
            .entries
            .values()
            .fold(0_u64, |acc, e| acc.saturating_add(e.total_bytes()));
        let mut required = used.saturating_sub(inner.capacity);
        if required == 0 {
            return Ok(0);
        }
        let mut eviction_urls = Vec::new();
        for url in eviction_order(&inner) {
            if required == 0 {
                break;
            }
            let bytes = inner.index.entries.get(&url).map_or(0, Entry::total_bytes);
            eviction_urls.push(url);
            required = required.saturating_sub(bytes);
        }
        if eviction_urls.is_empty() {
            return Ok(0);
        }
        let previous_index = inner.index.clone();
        let evicted = eviction_urls.len();
        let retired: Vec<Entry> = eviction_urls
            .into_iter()
            .filter_map(|url| inner.index.entries.remove(&url))
            .collect();
        if let Err(error) = persist(&inner) {
            inner.index = previous_index;
            return Err(error);
        }
        for old in retired {
            for old_file in old.all_files() {
                let _ = fs::remove_file(inner.root.join("files").join(old_file));
            }
        }
        Ok(evicted)
    }

    /// Non-mutating check for whether a valid, uncorrupted replay file exists
    /// for `(source_url, format_selector)`.
    #[must_use]
    pub fn contains_for_format(&self, source_url: &str, format_selector: Option<&str>) -> bool {
        self.preview_path(source_url, format_selector).is_some()
    }

    /// Best-effort frame source. Unlike acquisition for playback this does
    /// not update the LRU, pin a file or block Clear. A decoder must tolerate
    /// a cache eviction between lookup and opening the file.
    #[must_use]
    pub fn preview_path(&self, source_url: &str, format_selector: Option<&str>) -> Option<PathBuf> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entry_key = lookup_entry_key(&inner, source_url)?;
        let entry = inner.index.entries.get(&entry_key)?;
        if entry.format_selector.as_deref() != format_selector {
            return None;
        }
        if is_entry_quarantined(&inner, &entry_key, entry) {
            return None;
        }
        let files_dir = inner.root.join("files");
        entry_files_present_on_disk(&files_dir, entry).then(|| files_dir.join(&entry.file))
    }

    /// Current entry counts, pin count, owned bytes on disk, and capacity.
    pub fn stats(&self) -> io::Result<ReplayCacheStats> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let files_dir = inner.root.join("files");
        let mut entry_count = 0_u64;
        let mut used_bytes = 0_u64;
        let mut pinned_count = 0_u64;
        for (entry_key, entry) in &inner.index.entries {
            if is_entry_quarantined(&inner, entry_key, entry) {
                continue;
            }
            if entry_files_present_on_disk(&files_dir, entry) {
                entry_count += 1;
                used_bytes = used_bytes.saturating_add(entry.total_bytes());
                if is_entry_pinned(&inner, entry) {
                    pinned_count += 1;
                }
            }
        }
        let staged_bytes = owned_bytes(&inner.root.join("staging"))?;
        Ok(ReplayCacheStats {
            entry_count,
            pinned_count,
            used_bytes,
            staged_bytes,
            capacity_bytes: inner.capacity,
        })
    }

    /// Pure read-only inspection of a cache directory on disk. Never creates
    /// directories or writes files, so callers can report truthful storage
    /// usage during Private Session or before first open.
    #[must_use]
    pub fn inspect(root: &Path, capacity_bytes: u64) -> ReplayCacheStats {
        let empty = ReplayCacheStats {
            entry_count: 0,
            pinned_count: 0,
            used_bytes: 0,
            staged_bytes: 0,
            capacity_bytes,
        };
        if !root.is_dir() {
            return empty;
        }
        let index = fs::read(root.join("index.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Index>(&bytes).ok())
            .filter(|i| i.version == 1)
            .unwrap_or_default();
        let files_dir = root.join("files");
        let staging_dir = root.join("staging");
        let mut entry_count = 0_u64;
        let mut used_bytes = 0_u64;
        for (entry_key, entry) in &index.entries {
            if entry.quarantined
                || is_quarantined_version_in_index(
                    &index,
                    entry_key,
                    entry.format_selector.as_deref(),
                    &entry.version(),
                )
            {
                continue;
            }
            if entry_files_present_on_disk(&files_dir, entry) {
                entry_count += 1;
                used_bytes = used_bytes.saturating_add(entry.total_bytes());
            }
        }
        let staged_bytes = if staging_dir.is_dir() {
            owned_bytes(&staging_dir).unwrap_or(0)
        } else {
            0
        };
        ReplayCacheStats {
            entry_count,
            pinned_count: 0,
            used_bytes,
            staged_bytes,
            capacity_bytes,
        }
    }
}

/// The address a saved replay of `url` is filed under: every URL shape of one
/// YouTube video (`watch?v=`, `youtu.be/`, `/shorts/`, extra `pp=`/`si=`
/// parameters) becomes `https://www.youtube.com/watch?v=<id>`, so whichever way
/// the video is opened again finds the copy. Any other URL is its own key.
#[must_use]
pub fn replay_source_key(url: &str) -> String {
    match crate::youtube_access::youtube_video_id(url) {
        Some(id) => format!("https://www.youtube.com/watch?v={id}"),
        None => url.to_owned(),
    }
}

/// Whether `url` is eligible for direct HTTP(S) replay caching without `yt-dlp`.
///
/// Accepts public, credential-free `http://` and `https://` media URLs that do
/// not require a page extractor (`yt-dlp`) and are not playlist/adaptive
/// manifests (`.m3u8`, `.m3u`, `.mpd`, `.pls`).
#[must_use]
pub fn is_direct_replay_eligible(url: &str) -> bool {
    if validate_public_http_url(url).is_err() {
        return false;
    }
    if url_resolver::needs_yt_dlp(url) {
        return false;
    }
    !has_manifest_extension(url)
}

fn url_path_extension(url: &str) -> Option<String> {
    let without_fragment = url.split('#').next().unwrap_or(url);
    let without_query = without_fragment
        .split('?')
        .next()
        .unwrap_or(without_fragment);
    let after_scheme = without_query.split_once("://")?.1;
    let path_start = after_scheme.find('/')?;
    let path = &after_scheme[path_start..];
    let segment = path.rsplit('/').next()?;
    let (_, ext) = segment.rsplit_once('.')?;
    let ext = ext.to_ascii_lowercase();
    (!ext.is_empty() && ext.len() <= 16 && ext.bytes().all(|b| b.is_ascii_alphanumeric()))
        .then_some(ext)
}

fn has_manifest_extension(url: &str) -> bool {
    matches!(
        url_path_extension(url).as_deref(),
        Some("m3u8" | "m3u" | "mpd" | "pls" | "ism" | "f4m")
    )
}

/// How much of a partial copy has to sit on disk past the place playback starts.
pub const PARTIAL_COPY_MIN_LEAD_SECONDS: f64 = 10.0;

/// The same for an open that continues a partial copy at its boundary. Every such open
/// is a visible reload, so it is worth making only for a long stretch.
pub const PARTIAL_COPY_CONTINUE_LEAD_SECONDS: f64 = 60.0;

/// The fragment index of a video lies in its first bytes; nothing past this is read.
const PARTIAL_COPY_INDEX_HEAD_BYTES: u64 = 512 * 1024;

/// What one open of a partial copy has to respect: what the platform allows while the
/// downloader still owns the files, and what is known about the video.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PartialCopyRules {
    /// True where a file that somebody holds open cannot be renamed (Windows). The
    /// downloader renames its growing file when it finishes, so a reader there would
    /// break the download: such a platform never opens a partial copy.
    pub reader_blocks_rename: bool,
    /// Seconds that must be on disk past the start position.
    pub min_lead_seconds: f64,
    /// The lead is also at least as long as the last two fragments on disk.
    pub lead_spans_two_fragments: bool,
    /// The duration of the video as its page gave it, when the page did.
    pub page_duration_seconds: Option<f64>,
}

impl PartialCopyRules {
    /// The rules of the platform this build runs on.
    #[must_use]
    pub fn for_this_platform() -> Self {
        Self {
            reader_blocks_rename: cfg!(windows),
            min_lead_seconds: PARTIAL_COPY_MIN_LEAD_SECONDS,
            lead_spans_two_fragments: false,
            page_duration_seconds: None,
        }
    }
}

/// A copy that is still downloading and can already play from disk: the growing video
/// and its finished audio, with the time up to which the video is on disk.
#[derive(Clone, Debug, PartialEq)]
pub struct PartialCopy {
    pub video: PathBuf,
    pub audio: PathBuf,
    pub video_bytes: u64,
    /// Playback from disk is correct up to here and not a frame further.
    pub covered_seconds: f64,
    pub duration_seconds: f64,
    /// The downloader has finished the video and every fragment is on disk.
    pub complete: bool,
}

/// Why a copy that is still downloading does not open from disk. The open then goes to
/// the network exactly as it did before partial copies existed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartialCopyRefusal {
    /// A reader would stop the downloader from renaming its file.
    ReaderBlocksRename,
    /// The staging directory does not hold exactly one video and one audio track.
    NotTwoTracks,
    /// The audio is still downloading: the engine would play the picture in silence.
    AudioIncomplete,
    /// The video carries no fragment index at its start, so nothing says how far it plays.
    NoFragmentIndex,
    /// The index cannot be shown to describe the whole video: it is shorter than the
    /// page says, or nothing says how long the video is while it still grows.
    IndexShorterThanVideo,
    /// The place playback starts is not on disk yet.
    StartNotCovered,
    /// The files could not be read.
    Io,
}

impl fmt::Display for PartialCopyRefusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::ReaderBlocksRename => "a reader would block the downloader's rename",
            Self::NotTwoTracks => "the download is not one video and one audio track",
            Self::AudioIncomplete => "the audio is still downloading",
            Self::NoFragmentIndex => "the video has no fragment index at its start",
            Self::IndexShorterThanVideo => "the fragment index may not cover the whole video",
            Self::StartNotCovered => "the start position is not downloaded yet",
            Self::Io => "the partial copy could not be read",
        })
    }
}

/// How far a fragmented video plays with only its first bytes on disk.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FragmentCoverage {
    pub covered_seconds: f64,
    pub total_seconds: f64,
    /// Every fragment the index names is on disk.
    pub complete: bool,
    /// The duration of the last two fragments on disk.
    pub last_two_seconds: f64,
    /// Where the last fragment the index names ends in the file.
    pub indexed_end: u64,
}

struct IsoBox<'a> {
    kind: [u8; 4],
    payload: &'a [u8],
    /// Offset of the first byte after the box, from the start of the slice walked.
    end: usize,
}

/// The first box of `data` when all of it lies inside `data`.
fn first_iso_box(data: &[u8], offset: usize) -> Option<IsoBox<'_>> {
    let header = data.get(offset..offset.checked_add(8)?)?;
    let size32 = u32::from_be_bytes(header[..4].try_into().ok()?);
    let kind: [u8; 4] = header[4..8].try_into().ok()?;
    let (header_len, size) = match size32 {
        // "To the end of the file" cannot be bounded from a head of the file.
        0 => return None,
        1 => {
            let large = data.get(offset + 8..offset.checked_add(16)?)?;
            (16_usize, u64::from_be_bytes(large.try_into().ok()?))
        }
        size => (8_usize, u64::from(size)),
    };
    let size = usize::try_from(size).ok()?;
    if size < header_len {
        return None;
    }
    let end = offset.checked_add(size)?;
    Some(IsoBox {
        kind,
        payload: data.get(offset + header_len..end)?,
        end,
    })
}

fn child_boxes(data: &[u8]) -> impl Iterator<Item = IsoBox<'_>> {
    let mut offset = 0;
    std::iter::from_fn(move || {
        let found = first_iso_box(data, offset)?;
        offset = found.end;
        Some(found)
    })
}

fn movie_has_video_track(movie: &[u8]) -> bool {
    child_boxes(movie)
        .filter(|track| &track.kind == b"trak")
        .flat_map(|track| child_boxes(track.payload))
        .filter(|media| &media.kind == b"mdia")
        .flat_map(|media| child_boxes(media.payload))
        .any(|handler| {
            &handler.kind == b"hdlr" && handler.payload.get(8..12) == Some(b"vide".as_slice())
        })
}

fn be_u32(data: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_be_bytes(
        data.get(offset..offset.checked_add(4)?)?.try_into().ok()?,
    ))
}

fn be_u64(data: &[u8], offset: usize) -> Option<u64> {
    Some(u64::from_be_bytes(
        data.get(offset..offset.checked_add(8)?)?.try_into().ok()?,
    ))
}

/// Read the fragment index (`sidx`) of a fragmented MP4 video from `head`, the first
/// bytes of the file, and say how far the file plays when only `available_bytes` of it
/// exist. `None` when `head` is not such a video or its index is not wholly inside
/// `head`: no index, an index of indexes, a file that is audio only.
#[must_use]
pub fn fragment_coverage(head: &[u8], available_bytes: u64) -> Option<FragmentCoverage> {
    let mut has_video = false;
    for top in child_boxes(head) {
        match &top.kind {
            b"moov" => has_video = movie_has_video_track(top.payload),
            b"sidx" => {
                if !has_video {
                    return None;
                }
                return index_coverage(top.payload, top.end as u64, available_bytes);
            }
            // Media before any index: this file has none where a partial copy needs it.
            b"moof" | b"mdat" => return None,
            _ => {}
        }
    }
    None
}

fn index_coverage(index: &[u8], index_end: u64, available_bytes: u64) -> Option<FragmentCoverage> {
    let version = *index.first()?;
    let timescale = be_u32(index, 8)?;
    if timescale == 0 {
        return None;
    }
    let (first_offset, mut cursor) = match version {
        0 => (u64::from(be_u32(index, 16)?), 20_usize),
        1 => (be_u64(index, 20)?, 28_usize),
        _ => return None,
    };
    let count = u16::from_be_bytes(index.get(cursor + 2..cursor + 4)?.try_into().ok()?);
    cursor += 4;
    if count == 0 {
        return None;
    }
    let mut fragment_end = index_end.checked_add(first_offset)?;
    let mut covered_ticks = 0_u64;
    let mut total_ticks = 0_u64;
    let mut gap = false;
    let mut last_two = [0_u64; 2];
    for _ in 0..count {
        let reference = be_u32(index, cursor)?;
        let ticks = u64::from(be_u32(index, cursor + 4)?);
        cursor += 12;
        // The top bit marks a reference to another index instead of media.
        if reference & 0x8000_0000 != 0 {
            return None;
        }
        fragment_end = fragment_end.checked_add(u64::from(reference))?;
        total_ticks = total_ticks.checked_add(ticks)?;
        if !gap && fragment_end <= available_bytes {
            covered_ticks = total_ticks;
            last_two = [last_two[1], ticks];
        } else {
            gap = true;
        }
    }
    let seconds = |ticks: u64| ticks as f64 / f64::from(timescale);
    Some(FragmentCoverage {
        covered_seconds: seconds(covered_ticks),
        total_seconds: seconds(total_ticks),
        complete: !gap,
        last_two_seconds: seconds(last_two[0] + last_two[1]),
        indexed_end: fragment_end,
    })
}

struct StagedTrack {
    path: PathBuf,
    growing: bool,
}

/// `<stem>.f<format>.<ext>` is a finished track of a split download and the same name
/// with `.part` is one still growing. Everything else in staging is not a track.
fn staged_track(directory: &Path, stem: &str, name: &str) -> Option<StagedTrack> {
    let rest = name.strip_prefix(stem)?.strip_prefix(".f")?;
    let (rest, growing) = match rest.strip_suffix(".part") {
        Some(rest) => (rest, true),
        None => (rest, false),
    };
    let (format, extension) = rest.split_once('.')?;
    let plain = |text: &str| {
        !text.is_empty()
            && text
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    };
    (plain(format) && plain(extension) && !matches!(extension, "part" | "ytdl" | "temp" | "tmp"))
        .then(|| StagedTrack {
            path: directory.join(name),
            growing,
        })
}

fn read_track_head(path: &Path) -> io::Result<(Vec<u8>, u64)> {
    use std::io::Read;
    let file = open_regular_nofollow(path)?;
    let metadata = file.metadata()?;
    if !metadata.file_type().is_file() {
        return Err(invalid("staged track is not a regular file"));
    }
    let mut head = Vec::new();
    file.take(PARTIAL_COPY_INDEX_HEAD_BYTES)
        .read_to_end(&mut head)?;
    Ok((head, metadata.len()))
}

/// The kind of the box that starts at `offset`, or `None` when its header is not whole.
fn box_kind_at(path: &Path, offset: u64) -> io::Result<Option<[u8; 4]>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = open_regular_nofollow(path)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut header = Vec::with_capacity(8);
    file.take(8).read_to_end(&mut header)?;
    Ok(header
        .get(4..8)
        .and_then(|kind| <[u8; 4]>::try_from(kind).ok()))
}

impl ReplayCacheStaging {
    /// The copy this download has on disk so far, when it can already play from
    /// `start_seconds`. Reads the first bytes of the two track files and nothing else:
    /// it never writes, renames or locks what the downloader owns.
    pub fn partial_copy(
        &self,
        start_seconds: f64,
        rules: &PartialCopyRules,
    ) -> Result<PartialCopy, PartialCopyRefusal> {
        if rules.reader_blocks_rename {
            return Err(PartialCopyRefusal::ReaderBlocksRename);
        }
        let stem = self.download_target().file_stem;
        let mut tracks = Vec::new();
        for entry in fs::read_dir(&self.directory).map_err(|_| PartialCopyRefusal::Io)? {
            let entry = entry.map_err(|_| PartialCopyRefusal::Io)?;
            if let Some(name) = entry.file_name().to_str()
                && let Some(track) = staged_track(&self.directory, &stem, name)
            {
                tracks.push(track);
            }
        }
        if tracks.len() != 2 {
            return Err(PartialCopyRefusal::NotTwoTracks);
        }
        let mut heads = Vec::with_capacity(2);
        for track in &tracks {
            let (head, bytes) = read_track_head(&track.path).map_err(|_| PartialCopyRefusal::Io)?;
            heads.push((fragment_coverage(&head, bytes), bytes));
        }
        let video_index = match (heads[0].0, heads[1].0) {
            (Some(_), None) => 0,
            (None, Some(_)) => 1,
            // Two videos is not a copy this cache makes; none means no index to trust.
            (Some(_), Some(_)) => return Err(PartialCopyRefusal::NotTwoTracks),
            (None, None) => return Err(PartialCopyRefusal::NoFragmentIndex),
        };
        let audio = &tracks[1 - video_index];
        if audio.growing || heads[1 - video_index].1 == 0 {
            return Err(PartialCopyRefusal::AudioIncomplete);
        }
        let video = &tracks[video_index];
        let (coverage, video_bytes) = heads[video_index];
        let coverage = coverage.ok_or(PartialCopyRefusal::NoFragmentIndex)?;
        // An index at the head of every segment describes its own segment only. Such a
        // file goes on with another segment where this index ends.
        if video_bytes > coverage.indexed_end {
            match box_kind_at(&video.path, coverage.indexed_end) {
                Ok(Some(kind)) if matches!(&kind, b"moof" | b"sidx" | b"styp") => {
                    return Err(PartialCopyRefusal::NoFragmentIndex);
                }
                Ok(None) if video.growing => return Err(PartialCopyRefusal::NoFragmentIndex),
                Ok(_) => {}
                Err(_) => return Err(PartialCopyRefusal::Io),
            }
        }
        let page_duration = rules
            .page_duration_seconds
            .filter(|seconds| seconds.is_finite() && *seconds > 0.0);
        match page_duration {
            Some(page) if !durations_compatible(page, coverage.total_seconds) => {
                return Err(PartialCopyRefusal::IndexShorterThanVideo);
            }
            // Everything the index names is on disk and the file still grows: without a
            // duration from the page this may be the first segment of many.
            None if video.growing && coverage.complete => {
                return Err(PartialCopyRefusal::IndexShorterThanVideo);
            }
            _ => {}
        }
        // A video the downloader has not finished is never the whole video.
        let complete = coverage.complete && !video.growing;
        let start = if start_seconds.is_finite() {
            start_seconds.max(0.0)
        } else {
            0.0
        };
        let mut lead = rules.min_lead_seconds.max(0.0);
        if rules.lead_spans_two_fragments {
            lead = lead.max(coverage.last_two_seconds);
        }
        if !complete && coverage.covered_seconds < start + lead {
            return Err(PartialCopyRefusal::StartNotCovered);
        }
        Ok(PartialCopy {
            video: video.path.clone(),
            audio: audio.path.clone(),
            video_bytes,
            covered_seconds: coverage.covered_seconds,
            duration_seconds: coverage.total_seconds,
            complete,
        })
    }
}

fn artifact_owner(name: &str) -> Option<u32> {
    let mut parts = name.splitn(4, '-');
    if parts.next()? != "job" {
        return None;
    }
    let owner = parts.next()?.parse::<u32>().ok().filter(|id| *id != 0)?;
    parts.next()?.parse::<u64>().ok()?;
    let suffix = parts.next()?;
    let hash = suffix.split('.').next()?;
    (hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(owner)
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && Path::new(name).file_name().and_then(|s| s.to_str()) == Some(name)
        && name != "."
        && name != ".."
}
fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
fn modified_ns(metadata: &fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos().min(u64::MAX as u128) as u64)
}
fn owned_bytes(root: &Path) -> io::Result<u64> {
    let mut sum: u64 = 0;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let metadata = fs::symlink_metadata(entry.path())?;
        if metadata.file_type().is_dir() {
            sum = sum.saturating_add(owned_bytes(&entry.path())?);
        } else if metadata.file_type().is_file() {
            sum = sum.saturating_add(metadata.len());
        }
    }
    Ok(sum)
}
fn is_safe_companion_extension(ext: &str) -> bool {
    !ext.is_empty()
        && ext.len() <= 16
        && ext
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
fn validate_staged_companion(
    track: &StagedCompanionTrack,
    staging_dir: &Path,
) -> io::Result<PathBuf> {
    if !is_safe_companion_extension(&track.extension) {
        return Err(invalid("companion track extension is invalid"));
    }
    if track.content_fingerprint.is_empty() || track.byte_len == 0 {
        return Err(invalid("companion track metadata is incomplete"));
    }
    if track.file_revision.len != track.byte_len {
        return Err(invalid("companion track revision size mismatch"));
    }
    let meta = fs::symlink_metadata(&track.path)?;
    if !meta.file_type().is_file()
        || meta.len() != track.byte_len
        || file_revision_from_metadata(&meta) != track.file_revision
    {
        return Err(invalid("staged companion track is invalid"));
    }
    let canon = fs::canonicalize(&track.path)?;
    if canon.parent() != Some(staging_dir) {
        return Err(invalid("staged companion track is outside staging"));
    }
    Ok(canon)
}
fn promote_staged_file(
    src: &Path,
    dst: &Path,
    promoted: &mut Vec<PathBuf>,
) -> io::Result<FileRevision> {
    fs::rename(src, dst)?;
    promoted.push(dst.to_path_buf());
    set_unix_mode(dst, 0o600)?;
    let meta = fs::symlink_metadata(dst)?;
    if !meta.file_type().is_file() {
        return Err(invalid("promoted cache file is not a regular file"));
    }
    Ok(file_revision_from_metadata(&meta))
}
fn rollback_promoted_files(promoted: Vec<PathBuf>) {
    for path in promoted {
        let _ = fs::remove_file(path);
    }
}
fn is_entry_pinned(inner: &Inner, entry: &Entry) -> bool {
    entry
        .all_files()
        .into_iter()
        .any(|f| inner.pins.contains_key(f))
}
fn entry_file_matches_lstat(
    files_dir: &Path,
    file: &str,
    expected_len: u64,
    expected_modified_ns: u64,
    expected_rev: Option<FileRevision>,
) -> io::Result<Option<(PathBuf, FileRevision)>> {
    if !valid_name(file) {
        return Ok(None);
    }
    let path = files_dir.join(file);
    let meta = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    let rev = file_revision_from_metadata(&meta);
    if meta.file_type().is_file()
        && rev.len == expected_len
        && rev.modified_ns == expected_modified_ns
        && expected_rev.is_none_or(|exp| exp == rev)
    {
        Ok(Some((path, rev)))
    } else {
        Ok(None)
    }
}
fn entry_files_present_on_disk(files_dir: &Path, entry: &Entry) -> bool {
    if !entry.has_valid_file_names() {
        return false;
    }
    if !matches!(
        entry_file_matches_lstat(
            files_dir,
            &entry.file,
            entry.byte_len,
            entry.modified_ns,
            entry.file_revision,
        ),
        Ok(Some(_))
    ) {
        return false;
    }
    if let Some(companions) = &entry.companion_tracks {
        if companions.video.content_fingerprint.is_empty()
            || companions.audio.content_fingerprint.is_empty()
        {
            return false;
        }
        for track in [&companions.video, &companions.audio] {
            if !matches!(
                entry_file_matches_lstat(
                    files_dir,
                    &track.file,
                    track.byte_len,
                    track.modified_ns,
                    Some(track.file_revision),
                ),
                Ok(Some(_))
            ) {
                return false;
            }
        }
    }
    true
}
fn companions_match_entry(
    entry_companions: &Option<CompanionTracks>,
    cand_companions: &Option<PinnedCompanionTracks>,
) -> bool {
    match (entry_companions, cand_companions) {
        (None, None) => true,
        (Some(rec), Some(cand)) => {
            cand.video.path.file_name().and_then(|s| s.to_str()) == Some(rec.video.file.as_str())
                && cand.audio.path.file_name().and_then(|s| s.to_str())
                    == Some(rec.audio.file.as_str())
                && rec.video.byte_len == cand.video.byte_len
                && rec.audio.byte_len == cand.audio.byte_len
                && rec.video.content_fingerprint == cand.video.content_fingerprint
                && rec.audio.content_fingerprint == cand.audio.content_fingerprint
                && rec.video.file_revision == cand.video.file_revision
                && rec.audio.file_revision == cand.audio.file_revision
        }
        _ => false,
    }
}
fn eviction_order(inner: &Inner) -> Vec<String> {
    let mut entries = inner
        .index
        .entries
        .iter()
        .filter(|(k, e)| !is_entry_pinned(inner, e) && !is_entry_quarantined(inner, k, e))
        .map(|(url, e)| (e.last_used, url.clone()))
        .collect::<Vec<_>>();
    entries.sort();
    entries.into_iter().map(|(_, url)| url).collect()
}
fn lookup_entry_key(inner: &Inner, source_url: &str) -> Option<String> {
    let canonical = replay_source_key(source_url);
    if inner.index.entries.contains_key(&canonical) {
        Some(canonical)
    } else if canonical != source_url && inner.index.entries.contains_key(source_url) {
        Some(source_url.to_owned())
    } else {
        None
    }
}
fn unix_now_i64() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}
fn max_known_generation(index: &Index) -> u64 {
    let entry_max = index
        .entries
        .values()
        .map(|e| e.generation)
        .max()
        .unwrap_or(0);
    let quar_max = index
        .quarantined
        .iter()
        .map(|q| q.version.generation)
        .max()
        .unwrap_or(0);
    entry_max.max(quar_max)
}
fn is_quarantined_version_in_index(
    index: &Index,
    source_url: &str,
    format_selector: Option<&str>,
    version: &QuarantineVersion,
) -> bool {
    let canonical_key = replay_source_key(source_url);
    index.quarantined.iter().any(|rec| {
        rec.canonical_source_key == canonical_key
            && &rec.version == version
            && (format_selector.is_none()
                || rec.format_selector.is_none()
                || rec.format_selector.as_deref() == format_selector)
    })
}
fn is_entry_quarantined(inner: &Inner, entry_key: &str, entry: &Entry) -> bool {
    entry.quarantined
        || is_quarantined_version_in_index(
            &inner.index,
            entry_key,
            entry.format_selector.as_deref(),
            &entry.version(),
        )
}
fn record_quarantine_tombstone(
    index: &mut Index,
    canonical_source_key: String,
    format_selector: Option<String>,
    version: QuarantineVersion,
    quarantined_at_unix: i64,
    reason: &str,
) {
    index.quarantined.retain(|rec| {
        !(rec.canonical_source_key == canonical_source_key
            && rec.format_selector == format_selector
            && rec.version == version)
    });
    index.quarantined.push(QuarantinedRecord {
        canonical_source_key,
        format_selector,
        version,
        quarantined_at_unix,
        reason: reason.to_owned(),
    });
    if index.quarantined.len() > MAX_QUARANTINED_RECORDS {
        let excess = index.quarantined.len() - MAX_QUARANTINED_RECORDS;
        index.quarantined.drain(..excess);
    }
}
fn quarantine_versioned_locked(
    inner: &mut Inner,
    source_url: &str,
    format_selector: Option<&str>,
    expected_version: Option<QuarantineVersion>,
    permanently_unusable: bool,
    reason: &str,
    now_unix: i64,
) -> io::Result<bool> {
    let canonical_key = replay_source_key(source_url);
    let matching_keys: Vec<String> = inner
        .index
        .entries
        .iter()
        .filter(|(k, e)| {
            (replay_source_key(k) == canonical_key || k.as_str() == source_url)
                && format_selector.is_none_or(|fs| e.format_selector.as_deref() == Some(fs))
                && expected_version.is_none_or(|v| e.version() == v)
        })
        .map(|(k, _)| k.clone())
        .collect();

    if matching_keys.is_empty() && !permanently_unusable {
        return Ok(false);
    }

    let previous_index = inner.index.clone();
    let mut files_to_unlink = Vec::new();
    for key in &matching_keys {
        let (entry_fmt, entry_ver, entry_pinned, entry_files) = {
            let entry = inner
                .index
                .entries
                .get(key)
                .expect("matching key exists in entries");
            (
                entry.format_selector.clone(),
                entry.version(),
                is_entry_pinned(inner, entry),
                entry
                    .all_files()
                    .into_iter()
                    .map(str::to_owned)
                    .collect::<Vec<_>>(),
            )
        };
        if permanently_unusable {
            record_quarantine_tombstone(
                &mut inner.index,
                canonical_key.clone(),
                entry_fmt,
                entry_ver,
                now_unix,
                reason,
            );
        }
        if entry_pinned {
            if let Some(entry) = inner.index.entries.get_mut(key) {
                entry.quarantined = true;
            }
        } else {
            inner.index.entries.remove(key);
            files_to_unlink.extend(entry_files);
        }
    }

    if matching_keys.is_empty()
        && permanently_unusable
        && let Some(version) = expected_version
    {
        record_quarantine_tombstone(
            &mut inner.index,
            canonical_key,
            format_selector.map(str::to_owned),
            version,
            now_unix,
            reason,
        );
    }

    if let Err(err) = persist(inner) {
        inner.index = previous_index;
        return Err(err);
    }

    for file in files_to_unlink {
        let _ = fs::remove_file(inner.root.join("files").join(file));
    }
    Ok(!matching_keys.is_empty())
}
fn remove_entry(inner: &mut Inner, url: &str) -> io::Result<bool> {
    let Some(entry) = inner.index.entries.get(url) else {
        return Ok(false);
    };
    for file_name in entry.all_files() {
        match fs::remove_file(inner.root.join("files").join(file_name)) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    inner.index.entries.remove(url);
    Ok(true)
}
#[cfg(unix)]
fn set_unix_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}
#[cfg(not(unix))]
fn set_unix_mode(_path: &Path, _mode: u32) -> io::Result<()> {
    Ok(())
}
fn persist(inner: &Inner) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(&inner.index)?;
    let temporary = inner.root.join(format!("index-{}.tmp", std::process::id()));
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(&bytes)?;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    {
        fs::write(&temporary, bytes)?;
    }
    if let Err(error) = fs::rename(&temporary, inner.root.join("index.json")) {
        let _ = fs::remove_file(temporary);
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replay_handoff::{TrackDescriptor, compute_content_fingerprint};

    fn test_audio_track() -> Vec<TrackDescriptor> {
        vec![TrackDescriptor {
            id: 1,
            lang: Some("en".to_owned()),
            default: true,
            ..TrackDescriptor::default()
        }]
    }

    #[test]
    fn every_url_shape_of_one_youtube_video_files_its_replay_under_one_key() {
        let key = "https://www.youtube.com/watch?v=Tai4Dh1suDY";
        for shape in [
            key,
            "https://www.youtube.com/watch?v=Tai4Dh1suDY&pp=ygUFaGVsbG8%3D",
            "https://youtu.be/Tai4Dh1suDY?si=abc",
            "https://m.youtube.com/watch?v=Tai4Dh1suDY",
            "https://www.youtube.com/shorts/Tai4Dh1suDY",
        ] {
            assert_eq!(replay_source_key(shape), key, "{shape}");
        }
        let other = "https://videos.example/watch/42?pp=1";
        assert_eq!(replay_source_key(other), other);
    }
    fn complete(cache: &ReplayCache, url: &str, id: u64, format: Option<&str>) -> PathBuf {
        let staging = cache
            .begin_download_for_format(url, DownloadJobId(id), format)
            .unwrap();
        let path = staging
            .download_target()
            .staging_directory
            .join("media.mp4");
        fs::write(&path, [1, 2, 3, 4]).unwrap();
        cache
            .complete_download(staging, DownloadedMedia::new(path, 4).unwrap(), id as i64)
            .unwrap()
            .path
    }
    #[test]
    fn failed_promotion_preserves_previously_usable_cache_files() {
        for failure in ["pinned", "destination", "persist"] {
            let root = tempfile::tempdir().unwrap();
            let cache = ReplayCache::open(root.path(), 8).unwrap();
            let first = complete(&cache, "https://example.com/first", 1, None);
            let second = complete(&cache, "https://example.com/second", 2, None);
            let url = "https://example.com/second";
            let staging = cache.begin_download(url, DownloadJobId(3)).unwrap();
            let media_path = staging
                .download_target()
                .staging_directory
                .join("media.mp4");
            fs::write(&media_path, [5, 6, 7, 8]).unwrap();
            let pin = (failure == "pinned").then(|| cache.acquire(url, 3).unwrap().unwrap());
            if failure == "destination" {
                let name = format!(
                    "{}.mp4",
                    staging.directory.file_name().unwrap().to_string_lossy()
                );
                fs::write(root.path().join("files").join(name), b"").unwrap();
            }
            let blocked_index = root
                .path()
                .join(format!("index-{}.tmp", std::process::id()));
            if failure == "persist" {
                fs::create_dir(&blocked_index).unwrap();
            }
            assert!(
                cache
                    .complete_download(staging, DownloadedMedia::new(media_path, 4).unwrap(), 4)
                    .is_err(),
                "{failure}"
            );
            assert_eq!(fs::read(&first).unwrap(), [1, 2, 3, 4], "{failure}");
            assert_eq!(fs::read(&second).unwrap(), [1, 2, 3, 4], "{failure}");
            if failure == "persist" {
                fs::remove_dir(blocked_index).unwrap();
            }
            drop(pin);
            let reopened = ReplayCache::open(root.path(), 8).unwrap();
            assert!(
                reopened
                    .acquire("https://example.com/first", 5)
                    .unwrap()
                    .is_some(),
                "{failure}"
            );
            assert!(reopened.acquire(url, 5).unwrap().is_some(), "{failure}");
        }
    }

    #[test]
    fn complete_replay_preserves_original_url_and_format_without_extractor() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ReplayCache::open(dir.path(), 20).unwrap();
        let url = "https://example.com/video";
        let path = complete(&cache, url, 1, Some("best[height<=1080]"));
        let replay = cache
            .acquire_for_format(url, Some("best[height<=1080]"), 2)
            .unwrap()
            .unwrap();
        assert_eq!(replay.source_url, url);
        assert_eq!(replay.path, path);
        assert!(
            cache
                .acquire_for_format(url, Some("worst"), 3)
                .unwrap()
                .is_none()
        );
        drop(replay);
        let reopened = ReplayCache::open(dir.path(), 20).unwrap();
        assert_eq!(
            reopened
                .acquire_for_format(url, Some("best[height<=1080]"), 4)
                .unwrap()
                .unwrap()
                .byte_len,
            4
        );
    }
    #[test]
    fn pinned_media_survives_eviction_and_clear_until_export_finishes() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ReplayCache::open(dir.path(), 8).unwrap();
        let a = complete(&cache, "https://example.com/a", 1, None);
        let pin = cache.acquire("https://example.com/a", 2).unwrap().unwrap();
        let b = complete(&cache, "https://example.com/b", 3, None);
        // There is room for two: `b` goes, although `a` is older, because `a` is in use.
        let c = complete(&cache, "https://example.com/c", 4, None);
        assert!(a.exists() && !b.exists());
        let result = cache.clear_unpinned().unwrap();
        assert_eq!(result.removed, 1);
        assert_eq!(result.retained_pinned, 1);
        assert!(a.exists());
        assert!(!c.exists());
        drop(pin);
        assert_eq!(cache.clear_unpinned().unwrap().removed, 1);
        assert!(!a.exists());
    }
    #[test]
    fn clearing_everything_takes_a_pinned_entry_now_and_its_file_with_the_last_pin() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ReplayCache::open(dir.path(), 8).unwrap();
        let a = complete(&cache, "https://example.com/a", 1, None);
        let b = complete(&cache, "https://example.com/b", 2, None);
        let pins = [3, 4].map(|now| {
            cache
                .acquire("https://example.com/a", now)
                .unwrap()
                .unwrap()
        });
        let result = cache.clear_all().unwrap();
        assert_eq!((result.removed, result.retained_pinned), (2, 0));
        assert_eq!(cache.stats().unwrap().entry_count, 0);
        assert!(cache.acquire("https://example.com/a", 5).unwrap().is_none());
        assert!(!b.exists());
        let [first, last] = pins;
        drop(first);
        assert!(a.exists(), "a reader still holds the file");
        drop(last);
        assert!(!a.exists());
    }
    #[test]
    fn download_admitted_while_the_previous_replay_is_pinned_cannot_evict_it_after_unpin() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ReplayCache::open(dir.path(), 6).unwrap();
        let clip_a = "https://example.com/clip-a.mp4";
        let clip_b = "https://example.com/clip-b.mp4";
        let first = complete(&cache, clip_a, 1, None);
        let reader = cache.acquire(clip_a, 2).unwrap().unwrap();

        let staging = cache.begin_download(clip_b, DownloadJobId(3)).unwrap();
        assert_eq!(staging.max_bytes(), 2);
        // Releasing A does not expand a download's already allocated budget.
        drop(reader);
        let path = staging
            .download_target()
            .staging_directory
            .join("media.mp4");
        fs::write(&path, [5, 6, 7, 8]).unwrap();
        let Err(error) =
            cache.complete_download(staging, DownloadedMedia::new(path, 4).unwrap(), 3)
        else {
            panic!("download exceeded its admission budget");
        };
        assert_eq!(error.to_string(), "completed media size is invalid");
        assert_eq!(cache.stats().unwrap().entry_count, 1);
        assert!(first.exists());

        let second = complete(&cache, clip_b, 4, None);
        assert!(second.exists());
        assert!(!first.exists());
        assert_eq!(cache.stats().unwrap().entry_count, 1);
    }

    #[test]
    fn retains_multiple_replays_and_evicts_oldest_only_when_capacity_requires_it() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ReplayCache::open(dir.path(), 8).unwrap();
        let a = complete(&cache, "https://example.com/a", 1, None);
        let b = complete(&cache, "https://example.com/b", 2, None);
        assert!(a.exists() && b.exists());
        let c = complete(&cache, "https://example.com/c", 3, None);
        assert!(!a.exists());
        assert!(b.exists() && c.exists());
        assert!(cache.acquire("https://example.com/a", 4).unwrap().is_none());

        // Watched again, `b` is the newer one, and the next to go is `c`.
        drop(cache.acquire("https://example.com/b", 5).unwrap().unwrap());
        complete(&cache, "https://example.com/d", 6, None);
        assert!(b.exists() && !c.exists());
    }

    #[test]
    fn restart_recovers_dead_owned_partials_and_orphans_but_keeps_live_and_unknown_files() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ReplayCache::open(dir.path(), 20).unwrap();
        let retained = complete(&cache, "https://example.com/a", 1, None);
        let dead = dir.path().join("staging/job-13-1-0123456789abcdef");
        let live = dir.path().join("staging/job-12-1-0123456789abcdef");
        let orphan = dir.path().join("files/job-13-2-0123456789abcdef.mp4");
        let unknown = dir.path().join("staging/user-folder");
        for path in [&dead, &live, &unknown] {
            fs::create_dir(path).unwrap();
            fs::write(path.join("partial"), b"partial").unwrap();
        }
        fs::write(&orphan, b"orphan").unwrap();
        drop(cache);
        let reopened = ReplayCache::open(dir.path(), 20).unwrap();
        assert_eq!(reopened.recover_abandoned(|owner| owner == 12).unwrap(), 2);
        assert!(!dead.exists() && !orphan.exists());
        assert!(live.exists() && unknown.exists() && retained.exists());
        assert_eq!(reopened.recover_abandoned(|_| false).unwrap(), 1);
        assert!(unknown.exists());
        assert!(
            reopened
                .acquire("https://example.com/a", 2)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn partial_failure_missing_and_changed_file_are_cache_misses() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ReplayCache::open(dir.path(), 20).unwrap();
        let staging = cache
            .begin_download("https://example.com/a", DownloadJobId(1))
            .unwrap();
        let partial = staging
            .download_target()
            .staging_directory
            .join("media.mp4.part");
        fs::write(&partial, b"partial").unwrap();
        assert!(cache.acquire("https://example.com/a", 1).unwrap().is_none());
        cache.abandon_download(staging).unwrap();
        assert!(!partial.exists());
        let path = complete(&cache, "https://example.com/a", 2, None);
        fs::write(&path, b"changed").unwrap();
        assert!(cache.acquire("https://example.com/a", 3).unwrap().is_none());
        let path = complete(&cache, "https://example.com/a", 4, None);
        fs::remove_file(path).unwrap();
        assert!(cache.acquire("https://example.com/a", 5).unwrap().is_none());
    }
    #[test]
    fn invalid_promotion_cleans_only_own_staging_and_preserves_user_file() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ReplayCache::open(dir.path().join("cache"), 20).unwrap();
        let user = dir.path().join("saved.mp4");
        fs::write(&user, b"user").unwrap();
        let staging = cache
            .begin_download("https://example.com/a", DownloadJobId(1))
            .unwrap();
        let owned = staging.download_target().staging_directory;
        assert!(
            cache
                .complete_download(staging, DownloadedMedia::new(&user, 4).unwrap(), 1)
                .is_err()
        );
        assert!(user.exists());
        assert!(!owned.exists());
    }

    #[test]
    fn set_capacity_evicts_oldest_unpinned_and_protects_pinned() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ReplayCache::open(dir.path(), 12).unwrap();
        let a = complete(&cache, "https://example.com/a", 1, None);
        let b = complete(&cache, "https://example.com/b", 2, None);
        let c = complete(&cache, "https://example.com/c", 3, None);
        let _pin_a = cache.acquire("https://example.com/a", 4).unwrap().unwrap();
        assert_eq!(cache.stats().unwrap().entry_count, 3);
        assert_eq!(cache.stats().unwrap().pinned_count, 1);

        let evicted = cache.set_capacity(8).unwrap();
        assert_eq!(evicted, 1);
        assert!(a.exists());
        assert!(!b.exists());
        assert!(c.exists());
        assert_eq!(cache.capacity_bytes(), 8);
        assert_eq!(cache.stats().unwrap().used_bytes, 8);
        assert!(cache.contains_for_format("https://example.com/a", None));
        assert!(!cache.contains_for_format("https://example.com/b", None));
        assert!(cache.contains_for_format("https://example.com/c", None));
    }

    #[test]
    fn inspect_is_read_only_and_never_creates_missing_directory() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("never-created");
        let stats = ReplayCache::inspect(&missing, 4096);
        assert_eq!(stats.entry_count, 0);
        assert_eq!(stats.used_bytes, 0);
        assert_eq!(stats.capacity_bytes, 4096);
        assert!(!missing.exists());

        let cache = ReplayCache::open(&missing, 4096).unwrap();
        complete(&cache, "https://example.com/one", 1, None);
        let populated = ReplayCache::inspect(&missing, 4096);
        assert_eq!(populated.entry_count, 1);
        assert_eq!(populated.used_bytes, 4);
    }

    #[test]
    fn direct_replay_eligibility_and_extension_rules() {
        assert!(is_direct_replay_eligible("http://127.0.0.1:8080/clip.mp4"));
        assert!(is_direct_replay_eligible(
            "https://cdn.example.test/video.mkv?token=1"
        ));
        assert!(!is_direct_replay_eligible(
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
        ));
        assert!(!is_direct_replay_eligible(
            "https://cdn.example.test/live/index.m3u8"
        ));
        assert!(!is_direct_replay_eligible(
            "https://cdn.example.test/manifest.mpd"
        ));
        assert!(!is_direct_replay_eligible("file:///tmp/local.mp4"));
        assert!(!is_direct_replay_eligible(
            "https://user:pass@cdn.example.test/clip.mp4"
        ));
    }

    fn minimal_mp4_bytes(mdat_size: usize) -> Vec<u8> {
        let mut out = Vec::new();
        let ftyp_payload = b"isom\x00\x00\x02\x00isommp41";
        out.extend_from_slice(&((8 + ftyp_payload.len()) as u32).to_be_bytes());
        out.extend_from_slice(b"ftyp");
        out.extend_from_slice(ftyp_payload);
        let mvhd_payload = [0u8; 16];
        out.extend_from_slice(&((8 + 8 + mvhd_payload.len()) as u32).to_be_bytes());
        out.extend_from_slice(b"moov");
        out.extend_from_slice(&((8 + mvhd_payload.len()) as u32).to_be_bytes());
        out.extend_from_slice(b"mvhd");
        out.extend_from_slice(&mvhd_payload);
        out.extend_from_slice(&((8 + mdat_size) as u32).to_be_bytes());
        out.extend_from_slice(b"mdat");
        out.extend(std::iter::repeat_n(0xAA_u8, mdat_size));
        out
    }

    #[test]
    fn tamper_with_preserved_mtime_is_rejected_and_purged() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ReplayCache::open(dir.path(), 1024 * 1024).unwrap();
        let url = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
        let payload = minimal_mp4_bytes(256 * 1024);

        let staging = cache.begin_download(url, DownloadJobId(1)).unwrap();
        let staged_path = staging
            .download_target()
            .staging_directory
            .join("media.mp4");
        fs::write(&staged_path, &payload).unwrap();
        let fp = compute_content_fingerprint(&staged_path).unwrap();
        let meta = CachedMediaMetadata {
            video_id: Some("dQw4w9WgXcQ".to_owned()),
            duration_ms: Some(120_000),
            verified_duration_ms: Some(120_000),
            video_height: Some(1080),
            has_video: Some(true),
            has_audio: Some(true),
            container_verified: true,
            video_codec: Some("h264".to_owned()),
            fps_milli: Some(60_000),
            audio_tracks: test_audio_track(),
            subtitle_tracks: Vec::new(),
            availability: Some("public".to_owned()),
        };
        let committed = cache
            .complete_download_with_metadata(
                staging,
                DownloadedMedia::new(staged_path, payload.len() as u64).unwrap(),
                10,
                Some(fp.clone()),
                Some(meta.clone()),
            )
            .unwrap();

        let verified = cache
            .acquire_verified_for_format(url, None, 11)
            .unwrap()
            .unwrap();
        assert_eq!(verified.content_fingerprint.as_deref(), Some(fp.as_str()));
        assert_eq!(verified.metadata.as_ref(), Some(&meta));
        drop(verified);

        // Tamper a byte at 25% offset (outside head/mid/tail 64 KiB windows)
        // while keeping exact file size and original mtime.
        let orig_mtime = fs::symlink_metadata(&committed.path)
            .unwrap()
            .modified()
            .unwrap();
        let mut tampered = payload;
        let offset_quarter = tampered.len() / 4;
        tampered[offset_quarter] ^= 0x55;
        {
            let file = fs::OpenOptions::new()
                .write(true)
                .truncate(false)
                .open(&committed.path)
                .unwrap();
            use std::io::Write;
            let mut f = file;
            f.write_all(&tampered).unwrap();
            f.set_modified(orig_mtime).unwrap();
        }

        assert!(
            cache
                .acquire_verified_for_format(url, None, 12)
                .unwrap()
                .is_none()
        );
        assert!(!committed.path.exists());
        assert_eq!(cache.stats().unwrap().entry_count, 0);
    }

    #[test]
    fn verified_metadata_and_fingerprint_roundtrip_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let url = "https://www.youtube.com/watch?v=Tai4Dh1suDY";
        let payload = minimal_mp4_bytes(1024);
        let meta = CachedMediaMetadata {
            video_id: Some("Tai4Dh1suDY".to_owned()),
            duration_ms: Some(95_500),
            verified_duration_ms: Some(95_500),
            video_height: Some(720),
            has_video: Some(true),
            has_audio: Some(true),
            container_verified: true,
            video_codec: Some("vp9".to_owned()),
            fps_milli: Some(30_000),
            audio_tracks: test_audio_track(),
            subtitle_tracks: Vec::new(),
            availability: Some("public".to_owned()),
        };
        let fp = {
            let cache = ReplayCache::open(dir.path(), 1024 * 1024).unwrap();
            let staging = cache
                .begin_download_for_format(url, DownloadJobId(7), Some("best[height<=720]"))
                .unwrap();
            let staged_path = staging
                .download_target()
                .staging_directory
                .join("media.mp4");
            fs::write(&staged_path, &payload).unwrap();
            let fp = compute_content_fingerprint(&staged_path).unwrap();
            cache
                .complete_download_with_metadata(
                    staging,
                    DownloadedMedia::new(staged_path, payload.len() as u64).unwrap(),
                    20,
                    Some(fp.clone()),
                    Some(meta.clone()),
                )
                .unwrap();
            fp
        };

        let reopened = ReplayCache::open(dir.path(), 1024 * 1024).unwrap();
        let verified = reopened
            .acquire_verified_for_format(url, Some("best[height<=720]"), 21)
            .unwrap()
            .unwrap();
        assert_eq!(verified.content_fingerprint.as_deref(), Some(fp.as_str()));
        assert_eq!(verified.metadata.as_ref(), Some(&meta));
        assert_eq!(verified.acquired.byte_len, payload.len() as u64);
    }

    #[test]
    fn pin_for_verification_splits_pinning_from_off_lock_verification() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ReplayCache::open(dir.path(), 1024 * 1024).unwrap();
        let url = "https://youtu.be/dQw4w9WgXcQ";
        let canonical = replay_source_key(url);
        let payload = minimal_mp4_bytes(200 * 1024);

        let staging = cache
            .begin_download_for_format(&canonical, DownloadJobId(11), Some("best[height<=1080]"))
            .unwrap();
        let staged_path = staging
            .download_target()
            .staging_directory
            .join("media.mp4");
        fs::write(&staged_path, &payload).unwrap();
        let fp = compute_content_fingerprint(&staged_path).unwrap();
        let meta = CachedMediaMetadata {
            video_id: Some("dQw4w9WgXcQ".to_owned()),
            duration_ms: Some(120_000),
            verified_duration_ms: Some(120_000),
            video_height: Some(1080),
            has_video: Some(true),
            has_audio: Some(true),
            container_verified: true,
            video_codec: Some("h264".to_owned()),
            fps_milli: Some(24_000),
            audio_tracks: test_audio_track(),
            subtitle_tracks: Vec::new(),
            availability: Some("public".to_owned()),
        };
        let committed = cache
            .complete_download_with_metadata(
                staging,
                DownloadedMedia::new(staged_path, payload.len() as u64).unwrap(),
                50,
                Some(fp.clone()),
                Some(meta),
            )
            .unwrap();

        // Tamper a byte while preserving size & mtime BEFORE calling pin_for_verification:
        // pin_for_verification must succeed in O(1) without hashing file bytes, and must hold
        // an active pin protecting the file from clear_unpinned until verification finishes.
        let orig_mtime = fs::symlink_metadata(&committed.path)
            .unwrap()
            .modified()
            .unwrap();
        let mut tampered = payload;
        tampered[50 * 1024] ^= 0x3C;
        {
            use std::io::Write;
            let mut f = fs::OpenOptions::new()
                .write(true)
                .truncate(false)
                .open(&committed.path)
                .unwrap();
            f.write_all(&tampered).unwrap();
            f.set_modified(orig_mtime).unwrap();
        }

        let candidate = cache
            .pin_for_verification(url, Some("best[height<=1080]"))
            .unwrap()
            .expect("O(1) pin should not inspect file contents");
        assert_eq!(candidate.canonical_source_key, canonical);
        assert_eq!(cache.stats().unwrap().pinned_count, 1);
        assert_eq!(cache.clear_unpinned().unwrap().retained_pinned, 1);
        assert!(committed.path.exists());

        // Cancellation preserves the entry without evicting it.
        let cancelled = AtomicBool::new(true);
        assert_eq!(
            verify_pinned_candidate(&candidate, &cancelled),
            ReplayIntegrityVerdict::Cancelled
        );
        assert!(committed.path.exists());

        // Off-lock verification catches the mid-file tamper, and corruption-only invalidation
        // purges the entry after releasing its pin.
        let active = AtomicBool::new(false);
        assert!(matches!(
            verify_pinned_candidate(&candidate, &active),
            ReplayIntegrityVerdict::CorruptOrInvalid(_)
        ));
        assert!(cache.invalidate_corrupt_candidate(candidate).unwrap());
        assert!(!committed.path.exists());
        assert_eq!(cache.stats().unwrap().entry_count, 0);
    }

    #[test]
    fn transient_io_error_never_evicts_cached_entry_and_stale_invalidation_skips_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ReplayCache::open(dir.path(), 1024 * 1024).unwrap();
        let url = "https://www.youtube.com/watch?v=Tai4Dh1suDY";
        let payload = minimal_mp4_bytes(4096);

        let staging = cache.begin_download(url, DownloadJobId(1)).unwrap();
        let staged_path = staging
            .download_target()
            .staging_directory
            .join("media.mp4");
        fs::write(&staged_path, &payload).unwrap();
        let fp = compute_content_fingerprint(&staged_path).unwrap();
        let meta = CachedMediaMetadata {
            video_id: Some("Tai4Dh1suDY".to_owned()),
            duration_ms: Some(90_000),
            verified_duration_ms: Some(90_000),
            video_height: Some(720),
            has_video: Some(true),
            has_audio: Some(true),
            container_verified: true,
            video_codec: Some("vp9".to_owned()),
            fps_milli: Some(60_000),
            audio_tracks: test_audio_track(),
            subtitle_tracks: Vec::new(),
            availability: Some("public".to_owned()),
        };
        let committed = cache
            .complete_download_with_metadata(
                staging,
                DownloadedMedia::new(staged_path, payload.len() as u64).unwrap(),
                10,
                Some(fp.clone()),
                Some(meta.clone()),
            )
            .unwrap();
        let orig_mtime_ns = modified_ns(&fs::symlink_metadata(&committed.path).unwrap());

        // Simulated transient I/O error returns Err but leaves file + index entry intact.
        let err = cache
            .acquire_verified_with(url, None, 11, |_| {
                ReplayIntegrityVerdict::TransientIo("simulated EMFILE".to_owned())
            })
            .err()
            .expect("transient error should surface Err");
        assert!(err.to_string().contains("simulated EMFILE"));
        assert!(committed.path.exists());
        assert_eq!(cache.stats().unwrap().entry_count, 1);

        // Subsequent acquisition succeeds.
        let verified = cache
            .acquire_verified_for_format(url, None, 12)
            .unwrap()
            .unwrap();
        assert_eq!(verified.content_fingerprint.as_deref(), Some(fp.as_str()));
        drop(verified);

        // Stale invalidation with mismatched fingerprint/bytes/mtime does not touch the entry.
        assert!(
            !cache
                .invalidate_entry_if_unchanged(
                    url,
                    Some("0000000000000000000000000000000000000000000000000000000000000000"),
                    payload.len() as u64,
                    orig_mtime_ns,
                )
                .unwrap()
        );
        assert!(committed.path.exists());
        assert_eq!(cache.stats().unwrap().entry_count, 1);

        // Exact-match invalidation removes the unpinned entry.
        assert!(
            cache
                .invalidate_entry_if_unchanged(
                    url,
                    Some(fp.as_str()),
                    payload.len() as u64,
                    orig_mtime_ns,
                )
                .unwrap()
        );
        assert!(!committed.path.exists());
        assert_eq!(cache.stats().unwrap().entry_count, 0);

        #[cfg(unix)]
        {
            assert!(is_transient_verify_io_error(&io::Error::from_raw_os_error(
                libc::EMFILE
            )));
            assert!(is_transient_verify_io_error(&io::Error::from_raw_os_error(
                libc::ENFILE
            )));
            assert!(is_transient_verify_io_error(&io::Error::from_raw_os_error(
                libc::EIO
            )));
            assert!(is_transient_verify_io_error(&io::Error::from_raw_os_error(
                libc::EAGAIN
            )));
            assert!(is_transient_verify_io_error(&io::Error::from_raw_os_error(
                libc::EBUSY
            )));
        }
    }

    #[test]
    fn legacy_v1_index_without_metadata_fields_loads_and_acquires() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("files")).unwrap();
        fs::create_dir_all(dir.path().join("staging")).unwrap();
        let file_name = "job-1-1-0123456789abcdef.mp4";
        let file_path = dir.path().join("files").join(file_name);
        fs::write(&file_path, b"legacy12").unwrap();
        let mtime_ns = modified_ns(&fs::symlink_metadata(&file_path).unwrap());

        let legacy_json = serde_json::json!({
            "version": 1,
            "entries": {
                "https://example.com/legacy": {
                    "file": file_name,
                    "extension": "mp4",
                    "byte_len": 8,
                    "modified_ns": mtime_ns,
                    "last_used": 100,
                    "format_selector": null
                }
            }
        });
        fs::write(
            dir.path().join("index.json"),
            serde_json::to_vec_pretty(&legacy_json).unwrap(),
        )
        .unwrap();

        let cache = ReplayCache::open(dir.path(), 1024).unwrap();
        let verified = cache
            .acquire_verified_for_format("https://example.com/legacy", None, 200)
            .unwrap()
            .unwrap();
        assert!(verified.metadata.is_none());
        assert!(verified.content_fingerprint.is_none());
        assert_eq!(verified.acquired.byte_len, 8);
    }

    fn commit_valid_youtube(
        cache: &ReplayCache,
        url: &str,
        video_id: &str,
        job_id: u64,
        format: Option<&str>,
        mdat_bytes: usize,
    ) -> ReplayCacheCommit {
        let payload = minimal_mp4_bytes(mdat_bytes);
        let staging = cache
            .begin_download_for_format(url, DownloadJobId(job_id), format)
            .unwrap();
        let staged_path = staging
            .download_target()
            .staging_directory
            .join("media.mp4");
        fs::write(&staged_path, &payload).unwrap();
        let fp = compute_content_fingerprint(&staged_path).unwrap();
        let meta = CachedMediaMetadata {
            video_id: Some(video_id.to_owned()),
            duration_ms: Some(120_000),
            verified_duration_ms: Some(120_000),
            video_height: Some(1080),
            has_video: Some(true),
            has_audio: Some(true),
            container_verified: true,
            video_codec: Some("h264".to_owned()),
            fps_milli: Some(24_000),
            audio_tracks: test_audio_track(),
            subtitle_tracks: Vec::new(),
            availability: Some("public".to_owned()),
        };
        cache
            .complete_download_with_metadata(
                staging,
                DownloadedMedia::new(staged_path, payload.len() as u64).unwrap(),
                job_id as i64 * 10,
                Some(fp),
                Some(meta),
            )
            .unwrap()
    }

    #[test]
    fn second_pin_holds_file_while_quarantine_blocks_aliases_and_reopen_until_last_pin_drops() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ReplayCache::open(dir.path(), 4 * 1024 * 1024).unwrap();
        let canonical = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
        let alias_youtu_be = "https://youtu.be/dQw4w9WgXcQ?si=abc";
        let alias_mobile = "https://m.youtube.com/watch?v=dQw4w9WgXcQ";
        let selector = Some("best[height<=1080]");

        let committed = commit_valid_youtube(&cache, canonical, "dQw4w9WgXcQ", 1, selector, 4096);

        // Simulate Save Video holding a 2nd pin on the cached file.
        let export_pin = cache
            .pin_for_verification(canonical, selector)
            .unwrap()
            .expect("initial pin");
        let v1 = export_pin.version();

        // Quarantine the version while export_pin is still held.
        cache
            .quarantine_versioned(canonical, selector, v1, true, "broken mdat tail")
            .unwrap();
        assert!(committed.path.exists(), "held 2nd pin must keep file alive");
        assert!(cache.is_quarantined_version(canonical, selector, &v1));
        assert!(cache.is_quarantined_version(alias_youtu_be, selector, &v1));

        // Subsequent lookups across all aliases must be blocked and stats must ignore it.
        for alias in [canonical, alias_youtu_be, alias_mobile] {
            assert!(
                cache
                    .pin_for_verification(alias, selector)
                    .unwrap()
                    .is_none(),
                "{alias}"
            );
            assert!(
                cache
                    .acquire_verified_for_format(alias, selector, 99)
                    .unwrap()
                    .is_none(),
                "{alias}"
            );
            assert!(cache.preview_path(alias, selector).is_none(), "{alias}");
        }
        let stats = cache.stats().unwrap();
        assert_eq!(stats.entry_count, 0);
        assert_eq!(stats.pinned_count, 0);
        assert_eq!(stats.used_bytes, 0);

        // Reopening cache while 2nd pin is held must still refuse quarantined entry and preserve file.
        let reopened = ReplayCache::open(dir.path(), 4 * 1024 * 1024).unwrap();
        assert!(reopened.is_quarantined_version(alias_youtu_be, selector, &v1));
        assert!(
            reopened
                .pin_for_verification(alias_youtu_be, selector)
                .unwrap()
                .is_none()
        );
        assert!(
            reopened
                .acquire_verified_for_format(canonical, selector, 100)
                .unwrap()
                .is_none()
        );
        assert!(reopened.preview_path(alias_mobile, selector).is_none());
        assert!(committed.path.exists());
        drop(reopened);

        // Dropping the last pin unlinks the quarantined file and removes the entry.
        drop(export_pin);
        assert!(
            !committed.path.exists(),
            "dropping last pin must delete quarantined file"
        );
        let reopened2 = ReplayCache::open(dir.path(), 4 * 1024 * 1024).unwrap();
        assert!(reopened2.is_quarantined_version(canonical, selector, &v1));
        assert_eq!(reopened2.stats().unwrap().entry_count, 0);
    }

    #[test]
    fn file_revision_rejects_symlink_and_swapped_inode_and_toctou() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ReplayCache::open(dir.path(), 4 * 1024 * 1024).unwrap();
        let url = "https://www.youtube.com/watch?v=Tai4Dh1suDY";
        let committed = commit_valid_youtube(&cache, url, "Tai4Dh1suDY", 1, None, 8192);

        let candidate = cache.pin_for_verification(url, None).unwrap().unwrap();
        let orig_bytes = fs::read(&committed.path).unwrap();
        let orig_mtime = fs::symlink_metadata(&committed.path)
            .unwrap()
            .modified()
            .unwrap();
        assert!(cache.open_pinned_for_read(&candidate).is_ok());

        // Replace committed file atomically with a different inode having identical bytes & mtime.
        let replacement = dir.path().join("replacement.mp4");
        fs::write(&replacement, &orig_bytes).unwrap();
        {
            let f = fs::OpenOptions::new()
                .write(true)
                .open(&replacement)
                .unwrap();
            f.set_modified(orig_mtime).unwrap();
        }
        #[cfg(unix)]
        {
            fs::rename(&replacement, &committed.path).unwrap();
            let live_rev = crate::replay_handoff::read_file_revision(&committed.path).unwrap();
            assert_ne!(live_rev, candidate.file_revision);
            assert!(matches!(
                verify_pinned_candidate(&candidate, &AtomicBool::new(false)),
                ReplayIntegrityVerdict::CorruptOrInvalid(_)
            ));
            assert!(cache.open_pinned_for_read(&candidate).is_err());

            // Also verify symlink swap rejection.
            let target = dir.path().join("sym_target.mp4");
            fs::write(&target, &orig_bytes).unwrap();
            fs::remove_file(&committed.path).unwrap();
            std::os::unix::fs::symlink(&target, &committed.path).unwrap();
            assert!(matches!(
                verify_pinned_candidate(&candidate, &AtomicBool::new(false)),
                ReplayIntegrityVerdict::CorruptOrInvalid(_)
            ));
            assert!(cache.open_pinned_for_read(&candidate).is_err());
        }
        drop(candidate);
    }

    #[test]
    fn newer_download_publishes_cleanly_despite_old_quarantine_and_stale_invalidation() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ReplayCache::open(dir.path(), 4 * 1024 * 1024).unwrap();
        let url = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
        let selector = Some("best");

        let c1 = commit_valid_youtube(&cache, url, "dQw4w9WgXcQ", 1, selector, 4096);
        let p1 = cache.pin_for_verification(url, selector).unwrap().unwrap();
        let v1 = p1.version();
        assert!(cache.invalidate_corrupt_candidate(p1).unwrap());
        assert!(!c1.path.exists());
        assert!(cache.is_quarantined_version(url, selector, &v1));
        assert!(
            cache
                .acquire_verified_for_format(url, selector, 20)
                .unwrap()
                .is_none()
        );

        // Fresh download with new generation & fingerprint clears the old tombstone and succeeds.
        let c2 = commit_valid_youtube(&cache, url, "dQw4w9WgXcQ", 2, selector, 8192);
        assert!(c2.path.exists());
        let verified = cache
            .acquire_verified_for_format(url, selector, 30)
            .unwrap()
            .expect("fresh valid download must succeed");
        assert_eq!(verified.acquired.path, c2.path);
        drop(verified);

        // Stale quarantine targeting v1 must NOT touch v2.
        cache
            .quarantine_versioned(url, selector, v1, true, "stale worker")
            .unwrap();
        assert!(c2.path.exists());
        assert!(cache.is_quarantined_version(url, selector, &v1));
        assert!(
            cache
                .acquire_verified_for_format(url, selector, 31)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn enforces_strict_youtube_metadata_policy_in_pin_and_verify() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ReplayCache::open(dir.path(), 4 * 1024 * 1024).unwrap();
        let url = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
        let payload = minimal_mp4_bytes(4096);

        // Non-public availability must be rejected by pin_for_verification.
        let staging = cache.begin_download(url, DownloadJobId(1)).unwrap();
        let staged = staging
            .download_target()
            .staging_directory
            .join("media.mp4");
        fs::write(&staged, &payload).unwrap();
        let fp = compute_content_fingerprint(&staged).unwrap();
        let unlisted_meta = CachedMediaMetadata {
            video_id: Some("dQw4w9WgXcQ".to_owned()),
            duration_ms: Some(120_000),
            verified_duration_ms: Some(120_000),
            video_height: Some(1080),
            has_video: Some(true),
            has_audio: Some(true),
            container_verified: true,
            video_codec: Some("h264".to_owned()),
            fps_milli: Some(24_000),
            audio_tracks: test_audio_track(),
            subtitle_tracks: Vec::new(),
            availability: Some("unlisted".to_owned()),
        };
        cache
            .complete_download_with_metadata(
                staging,
                DownloadedMedia::new(staged, payload.len() as u64).unwrap(),
                10,
                Some(fp),
                Some(unlisted_meta),
            )
            .unwrap();
        assert!(cache.pin_for_verification(url, None).unwrap().is_none());

        // Also test verify_pinned_candidate fail-closed behavior across YouTube policy checks.
        let _ = commit_valid_youtube(&cache, url, "dQw4w9WgXcQ", 2, None, 4096);
        let base = cache.pin_for_verification(url, None).unwrap().unwrap();
        let active = AtomicBool::new(false);
        assert_eq!(
            verify_pinned_candidate(&base, &active),
            ReplayIntegrityVerdict::Verified
        );

        let mut no_fp = cache.pin_for_verification(url, None).unwrap().unwrap();
        no_fp.content_fingerprint = None;
        assert!(matches!(
            verify_pinned_candidate(&no_fp, &active),
            ReplayIntegrityVerdict::CorruptOrInvalid(_)
        ));
        drop(no_fp);

        let mut bad_vid = cache.pin_for_verification(url, None).unwrap().unwrap();
        bad_vid.metadata.as_mut().unwrap().video_id = Some("otherVideo1".to_owned());
        assert!(matches!(
            verify_pinned_candidate(&bad_vid, &active),
            ReplayIntegrityVerdict::CorruptOrInvalid(_)
        ));
        drop(bad_vid);

        let mut no_tracks = cache.pin_for_verification(url, None).unwrap().unwrap();
        no_tracks.metadata.as_mut().unwrap().audio_tracks.clear();
        assert!(matches!(
            verify_pinned_candidate(&no_tracks, &active),
            ReplayIntegrityVerdict::CorruptOrInvalid(_)
        ));
        drop(no_tracks);

        let mut bad_dur = cache.pin_for_verification(url, None).unwrap().unwrap();
        bad_dur.metadata.as_mut().unwrap().verified_duration_ms = Some(10_000);
        assert!(matches!(
            verify_pinned_candidate(&bad_dur, &active),
            ReplayIntegrityVerdict::CorruptOrInvalid(_)
        ));
        drop(bad_dur);
        drop(base);
    }

    #[cfg(unix)]
    #[test]
    fn unix_permissions_enforce_owner_only_access_on_dirs_index_and_media() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("cache");
        let cache = ReplayCache::open(&root, 4 * 1024 * 1024).unwrap();
        let staging = cache
            .begin_download("https://example.com/clip", DownloadJobId(1))
            .unwrap();
        let stage_dir = staging.download_target().staging_directory.clone();
        assert_eq!(
            fs::symlink_metadata(&root).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::symlink_metadata(root.join("files"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            fs::symlink_metadata(root.join("staging"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            fs::symlink_metadata(&stage_dir)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );

        let staged = stage_dir.join("media.mp4");
        fs::write(&staged, b"owner-only").unwrap();
        let committed = cache
            .complete_download(staging, DownloadedMedia::new(staged, 10).unwrap(), 1)
            .unwrap();
        assert_eq!(
            fs::symlink_metadata(&committed.path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            fs::symlink_metadata(root.join("index.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    fn sha256_hex_bytes(bytes: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
        hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn stage_companion_mp4(
        stage_dir: &Path,
        name: &str,
        extension: &str,
        payload: &[u8],
    ) -> StagedCompanionTrack {
        let path = stage_dir.join(name);
        fs::write(&path, payload).unwrap();
        let file_revision = crate::replay_handoff::read_file_revision(&path).unwrap();
        StagedCompanionTrack {
            path,
            extension: extension.to_owned(),
            byte_len: payload.len() as u64,
            content_fingerprint: sha256_hex_bytes(payload),
            file_revision,
        }
    }

    fn valid_youtube_meta(video_id: &str) -> CachedMediaMetadata {
        use crate::replay_handoff::TrackDescriptor;

        CachedMediaMetadata {
            video_id: Some(video_id.to_owned()),
            duration_ms: Some(120_000),
            verified_duration_ms: Some(120_000),
            video_height: Some(1080),
            container_verified: true,
            has_video: Some(true),
            has_audio: Some(true),
            video_codec: Some("h264".to_owned()),
            fps_milli: Some(24_000),
            audio_tracks: vec![TrackDescriptor {
                id: 1,
                lang: Some("en".to_owned()),
                title: Some("Original".to_owned()),
                codec: Some("mp4a".to_owned()),
                default: true,
                external: false,
                external_filename: None,
            }],
            subtitle_tracks: Vec::new(),
            availability: Some("public".to_owned()),
        }
    }

    #[test]
    fn companion_tracks_commit_reopen_stats_eviction_and_pin_lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("cache");
        let main_bytes = minimal_mp4_bytes(4096);
        let video_bytes = minimal_mp4_bytes(2048);
        let audio_bytes = minimal_mp4_bytes(1024);
        let total_entry1 = (main_bytes.len() + video_bytes.len() + audio_bytes.len()) as u64;

        let url1 = "https://www.youtube.com/watch?v=Tai4Dh1suDY";
        let url2 = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
        let other_bytes = minimal_mp4_bytes(4096);
        let cap = total_entry1 + other_bytes.len() as u64 - 1;

        let cache = ReplayCache::open(&root, cap).unwrap();
        let staging1 = cache
            .begin_download_for_format(url1, DownloadJobId(1), Some("bestvideo+bestaudio"))
            .unwrap();
        let stage_dir1 = staging1.download_target().staging_directory.clone();
        let main_path1 = stage_dir1.join("media.mp4");
        fs::write(&main_path1, &main_bytes).unwrap();
        let companions1 = StagedCompanionTracks {
            video: stage_companion_mp4(&stage_dir1, "video.mp4", "mp4", &video_bytes),
            audio: stage_companion_mp4(&stage_dir1, "audio.m4a", "m4a", &audio_bytes),
        };
        let commit1 = cache
            .commit_with_metadata_and_companions(
                staging1,
                DownloadedMedia::new(main_path1, main_bytes.len() as u64).unwrap(),
                100,
                Some(sha256_hex_bytes(&main_bytes)),
                Some(valid_youtube_meta("Tai4Dh1suDY")),
                Some(companions1),
            )
            .unwrap();
        assert_eq!(commit1.evicted, 0);

        let stats = cache.stats().unwrap();
        assert_eq!(stats.entry_count, 1);
        assert_eq!(stats.used_bytes, total_entry1);

        // Reopen preserves companions, accounts all 3 bytes, and recover_abandoned keeps them.
        drop(cache);
        assert_eq!(ReplayCache::inspect(&root, cap).used_bytes, total_entry1);
        let cache = ReplayCache::open(&root, cap).unwrap();
        assert_eq!(cache.recover_abandoned(|_| false).unwrap(), 0);

        // Pin protects all 3 files from clear_unpinned.
        let cand = cache
            .pin_for_verification(url1, Some("bestvideo+bestaudio"))
            .unwrap()
            .unwrap();
        let comps = cand.companion_tracks.as_ref().unwrap().clone();
        assert!(comps.video.path.is_file());
        assert!(comps.audio.path.is_file());
        assert_eq!(
            verify_pinned_candidate(&cand, &AtomicBool::new(false)),
            ReplayIntegrityVerdict::Verified
        );
        let clear = cache.clear_unpinned().unwrap();
        assert_eq!(clear.removed, 0);
        assert_eq!(clear.retained_pinned, 1);
        assert!(cand.path.is_file());
        assert!(comps.video.path.is_file());
        assert!(comps.audio.path.is_file());
        drop(cand);

        // Quarantine + 2nd pin retains all 3 files until final pin drops, then unlinks all 3.
        let cand1 = cache
            .pin_for_verification(url1, Some("bestvideo+bestaudio"))
            .unwrap()
            .unwrap();
        let cand2 = cache
            .pin_for_verification(url1, Some("bestvideo+bestaudio"))
            .unwrap()
            .unwrap();
        let v_file = comps.video.path.clone();
        let a_file = comps.audio.path.clone();
        let m_file = cand1.path.clone();
        let ver = cand1.version();
        cache
            .quarantine_versioned(url1, Some("bestvideo+bestaudio"), ver, true, "test")
            .unwrap();
        drop(cand1);
        assert!(m_file.is_file());
        assert!(v_file.is_file());
        assert!(a_file.is_file());
        drop(cand2);
        assert!(!m_file.exists());
        assert!(!v_file.exists());
        assert!(!a_file.exists());

        // Re-commit url1 (now different mtime/generation), then insert url2 to evict all 3 files.
        let staging1b = cache
            .begin_download_for_format(url1, DownloadJobId(2), Some("bestvideo+bestaudio"))
            .unwrap();
        let stage_dir1b = staging1b.download_target().staging_directory.clone();
        let main_path1b = stage_dir1b.join("media.mp4");
        fs::write(&main_path1b, &main_bytes).unwrap();
        let companions1b = StagedCompanionTracks {
            video: stage_companion_mp4(&stage_dir1b, "video.mp4", "mp4", &video_bytes),
            audio: stage_companion_mp4(&stage_dir1b, "audio.m4a", "m4a", &audio_bytes),
        };
        let commit1b = cache
            .commit_with_metadata_and_companions(
                staging1b,
                DownloadedMedia::new(main_path1b, main_bytes.len() as u64).unwrap(),
                101,
                Some(sha256_hex_bytes(&main_bytes)),
                Some(valid_youtube_meta("Tai4Dh1suDY")),
                Some(companions1b),
            )
            .unwrap();
        let cand1b = cache
            .pin_for_verification(url1, Some("bestvideo+bestaudio"))
            .unwrap()
            .unwrap();
        let c_paths = cand1b.companion_tracks.as_ref().unwrap().clone();
        drop(cand1b);

        let staging2 = cache.begin_download(url2, DownloadJobId(3)).unwrap();
        let main_path2 = staging2
            .download_target()
            .staging_directory
            .join("media.mp4");
        fs::write(&main_path2, &other_bytes).unwrap();
        let commit2 = cache
            .commit_with_metadata(
                staging2,
                DownloadedMedia::new(main_path2, other_bytes.len() as u64).unwrap(),
                200,
                Some(sha256_hex_bytes(&other_bytes)),
                Some(valid_youtube_meta("dQw4w9WgXcQ")),
            )
            .unwrap();
        assert_eq!(commit2.evicted, 1);
        assert!(!commit1b.path.exists());
        assert!(!c_paths.video.path.exists());
        assert!(!c_paths.audio.path.exists());
    }

    #[test]
    fn companion_tracks_fail_closed_on_tampered_symlink_missing_or_unsafe_ext() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("cache");
        let cache = ReplayCache::open(&root, 4 * 1024 * 1024).unwrap();
        let url = "https://www.youtube.com/watch?v=Tai4Dh1suDY";

        let main_bytes = minimal_mp4_bytes(4096);
        let video_bytes = minimal_mp4_bytes(2048);
        let audio_bytes = minimal_mp4_bytes(1024);

        // Reject unsafe companion extensions cleanly without polluting cache.
        let bad_staging = cache.begin_download(url, DownloadJobId(1)).unwrap();
        let bad_dir = bad_staging.download_target().staging_directory.clone();
        let bad_main = bad_dir.join("media.mp4");
        fs::write(&bad_main, &main_bytes).unwrap();
        let bad_comps = StagedCompanionTracks {
            video: stage_companion_mp4(&bad_dir, "video.mp4", "../evil", &video_bytes),
            audio: stage_companion_mp4(&bad_dir, "audio.m4a", "m4a", &audio_bytes),
        };
        assert!(
            cache
                .commit_with_metadata_and_companions(
                    bad_staging,
                    DownloadedMedia::new(bad_main, main_bytes.len() as u64).unwrap(),
                    10,
                    Some(sha256_hex_bytes(&main_bytes)),
                    Some(valid_youtube_meta("Tai4Dh1suDY")),
                    Some(bad_comps),
                )
                .is_err()
        );
        assert_eq!(cache.stats().unwrap().entry_count, 0);

        // Commit valid companions and verify corruption / missing / symlink fails closed.
        let staging = cache.begin_download(url, DownloadJobId(2)).unwrap();
        let stage_dir = staging.download_target().staging_directory.clone();
        let main_path = stage_dir.join("media.mp4");
        fs::write(&main_path, &main_bytes).unwrap();
        let comps = StagedCompanionTracks {
            video: stage_companion_mp4(&stage_dir, "video.mp4", "mp4", &video_bytes),
            audio: stage_companion_mp4(&stage_dir, "audio.m4a", "m4a", &audio_bytes),
        };
        cache
            .commit_with_metadata_and_companions(
                staging,
                DownloadedMedia::new(main_path, main_bytes.len() as u64).unwrap(),
                20,
                Some(sha256_hex_bytes(&main_bytes)),
                Some(valid_youtube_meta("Tai4Dh1suDY")),
                Some(comps),
            )
            .unwrap();

        let cand = cache.pin_for_verification(url, None).unwrap().unwrap();
        let audio_path = cand.companion_tracks.as_ref().unwrap().audio.path.clone();
        let mut tampered_audio = audio_bytes.clone();
        tampered_audio[0] ^= 0xFF;
        fs::write(&audio_path, &tampered_audio).unwrap();
        assert!(matches!(
            verify_pinned_candidate(&cand, &AtomicBool::new(false)),
            ReplayIntegrityVerdict::CorruptOrInvalid(_)
        ));
        drop(cand);

        // Missing companion invalidates unpinned entry cleanly.
        fs::remove_file(&audio_path).unwrap();
        assert!(cache.pin_for_verification(url, None).unwrap().is_none());
        assert_eq!(cache.stats().unwrap().entry_count, 0);

        #[cfg(unix)]
        {
            let staging2 = cache.begin_download(url, DownloadJobId(3)).unwrap();
            let stage_dir2 = staging2.download_target().staging_directory.clone();
            let main_path2 = stage_dir2.join("media.mp4");
            fs::write(&main_path2, &main_bytes).unwrap();
            let comps2 = StagedCompanionTracks {
                video: stage_companion_mp4(&stage_dir2, "video.mp4", "mp4", &video_bytes),
                audio: stage_companion_mp4(&stage_dir2, "audio.m4a", "m4a", &audio_bytes),
            };
            cache
                .commit_with_metadata_and_companions(
                    staging2,
                    DownloadedMedia::new(main_path2, main_bytes.len() as u64).unwrap(),
                    30,
                    Some(sha256_hex_bytes(&main_bytes)),
                    Some(valid_youtube_meta("Tai4Dh1suDY")),
                    Some(comps2),
                )
                .unwrap();

            let cand2 = cache.pin_for_verification(url, None).unwrap().unwrap();
            let video_path2 = cand2.companion_tracks.as_ref().unwrap().video.path.clone();
            let decoy = dir.path().join("decoy.mp4");
            fs::write(&decoy, &video_bytes).unwrap();
            fs::remove_file(&video_path2).unwrap();
            std::os::unix::fs::symlink(&decoy, &video_path2).unwrap();
            assert!(matches!(
                verify_pinned_candidate(&cand2, &AtomicBool::new(false)),
                ReplayIntegrityVerdict::CorruptOrInvalid(_)
            ));
            drop(cand2);
            assert!(cache.pin_for_verification(url, None).unwrap().is_none());
        }
    }

    fn iso_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut bytes = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
        bytes.extend_from_slice(kind);
        bytes.extend_from_slice(payload);
        bytes
    }

    /// A version 0 fragment index of these `(bytes, milliseconds)` fragments.
    fn fragment_index(fragments: &[(u32, u32)]) -> Vec<u8> {
        let mut index = vec![0; 4];
        index.extend_from_slice(&1_u32.to_be_bytes());
        index.extend_from_slice(&1000_u32.to_be_bytes());
        index.extend_from_slice(&[0; 8]);
        index.extend_from_slice(&[0; 2]);
        index.extend_from_slice(&(fragments.len() as u16).to_be_bytes());
        for (bytes, milliseconds) in fragments {
            index.extend_from_slice(&bytes.to_be_bytes());
            index.extend_from_slice(&milliseconds.to_be_bytes());
            index.extend_from_slice(&0x9000_0000_u32.to_be_bytes());
        }
        iso_box(b"sidx", &index)
    }

    /// A fragmented MP4 track the way a split download delivers it: the movie header,
    /// one fragment index, then the fragments. Each fragment is `(bytes, milliseconds)`.
    /// Returns the file and the offset of its first fragment.
    fn fragmented_track(handler: &[u8; 4], fragments: &[(u32, u32)]) -> (Vec<u8>, usize) {
        let mut handler_payload = vec![0; 8];
        handler_payload.extend_from_slice(handler);
        handler_payload.extend_from_slice(&[0; 13]);
        let movie = iso_box(
            b"moov",
            &iso_box(
                b"trak",
                &iso_box(b"mdia", &iso_box(b"hdlr", &handler_payload)),
            ),
        );
        let mut file = iso_box(b"ftyp", b"dash\0\0\0\0iso6");
        file.extend_from_slice(&movie);
        file.extend_from_slice(&fragment_index(fragments));
        let first_fragment = file.len();
        for (bytes, _) in fragments {
            file.extend(std::iter::repeat_n(0xAB, *bytes as usize));
        }
        (file, first_fragment)
    }

    const FOUR_FRAGMENTS: [(u32, u32); 4] = [(1000, 5000); 4];

    fn open_rules() -> PartialCopyRules {
        PartialCopyRules {
            reader_blocks_rename: false,
            min_lead_seconds: 2.0,
            ..PartialCopyRules::for_this_platform()
        }
    }

    /// A download in progress with these files in its staging directory.
    fn staged(files: &[(&str, &[u8])]) -> (tempfile::TempDir, ReplayCacheStaging) {
        let root = tempfile::tempdir().unwrap();
        let cache = ReplayCache::open(root.path(), 1 << 20).unwrap();
        let staging = cache
            .begin_download("https://example.com/long", DownloadJobId(1))
            .unwrap();
        for (name, bytes) in files {
            fs::write(staging.directory.join(name), bytes).unwrap();
        }
        (root, staging)
    }

    #[test]
    fn an_index_of_the_first_segment_only_is_not_taken_for_the_whole_video() {
        // One index at the head of every segment, as common packagers write it.
        let (mut video, _) = fragmented_track(b"vide", &[(1000, 5000)]);
        let one_segment = video.len();
        video.extend_from_slice(&fragment_index(&[(1000, 5000)]));
        video.extend(std::iter::repeat_n(0xAB, 1000));
        let audio: (&str, &[u8]) = ("media.f2.m4a", b"finished audio");
        let page = |seconds| PartialCopyRules {
            page_duration_seconds: Some(seconds),
            ..open_rules()
        };

        // The second segment is on disk: the file goes on where the index ends.
        for (name, header) in [
            ("media.f1.mp4.part", b"sidx"),
            ("media.f1.mp4", b"sidx"),
            ("media.f1.mp4", b"styp"),
            ("media.f1.mp4", b"moof"),
        ] {
            video[one_segment + 4..one_segment + 8].copy_from_slice(header);
            let (_root, staging) = staged(&[(name, video.as_slice()), audio]);
            for start in [0.0, 2400.0] {
                assert_eq!(
                    staging.partial_copy(start, &open_rules()),
                    Err(PartialCopyRefusal::NoFragmentIndex),
                    "{name} {start}"
                );
            }
        }
        // The next header is not whole yet.
        let (_root, staging) = staged(&[("media.f1.mp4.part", &video[..one_segment + 5]), audio]);
        assert_eq!(
            staging.partial_copy(0.0, &page(5.0)),
            Err(PartialCopyRefusal::NoFragmentIndex)
        );

        // Only the first segment is on disk. Nothing in the file says more will come.
        let (_root, staging) = staged(&[("media.f1.mp4.part", &video[..one_segment]), audio]);
        for rules in [open_rules(), page(2400.0)] {
            for start in [0.0, 2400.0] {
                assert_eq!(
                    staging.partial_copy(start, &rules),
                    Err(PartialCopyRefusal::IndexShorterThanVideo)
                );
            }
        }
        // The page says five seconds: that is the video. While it grows it has an end,
        // and its start has to be on disk like any other.
        let copy = staging.partial_copy(0.0, &page(5.0)).unwrap();
        assert!(!copy.complete);
        assert_eq!(copy.covered_seconds, 5.0);
        assert_eq!(
            staging.partial_copy(4.0, &page(5.0)),
            Err(PartialCopyRefusal::StartNotCovered)
        );
        // A shorter index is refused for a finished video too.
        let (_root, staging) = staged(&[("media.f1.mp4", &video[..one_segment]), audio]);
        assert_eq!(
            staging.partial_copy(0.0, &page(2400.0)),
            Err(PartialCopyRefusal::IndexShorterThanVideo)
        );
        assert!(staging.partial_copy(0.0, &open_rules()).unwrap().complete);
    }

    #[test]
    fn the_index_of_a_long_video_is_read_whole() {
        // Two hours in fragments of two seconds: the index alone takes 43 KB.
        let (video, first_fragment) = fragmented_track(b"vide", &[(10, 2000); 3600]);
        let (_root, staging) = staged(&[
            ("media.f1.mp4.part", &video[..first_fragment + 1000]),
            ("media.f2.m4a", b"finished audio".as_slice()),
        ]);
        let copy = staging.partial_copy(0.0, &open_rules()).unwrap();
        assert_eq!(copy.covered_seconds, 200.0);
        assert_eq!(copy.duration_seconds, 7200.0);
    }

    #[test]
    fn an_open_that_continues_a_copy_needs_the_last_two_fragments_as_its_lead() {
        // Six fragments of forty seconds; five of them are on disk.
        let (video, first_fragment) = fragmented_track(b"vide", &[(1000, 40_000); 6]);
        let (_root, staging) = staged(&[
            ("media.f1.mp4.part", &video[..first_fragment + 5000]),
            ("media.f2.m4a", b"finished audio".as_slice()),
        ]);
        let lead = |seconds| PartialCopyRules {
            min_lead_seconds: seconds,
            ..open_rules()
        };
        let two_fragments = |seconds| PartialCopyRules {
            lead_spans_two_fragments: true,
            ..lead(seconds)
        };
        assert_eq!(
            staging
                .partial_copy(130.0, &lead(60.0))
                .unwrap()
                .covered_seconds,
            200.0
        );
        assert_eq!(
            staging.partial_copy(130.0, &two_fragments(60.0)),
            Err(PartialCopyRefusal::StartNotCovered)
        );
        assert!(staging.partial_copy(120.0, &two_fragments(60.0)).is_ok());
        // The longer of the two is the lead.
        assert_eq!(
            staging.partial_copy(100.0, &two_fragments(110.0)),
            Err(PartialCopyRefusal::StartNotCovered)
        );
    }

    #[test]
    fn a_partial_copy_plays_exactly_the_fragments_that_are_on_disk() {
        let root = tempfile::tempdir().unwrap();
        let cache = ReplayCache::open(root.path(), 1 << 20).unwrap();
        let staging = cache
            .begin_download("https://example.com/long", DownloadJobId(1))
            .unwrap();
        let directory = staging.download_target().staging_directory;
        let (video, first_fragment) = fragmented_track(b"vide", &FOUR_FRAGMENTS);
        let growing = directory.join("media.f401.mp4.part");
        let audio = directory.join("media.f251.webm");
        fs::write(&audio, b"finished audio").unwrap();

        // Two fragments and half of the third: ten seconds play, not twelve and a half.
        fs::write(&growing, &video[..first_fragment + 2500]).unwrap();
        let copy = staging.partial_copy(0.0, &open_rules()).unwrap();
        assert_eq!(copy.video, growing);
        assert_eq!(copy.audio, audio);
        assert_eq!(copy.covered_seconds, 10.0);
        assert_eq!(copy.duration_seconds, 20.0);
        assert!(!copy.complete);
        assert_eq!(copy.video_bytes, (first_fragment + 2500) as u64);
        assert_eq!(staging.partial_copy(8.0, &open_rules()), Ok(copy));
        assert_eq!(
            staging.partial_copy(8.5, &open_rules()),
            Err(PartialCopyRefusal::StartNotCovered)
        );

        // The download goes on: the same question now reaches further.
        fs::write(&growing, &video[..first_fragment + 3000]).unwrap();
        let copy = staging.partial_copy(13.0, &open_rules()).unwrap();
        assert_eq!(copy.covered_seconds, 15.0);
        // Asking changed nothing the downloader owns.
        assert_eq!(fs::read(&growing).unwrap(), &video[..first_fragment + 3000]);

        // The video is finished and renamed while the tracks are being merged.
        fs::remove_file(&growing).unwrap();
        let finished = directory.join("media.f401.mp4");
        fs::write(&finished, &video).unwrap();
        fs::write(directory.join("media.temp.webm"), b"merging").unwrap();
        let copy = staging.partial_copy(19.5, &open_rules()).unwrap();
        assert_eq!(copy.video, finished);
        assert!(copy.complete);
        assert_eq!(copy.covered_seconds, 20.0);

        // A partial copy is staged bytes of the cache and leaves with its download.
        assert!(cache.stats().unwrap().staged_bytes >= video.len() as u64);
        cache.abandon_download(staging).unwrap();
        assert!(!finished.exists() && !audio.exists());
        assert_eq!(cache.stats().unwrap().staged_bytes, 0);
    }

    #[test]
    fn a_platform_whose_readers_block_a_rename_never_opens_a_partial_copy() {
        let root = tempfile::tempdir().unwrap();
        let cache = ReplayCache::open(root.path(), 1 << 20).unwrap();
        let staging = cache
            .begin_download("https://example.com/long", DownloadJobId(1))
            .unwrap();
        let directory = staging.download_target().staging_directory;
        let (video, first_fragment) = fragmented_track(b"vide", &FOUR_FRAGMENTS);
        fs::write(
            directory.join("media.f401.mp4.part"),
            &video[..first_fragment + 3000],
        )
        .unwrap();
        fs::write(directory.join("media.f251.webm"), b"finished audio").unwrap();
        assert!(staging.partial_copy(0.0, &open_rules()).is_ok());

        let rules = PartialCopyRules {
            reader_blocks_rename: true,
            ..open_rules()
        };
        assert_eq!(
            staging.partial_copy(0.0, &rules),
            Err(PartialCopyRefusal::ReaderBlocksRename)
        );
        assert_eq!(
            PartialCopyRules::for_this_platform().reader_blocks_rename,
            cfg!(windows)
        );
    }

    #[test]
    fn a_partial_copy_the_engine_would_play_wrong_is_refused() {
        let (video, first_fragment) = fragmented_track(b"vide", &FOUR_FRAGMENTS);
        let part = &video[..first_fragment + 3000];
        let (sound, sound_start) = fragmented_track(b"soun", &FOUR_FRAGMENTS);
        type Files<'a> = &'a [(&'a str, &'a [u8])];
        let cases: [(Files, PartialCopyRefusal); 6] = [
            // The audio is the growing file: the picture would play in silence.
            (
                &[
                    ("media.f401.mp4.part", part),
                    ("media.f251.webm.part", b"half".as_slice()),
                ],
                PartialCopyRefusal::AudioIncomplete,
            ),
            (
                &[
                    ("media.f401.mp4.part", part),
                    ("media.f251.webm", b"".as_slice()),
                ],
                PartialCopyRefusal::AudioIncomplete,
            ),
            // A video without a fragment index at its start (VP9 in WebM).
            (
                &[
                    (
                        "media.f313.webm.part",
                        b"\x1a\x45\xdf\xa3 no index".as_slice(),
                    ),
                    ("media.f251.webm", b"finished audio".as_slice()),
                ],
                PartialCopyRefusal::NoFragmentIndex,
            ),
            // The growing file is the audio of a video-first download.
            (
                &[
                    ("media.f140.m4a.part", &sound[..sound_start + 3000]),
                    (
                        "media.f313.webm",
                        b"\x1a\x45\xdf\xa3 finished video".as_slice(),
                    ),
                ],
                PartialCopyRefusal::NoFragmentIndex,
            ),
            (
                &[("media.f401.mp4.part", part)],
                PartialCopyRefusal::NotTwoTracks,
            ),
            (
                &[
                    ("media.f401.mp4.part", part),
                    ("media.f399.mp4", video.as_slice()),
                ],
                PartialCopyRefusal::NotTwoTracks,
            ),
        ];
        for (index, (files, refusal)) in cases.into_iter().enumerate() {
            let root = tempfile::tempdir().unwrap();
            let cache = ReplayCache::open(root.path(), 1 << 20).unwrap();
            let staging = cache
                .begin_download("https://example.com/long", DownloadJobId(1))
                .unwrap();
            let directory = staging.download_target().staging_directory;
            // What a download leaves beside its tracks is not a track.
            fs::write(directory.join("media.webm"), b"merged").unwrap();
            fs::write(directory.join("media.f401.mp4.ytdl"), b"{}").unwrap();
            for (name, bytes) in files {
                fs::write(directory.join(name), bytes).unwrap();
            }
            assert_eq!(
                staging.partial_copy(0.0, &open_rules()),
                Err(refusal),
                "case {index}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_partial_copy_never_follows_a_link_out_of_staging() {
        let root = tempfile::tempdir().unwrap();
        let cache = ReplayCache::open(root.path().join("cache"), 1 << 20).unwrap();
        let staging = cache
            .begin_download("https://example.com/long", DownloadJobId(1))
            .unwrap();
        let directory = staging.download_target().staging_directory;
        let (video, _) = fragmented_track(b"vide", &FOUR_FRAGMENTS);
        let outside = root.path().join("outside.mp4");
        fs::write(&outside, &video).unwrap();
        std::os::unix::fs::symlink(&outside, directory.join("media.f401.mp4")).unwrap();
        fs::write(directory.join("media.f251.webm"), b"finished audio").unwrap();
        assert_eq!(
            staging.partial_copy(0.0, &open_rules()),
            Err(PartialCopyRefusal::Io)
        );
    }

    #[test]
    fn fragment_coverage_reads_both_index_versions_and_refuses_what_it_cannot_bound() {
        let (video, first_fragment) = fragmented_track(b"vide", &FOUR_FRAGMENTS);
        let head = &video[..first_fragment];
        let at = |bytes: usize| fragment_coverage(head, (first_fragment + bytes) as u64).unwrap();
        assert_eq!(at(0).covered_seconds, 0.0);
        assert_eq!(at(999).covered_seconds, 0.0);
        assert_eq!(at(1000).covered_seconds, 5.0);
        assert_eq!(at(3999).covered_seconds, 15.0);
        assert!(!at(3999).complete);
        assert!(at(4000).complete);
        assert_eq!(at(4000).total_seconds, 20.0);

        // Version 1 keeps 64-bit times and offsets; the first fragment starts 16 bytes on.
        let movie_end = head.len() - (8 + 24 + 4 * 12);
        let mut wide = head[..movie_end].to_vec();
        let mut index = vec![1, 0, 0, 0];
        index.extend_from_slice(&1_u32.to_be_bytes());
        index.extend_from_slice(&1000_u32.to_be_bytes());
        index.extend_from_slice(&0_u64.to_be_bytes());
        index.extend_from_slice(&16_u64.to_be_bytes());
        index.extend_from_slice(&[0, 0, 0, 1]);
        index.extend_from_slice(&500_u32.to_be_bytes());
        index.extend_from_slice(&7000_u32.to_be_bytes());
        index.extend_from_slice(&0_u32.to_be_bytes());
        wide.extend_from_slice(&iso_box(b"sidx", &index));
        let end = wide.len() as u64 + 16 + 500;
        assert_eq!(
            fragment_coverage(&wide, end - 1).unwrap().covered_seconds,
            0.0
        );
        assert_eq!(fragment_coverage(&wide, end).unwrap().covered_seconds, 7.0);

        // An index cut off by the end of the head, an audio-only file, an index of indexes.
        assert_eq!(fragment_coverage(&head[..head.len() - 1], u64::MAX), None);
        let (sound, sound_start) = fragmented_track(b"soun", &FOUR_FRAGMENTS);
        assert_eq!(fragment_coverage(&sound[..sound_start], u64::MAX), None);
        let mut nested = head.to_vec();
        let reference = nested.len() - 4 * 12;
        nested[reference] |= 0x80;
        assert_eq!(fragment_coverage(&nested, u64::MAX), None);
    }

    #[test]
    fn fragment_coverage_reads_a_video_written_by_ffmpeg() {
        // Twelve one-second fragments of a 64x36 test pattern with the index up front,
        // the layout a split download delivers. The last fragment ends at byte 10583.
        let video = fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fragmented-video.mp4"),
        )
        .unwrap();
        let at = |bytes: u64| fragment_coverage(&video, bytes).unwrap();
        assert_eq!(at(3000).covered_seconds, 1.0);
        assert_eq!(at(5429).covered_seconds, 5.0);
        assert_eq!(at(5429).total_seconds, 12.0);
        assert_eq!(at(10582).covered_seconds, 11.0);
        assert!(!at(10582).complete);
        assert!(at(10583).complete);
        assert_eq!(at(10583).covered_seconds, 12.0);
        // The index ends at byte 925: that much of the file answers, a byte less does not.
        assert_eq!(
            fragment_coverage(&video[..925], 5429).map(|coverage| coverage.covered_seconds),
            Some(5.0)
        );
        assert_eq!(fragment_coverage(&video[..924], 5429), None);
    }
}
