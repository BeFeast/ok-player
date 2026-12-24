//! Naming a file without the `..` steps in its path.
//!
//! After a symbolic link `..` leads elsewhere than the text says, so the text
//! alone never decides: the file system is asked about the folder that the last
//! `..` leads to. Everything here may wait for a slow volume.

use std::path::{Component, Path, PathBuf};

/// `path` cut after its last `..`, or `None` when it has none. Many files share
/// the first half, so a caller with a long list asks once per folder.
pub(crate) fn split(path: &Path) -> Option<(PathBuf, PathBuf)> {
    let parts: Vec<_> = path.components().collect();
    let last = parts
        .iter()
        .rposition(|part| *part == Component::ParentDir)?;
    let (steps, rest) = parts.split_at(last + 1);
    Some((steps.iter().collect(), rest.iter().collect()))
}

/// `steps` as its text reads.
pub(crate) fn as_written(steps: &Path) -> PathBuf {
    let mut plain = PathBuf::new();
    for part in steps.components() {
        if part == Component::ParentDir {
            plain.pop();
        } else {
            plain.push(part);
        }
    }
    plain
}

/// The folder `steps` leads to: as its text reads when that is the same folder,
/// otherwise its real path. `None` when it cannot be reached.
pub(crate) fn folder(steps: &Path) -> Option<PathBuf> {
    let real = steps.canonicalize().ok()?;
    let plain = as_written(steps);
    Some(if plain.canonicalize().is_ok_and(|folder| folder == real) {
        plain
    } else {
        real
    })
}

/// The same file named without `..`. A path that cannot be resolved stays as it is.
#[must_use]
pub fn without_parent_steps(path: PathBuf) -> PathBuf {
    let Some((steps, rest)) = split(&path) else {
        return path;
    };
    folder(&steps).map_or(path, |folder| folder.join(rest))
}
