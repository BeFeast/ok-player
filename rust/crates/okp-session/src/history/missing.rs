//! Which remembered local files are really gone. A file on a drive that is not
//! connected looks the same to a plain existence check, but it comes back with the
//! drive, so its entry must survive a clean-up of missing files.
//!
//! Shells query history on their UI thread, with the session locked, and one look at a
//! sleeping network disk can take seconds. So, like the karaoke badge, an answer comes
//! from what a background thread last found, and the query only hands that thread the
//! files to check again. A changed answer is reported as `history_changed`.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::Duration;

use okp_core::playlist::PlaylistItem;

use super::writer::Waker;

/// How long a clean-up waits for the last look at the files it is about to forget.
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    Present,
    /// Proven deleted or moved.
    Gone,
    /// Not reachable, but its drive may only be disconnected.
    Offline,
}

type Check = fn(&str) -> Verdict;

/// The last verdicts and the thread that renews them, started by the first request.
pub(super) struct MissingFiles {
    shared: Arc<Shared>,
    /// Wakes the thread for what is `pending`; one wake-up waits at most.
    wake: OnceLock<Option<SyncSender<()>>>,
    check: Check,
}

#[derive(Default)]
struct Shared {
    known: Mutex<HashMap<String, Verdict>>,
    /// The files to check next, each once however often they are asked for.
    pending: Mutex<BTreeSet<String>>,
    /// A last look before a clean-up is still out, on a disk that may be hanging.
    confirming: AtomicBool,
    changed: AtomicBool,
    waker: Mutex<Option<Waker>>,
}

impl MissingFiles {
    pub(super) fn new() -> Self {
        Self::with_check(verdict)
    }

    pub(super) fn with_check(check: Check) -> Self {
        Self {
            shared: Arc::default(),
            wake: OnceLock::new(),
            check,
        }
    }

    /// `waker` is called when a check changed an answer.
    pub(super) fn set_waker(&self, waker: Waker) {
        *lock(&self.shared.waker) = Some(waker);
    }

    /// Have `keys` checked in the background. Never touches the disk itself.
    pub(super) fn request(&self, keys: Vec<String>) {
        if keys.is_empty() {
            return;
        }
        lock(&self.shared.pending).extend(keys);
        let wake = self.wake.get_or_init(|| {
            let (wake, inbox) = mpsc::sync_channel(1);
            let (shared, check) = (Arc::clone(&self.shared), self.check);
            thread::Builder::new()
                .name("okp-session-missing-files".to_owned())
                .spawn(move || run(&inbox, &shared, check))
                .ok()
                .map(|_| wake)
        });
        if let Some(wake) = wake {
            // A wake-up that already waits takes these files along.
            let _ = wake.try_send(());
        }
    }

    pub(super) fn last(&self, key: &str) -> Option<Verdict> {
        lock(&self.shared.known).get(key).copied()
    }

    pub(super) fn is_gone(&self, key: &str) -> bool {
        self.last(key) == Some(Verdict::Gone)
    }

    /// Look at `keys` once more, on a thread of its own, and return those still gone.
    /// `None` when the disk does not answer in time; that thread only answers, so what
    /// it finds afterwards goes nowhere and changes nothing. While it is still out, a
    /// further look is refused at once.
    pub(super) fn confirm(&self, keys: Vec<String>) -> Option<Vec<String>> {
        if self.shared.confirming.swap(true, Ordering::AcqRel) {
            return None;
        }
        let (answer, wait) = mpsc::channel();
        let (looking, check) = (Looking(Arc::clone(&self.shared)), self.check);
        thread::Builder::new()
            .name("okp-session-missing-confirm".to_owned())
            .spawn(move || {
                let gone = keys
                    .into_iter()
                    .filter(|key| check(key) == Verdict::Gone)
                    .collect();
                drop(looking);
                let _ = answer.send(gone);
            })
            .ok()?;
        wait.recv_timeout(CONFIRM_TIMEOUT).ok()
    }

    /// True once after a background check changed an answer.
    pub(super) fn take_changed(&self) -> bool {
        self.shared.changed.swap(false, Ordering::AcqRel)
    }
}

/// Allows the next last look when this one ends, however it ends.
struct Looking(Arc<Shared>);

impl Drop for Looking {
    fn drop(&mut self) {
        self.0.confirming.store(false, Ordering::Release);
    }
}

fn run(inbox: &Receiver<()>, shared: &Shared, check: Check) {
    while inbox.recv().is_ok() {
        let keys = std::mem::take(&mut *lock(&shared.pending));
        let mut any = false;
        for key in keys {
            let found = check(&key);
            let previous = lock(&shared.known).insert(key, found);
            any |= previous.unwrap_or(Verdict::Present) != found;
        }
        if any {
            shared.changed.store(true, Ordering::Release);
            let waker = lock(&shared.waker).clone();
            if let Some(waker) = waker {
                waker();
            }
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn verdict(key: &str) -> Verdict {
    if super::store::is_history_path_listable(key) {
        Verdict::Present
    } else if Places::of_this_system().is_gone(key) {
        Verdict::Gone
    } else {
        Verdict::Offline
    }
}

/// What tells a deleted file from one whose drive is away. In doubt a file counts as
/// offline: a wrong "gone" would cost its history, a wrong "offline" costs nothing.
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

    /// True only when the file is proven gone: its volume is there and the file is not.
    /// URLs, network locations, links that lead nowhere and paths that cannot be read
    /// all answer false.
    fn is_gone(&self, key: &str) -> bool {
        if super::store::is_history_path_listable(key) {
            return false;
        }
        let PlaylistItem::Local(path) = PlaylistItem::from_history_key(key) else {
            return false;
        };
        path.is_absolute()
            && path.ancestors().last().is_some_and(Path::exists)
            && !unreadable(&path)
            && !behind_link(&path)
            && self.folder_was_there(&path)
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
            .any(|entry| !okp_core::media_formats::is_hidden_file(entry.path()))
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
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    use super::*;

    static RELEASED: AtomicBool = AtomicBool::new(false);
    static LOOKS: AtomicUsize = AtomicUsize::new(0);

    /// A disk that does not answer until it is released.
    fn sleeping_disk(_: &str) -> Verdict {
        LOOKS.fetch_add(1, Ordering::AcqRel);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !RELEASED.load(Ordering::Acquire) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(2));
        }
        Verdict::Gone
    }

    /// A shell asks on its UI thread with the session locked: neither the question nor
    /// a clean-up may wait for a disk that hangs.
    #[test]
    fn a_disk_that_hangs_holds_up_neither_the_answer_nor_the_clean_up() {
        let files = MissingFiles::with_check(sleeping_disk);
        let key = "/film.mkv".to_owned();
        let asked = Instant::now();
        files.request(vec![key.clone()]);
        assert_eq!(files.last(&key), None);
        assert!(!files.take_changed());
        assert!(asked.elapsed() < Duration::from_millis(500));
        assert_eq!(files.confirm(vec![key.clone()]), None);

        // Asking again and again piles up neither lists nor threads.
        let again = Instant::now();
        for _ in 0..200 {
            files.request(vec![key.clone(), "/other.mkv".to_owned()]);
            assert_eq!(files.confirm(vec![key.clone()]), None);
        }
        assert!(again.elapsed() < Duration::from_millis(500));
        assert_eq!(lock(&files.shared.pending).len(), 2);
        assert_eq!(LOOKS.load(Ordering::Acquire), 2, "one check, one last look");

        RELEASED.store(true, Ordering::Release);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !files.is_gone("/other.mkv") || files.shared.confirming.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "the check never finished");
            thread::sleep(Duration::from_millis(2));
        }
        assert!(files.is_gone(&key));
        assert_eq!(
            LOOKS.load(Ordering::Acquire),
            4,
            "the waiting list ran once"
        );
        assert_eq!(files.confirm(vec![key.clone()]), Some(vec![key]));
    }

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
        let dir = okp_test_fixtures::unique_temp_dir("history-missing");
        let dir = dir.path();
        let places = Places {
            mounts: vec![(dir.join("Volumes"), 1)],
            own: vec![dir.join("home")],
        };
        let gone = |path: &str| places.is_gone(dir.join(path).to_str().unwrap());
        for folder in ["Volumes/Disk", "home/Downloads", "home/nas", "srv/films"] {
            fs::create_dir_all(dir.join(folder)).unwrap();
        }
        fs::write(dir.join("home/Downloads/here.mkv"), b"x").unwrap();
        fs::write(dir.join("srv/films/other.mkv"), b"x").unwrap();
        std::os::unix::fs::symlink(dir.join("away"), dir.join("home/share")).unwrap();

        assert!(gone("home/Downloads/deleted.mkv"));
        assert!(gone("home/Downloads/deleted folder/film.mkv"));
        assert!(gone("srv/films/deleted.mkv"), "its folder is there");
        assert!(!gone("home/Downloads/here.mkv"));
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
        assert!(!places.is_gone("https://example.com/film.mkv"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_volume_on_a_device_of_its_own_is_mounted() {
        assert!(is_mounted(Path::new("/proc")));
        assert!(!is_mounted(Path::new("/proc/self")));
    }
}
