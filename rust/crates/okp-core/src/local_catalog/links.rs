//! Links found inside library folders: symbolic links and Finder aliases.
//! A scan only reports them. Nothing here follows one until the user asks.
use super::{Item, item};
use crate::{media_formats, natural_compare};
use serde::Serialize;
use serde_json::{Value, json};
use std::fs;
use std::path::{Component, Path, PathBuf};

pub(super) const MAX_LINKS: usize = 200;
const MAX_LISTED: usize = 20_000;
const NOT_FOUND: &str = "This link does not lead to a folder or video that can be opened.";

#[derive(Debug, Serialize)]
pub(super) struct Link {
    path: PathBuf,
    pub(super) name: String,
    /// Where a symbolic link points, as written. Never checked here: a target
    /// on a server that is away would hold up the scan. An alias is resolved
    /// by the system the shell runs on.
    target: Option<PathBuf>,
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
        Some(Self {
            path: path.into(),
            name: path.file_name()?.to_str()?.to_owned(),
            target,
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

#[derive(Serialize)]
struct Subfolder {
    path: PathBuf,
    name: String,
}

/// List one level of a folder, or confirm one video. Can block for as long as
/// the file system does, so call it from a thread the caller can abandon.
pub(super) fn browse(path: &Path) -> Result<Value, &'static str> {
    let target = path
        .is_absolute()
        .then(|| path.canonicalize().ok())
        .flatten()
        .filter(|target| target.to_str().is_some() && !media_formats::in_macos_package(target))
        .ok_or(NOT_FOUND)?;
    if !target.is_dir() {
        let video = target.is_file().then(|| item(&target, false)).flatten();
        return video
            .map(|video| json!({"target":target, "directory":false, "items":[video]}))
            .ok_or(NOT_FOUND);
    }
    let mut folders = Vec::new();
    let mut items: Vec<Item> = Vec::new();
    let mut partial = false;
    for (index, entry) in fs::read_dir(&target).map_err(|_| NOT_FOUND)?.enumerate() {
        let Some(entry) = entry.ok().filter(|_| index < MAX_LISTED) else {
            partial = true;
            break;
        };
        let mut path = entry.path();
        if media_formats::is_hidden_file(&path) {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
            partial = true;
            continue;
        };
        // One file keeps one place in History however it was reached.
        if entry.file_type().is_ok_and(|kind| kind.is_symlink()) {
            let Ok(resolved) = path.canonicalize() else {
                continue;
            };
            path = resolved;
        }
        if path.is_dir() {
            if !media_formats::is_macos_package_dir(&path) {
                folders.push(Subfolder { path, name });
            }
        } else if path.is_file()
            && !is_alias(&path)
            && let Some(video) = item(&path, false)
        {
            items.push(video);
        }
    }
    folders.sort_unstable_by(|a, b| natural_compare::compare(Some(&a.name), Some(&b.name)));
    items.sort_unstable_by(|a, b| {
        natural_compare::compare(Some(&a.title), Some(&b.title)).then_with(|| a.path.cmp(&b.path))
    });
    Ok(
        json!({"target":target, "directory":true, "subfolders":folders, "items":items,
              "partial":partial}),
    )
}
