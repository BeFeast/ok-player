//! Whether the drive of a local file is there. A file on one that is not connected looks deleted
//! to a plain existence check, but it comes back with the drive.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Whether `path`, where no file was found, is on a drive that is there: only then has the file
/// been deleted or moved. False in doubt, also for a path that cannot be read and for one behind a
/// link that leads nowhere. Asks the disk, which can take long.
#[must_use]
pub fn is_there(path: &Path) -> bool {
    Places::of_this_system().have_drive_of(path)
}

/// [`is_there`], and no other drive can have taken its place. Drives are mounted under the names
/// they carry, and two can carry the same one, such as `/Volumes/NO NAME`.
#[must_use]
pub fn is_surely_there(path: &Path) -> bool {
    Places::of_this_system().surely_have_drive_of(path)
}

/// What tells a deleted file from one whose drive is away. In doubt a file counts as
/// offline: a wrong "gone" would cost its history or the saved queue, a wrong "offline" costs nothing.
struct Places {
    /// Folders that hold mount points, and how many names below them name one volume.
    mounts: Vec<(PathBuf, usize)>,
    /// Folders where a missing parent folder means it was deleted. Elsewhere it may be
    /// a volume mounted at a place of the user's choice.
    own: Vec<PathBuf>,
}

impl Places {
    fn of_this_system() -> Self {
        let own = ["HOME", "USERPROFILE"]
            .into_iter()
            .filter_map(|name| std::env::var_os(name).map(PathBuf::from))
            .chain([std::env::temp_dir()])
            .chain(
                [
                    "/tmp",
                    "/private/tmp",
                    "/var/folders",
                    "/private/var/folders",
                ]
                .map(PathBuf::from),
            )
            .filter(|path| path.is_absolute() && path.parent().is_some())
            .collect();
        let mounts = [
            ("/Volumes", 1),
            ("/mnt", 1),
            ("/run/media", 2),
            ("/media", 2),
        ]
        .map(|(path, depth)| (PathBuf::from(path), depth))
        .into();
        Self { mounts, own }
    }

    fn have_drive_of(&self, path: &Path) -> bool {
        path.is_absolute()
            && path.ancestors().last().is_some_and(Path::exists)
            && !unreadable(path)
            && !behind_link(path)
            && self.folder_was_there(path)
    }

    fn surely_have_drive_of(&self, path: &Path) -> bool {
        self.mount_folder(path).is_none() && self.have_drive_of(path)
    }

    fn folder_was_there(&self, path: &Path) -> bool {
        if let Some(mount) = self.mount_folder(path) {
            return is_mounted(&mount);
        }
        let Some(folder) = path.parent() else {
            return false;
        };
        // An unmounted volume leaves an empty folder where its files were, so an empty
        // one proves nothing, be it the file's own folder or the last one still there.
        let Some(last) = folder.ancestors().find(|part| part.is_dir()) else {
            return false;
        };
        holds_files(last) && (last == folder || self.own.iter().any(|own| path.starts_with(own)))
    }

    fn mount_folder(&self, path: &Path) -> Option<PathBuf> {
        self.mounts.iter().find_map(|(parent, depth)| {
            let names: Vec<_> = path
                .strip_prefix(parent)
                .ok()?
                .components()
                .take(*depth)
                .collect();
            (names.len() == *depth).then(|| parent.join(names.iter().collect::<PathBuf>()))
        })
    }
}

/// Whether `folder` holds more than Finder's settings. macOS asks the user for
/// permission when an app lists Downloads, Desktop or Documents, and opening History
/// must not raise that question, so there it is told from the link count: on APFS and
/// HFS+ a folder has two links and one for each item. Another file system may report
/// fewer, which only makes a file offline.
#[cfg(target_os = "macos")]
fn holds_files(folder: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let settings = folder.join(".DS_Store").symlink_metadata().is_ok();
    fs::metadata(folder).is_ok_and(|metadata| metadata.nlink() > 2 + u64::from(settings))
}

/// Whether `folder` holds more than hidden files.
#[cfg(not(target_os = "macos"))]
fn holds_files(folder: &Path) -> bool {
    fs::read_dir(folder).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|entry| !crate::media_formats::is_hidden_file(entry.path()))
    })
}

/// A volume is mounted at `folder` when the folder is on another device than the one
/// that holds it. A folder left behind by a disconnected drive is on the same one,
/// whatever it contains.
#[cfg(unix)]
fn is_mounted(folder: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let device = |path: &Path| fs::metadata(path).ok().map(|metadata| metadata.dev());
    matches!(
        (device(folder), folder.parent().and_then(device)),
        (Some(volume), Some(holder)) if volume != holder
    )
}

#[cfg(not(unix))]
fn is_mounted(_: &Path) -> bool {
    false
}

fn unreadable(path: &Path) -> bool {
    fs::metadata(path).is_err_and(|error| {
        !matches!(
            error.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
        )
    })
}

/// The path leads through a link that is dead, or into another place than it names,
/// such as a link in Downloads to a folder on a network share.
fn behind_link(path: &Path) -> bool {
    path.ancestors().any(|part| {
        part.symlink_metadata()
            .is_ok_and(|metadata| metadata.file_type().is_symlink())
            && !is_system_link(part)
    })
}

/// macOS itself links `/tmp` and `/var` into `/private`.
fn is_system_link(path: &Path) -> bool {
    path.parent()
        .is_some_and(|parent| parent.parent().is_none())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_volume_is_named_by_its_mount_folder() {
        let places = Places::of_this_system();
        let mount = |path| places.mount_folder(Path::new(path));
        assert_eq!(mount("/Volumes/Disk/a/b.mkv"), Some("/Volumes/Disk".into()));
        assert_eq!(
            mount("/run/media/me/USB/b.mkv"),
            Some("/run/media/me/USB".into())
        );
        assert_eq!(mount("/Users/me/Downloads/b.mkv"), None);
    }

    #[cfg(unix)]
    #[test]
    fn only_a_file_proven_deleted_is_gone() {
        let dir = okp_test_fixtures::unique_temp_dir("drive-away");
        let dir = dir.path();
        let places = Places {
            mounts: vec![(dir.join("Volumes"), 1)],
            own: vec![dir.join("home")],
        };
        let gone = |path: &str| places.have_drive_of(&dir.join(path));
        for folder in ["Volumes/Disk", "home/Downloads", "home/nas", "srv/films"] {
            fs::create_dir_all(dir.join(folder)).unwrap();
        }
        fs::write(dir.join("home/Downloads/other.mkv"), b"x").unwrap();
        fs::write(dir.join("srv/films/other.mkv"), b"x").unwrap();
        std::os::unix::fs::symlink(dir.join("away"), dir.join("home/share")).unwrap();

        assert!(gone("home/Downloads/deleted.mkv"));
        assert!(gone("home/Downloads/deleted folder/film.mkv"));
        assert!(gone("srv/films/deleted.mkv"), "its folder is there");
        assert!(!gone("home/share/film.mkv"), "behind a dead link");
        assert!(!gone("home/nas/films/film.mkv"), "an empty mount point");
        assert!(
            !gone("home/nas/film.mkv"),
            "directly in an empty mount point"
        );
        fs::write(dir.join("home/nas/.DS_Store"), b"x").unwrap();
        assert!(!gone("home/nas/film.mkv"), "only Finder's file is left");
        assert!(
            !gone("home/nas/films/film.mkv"),
            "the same for its branches"
        );
        assert!(!gone("srv/nas/film.mkv"), "a volume mounted elsewhere");
        assert!(!gone("Volumes/Other/film.mkv"));
        // Finder leaves its settings in the folder of a disk that was pulled out.
        fs::write(dir.join("Volumes/Disk/.DS_Store"), b"x").unwrap();
        assert!(!gone("Volumes/Disk/film.mkv"));
        assert!(!places.have_drive_of(Path::new("film.mkv")));
    }

    /// `/dev` is a volume of its own on every Unix.
    #[cfg(unix)]
    #[test]
    fn a_mounted_drive_may_be_another_one_of_the_same_name() {
        let places = |mounts| Places {
            mounts,
            own: Vec::new(),
        };
        let film = Path::new("/dev/okp-not-there.mkv");
        let mounted = places(vec![("/".into(), 1)]);
        assert!(mounted.have_drive_of(film));
        assert!(!mounted.surely_have_drive_of(film));
        assert!(places(Vec::new()).surely_have_drive_of(film));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_volume_on_a_device_of_its_own_is_mounted() {
        assert!(is_mounted(Path::new("/proc")));
        assert!(!is_mounted(Path::new("/proc/self")));
    }
}
