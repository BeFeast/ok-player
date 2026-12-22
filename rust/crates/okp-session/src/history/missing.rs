//! Which remembered local files are really gone. A file on a drive that is not
//! connected looks the same to a plain existence check, but it comes back with the
//! drive, so its entry must survive a clean-up of missing files.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use okp_core::playlist::PlaylistItem;

/// True only when the path is proven gone: its volume is there and the file is not.
/// URLs, network locations, disconnected volumes, links that lead nowhere and paths
/// that cannot be read all answer false.
pub(super) fn is_gone(key: &str) -> bool {
    if super::store::is_history_path_listable(key) {
        return false;
    }
    let PlaylistItem::Local(path) = PlaylistItem::from_history_key(key) else {
        return false;
    };
    path.is_absolute() && !unreadable(&path) && !on_absent_volume(&path) && !behind_dead_link(&path)
}

fn unreadable(path: &Path) -> bool {
    fs::metadata(path).is_err_and(|error| {
        !matches!(
            error.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
        )
    })
}

/// The path or one of its folders is a link whose target is not there now, such as
/// a link in Downloads to a folder on a network share.
fn behind_dead_link(path: &Path) -> bool {
    path.ancestors().any(|part| {
        part.symlink_metadata()
            .is_ok_and(|metadata| metadata.file_type().is_symlink())
            && (fs::metadata(part).is_err()
                || fs::canonicalize(part).is_ok_and(|target| on_absent_volume(&target)))
    })
}

/// The drive is not connected: its mount folder is gone, or left behind empty.
fn on_absent_volume(path: &Path) -> bool {
    if path.ancestors().last().is_none_or(|root| !root.exists()) {
        return true;
    }
    mount_folder(path).is_some_and(|mount| {
        fs::read_dir(mount).map_or(true, |mut entries| entries.next().is_none())
    })
}

/// Where the systems mount removable and network volumes.
fn mount_folder(path: &Path) -> Option<PathBuf> {
    // The folder that holds the mounts, and how many names below it name one volume.
    [
        ("/Volumes", 1),
        ("/mnt", 1),
        ("/run/media", 2),
        ("/media", 2),
    ]
    .into_iter()
    .find_map(|(parent, depth)| {
        let names: Vec<_> = path
            .strip_prefix(parent)
            .ok()?
            .components()
            .take(depth)
            .collect();
        (names.len() == depth).then(|| Path::new(parent).join(names.iter().collect::<PathBuf>()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_volume_is_named_by_its_mount_folder() {
        let mount = |path| mount_folder(Path::new(path));
        assert_eq!(mount("/Volumes/Odin/a/b.mkv"), Some("/Volumes/Odin".into()));
        assert_eq!(
            mount("/run/media/me/USB/b.mkv"),
            Some("/run/media/me/USB".into())
        );
        assert_eq!(mount("/Users/me/Downloads/b.mkv"), None);
    }

    #[cfg(unix)]
    #[test]
    fn only_a_file_proven_deleted_is_gone() {
        let dir = okp_test_fixtures::unique_temp_dir("history-missing");
        let dir = dir.path();
        let key = |path: PathBuf| path.to_str().unwrap().to_owned();
        let present = dir.join("here.mkv");
        fs::write(&present, b"x").unwrap();
        std::os::unix::fs::symlink(dir.join("not-mounted"), dir.join("share")).unwrap();

        assert!(is_gone(&key(dir.join("deleted.mkv"))));
        assert!(is_gone(&key(dir.join("deleted folder/film.mkv"))));
        assert!(!is_gone(&key(present)));
        assert!(!is_gone(&key(dir.join("share/film.mkv"))));
        assert!(!is_gone("/Volumes/okp-not-connected/film.mkv"));
        assert!(!is_gone("https://example.com/film.mkv"));
    }
}
