//! Small catalogue images. Callers check current catalogue access before looking
//! here. This cache never supplies titles, navigation, or playback grants.
use super::{Catalogue, Failure, Server, download_artwork, field, validate_artwork};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

// The first hex digit partitions the total 128 MiB / 2,048 poster budget.
// Eviction only has to stat one small directory on a miss. Hits never scan.
const MAX_BYTES: u64 = 8 * 1024 * 1024;
const MAX_ENTRIES: usize = 128;
const MAX_IMAGE: u64 = 2 * 1024 * 1024;

#[derive(Clone)]
pub(super) struct Cache {
    root: PathBuf,
    account: String,
}

impl Cache {
    pub(super) fn new(root: PathBuf, account: &str) -> Option<Self> {
        root.is_absolute().then(|| Self {
            root,
            account: account.to_owned(),
        })
    }

    /// The same private place and account also hold other derived data.
    pub(super) fn location(&self) -> (&Path, &str) {
        (&self.root, &self.account)
    }

    pub(super) fn path(&self, id: &str, version: &str) -> io::Result<PathBuf> {
        // The account is itself a digest of origin, server UUID and user UUID.
        let key =
            crate::sha256sums::sha256_hex(format!("{}:{id}:{version}", self.account).as_bytes());
        let directory = self.root.join("jellyfin-posters-v1");
        let bucket = directory.join(&key[..1]);
        for path in [&self.root, &directory, &bucket] {
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            builder.recursive(true).create(path)?;
            if !path.symlink_metadata()?.is_dir() {
                return Err(io::ErrorKind::InvalidInput.into());
            }
        }
        Ok(bucket.join(format!("{key}.jpg")))
    }
}

// Prefer Jellyfin's primary cover. Home videos and folders may instead
// expose just a thumbnail or a backdrop. Never probe unadvertised images.
pub(super) fn project_artwork(row: &Value, node: &mut Value) {
    let tags = &row["ImageTags"];
    let thumb = field(tags, "Thumb").ok();
    let backdrop = row["BackdropImageTags"][0]
        .as_str()
        .filter(|tag| !tag.trim().is_empty());
    // Keep only version digests. A wide transport thumbnail must not
    // displace the portrait cover or use the wrong cached variant.
    if let Some(tag) = thumb {
        node["thumbTag"] = crate::sha256sums::sha256_hex(format!("Thumb:{tag}").as_bytes()).into();
    }
    if let Some(tag) = backdrop {
        node["backdropTag"] =
            crate::sha256sums::sha256_hex(format!("Backdrop/0:{tag}").as_bytes()).into();
    }
    if let Ok(tag) = field(tags, "Primary") {
        node["artworkTag"] = crate::sha256sums::sha256_hex(tag.as_bytes()).into();
    } else if thumb.is_some() {
        node["artworkKind"] = "Thumb".into();
        node["artworkTag"] = node["thumbTag"].clone();
    } else if backdrop.is_some() {
        node["artworkKind"] = "Backdrop/0".into();
        node["artworkTag"] = node["backdropTag"].clone();
    } else {
        node["artwork"] = false.into();
        return;
    }
    node["artwork"] = true.into();
}

/// The cover of the show an episode belongs to. The episode's own picture is
/// a still from it, which does not name the show on a mixed shelf.
pub(super) fn series_poster(row: &Value, visibility: &super::Visibility) -> Option<Value> {
    if row["Type"] != "Episode" {
        return None;
    }
    let series = uuid::Uuid::parse_str(field(row, "SeriesId").ok()?).ok()?;
    let tag = field(row, "SeriesPrimaryImageTag").ok()?;
    visibility.not_denied(series).then(|| {
        serde_json::json!({
            "id": series.simple().to_string(),
            "artworkTag": crate::sha256sums::sha256_hex(tag.as_bytes()),
        })
    })
}

/// Resolve only advertised images for an authorized video. A failed
/// thumbnail is optional, but losing the session always stops the lookup.
pub(super) fn video_thumbnail(
    server: &Server,
    id: &str,
    row: &Value,
    cache: Option<&Cache>,
) -> Result<Option<String>, Failure> {
    for (kind, key) in [
        ("Thumb", "thumbTag"),
        ("Backdrop/0", "backdropTag"),
        ("Primary", "artworkTag"),
    ] {
        if kind == "Primary" && !row["artworkKind"].is_null() {
            continue;
        }
        let Some(tag) = row[key].as_str() else {
            continue;
        };
        match load(server, id, kind, cache.and_then(|c| c.path(id, tag).ok())) {
            Ok(bytes) => return Ok(Some(bytes)),
            Err(Failure::Expired) => return Err(Failure::Expired),
            Err(_) => continue,
        }
    }
    Ok(None)
}

/// Where the frame that stands in for a missing picture is kept. The server has no version
/// for it; another file under the same id has another length.
fn still_path(cache: Option<&Cache>, id: &str, row: &Value) -> Option<PathBuf> {
    cache?.path(id, &format!("still:{}", row["duration"])).ok()
}

pub(super) fn kept_still(cache: Option<&Cache>, id: &str, row: &Value) -> Option<String> {
    read(&still_path(cache, id, row)?).map(|bytes| STANDARD.encode(bytes))
}

pub(super) fn keep_still(
    cache: Option<&Cache>,
    id: &str,
    row: &Value,
    image: &str,
) -> Result<(), Failure> {
    let bytes = STANDARD
        .decode(image)
        .map_err(|_| Failure::InvalidRequest)?;
    validate_artwork(&bytes, false)?;
    if let Some(path) = still_path(cache, id, row) {
        let _ = save(&path, &bytes);
    }
    Ok(())
}

pub(super) fn get(
    server: &Server,
    id: &str,
    catalogue: &Catalogue,
    cache: Option<&Cache>,
) -> Result<String, Failure> {
    let row = catalogue
        .artwork_row(id)
        .or_else(|| catalogue.series_poster(id));
    // Personal photos are not poster cache entries. Keep these in memory.
    let path = cache
        .filter(|_| !row.is_some_and(|r| r["kind"] == "Photo"))
        .and_then(|cache| cache.path(id, row?["artworkTag"].as_str()?).ok());
    let kind = match row.and_then(|r| r["artworkKind"].as_str()) {
        Some("Thumb") => "Thumb",
        Some("Backdrop/0") => "Backdrop/0",
        _ => "Primary",
    };
    let source = row.and_then(|r| r["coverSource"].as_str()).unwrap_or(id);
    load(server, source, kind, path)
}

fn load(
    server: &Server,
    id: &str,
    kind: &'static str,
    path: Option<PathBuf>,
) -> Result<String, Failure> {
    if let Some(bytes) = path.as_deref().and_then(read) {
        return Ok(STANDARD.encode(bytes));
    }
    let bytes = download_artwork(server, id, kind, false)?;
    if let Some(path) = path {
        // Full disk, permissions and concurrent cleanup must not turn a
        // successful, validated network response into a broken poster.
        let _ = save(&path, &bytes);
    }
    Ok(STANDARD.encode(bytes))
}

pub(super) fn read(path: &Path) -> Option<Vec<u8>> {
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_IMAGE {
        return None;
    }
    let mut options = fs::File::options();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW);
    let mut bytes = Vec::new();
    options
        .open(path)
        .ok()?
        .take(MAX_IMAGE + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_IMAGE || !bytes.ends_with(&[0xff, 0xd9]) {
        return None;
    }
    validate_artwork(&bytes, false).ok()?;
    Some(bytes)
}

pub(super) fn save(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static WRITER: Mutex<()> = Mutex::new(());
    let _guard = WRITER.lock().map_err(|_| io::ErrorKind::Other)?;
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    if bytes.len() as u64 > MAX_IMAGE {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut staging = tempfile::NamedTempFile::new_in(dir)?;
    staging.write_all(bytes)?;
    make_room(dir, MAX_ENTRIES - 1, MAX_BYTES - bytes.len() as u64)?;
    staging.persist(path)?;
    Ok(())
}

fn make_room(dir: &Path, count: usize, budget: u64) -> io::Result<()> {
    let mut files = Vec::new();
    let mut total = 0u64;
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if !path
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| s.strip_suffix(".jpg"))
            .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            continue;
        }
        let meta = path.symlink_metadata()?;
        if meta.is_file() {
            total = total.saturating_add(meta.len());
            files.push((meta.modified()?, path, meta.len()));
        }
    }
    files.sort_unstable();
    let mut remaining = files.len();
    for (_, path, size) in files {
        if remaining <= count && total <= budget {
            break;
        }
        fs::remove_file(path)?;
        remaining -= 1;
        total -= size;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eviction_enforces_file_and_byte_limits_without_touching_unrelated_files() {
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join("other.jpg");
        fs::write(&other, b"preserve").unwrap();
        let path = |n| dir.path().join(format!("{n:064x}.jpg"));
        for n in 0..5 {
            fs::write(path(n), [0; 10]).unwrap();
            // The higher the number, the older the picture.
            let time = std::time::SystemTime::now() - std::time::Duration::from_secs(60 * n);
            let file = fs::File::options().write(true).open(path(n)).unwrap();
            file.set_modified(time).unwrap();
        }
        make_room(dir.path(), 3, 100).unwrap();
        let kept = || (0..5).filter(|&n| path(n).exists()).collect::<Vec<_>>();
        assert_eq!(kept(), [0, 1, 2], "the oldest go first");
        make_room(dir.path(), 3, 11).unwrap();
        assert_eq!(kept(), [0]);
        assert_eq!(fs::read(other).unwrap(), b"preserve");
    }

    #[test]
    fn oversized_and_invalid_cached_jpegs_are_misses() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("poster.jpg");
        let file = fs::File::create(&image).unwrap();
        file.set_len(MAX_IMAGE + 1).unwrap();
        assert!(read(&image).is_none());
        fs::write(&image, [0, 0, 255, 217]).unwrap();
        assert!(read(&image).is_none());
        let mut large = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut large)
            .encode_image(&image::RgbImage::new(1025, 1))
            .unwrap();
        fs::write(&image, large).unwrap();
        assert!(read(&image).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn the_cache_does_not_follow_a_redirected_directory() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(other.path(), dir.path().join("jellyfin-posters-v1")).unwrap();
        let cache = Cache::new(dir.path().to_owned(), "account").unwrap();
        assert!(cache.path("item", "version").is_err());
        assert_eq!(fs::read_dir(other.path()).unwrap().count(), 0);
    }
}
