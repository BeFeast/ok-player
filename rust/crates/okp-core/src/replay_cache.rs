//! Complete, bounded replay files keyed by the original page URL.
//!
//! Only a successful native download can be promoted. Pins protect files used by
//! playback or export; filenames and partial directories remain cache-owned.
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::media_download::{
    DownloadJobId, DownloadPurpose, DownloadRejection, DownloadTarget, DownloadedMedia,
    MediaDownloadOutcome, MediaDownloadProgress, MediaDownloadRequest, validate_public_http_url,
};
use crate::url_resolver;

pub const DEFAULT_REPLAY_CACHE_CAPACITY_BYTES: u64 = 5 * 1024 * 1024 * 1024;
pub const MIN_REPLAY_CACHE_CAPACITY_BYTES: u64 = 1;
pub const MAX_REPLAY_CACHE_CAPACITY_BYTES: u64 = 50 * 1024 * 1024 * 1024;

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

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Entry {
    file: String,
    extension: String,
    byte_len: u64,
    modified_ns: u64,
    last_used: i64,
    #[serde(default)]
    format_selector: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Index {
    version: u32,
    entries: BTreeMap<String, Entry>,
}

impl Default for Index {
    fn default() -> Self {
        Self {
            version: 1,
            entries: BTreeMap::new(),
        }
    }
}

struct Inner {
    root: PathBuf,
    capacity: u64,
    index: Index,
    pins: BTreeMap<String, usize>,
}

#[derive(Clone)]
pub struct ReplayCache {
    inner: Arc<Mutex<Inner>>,
}

pub struct ReplayCachePin {
    inner: Arc<Mutex<Inner>>,
    file: String,
}

impl Drop for ReplayCachePin {
    fn drop(&mut self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = inner.pins.get_mut(&self.file) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                inner.pins.remove(&self.file);
            }
        }
    }
}

pub struct AcquiredReplay {
    pub source_url: String,
    pub path: PathBuf,
    pub extension: String,
    pub byte_len: u64,
    pub pin: ReplayCachePin,
}

pub struct ReplayCacheStaging {
    root: PathBuf,
    directory: PathBuf,
    source_url: String,
    format_selector: Option<String>,
    max_bytes: u64,
}

impl ReplayCacheStaging {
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
        fs::create_dir_all(root.join("files"))?;
        fs::create_dir_all(root.join("staging"))?;
        let index = match fs::read(root.join("index.json")) {
            Ok(bytes) => serde_json::from_slice::<Index>(&bytes)
                .ok()
                .filter(|i| i.version == 1)
                .unwrap_or_default(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Index::default(),
            Err(e) => return Err(e),
        };
        let mut inner = Inner {
            root,
            capacity: capacity_bytes,
            index,
            pins: BTreeMap::new(),
        };
        inner
            .index
            .entries
            .retain(|_, entry| valid_name(&entry.file));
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
            .filter(|e| inner.pins.contains_key(&e.file))
            .map(|e| e.byte_len)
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
        Ok(ReplayCacheStaging {
            root: inner.root.clone(),
            directory,
            source_url: source_url.into(),
            format_selector: format_selector.map(str::to_owned),
            max_bytes: available,
        })
    }

    pub fn complete_download(
        &self,
        staging: ReplayCacheStaging,
        media: DownloadedMedia,
        now_unix: i64,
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
        let mut eviction_urls = Vec::new();
        let total = owned_bytes(&inner.root.join("files"))?
            .saturating_add(owned_bytes(&inner.root.join("staging"))?);
        let mut required = total.saturating_sub(inner.capacity);
        for url in eviction_order(&inner) {
            if required == 0 {
                break;
            }
            let bytes = inner.index.entries.get(&url).map_or(0, |e| e.byte_len);
            eviction_urls.push(url);
            required = required.saturating_sub(bytes);
        }
        if required != 0 {
            return Err(io::Error::other("cache capacity is exhausted"));
        }
        if let Some(old) = inner.index.entries.get(&staging.source_url)
            && inner.pins.contains_key(&old.file)
        {
            return Err(io::Error::other("existing replay is in use"));
        }
        let name = format!(
            "{}.{}",
            staging.directory.file_name().unwrap().to_string_lossy(),
            media.extension
        );
        let destination = inner.root.join("files").join(&name);
        if destination.exists() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "cache output exists",
            ));
        }
        fs::rename(&source, &destination)?;
        let entry = Entry {
            file: name,
            extension: media.extension,
            byte_len: media.byte_len,
            modified_ns: modified_ns(&metadata),
            last_used: now_unix,
            format_selector: staging.format_selector.clone(),
        };
        // Persist the complete replacement index before reclaiming old media.
        // A failed promotion must leave previously usable replays intact.
        let previous_index = inner.index.clone();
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
            let _ = fs::remove_file(&destination);
            return Err(error);
        }
        for old in retired {
            let _ = fs::remove_file(inner.root.join("files").join(old.file));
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

    pub fn acquire(&self, source_url: &str, now_unix: i64) -> io::Result<Option<AcquiredReplay>> {
        self.acquire_for_format(source_url, None, now_unix)
    }

    pub fn acquire_for_format(
        &self,
        source_url: &str,
        format_selector: Option<&str>,
        now_unix: i64,
    ) -> io::Result<Option<AcquiredReplay>> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = inner.index.entries.get(source_url).cloned() else {
            return Ok(None);
        };
        if entry.format_selector.as_deref() != format_selector {
            return Ok(None);
        }
        let path = inner.root.join("files").join(&entry.file);
        let valid = fs::symlink_metadata(&path).is_ok_and(|m| {
            m.file_type().is_file()
                && m.len() == entry.byte_len
                && modified_ns(&m) == entry.modified_ns
        });
        if !valid {
            if !inner.pins.contains_key(&entry.file) {
                remove_entry(&mut inner, source_url)?;
                persist(&inner)?;
            }
            return Ok(None);
        }
        inner.index.entries.get_mut(source_url).unwrap().last_used = now_unix;
        persist(&inner)?;
        *inner.pins.entry(entry.file.clone()).or_default() += 1;
        Ok(Some(AcquiredReplay {
            source_url: source_url.into(),
            path,
            extension: entry.extension,
            byte_len: entry.byte_len,
            pin: ReplayCachePin {
                inner: Arc::clone(&self.inner),
                file: entry.file,
            },
        }))
    }

    pub fn invalidate(&self, source_url: &str) -> io::Result<bool> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner
            .index
            .entries
            .get(source_url)
            .is_some_and(|e| inner.pins.contains_key(&e.file))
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
                        && inner.index.entries.values().any(|entry| entry.file == name))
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
            .fold(0_u64, |acc, e| acc.saturating_add(e.byte_len));
        let mut required = used.saturating_sub(inner.capacity);
        if required == 0 {
            return Ok(0);
        }
        let mut eviction_urls = Vec::new();
        for url in eviction_order(&inner) {
            if required == 0 {
                break;
            }
            let bytes = inner.index.entries.get(&url).map_or(0, |e| e.byte_len);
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
            let _ = fs::remove_file(inner.root.join("files").join(old.file));
        }
        Ok(evicted)
    }

    /// Non-mutating check for whether a valid, uncorrupted replay file exists
    /// for `(source_url, format_selector)`.
    #[must_use]
    pub fn contains_for_format(&self, source_url: &str, format_selector: Option<&str>) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = inner.index.entries.get(source_url) else {
            return false;
        };
        if entry.format_selector.as_deref() != format_selector {
            return false;
        }
        let path = inner.root.join("files").join(&entry.file);
        fs::symlink_metadata(&path).is_ok_and(|m| {
            m.file_type().is_file()
                && m.len() == entry.byte_len
                && modified_ns(&m) == entry.modified_ns
        })
    }

    /// Current entry counts, pin count, owned bytes on disk, and capacity.
    pub fn stats(&self) -> io::Result<ReplayCacheStats> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut entry_count = 0_u64;
        let mut used_bytes = 0_u64;
        for entry in inner.index.entries.values() {
            let path = inner.root.join("files").join(&entry.file);
            if fs::symlink_metadata(&path).is_ok_and(|m| {
                m.file_type().is_file()
                    && m.len() == entry.byte_len
                    && modified_ns(&m) == entry.modified_ns
            }) {
                entry_count += 1;
                used_bytes = used_bytes.saturating_add(entry.byte_len);
            }
        }
        let pinned_count = inner
            .index
            .entries
            .values()
            .filter(|entry| inner.pins.contains_key(&entry.file))
            .count() as u64;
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
        for entry in index.entries.values() {
            if valid_name(&entry.file)
                && fs::symlink_metadata(files_dir.join(&entry.file)).is_ok_and(|m| {
                    m.file_type().is_file()
                        && m.len() == entry.byte_len
                        && modified_ns(&m) == entry.modified_ns
                })
            {
                entry_count += 1;
                used_bytes = used_bytes.saturating_add(entry.byte_len);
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

fn is_manifest_content_type(content_type: &str) -> bool {
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    matches!(
        mime.as_str(),
        "application/vnd.apple.mpegurl"
            | "application/x-mpegurl"
            | "audio/mpegurl"
            | "audio/x-mpegurl"
            | "application/dash+xml"
            | "application/pls+xml"
    )
}

/// Infer a normalized media file extension for a direct HTTP(S) response.
/// Rejects manifests, HTML, JSON, and plain text.
#[must_use]
pub fn infer_direct_media_extension(url: &str, content_type: Option<&str>) -> Option<String> {
    if has_manifest_extension(url) {
        return None;
    }
    if let Some(ct) = content_type {
        let mime = ct
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if is_manifest_content_type(&mime)
            || mime.starts_with("text/")
            || mime == "application/json"
            || mime == "application/xml"
            || mime == "application/xhtml+xml"
        {
            return None;
        }
        let from_mime = match mime.as_str() {
            "video/mp4" => Some("mp4"),
            "video/x-m4v" => Some("m4v"),
            "video/webm" => Some("webm"),
            "video/x-matroska" => Some("mkv"),
            "video/quicktime" => Some("mov"),
            "video/mp2t" => Some("ts"),
            "video/ogg" => Some("ogv"),
            "audio/mpeg" => Some("mp3"),
            "audio/mp4" | "audio/x-m4a" => Some("m4a"),
            "audio/webm" => Some("weba"),
            "audio/ogg" => Some("ogg"),
            "audio/opus" => Some("opus"),
            "audio/flac" => Some("flac"),
            "audio/wav" | "audio/x-wav" => Some("wav"),
            _ => None,
        };
        if let Some(ext) = from_mime {
            return Some(ext.to_owned());
        }
    }
    let ext = url_path_extension(url)?;
    match ext.as_str() {
        "mp4" | "m4v" | "mkv" | "webm" | "mov" | "ts" | "ogv" | "mp3" | "m4a" | "ogg" | "opus"
        | "flac" | "wav" | "aac" => Some(ext),
        _ => None,
    }
}

fn is_loopback_http_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("http://127.0.0.1:")
        || lower.starts_with("http://127.0.0.1/")
        || lower.starts_with("http://localhost:")
        || lower.starts_with("http://localhost/")
        || lower.starts_with("http://[::1]:")
        || lower.starts_with("http://[::1]/")
}

/// Download a direct public HTTP(S) on-demand media file into caller-owned
/// staging, enforcing `request.max_bytes`, cancellation, and non-manifest checks.
pub fn download_direct_http_media(
    request: &MediaDownloadRequest,
    job_id: DownloadJobId,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(MediaDownloadProgress),
) -> MediaDownloadOutcome {
    if cancel.load(Ordering::Acquire) {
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
    if has_manifest_extension(&request.source_url) {
        return MediaDownloadOutcome::Rejected(DownloadRejection::Playlist);
    }
    if !is_direct_replay_eligible(&request.source_url) {
        return MediaDownloadOutcome::Rejected(DownloadRejection::InvalidUrl);
    }

    let mut config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(600)))
        .timeout_connect(Some(Duration::from_secs(5)))
        .timeout_recv_response(Some(Duration::from_secs(15)))
        .max_redirects(3)
        .http_status_as_error(false);
    if is_loopback_http_url(&request.source_url) {
        config = config.proxy(None);
    }
    let agent = ureq::Agent::new_with_config(config.build());
    let is_user_save = request.purpose == DownloadPurpose::UserSave;
    let user_agent = if is_user_save {
        "OK-Player-SaveVideo/1.0"
    } else {
        "OK-Player-ReplayCache/1.0"
    };
    let response = match agent
        .get(&request.source_url)
        .header("User-Agent", user_agent)
        .call()
    {
        Ok(response) => response,
        Err(error) => {
            return if cancel.load(Ordering::Acquire) {
                MediaDownloadOutcome::Cancelled
            } else {
                MediaDownloadOutcome::Failed {
                    message: if is_user_save {
                        format!("Direct video download failed: {error}")
                    } else {
                        format!("Direct replay download failed: {error}")
                    },
                }
            };
        }
    };

    if cancel.load(Ordering::Acquire) {
        return MediaDownloadOutcome::Cancelled;
    }
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return MediaDownloadOutcome::Failed {
            message: if is_user_save {
                format!("Video source returned HTTP {status}")
            } else {
                format!("Replay source returned HTTP {status}")
            },
        };
    }

    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    if content_type
        .as_deref()
        .is_some_and(is_manifest_content_type)
    {
        return MediaDownloadOutcome::Rejected(DownloadRejection::Playlist);
    }
    let Some(extension) =
        infer_direct_media_extension(&request.source_url, content_type.as_deref())
    else {
        return MediaDownloadOutcome::Failed {
            message: "Replay source is not a supported downloadable media file".to_owned(),
        };
    };

    let content_length = response
        .headers()
        .get("content-length")
        .and_then(|value| value.to_str().ok())
        .and_then(|raw| raw.trim().parse::<u64>().ok());
    if let Some(total) = content_length
        && total > request.max_bytes
    {
        return MediaDownloadOutcome::Failed {
            message: "Exceeds replay cache limit".to_owned(),
        };
    }

    let part_path = request
        .target
        .staging_directory
        .join(format!("{}.{extension}.part", request.target.file_stem));
    let final_path = request
        .target
        .staging_directory
        .join(format!("{}.{extension}", request.target.file_stem));

    let mut file = match File::create(&part_path) {
        Ok(file) => file,
        Err(error) => {
            return MediaDownloadOutcome::Failed {
                message: format!("Could not create replay staging file: {error}"),
            };
        }
    };

    let mut reader = response.into_body().into_reader();
    let mut buffer = [0_u8; 16 * 1024];
    let mut downloaded: u64 = 0;
    let mut last_reported: u64 = 0;
    loop {
        if cancel.load(Ordering::Acquire) {
            drop(file);
            let _ = fs::remove_file(&part_path);
            return MediaDownloadOutcome::Cancelled;
        }
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                let next_total = downloaded.saturating_add(read as u64);
                if next_total > request.max_bytes {
                    drop(file);
                    let _ = fs::remove_file(&part_path);
                    return MediaDownloadOutcome::Failed {
                        message: "Exceeds replay cache limit".to_owned(),
                    };
                }
                if let Err(error) = file.write_all(&buffer[..read]) {
                    drop(file);
                    let _ = fs::remove_file(&part_path);
                    return MediaDownloadOutcome::Failed {
                        message: format!("Could not write replay staging file: {error}"),
                    };
                }
                downloaded = next_total;
                if downloaded == read as u64
                    || downloaded.saturating_sub(last_reported) >= 64 * 1024
                {
                    last_reported = downloaded;
                    on_progress(MediaDownloadProgress {
                        job_id,
                        downloaded_bytes: downloaded,
                        total_bytes: content_length,
                    });
                }
            }
            Err(error) => {
                drop(file);
                let _ = fs::remove_file(&part_path);
                return if cancel.load(Ordering::Acquire) {
                    MediaDownloadOutcome::Cancelled
                } else {
                    MediaDownloadOutcome::Failed {
                        message: format!("Direct replay download interrupted: {error}"),
                    }
                };
            }
        }
    }

    if downloaded == 0 {
        drop(file);
        let _ = fs::remove_file(&part_path);
        return MediaDownloadOutcome::Failed {
            message: "Replay source returned an empty file".to_owned(),
        };
    }
    if downloaded != last_reported {
        on_progress(MediaDownloadProgress {
            job_id,
            downloaded_bytes: downloaded,
            total_bytes: content_length.or(Some(downloaded)),
        });
    }
    if let Err(error) = file.flush() {
        drop(file);
        let _ = fs::remove_file(&part_path);
        return MediaDownloadOutcome::Failed {
            message: format!("Could not flush replay staging file: {error}"),
        };
    }
    drop(file);
    if cancel.load(Ordering::Acquire) {
        let _ = fs::remove_file(&part_path);
        return MediaDownloadOutcome::Cancelled;
    }
    if let Err(error) = fs::rename(&part_path, &final_path) {
        let _ = fs::remove_file(&part_path);
        return MediaDownloadOutcome::Failed {
            message: format!("Could not finalize replay staging file: {error}"),
        };
    }
    match DownloadedMedia::new(final_path, downloaded) {
        Ok(media) => MediaDownloadOutcome::Completed(media),
        Err(rejection) => MediaDownloadOutcome::Rejected(rejection),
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
fn eviction_order(inner: &Inner) -> Vec<String> {
    let mut entries = inner
        .index
        .entries
        .iter()
        .filter(|(_, e)| !inner.pins.contains_key(&e.file))
        .map(|(url, e)| (e.last_used, url.clone()))
        .collect::<Vec<_>>();
    entries.sort();
    entries.into_iter().map(|(_, url)| url).collect()
}
fn remove_entry(inner: &mut Inner, url: &str) -> io::Result<bool> {
    let Some(entry) = inner.index.entries.get(url) else {
        return Ok(false);
    };
    match fs::remove_file(inner.root.join("files").join(&entry.file)) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    inner.index.entries.remove(url);
    Ok(true)
}
fn persist(inner: &Inner) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(&inner.index)?;
    let temporary = inner.root.join(format!("index-{}.tmp", std::process::id()));
    fs::write(&temporary, bytes)?;
    if let Err(error) = fs::rename(&temporary, inner.root.join("index.json")) {
        let _ = fs::remove_file(temporary);
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let result = cache.clear_unpinned().unwrap();
        assert_eq!(result.removed, 1);
        assert_eq!(result.retained_pinned, 1);
        assert!(a.exists());
        assert!(!b.exists());
        drop(pin);
        assert_eq!(cache.clear_unpinned().unwrap().removed, 1);
        assert!(!a.exists());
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

        assert_eq!(
            infer_direct_media_extension("http://127.0.0.1:8080/stream", Some("video/mp4")),
            Some("mp4".to_owned())
        );
        assert_eq!(
            infer_direct_media_extension(
                "http://127.0.0.1:8080/clip.webm",
                Some("application/octet-stream")
            ),
            Some("webm".to_owned())
        );
        assert_eq!(
            infer_direct_media_extension(
                "http://127.0.0.1:8080/clip.mp4",
                Some("application/vnd.apple.mpegurl")
            ),
            None
        );
        assert_eq!(
            infer_direct_media_extension(
                "http://127.0.0.1:8080/page.html",
                Some("text/html; charset=utf-8")
            ),
            None
        );
    }

    #[test]
    fn download_direct_http_media_completes_bounds_size_and_rejects_manifests_over_loopback() {
        use std::io::{BufRead, BufReader, Write as _};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let path = line.split_whitespace().nth(1).unwrap_or("/");
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
                        break;
                    }
                }
                match path {
                    "/clip.mp4" => {
                        let body = b"0123456789abcdef";
                        write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        )
                        .unwrap();
                        stream.write_all(body).unwrap();
                    }
                    "/big.mp4" => {
                        let body = [b'x'; 64];
                        write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        )
                        .unwrap();
                        stream.write_all(&body).unwrap();
                    }
                    "/stream" => {
                        let body = b"#EXTM3U\n";
                        write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        )
                        .unwrap();
                        stream.write_all(body).unwrap();
                    }
                    _ => {}
                }
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);

        // 1. Valid direct download completes and reports progress.
        let stage1 = dir.path().join("s1");
        fs::create_dir(&stage1).unwrap();
        let req1 = MediaDownloadRequest::public_vod(
            format!("http://{addr}/clip.mp4"),
            DownloadTarget::new(&stage1, "media").unwrap(),
            crate::media_download::DownloadPurpose::ReplayCache,
            crate::media_download::DownloadContainer::Preserve,
            32,
        )
        .unwrap();
        let mut saw_progress = false;
        let outcome1 = download_direct_http_media(&req1, DownloadJobId(1), &cancel, &mut |p| {
            if p.downloaded_bytes > 0 {
                saw_progress = true;
            }
        });
        assert!(saw_progress);
        match outcome1 {
            MediaDownloadOutcome::Completed(media) => {
                assert_eq!(media.extension, "mp4");
                assert_eq!(media.byte_len, 16);
                assert_eq!(fs::read(&media.path).unwrap(), b"0123456789abcdef");
            }
            other => panic!("expected completed download, got {other:?}"),
        }

        // 2. Oversized direct download is rejected before filling disk.
        let stage2 = dir.path().join("s2");
        fs::create_dir(&stage2).unwrap();
        let req2 = MediaDownloadRequest::public_vod(
            format!("http://{addr}/big.mp4"),
            DownloadTarget::new(&stage2, "media").unwrap(),
            crate::media_download::DownloadPurpose::ReplayCache,
            crate::media_download::DownloadContainer::Preserve,
            32,
        )
        .unwrap();
        let outcome2 = download_direct_http_media(&req2, DownloadJobId(2), &cancel, &mut |_| {});
        assert!(matches!(outcome2, MediaDownloadOutcome::Failed { .. }));

        // 3. HLS manifest content-type is rejected as Playlist.
        let stage3 = dir.path().join("s3");
        fs::create_dir(&stage3).unwrap();
        let req3 = MediaDownloadRequest::public_vod(
            format!("http://{addr}/stream"),
            DownloadTarget::new(&stage3, "media").unwrap(),
            crate::media_download::DownloadPurpose::ReplayCache,
            crate::media_download::DownloadContainer::Preserve,
            1024,
        )
        .unwrap();
        let outcome3 = download_direct_http_media(&req3, DownloadJobId(3), &cancel, &mut |_| {});
        assert_eq!(
            outcome3,
            MediaDownloadOutcome::Rejected(DownloadRejection::Playlist)
        );

        server.join().unwrap();
    }
}
