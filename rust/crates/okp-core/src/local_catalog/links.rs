//! Links found inside library folders: symbolic links and Finder aliases.
//! A scan only reports them. Nothing here follows one until the user asks.
use super::{Item, item};
use crate::{media_formats, natural_compare};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant, UNIX_EPOCH};

pub(super) const MAX_LINKS: usize = 200;
const MAX_LISTED: usize = 20_000;

#[derive(Debug, Serialize)]
pub(super) struct Link {
    path: PathBuf,
    pub(super) name: String,
    /// Where a symbolic link points, as written. Never checked here: a target
    /// on a server that is away would hold up the scan. An alias is resolved
    /// by the system the shell runs on.
    target: Option<PathBuf>,
    /// When the link itself last changed. An alias that now leads elsewhere
    /// has the same path and no target to compare.
    stamp: Option<u64>,
}

impl Link {
    pub(super) fn read(path: &Path, root: &Path, symbolic: bool) -> Option<Self> {
        let target = if symbolic {
            let target = plain(&path.parent()?.join(fs::read_link(path).ok()?));
            // The scan already lists what is inside the same folder.
            if target.starts_with(root) {
                return None;
            }
            target.to_str()?;
            Some(target)
        } else {
            None
        };
        path.to_str()?;
        let changed = fs::symlink_metadata(path).and_then(|meta| meta.modified());
        Some(Self {
            path: path.into(),
            name: path.file_name()?.to_str()?.to_owned(),
            target,
            stamp: changed
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .and_then(|time| u64::try_from(time.as_nanos()).ok()),
        })
    }
}

/// Fold `.` and `..` without asking the file system.
fn plain(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                result.pop();
            }
            part => result.push(part),
        }
    }
    result
}

/// Finder marks an alias in the file's Finder information. Reading the
/// attribute never downloads a file that only exists in the cloud.
#[cfg(target_os = "macos")]
pub(super) fn is_alias(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut info = [0_u8; 32];
    // SAFETY: both strings are NUL-terminated and `info` has the length passed.
    let size = unsafe {
        libc::getxattr(
            path.as_ptr(),
            c"com.apple.FinderInfo".as_ptr(),
            info.as_mut_ptr().cast(),
            info.len(),
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    size == 32 && info[8] & 0x80 != 0
}

#[cfg(not(target_os = "macos"))]
pub(super) fn is_alias(_: &Path) -> bool {
    false
}

/// What a link met inside a listed folder leads to.
pub(super) enum Target {
    Folder(PathBuf),
    Video(Box<Item>),
    /// Neither, or nothing is there.
    Other,
    /// The file system refused or failed. Opening the link says why.
    Unknown,
}

impl Target {
    fn read(link: &Path) -> Self {
        let target = match link.canonicalize() {
            Ok(target) => target,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Self::Other,
            Err(_) => return Self::Unknown,
        };
        if target.to_str().is_none() || media_formats::in_macos_package(&target) {
            return Self::Other;
        }
        match target.metadata() {
            Ok(meta) if meta.is_dir() => Self::Folder(target),
            Ok(meta) if meta.is_file() => {
                item(&target, false).map_or(Self::Other, |video| Self::Video(Box::new(video)))
            }
            Ok(_) => Self::Other,
            Err(_) => Self::Unknown,
        }
    }
}

type ReadTarget = dyn Fn(&Path) -> Target + Send + Sync;

/// Follows the links of one listed folder within a fixed time. A link to a
/// silent server stays unanswered and never holds up the folder around it.
pub(super) struct Follow {
    patience: Duration,
    read: Arc<ReadTarget>,
    /// Links whose answer is still awaited. They are not asked again.
    asked: Arc<Mutex<HashSet<PathBuf>>>,
}

impl Default for Follow {
    fn default() -> Self {
        Self::new(Duration::from_secs(1), Target::read)
    }
}

impl Follow {
    const WORKERS: usize = 8;

    pub(super) fn new(
        patience: Duration,
        read: impl Fn(&Path) -> Target + Send + Sync + 'static,
    ) -> Self {
        Self {
            patience,
            read: Arc::new(read),
            asked: Arc::default(),
        }
    }

    fn all(&self, links: &[PathBuf]) -> HashMap<PathBuf, Target> {
        let queue: Vec<_> = {
            let asked = self.asked.lock().unwrap_or_else(PoisonError::into_inner);
            links
                .iter()
                .filter(|l| !asked.contains(*l))
                .cloned()
                .collect()
        };
        let expected = queue.len();
        let queue = Arc::new(Mutex::new(queue));
        let (sender, receiver) = mpsc::channel();
        for _ in 0..expected.min(Self::WORKERS) {
            let (queue, sender) = (Arc::clone(&queue), sender.clone());
            let (asked, read) = (Arc::clone(&self.asked), Arc::clone(&self.read));
            std::thread::spawn(move || {
                loop {
                    let next = queue.lock().unwrap_or_else(PoisonError::into_inner).pop();
                    let Some(link) = next else { return };
                    let change = |insert: bool| {
                        let mut asked = asked.lock().unwrap_or_else(PoisonError::into_inner);
                        if insert {
                            asked.insert(link.clone())
                        } else {
                            asked.remove(&link)
                        }
                    };
                    if !change(true) {
                        continue;
                    }
                    let target = read(&link);
                    change(false);
                    if sender.send((link, target)).is_err() {
                        return;
                    }
                }
            });
        }
        drop(sender);
        let deadline = Instant::now() + self.patience;
        let mut found = HashMap::new();
        while found.len() < expected {
            let left = deadline.saturating_duration_since(Instant::now());
            let Ok((link, target)) = receiver.recv_timeout(left) else {
                break;
            };
            found.insert(link, target);
        }
        // Nobody waits for the rest any more.
        queue.lock().unwrap_or_else(PoisonError::into_inner).clear();
        found
    }
}

#[derive(Serialize)]
struct Subfolder {
    path: PathBuf,
    name: String,
}

/// Why a folder or video did not open. The shell shows the text and must not
/// go back to the file system for the reason.
fn refusal(reason: &str) -> Value {
    let error = match reason {
        "missing" => "The original is no longer there.",
        "denied" => {
            "OK Player has no access to it. Check its permissions, or Files & Folders in System Settings → Privacy & Security."
        }
        "offline" => "Not connected. Connect the drive or server, then try again.",
        _ => "This link does not lead to a folder or video that can be opened.",
    };
    json!({"error":error, "reason":reason})
}

fn reason(error: &io::Error) -> &'static str {
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => "missing",
        io::ErrorKind::PermissionDenied => "denied",
        _ => "offline",
    }
}

/// List one level of a folder, or confirm one video. Can block for as long as
/// the volume of `path` does, so call it from a thread the caller can abandon.
/// Links inside the folder have a time limit of their own.
pub(super) fn browse(path: &Path, follow: &Follow) -> Value {
    if !path.is_absolute() {
        return refusal("unsupported");
    }
    let opened = path
        .canonicalize()
        .and_then(|target| target.metadata().map(|meta| (target, meta)));
    let (target, meta) = match opened {
        Ok(opened) => opened,
        Err(error) => return refusal(reason(&error)),
    };
    if target.to_str().is_none() || media_formats::in_macos_package(&target) {
        return refusal("unsupported");
    }
    if !meta.is_dir() {
        let video = meta.is_file().then(|| item(&target, false)).flatten();
        return video.map_or_else(
            || refusal("unsupported"),
            |video| json!({"target":target, "directory":false, "items":[video]}),
        );
    }
    let entries = match fs::read_dir(&target) {
        Ok(entries) => entries,
        Err(error) => return refusal(reason(&error)),
    };
    let mut folders = Vec::new();
    let mut items: Vec<Item> = Vec::new();
    let mut links = Vec::new();
    let mut partial = false;
    for (index, entry) in entries.enumerate() {
        let Some(entry) = entry.ok().filter(|_| index < MAX_LISTED) else {
            partial = true;
            break;
        };
        let path = entry.path();
        if media_formats::is_hidden_file(&path) {
            continue;
        }
        // The kind comes from the listing. Asking a mounted folder itself
        // would wait for its server.
        let (Some(name), Ok(kind)) = (
            path.to_str().and(path.file_name()).and_then(|n| n.to_str()),
            entry.file_type(),
        ) else {
            partial = true;
            continue;
        };
        if kind.is_symlink() {
            links.push(path);
        } else if kind.is_dir() {
            if !media_formats::is_macos_package_dir(&path) {
                folders.push(Subfolder {
                    name: name.to_owned(),
                    path,
                });
            }
        } else if kind.is_file()
            && !is_alias(&path)
            && let Some(video) = item(&path, false)
        {
            items.push(video);
        }
    }
    let mut listed: HashSet<PathBuf> = folders
        .iter()
        .map(|folder| folder.path.clone())
        .chain(items.iter().map(|item| item.path.clone()))
        .collect();
    let mut targets = follow.all(&links);
    for link in links {
        // One file keeps one place in History however it was reached.
        let (folder, video) = match targets.remove(&link) {
            Some(Target::Folder(path)) => (Some(path), None),
            Some(Target::Video(video)) => (None, Some(*video)),
            Some(Target::Other) => continue,
            // No answer: keep the link itself. Opening it asks again and says why.
            Some(Target::Unknown) | None => match item(&link, false) {
                Some(video) => (None, Some(video)),
                None => (Some(link.clone()), None),
            },
        };
        if let Some(path) = folder
            && listed.insert(path.clone())
            && let Some(name) = link.file_name().and_then(|name| name.to_str())
        {
            folders.push(Subfolder {
                path,
                name: name.to_owned(),
            });
        }
        if let Some(video) = video
            && listed.insert(video.path.clone())
        {
            items.push(video);
        }
    }
    folders.sort_unstable_by(|a, b| natural_compare::compare(Some(&a.name), Some(&b.name)));
    items.sort_unstable_by(|a, b| {
        natural_compare::compare(Some(&a.title), Some(&b.title)).then_with(|| a.path.cmp(&b.path))
    });
    json!({"target":target, "directory":true, "subfolders":folders, "items":items,
           "partial":partial})
}
