//! Explicitly selected folders. Only the grants live on disk, never the scan,
//! playback state or search terms. Call from a worker, including on refresh.
use crate::{media_formats, natural_compare, nfo_metadata};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::{Duration, Instant};

pub(crate) mod identity;
mod links;
mod metadata;
#[cfg(any(windows, test))]
mod windows_path;

const MAX_FOLDERS: usize = 64;
const MAX_CONFIG: u64 = 256 * 1024;
const MAX_ENTRIES: usize = 250_000;
const MAX_VIDEOS: usize = 20_000;
const SETTINGS: &str = "library-folders.json";
const READ_FAILURE: &str = "Could not read the folder list. It has not been changed.";
const NO_ACCESS: &str = "This folder is unavailable. Check access and add it again.";
const WAITING: &str = "This disk or server has not answered yet.";
const PRIVATE: &str =
    "Folder settings and online descriptions are unavailable in a private session.";

/// A local tile only needs the exact file's playback information. Never
/// enumerate other history rows or touch the filesystem to paint this view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibraryMark {
    pub path: String,
    pub duration: f64,
    pub progress: f64,
    pub state: crate::history_format::HistoryStateKind,
    pub state_label: String,
    pub resume_from: Option<f64>,
    pub preview_from: Option<f64>,
}

pub fn library_marks(
    history: &crate::history::History,
    paths: &[String],
    resume_enabled: bool,
) -> Vec<LibraryMark> {
    let mut seen = std::collections::HashSet::new();
    paths
        .iter()
        .filter_map(|path| {
            if !Path::new(path).is_absolute() || !seen.insert(path) {
                return None;
            }
            let entry = history.files.get(path)?;
            if entry.view.hidden_from_history {
                return None;
            }
            let state = crate::history_format::derive_state(
                path,
                entry.position,
                entry.duration,
                entry.finished,
            );
            Some(LibraryMark {
                path: path.clone(),
                duration: entry.duration,
                progress: state.percent.clamp(0.0, 1.0),
                state: state.kind,
                state_label: if entry.finished {
                    "Finished".to_owned()
                } else {
                    state.label
                },
                resume_from: (resume_enabled && crate::recents_shelf::is_resumable(path, entry))
                    .then_some(entry.position),
                preview_from: entry.preview_from,
            })
        })
        .collect()
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum VideoKind {
    Movie,
    Episode,
    File,
}

#[derive(Debug)]
struct Name {
    kind: VideoKind,
    title: String,
    year: Option<u16>,
}

fn episode_marker(word: &str) -> bool {
    let lower = word.to_ascii_lowercase();
    let Some((season, episode)) = lower
        .strip_prefix('s')
        .and_then(|s| s.split_once('e'))
        .or_else(|| lower.split_once('x'))
    else {
        return false;
    };
    let digits = |s: &str| (1..=3).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    digits(season) && digits(episode) && episode != "0" && episode != "00"
}

/// A standalone marker such as S01E01 is sufficient for sibling discovery,
/// even when the file name alone cannot supply a series title.
#[must_use]
pub fn is_episode_path(path: &Path) -> bool {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .is_some_and(|stem| {
            stem.split(|c: char| c.is_whitespace() || "._()[]{}-".contains(c))
                .any(episode_marker)
        })
}

fn identify(stem: &str) -> Name {
    let file = || Name {
        kind: VideoKind::File,
        title: stem.into(),
        year: None,
    };
    let words: Vec<_> = stem
        .split(|c: char| c.is_whitespace() || "._()[]{}".contains(c))
        .filter(|word| !word.is_empty())
        .collect();
    if words.iter().any(|word| {
        matches!(
            word.to_lowercase().as_str(),
            "trailer"
                | "sample"
                | "teaser"
                | "screencast"
                | "screenrecording"
                | "img"
                | "dsc"
                | "трейлер"
                | "скринкаст"
        )
    }) || words.windows(2).any(|pair| {
        pair[0].eq_ignore_ascii_case("screen") && pair[1].eq_ignore_ascii_case("recording")
            || pair[0].to_lowercase() == "запись" && pair[1].to_lowercase() == "экрана"
    }) {
        return file();
    }
    let episode = words.iter().position(|word| episode_marker(word));
    let before = episode.unwrap_or(words.len());
    let date = words[..before]
        .iter()
        .enumerate()
        .rev()
        .find_map(|(i, word)| {
            let year = word.parse::<u16>().ok()?;
            (i > 0 && word.len() == 4 && (1888..=2099).contains(&year)).then_some((i, year))
        });
    let Some(end) = date.map(|(i, _)| i).or(episode) else {
        return file();
    };
    let title = words[..end].join(" ");
    let title = title.trim_end_matches([' ', '-', '–', '—']);
    if title.is_empty() || !title.chars().any(char::is_alphanumeric) {
        return file();
    }
    Name {
        kind: if episode.is_some() {
            VideoKind::Episode
        } else {
            VideoKind::Movie
        },
        title: title.to_owned(),
        year: date.map(|(_, year)| year),
    }
}

/// A filename hint only. Never a version match or permission to copy progress.
pub fn classify_title(title: &str) -> VideoKind {
    identify(title).kind
}

/// A grouping label for local episodes. Does not identify an edition.
pub fn series_name(title: &str) -> Option<String> {
    let name = identify(title);
    (name.kind == VideoKind::Episode).then_some(name.title)
}

/// Only for suggesting other editions on an open movie card. This is neither
/// a source identity nor evidence that two playback positions are compatible.
pub(crate) fn film_hint(title: &str, year: Option<u16>) -> Option<String> {
    let year = year.filter(|year| (1888..=2099).contains(year))?;
    if title.len() > 512 || !title.chars().any(char::is_alphanumeric) {
        return None;
    }
    let label = title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    Some(format!("{year} {label}"))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Folder {
    path: PathBuf,
    online: bool,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
}

/// Whether `path` is `folder` or inside it, by the text alone.
fn holds(folder: &Path, path: &Path) -> bool {
    #[cfg(windows)]
    return windows_path::holds(&folder.to_string_lossy(), &path.to_string_lossy());
    #[cfg(not(windows))]
    path.starts_with(folder)
}

impl Folder {
    /// A folder for a shell that reads it itself. Windows keeps the path as it
    /// was chosen, with its drive letter, and asks no disk about it.
    fn choose(path: &Path) -> Result<Self, &'static str> {
        #[cfg(windows)]
        return path
            .to_str()
            .and_then(windows_path::folder)
            .map(|path| Self {
                path: path.into(),
                online: false,
            })
            .ok_or(NO_ACCESS);
        #[cfg(not(windows))]
        Self::create(path, false)
    }

    fn create(path: &Path, online: bool) -> Result<Self, &'static str> {
        if !path.is_absolute() || !fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir()) {
            return Err(NO_ACCESS);
        }
        let path = path.canonicalize().map_err(|_| NO_ACCESS)?;
        if path.parent().is_none()
            || path.to_str().is_none()
            || media_formats::in_macos_package(&path)
        {
            return Err(NO_ACCESS);
        }
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        #[cfg(unix)]
        let meta = path.metadata().map_err(|_| NO_ACCESS)?;
        Ok(Self {
            path,
            online,
            #[cfg(unix)]
            device: meta.dev(),
            #[cfg(unix)]
            inode: meta.ino(),
        })
    }

    fn available(&self) -> bool {
        let Ok(current) = Self::create(&self.path, false) else {
            return false;
        };
        #[cfg(unix)]
        if current.inode != self.inode
            // The system renumbers volumes between restarts, so an ordinary
            // folder keeps its grant by path and inode. Root inodes repeat on
            // every volume, so a mount point still needs its own device.
            || (current.device != self.device && is_mount_point(&current.path, current.device))
        {
            return false;
        }
        current.path == self.path
    }
}

#[cfg(unix)]
fn is_mount_point(path: &Path, device: u64) -> bool {
    use std::os::unix::fs::MetadataExt;
    path.parent()
        .and_then(|parent| parent.metadata().ok())
        .is_none_or(|parent| parent.dev() != device)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    Yes,
    No,
    /// Nothing yet. The question stays open and its answer is kept.
    Silent,
}

#[derive(Default)]
struct Asked {
    waiting: HashSet<PathBuf>,
    late: HashMap<PathBuf, (bool, Instant)>,
}

/// A mounted server that went away can hold a file system call for minutes,
/// and a sleeping disk for many seconds. Ask from a separate thread, and keep
/// one unanswered question per folder.
#[derive(Clone)]
struct Probe {
    patience: Duration,
    asked: Arc<(Mutex<Asked>, Condvar)>,
}

impl Default for Probe {
    fn default() -> Self {
        Self {
            patience: Duration::from_secs(3),
            asked: Arc::default(),
        }
    }
}

impl Probe {
    /// How long an answer that came too late still counts.
    const FRESH: Duration = Duration::from_secs(30);

    fn lock(&self) -> MutexGuard<'_, Asked> {
        self.asked.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn available(&self, folder: &Folder) -> Answer {
        self.answer(&folder.path, {
            let folder = folder.clone();
            move || folder.available()
        })
    }

    fn answer(&self, path: &Path, ask: impl FnOnce() -> bool + Send + 'static) -> Answer {
        let result = |yes| if yes { Answer::Yes } else { Answer::No };
        {
            let mut asked = self.lock();
            if let Some((yes, at)) = asked.late.remove(path)
                && at.elapsed() < Self::FRESH
            {
                return result(yes);
            }
            if !asked.waiting.insert(path.into()) {
                return Answer::Silent;
            }
        }
        let (sender, receiver) = mpsc::channel();
        let (probe, key) = (self.clone(), path.to_path_buf());
        std::thread::spawn(move || {
            let yes = ask();
            let mut asked = probe.lock();
            asked.waiting.remove(&key);
            if sender.send(yes).is_err() {
                asked.late.insert(key, (yes, Instant::now()));
            }
            probe.asked.1.notify_all();
        });
        receiver
            .recv_timeout(self.patience)
            .map_or(Answer::Silent, result)
    }

    /// Return once the open question about this folder is answered.
    fn settle(&self, path: &Path) {
        let mut asked = self.lock();
        while asked.waiting.contains(path) {
            asked = self
                .asked
                .1
                .wait(asked)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Grants {
    version: u32,
    folders: Vec<Folder>,
}

impl Grants {
    fn load(file: &Path) -> Result<Self, &'static str> {
        let meta = match fs::symlink_metadata(file) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(Self {
                    version: 1,
                    folders: vec![],
                });
            }
            Ok(meta) if meta.is_file() && meta.len() <= MAX_CONFIG => meta,
            _ => return Err(READ_FAILURE),
        };
        let source = fs::File::open(file).map_err(|_| READ_FAILURE)?;
        let mut bytes = Vec::with_capacity(meta.len() as usize);
        source
            .take(MAX_CONFIG + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| READ_FAILURE)?;
        let config: Self = serde_json::from_slice(&bytes).map_err(|_| READ_FAILURE)?;
        if config.version != 1
            || config.folders.len() > MAX_FOLDERS
            || config
                .folders
                .iter()
                // On Windows a whole drive or share may be chosen.
                .any(|f| !f.path.is_absolute() || (!cfg!(windows) && f.path.parent().is_none()))
        {
            return Err(READ_FAILURE);
        }
        Ok(config)
    }

    fn insert(&mut self, folder: Folder) -> Result<(), &'static str> {
        if self.folders.len() >= MAX_FOLDERS {
            return Err("Too many folders.");
        }
        if self
            .folders
            .iter()
            .any(|old| holds(&folder.path, &old.path) || holds(&old.path, &folder.path))
        {
            return Err("Choose a folder that does not overlap a folder already in the library.");
        }
        self.folders.push(folder);
        Ok(())
    }

    /// The choice alone. Nothing is said about what is on the disk.
    fn listed(&self) -> Value {
        let folders: Vec<_> = self
            .folders
            .iter()
            .map(|folder| json!({"path":folder.path, "online":folder.online}))
            .collect();
        json!({"folders":folders})
    }

    fn checked_folder(&self, path: &Path, probe: &Probe) -> Result<&Folder, &'static str> {
        let folder = self
            .folders
            .iter()
            .find(|f| path.starts_with(&f.path))
            .ok_or(NO_ACCESS)?;
        match probe.available(folder) {
            Answer::Yes => {}
            Answer::No => return Err(NO_ACCESS),
            Answer::Silent => return Err(WAITING),
        }
        if media_formats::in_macos_package(path)
            || !path.canonicalize().is_ok_and(|p| p == path)
            || !path.is_file()
            || !media_formats::is_folder_media(path)
            || media_formats::is_audio(path)
            || path
                .strip_prefix(&folder.path)
                .map_err(|_| NO_ACCESS)?
                .iter()
                .any(media_formats::is_hidden_file)
        {
            return Err(NO_ACCESS);
        }
        Ok(folder)
    }

    fn save(&self, file: &Path, permitted: impl Fn() -> bool) -> io::Result<()> {
        let directory = file.parent().ok_or(io::ErrorKind::InvalidInput)?;
        fs::create_dir_all(directory)?;
        let mut staging = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer_pretty(&mut staging, self)?;
        staging.flush()?;
        staging.as_file().sync_all()?;
        if staging.as_file().metadata()?.len() > MAX_CONFIG || !permitted() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        staging.persist(file).map_err(|e| e.error)?;
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Item {
    path: PathBuf,
    filename: String,
    title: String,
    kind: VideoKind,
    year: Option<u16>,
    lookup_title: Option<String>,
    film_hint: Option<String>,
    available: bool,
}

fn local_metadata(path: &Path) -> Option<(nfo_metadata::NfoMetadata, Option<VideoKind>)> {
    // Use only the matching sidecar. A movie.nfo in Downloads must not
    // rename every unrelated video in the same directory.
    let nfo = path.with_extension("nfo");
    let meta = fs::symlink_metadata(&nfo).ok()?;
    if !meta.is_file() || meta.len() > nfo_metadata::MAX_SIDECAR_BYTES {
        return None;
    }
    let mut options = fs::File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut bytes = Vec::new();
    options
        .open(nfo)
        .ok()?
        .take(nfo_metadata::MAX_SIDECAR_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > nfo_metadata::MAX_SIDECAR_BYTES {
        return None;
    }
    let xml = nfo_metadata::decode_text(bytes)?;
    let document = roxmltree::Document::parse(&xml).ok()?;
    let root = document.root_element();
    let nfo = nfo_metadata::parse_element(root).filter(|nfo| nfo.title.len() <= 512)?;
    let kind = match root.tag_name().name().to_ascii_lowercase().as_str() {
        "movie" => Some(VideoKind::Movie),
        "episodedetails" => Some(VideoKind::Episode),
        _ => None,
    };
    Some((nfo, kind))
}

fn item(path: &Path, online: bool) -> Option<Item> {
    if !media_formats::is_folder_media(path) || media_formats::is_audio(path) {
        return None;
    }
    path.to_str()?;
    let filename = path.file_name()?.to_str()?.to_owned();
    let stem = path.file_stem()?.to_str()?;
    let name = identify(stem);
    // Only the filename-derived suggestion shown on the confirmation button
    // can be sent. Sidecar fields are never used to form a search request.
    let mut lookup_title =
        (online && name.kind != VideoKind::File && metadata::eligible(&name.title))
            .then(|| name.title.clone());
    let mut kind = name.kind;
    let mut year = name.year;
    let mut title = match name.kind {
        VideoKind::Movie => name.title,
        VideoKind::Episode => stem.replace(['.', '_'], " "),
        VideoKind::File => filename.clone(),
    };
    if let Some((nfo, declared)) = local_metadata(path) {
        title = nfo.title;
        if let Some(declared) = declared {
            if kind != declared {
                lookup_title = None;
            }
            kind = declared;
        }
        year = nfo
            .year
            .filter(|y| (1888..=2099).contains(y))
            .map(|y| y as u16)
            .or(year);
    }
    let film_hint = if kind == VideoKind::Movie {
        film_hint(&title, year)
    } else {
        None
    };
    Some(Item {
        path: path.into(),
        filename,
        title,
        kind,
        year,
        lookup_title,
        film_hint,
        available: true,
    })
}

#[derive(Default)]
struct Scan {
    remaining: usize,
    items: Vec<Item>,
    links: Vec<links::Link>,
    /// Subfolders of another user. There is nothing to retry or allow.
    skipped: usize,
    /// Directories that were not read to the end.
    unread: Vec<PathBuf>,
    partial: bool,
}

impl Scan {
    fn miss(&mut self, directory: &Path) {
        self.partial = true;
        self.unread.push(directory.into());
    }

    fn visit(&mut self, folder: &Folder, directory: &Path, depth: usize) {
        if depth > 64 || !directory.canonicalize().is_ok_and(|p| p == directory) {
            self.miss(directory);
            return;
        }
        let entries = match fs::read_dir(directory) {
            Ok(entries) => entries,
            // File permissions, not a privacy setting: macOS reports a folder it
            // guards itself as "not permitted" (EPERM), which stays a warning.
            #[cfg(unix)]
            Err(error) if depth > 0 && error.raw_os_error() == Some(libc::EACCES) => {
                self.skipped += 1;
                return;
            }
            Err(_) => {
                self.miss(directory);
                return;
            }
        };
        for entry in entries {
            if self.remaining == 0 || self.items.len() >= MAX_VIDEOS {
                self.miss(directory);
                return;
            }
            self.remaining -= 1;
            let Ok(entry) = entry else {
                self.miss(directory);
                continue;
            };
            let path = entry.path();
            if media_formats::is_hidden_file(&path) {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                self.miss(directory);
                continue;
            };
            // Never descend into links, including cycles and links out of the
            // grant. Report where they are; following one is the user's choice.
            if kind.is_symlink() || (kind.is_file() && links::is_alias(&path)) {
                if self.links.len() < links::MAX_LINKS
                    && let Some(link) = links::Link::read(&path, &folder.path, kind.is_symlink())
                {
                    self.links.push(link);
                }
            } else if kind.is_dir() && !media_formats::is_macos_package_dir(&path) {
                self.visit(folder, &path, depth + 1);
            } else if kind.is_file()
                && let Some(row) = item(&path, folder.online)
            {
                self.items.push(row);
            }
        }
    }

    /// Videos last seen in a folder stay listed, marked unavailable, while its
    /// drive or server is away, or when this scan could not read their part of
    /// it. The listing is kept in memory only.
    fn snapshot(
        folders: &[Folder],
        probe: &Probe,
        seen: &mut HashMap<PathBuf, Vec<Item>>,
    ) -> Value {
        seen.retain(|path, _| folders.iter().any(|folder| &folder.path == path));
        let mut scan = Self {
            remaining: MAX_ENTRIES,
            ..Default::default()
        };
        let mut any_partial = false;
        let roots: Vec<_> = folders
            .iter()
            .map(|folder| {
                scan.partial = false;
                scan.skipped = 0;
                scan.unread.clear();
                let answer = probe.available(folder);
                let mut lost = seen.remove(&folder.path).unwrap_or_default();
                let mut known = Vec::new();
                if answer == Answer::Yes {
                    let start = scan.items.len();
                    scan.visit(folder, &folder.path, 0);
                    let found: HashSet<_> = scan.items[start..].iter().map(|i| &i.path).collect();
                    lost.retain(|item| {
                        scan.unread
                            .iter()
                            .any(|unread| item.path.starts_with(unread))
                            && !found.contains(&item.path)
                    });
                    known = scan.items[start..].to_vec();
                }
                scan.items.extend(lost.iter().cloned().map(|item| Item {
                    available: false,
                    ..item
                }));
                known.append(&mut lost);
                seen.insert(folder.path.clone(), known);
                any_partial |= scan.partial;
                json!({"path":folder.path, "online":folder.online,
                       "available":answer == Answer::Yes, "pending":answer == Answer::Silent,
                       "partial":scan.partial, "skipped":scan.skipped})
            })
            .collect();
        scan.items.sort_unstable_by(|a, b| {
            natural_compare::compare(Some(&a.title), Some(&b.title))
                .then_with(|| a.path.cmp(&b.path))
        });
        scan.links
            .sort_unstable_by(|a, b| natural_compare::compare(Some(&a.name), Some(&b.name)));
        json!({"folders":roots, "items":scan.items, "links":scan.links, "partial":any_partial})
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Scan,
    Add {
        path: PathBuf,
        online: bool,
    },
    Remove {
        path: PathBuf,
    },
    Permission {
        path: PathBuf,
        online: bool,
    },
    Details {
        path: PathBuf,
    },
    Check {
        path: PathBuf,
    },
    /// One level of a linked folder the user can open. Grants nothing.
    Browse {
        path: PathBuf,
    },
    /// The chosen folders, for a shell that reads them itself. This and the two
    /// below answer with the list alone and scan nothing.
    Folders,
    Choose {
        path: PathBuf,
    },
    Forget {
        path: PathBuf,
    },
    /// Return when a pending folder has answered, however long that takes.
    Settle {
        path: PathBuf,
    },
}

/// One immutable profile location per instance. Serialize requests on a
/// background queue. A privacy change can invalidate queued work immediately.
pub struct LocalCatalog {
    file: PathBuf,
    epoch: AtomicU64,
    probe: Probe,
    follow: links::Follow,
    seen: Mutex<HashMap<PathBuf, Vec<Item>>>,
}

impl LocalCatalog {
    pub fn new(config_dir: &Path) -> Option<Self> {
        config_dir.is_absolute().then(|| Self {
            file: config_dir.join(SETTINGS),
            epoch: AtomicU64::new(1),
            probe: Probe::default(),
            follow: links::Follow::default(),
            seen: Mutex::default(),
        })
    }

    pub fn set_private(&self, private: bool) {
        let epoch = self.epoch.load(Ordering::Acquire);
        if (epoch & 1 == 1) != private {
            self.epoch.fetch_add(1, Ordering::AcqRel);
        }
    }

    pub fn request(&self, bytes: &[u8]) -> Value {
        self.process(bytes)
            .unwrap_or_else(|error| json!({"error":error, "pending":error == WAITING}))
    }

    fn snapshot(&self, folders: &[Folder]) -> Value {
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        Scan::snapshot(folders, &self.probe, &mut seen)
    }

    fn process(&self, bytes: &[u8]) -> Result<Value, &'static str> {
        let command: Request = serde_json::from_slice(bytes).map_err(|_| NO_ACCESS)?;
        // Touches no settings, so it may run beside a scan.
        match &command {
            Request::Browse { path } => return Ok(links::browse(path, &self.follow)),
            Request::Settle { path } => {
                self.probe.settle(path);
                return Ok(json!({}));
            }
            _ => {}
        }
        let epoch = self.epoch.load(Ordering::Acquire);
        let permitted = || epoch & 1 == 0 && epoch == self.epoch.load(Ordering::Acquire);
        let list_only = matches!(command, Request::Choose { .. } | Request::Forget { .. });
        let mut grants = Grants::load(&self.file)?;
        match command {
            Request::Scan => return Ok(self.snapshot(&grants.folders)),
            Request::Folders => return Ok(grants.listed()),
            Request::Check { path } => {
                grants.checked_folder(&path, &self.probe)?;
                return Ok(json!({"available":true}));
            }
            Request::Browse { .. } | Request::Settle { .. } => return Err(NO_ACCESS),
            _ if !permitted() => return Err(PRIVATE),
            Request::Add { path, online } => {
                grants.insert(Folder::create(&path, online)?)?;
            }
            Request::Choose { path } => {
                grants.insert(Folder::choose(&path)?)?;
            }
            Request::Remove { path } | Request::Forget { path } => {
                grants.folders.retain(|f| f.path != path);
            }
            Request::Permission { path, online } => {
                let folder = grants
                    .folders
                    .iter_mut()
                    .find(|f| f.path == path)
                    .ok_or(NO_ACCESS)?;
                if online && !folder.available() {
                    return Err(NO_ACCESS);
                }
                folder.online = online;
            }
            Request::Details { path } => {
                if !grants.checked_folder(&path, &self.probe)?.online {
                    return Err(NO_ACCESS);
                }
                let row = item(&path, true).ok_or(NO_ACCESS)?;
                let title = row.lookup_title.ok_or(NO_ACCESS)?;
                return metadata::lookup(&title, row.year, row.kind, permitted);
            }
        }
        grants
            .save(&self.file, permitted)
            .map_err(|_| "Could not save the folder settings.")?;
        if list_only {
            return Ok(grants.listed());
        }
        Ok(self.snapshot(&grants.folders))
    }
}

#[cfg(test)]
mod tests;
