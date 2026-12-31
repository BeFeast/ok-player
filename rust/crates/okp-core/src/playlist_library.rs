//! Library → Playlists. An original is resolved afresh by the caller. A
//! snapshot owns the visible queue order, independent of playback and shuffle.
//! Pass display labels and stable identities, never decoder handoffs or
//! credentials. Resolve unavailable media at playback time, not on load.
use crate::managed_tools::{ManagedTool, ToolSpec};
use crate::ok_player_uri::policy::{PathFlavor, check_kept_path};
use crate::url_resolver::youtube_playlist::{FlatPlaylist, PlaylistPage};
use crate::url_resolver::{ResolveControl, UrlResolverConfig, discover_yt_dlp};
use crate::{jellyfin, youtube_access::YoutubeVideo};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufWriter, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;

const VERSION: u32 = 1;
const MAX_BYTES: u64 = 32 * 1024 * 1024;
const MAX_ENTRIES: usize = 10_000;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedPlaylist {
    pub id: Uuid,
    pub label: String,
    pub content: PlaylistContent,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PlaylistContent {
    /// Canonical YouTube playlist page. No cached membership.
    Original {
        url: String,
    },
    Snapshot {
        entries: Vec<PlaylistEntry>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlaylistEntry {
    pub label: String,
    pub source: PlaylistSource,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PlaylistSource {
    Local {
        path: PathBuf,
    },
    #[serde(rename = "youtube")]
    YouTube {
        url: String,
    },
    /// The viewing profile's SHA-256 identity, item UUID and MediaSource.Id.
    /// Recheck the active profile and edition before requesting Direct Play.
    Jellyfin {
        profile: String,
        item: Uuid,
        edition: String,
    },
}

fn video_page(url: &str) -> Option<String> {
    YoutubeVideo::from_page(url, None, None).map(|video| video.page_url)
}

// Titles can be supplied by an extractor or fall back to a playback address.
// Reject the entire save if a display field would leak a route or credentials.
fn plain_text(text: &str) -> bool {
    if text.trim().is_empty() || text.chars().any(char::is_control) {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    ![
        "://",
        "bearer ",
        "authorization:",
        "cookie:",
        "cookie=",
        "token=",
        "secret=",
        "credential=",
        "sessionid=",
        "api_key=",
        "apikey=",
        "password=",
        "signature=",
        "sig=",
        "x-emby-token",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

/// Apply the same plain-text policy at storage and playback boundaries.
pub fn valid_label(label: &str) -> bool {
    label.chars().count() <= 512 && plain_text(label)
}

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PreviewError {
    InvalidInput,
    ResolverMissing,
    PlaylistUnavailable,
    PlaylistTooLong,
}

/// Read current membership without opening a session, changing the queue,
/// updating tools or consulting the viewer's sign-in. Never persist this result
/// unless the viewer separately chooses to save a snapshot.
pub fn preview_original(
    data_dir: &Path,
    url: &str,
    control: &ResolveControl,
) -> Result<Vec<PlaylistEntry>, PreviewError> {
    let page = PlaylistPage::parse(url).ok_or(PreviewError::InvalidInput)?;
    if !data_dir.is_absolute() {
        return Err(PreviewError::InvalidInput);
    }
    let config = UrlResolverConfig {
        managed_executable: ToolSpec::yt_dlp()
            .and_then(|spec| ManagedTool::new(data_dir, spec).installed()),
        ..UrlResolverConfig::default()
    };
    let tool = discover_yt_dlp(&config).ok_or(PreviewError::ResolverMissing)?;
    let playlist = page
        .extract(&tool, Duration::from_millis(config.timeout_ms), control)
        .map_err(|_| PreviewError::PlaylistUnavailable)?;
    preview_entries(playlist)
}

fn preview_entries(playlist: FlatPlaylist) -> Result<Vec<PlaylistEntry>, PreviewError> {
    if playlist.truncated {
        return Err(PreviewError::PlaylistTooLong);
    }
    Ok(playlist
        .entries
        .into_iter()
        .enumerate()
        .map(|(index, entry)| PlaylistEntry {
            label: entry
                .title
                .filter(|label| valid_label(label))
                .unwrap_or_else(|| format!("Video {}", index + 1)),
            // PlaylistPage constructs this from a validated YouTube video id.
            source: PlaylistSource::YouTube { url: entry.url },
        })
        .collect())
}

impl PlaylistSource {
    pub fn valid(&self) -> bool {
        self.valid_with_album(false)
    }

    /// A queue can refer to an album track before it has an edition. An
    /// explicitly saved playlist still requires the exact edition.
    pub(crate) fn valid_with_album(&self, allow_album: bool) -> bool {
        match self {
            // Removable media and servers may be offline. Do not stat, resolve or drop it.
            Self::Local { path } => {
                check_kept_path(path.as_os_str(), PathFlavor::native()).is_ok()
                    && path.to_str().is_some_and(plain_text)
            }
            Self::YouTube { url } => video_page(url).as_ref() == Some(url),
            Self::Jellyfin {
                profile,
                item,
                edition,
            } => {
                profile.len() == 64
                    && profile
                        .bytes()
                        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
                    && !item.is_nil()
                    && (jellyfin::valid_media_source_id(edition)
                        || (allow_album && edition == jellyfin::ALBUM_ORIGINAL))
            }
        }
    }
}

impl PlaylistEntry {
    fn valid(&self) -> bool {
        valid_label(&self.label) && self.source.valid()
    }

    /// The entry as a snapshot keeps it: a video by its own page.
    fn canonical(&self) -> Option<Self> {
        let mut entry = self.clone();
        if let PlaylistSource::YouTube { url } = &mut entry.source {
            *url = video_page(url)?;
        }
        Some(entry)
    }
}

/// The positions of the entries a snapshot cannot hold. One of them rejects
/// the whole save, so a shell names them to the viewer first. No I/O.
pub fn refused_entries(entries: &[PlaylistEntry]) -> Vec<usize> {
    entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| !entry.canonical().is_some_and(|entry| entry.valid()))
        .map(|(index, _)| index)
        .collect()
}

impl PlaylistContent {
    fn snapshot(entries: &[PlaylistEntry]) -> io::Result<Self> {
        if !(1..=MAX_ENTRIES).contains(&entries.len()) {
            return Err(ErrorKind::InvalidInput.into());
        }
        let entries = entries
            .iter()
            .map(|entry| entry.canonical().ok_or(ErrorKind::InvalidInput))
            .collect::<Result<_, _>>()?;
        Ok(Self::Snapshot { entries })
    }

    fn valid(&self) -> bool {
        match self {
            Self::Original { url } => {
                PlaylistPage::parse(url)
                    .map(PlaylistPage::into_url)
                    .as_ref()
                    == Some(url)
            }
            Self::Snapshot { entries } => {
                (1..=MAX_ENTRIES).contains(&entries.len())
                    && entries.iter().all(PlaylistEntry::valid)
            }
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u32,
    playlists: Vec<SavedPlaylist>,
}

impl Document {
    fn valid(&self) -> bool {
        let mut ids = HashSet::new();
        self.version == VERSION
            && self.playlists.iter().all(|playlist| {
                !playlist.id.is_nil()
                    && ids.insert(playlist.id)
                    && valid_label(&playlist.label)
                    && playlist.content.valid()
            })
    }
}

/// One library per application profile. Run disk operations off the UI thread.
/// Invalid input fails with InvalidInput. A malformed or newer document fails
/// with InvalidData and blocks every edit. A busy writer returns WouldBlock.
pub struct PlaylistLibrary {
    file: PathBuf,
}

struct WriteLock(File);

impl Drop for WriteLock {
    fn drop(&mut self) {
        // A concurrently launched extractor can retain a duplicate file
        // descriptor until exec. Release the lock as soon as our edit ends.
        let _ = self.0.unlock();
    }
}

impl PlaylistLibrary {
    /// Use the profile's absolute directory. Opening it performs no I/O.
    pub fn new(profile_dir: &Path) -> Option<Self> {
        profile_dir.is_absolute().then(|| Self {
            file: profile_dir.join("playlists.json"),
        })
    }

    /// Return independent values in creation order without creating or
    /// repairing any files. Only a missing document starts an empty library.
    pub fn list(&self) -> io::Result<Vec<SavedPlaylist>> {
        match self.file.symlink_metadata() {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
            Ok(m) if !m.is_file() || m.len() > MAX_BYTES => {
                return Err(ErrorKind::InvalidData.into());
            }
            Ok(_) => {}
        }
        let mut bytes = Vec::new();
        File::open(&self.file)?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)?;
        // Serde also accepts positional arrays for structs. A different
        // document such as [1, []] must not become an empty library.
        if bytes.len() as u64 > MAX_BYTES || !bytes.trim_ascii_start().starts_with(b"{") {
            return Err(ErrorKind::InvalidData.into());
        }
        let doc: Document = serde_json::from_slice(&bytes).map_err(|_| ErrorKind::InvalidData)?;
        if !doc.valid() {
            return Err(ErrorKind::InvalidData.into());
        }
        Ok(doc.playlists)
    }

    /// Save only the author's playlist page, even if the queue has changed.
    pub fn save_original(&self, label: &str, url: &str) -> io::Result<Uuid> {
        let url = PlaylistPage::parse(url)
            .ok_or(ErrorKind::InvalidInput)?
            .into_url();
        self.add(label, PlaylistContent::Original { url })
    }

    /// Save the actual edited order, including repeated occurrences. An
    /// unsupported row rejects the entire operation. Titles are plain text
    /// up to 512 characters and the queue can hold 1 to 10,000 entries.
    pub fn save_snapshot(&self, label: &str, entries: &[PlaylistEntry]) -> io::Result<Uuid> {
        self.add(label, PlaylistContent::snapshot(entries)?)
    }

    /// Only an explicit edit of an existing copy can change its membership.
    pub fn replace_snapshot(&self, id: Uuid, entries: &[PlaylistEntry]) -> io::Result<()> {
        let content = PlaylistContent::snapshot(entries)?;
        self.edit(|playlists| {
            let playlist = playlists
                .iter_mut()
                .find(|p| p.id == id)
                .ok_or(ErrorKind::NotFound)?;
            if !matches!(playlist.content, PlaylistContent::Snapshot { .. }) {
                return Err(ErrorKind::InvalidInput.into());
            }
            playlist.content = content;
            Ok(())
        })
    }

    /// Add to the end of an existing copy. The rows it has stay as they are.
    /// Titles of two Jellyfin profiles never share a copy: neither viewer
    /// would see it again. Another window may have added its own meanwhile.
    pub fn append_snapshot(&self, id: Uuid, entries: &[PlaylistEntry]) -> io::Result<()> {
        let PlaylistContent::Snapshot { entries: added } = PlaylistContent::snapshot(entries)?
        else {
            return Err(ErrorKind::InvalidInput.into());
        };
        self.edit(|playlists| {
            let playlist = playlists
                .iter_mut()
                .find(|p| p.id == id)
                .ok_or(ErrorKind::NotFound)?;
            let PlaylistContent::Snapshot { entries } = &mut playlist.content else {
                return Err(ErrorKind::InvalidInput.into());
            };
            entries.extend(added);
            let profiles: HashSet<_> = entries
                .iter()
                .filter_map(|entry| match &entry.source {
                    PlaylistSource::Jellyfin { profile, .. } => Some(profile),
                    _ => None,
                })
                .collect();
            if profiles.len() > 1 {
                return Err(ErrorKind::InvalidInput.into());
            }
            Ok(())
        })
    }

    /// Change only the display label. The ID, the position in the library and
    /// the content stay, for a link to an original too.
    pub fn rename(&self, id: Uuid, label: &str) -> io::Result<()> {
        self.edit(|playlists| {
            let playlist = playlists
                .iter_mut()
                .find(|p| p.id == id)
                .ok_or(ErrorKind::NotFound)?;
            label.clone_into(&mut playlist.label);
            Ok(())
        })
    }

    /// Forget just this saved reference, never its sources or media.
    pub fn remove(&self, id: Uuid) -> io::Result<()> {
        self.edit(|playlists| {
            let index = playlists
                .iter()
                .position(|playlist| playlist.id == id)
                .ok_or(ErrorKind::NotFound)?;
            playlists.remove(index);
            Ok(())
        })
    }

    fn add(&self, label: &str, content: PlaylistContent) -> io::Result<Uuid> {
        let id = Uuid::new_v4();
        self.edit(|playlists| {
            playlists.push(SavedPlaylist {
                id,
                label: label.to_owned(),
                content,
            });
            Ok(())
        })?;
        Ok(id)
    }

    fn edit(
        &self,
        change: impl FnOnce(&mut Vec<SavedPlaylist>) -> io::Result<()>,
    ) -> io::Result<()> {
        let directory = self.file.parent().ok_or(ErrorKind::InvalidInput)?;
        fs::create_dir_all(directory)?;
        // Lock the sidecar, not the inode replaced by persist. Reload under
        // the lock so edits from another window cannot erase other saves.
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.file.with_extension("lock"))?;
        lock.try_lock()?;
        let _guard = WriteLock(lock);
        let mut doc = Document {
            version: VERSION,
            playlists: self.list()?,
        };
        change(&mut doc.playlists)?;
        if !doc.valid() {
            return Err(ErrorKind::InvalidInput.into());
        }
        let mut staged = tempfile::NamedTempFile::new_in(directory)?;
        {
            let mut writer = BufWriter::new(&mut staged);
            serde_json::to_writer_pretty(&mut writer, &doc)?;
            writer.flush()?;
        }
        if staged.as_file().metadata()?.len() > MAX_BYTES {
            return Err(ErrorKind::InvalidInput.into());
        }
        staged.as_file().sync_all()?;
        staged.persist(&self.file).map_err(|e| e.error)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
