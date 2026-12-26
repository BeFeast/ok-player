//! Which remembered local files are really gone. A file on a drive that is not
//! connected looks the same to a plain existence check, but it comes back with the
//! drive, so its entry must survive a clean-up of missing files.
//!
//! Shells query history on their UI thread, with the session locked, and one look at a
//! sleeping network disk can take seconds. So, like the karaoke badge, an answer comes
//! from what the disk last said, and the query only asks it about the files again, each
//! volume on a thread of its own. Until the disk says otherwise a file counts as there.
//! A changed answer is reported as `history_changed`.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use okp_core::playlist::PlaylistItem;

use super::disk::{DiskQuestions, News};
use super::writer::Waker;

/// How long a clean-up waits for the last look at the files it is about to forget.
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    Present,
    /// Proven deleted or moved.
    Gone,
    /// Not there, but its drive may only be disconnected.
    Offline,
}

/// `None` when the disk cannot say: an error is no word about the file.
type Check = fn(&str) -> Option<Verdict>;

/// The last verdicts and the questions that renew them.
pub(super) struct MissingFiles {
    questions: DiskQuestions<String, Option<Verdict>>,
    known: Mutex<HashMap<String, Verdict>>,
    /// A last look before a clean-up is still out, on a disk that may be hanging.
    confirming: Arc<AtomicBool>,
    news: News,
    check: Check,
}

impl MissingFiles {
    pub(super) fn new() -> Self {
        Self::with_check(verdict)
    }

    pub(super) fn with_check(check: Check) -> Self {
        Self::asking(DiskQuestions::new(move |key: &String| check(key)), check)
    }

    /// Volumes are mounted at `places` and nowhere else.
    #[cfg(test)]
    pub(super) fn with_places(check: Check, places: &[&str]) -> Self {
        let questions = DiskQuestions::with_places(move |key: &String| check(key), places);
        Self::asking(questions, check)
    }

    fn asking(questions: DiskQuestions<String, Option<Verdict>>, check: Check) -> Self {
        Self {
            questions,
            known: Mutex::default(),
            confirming: Arc::default(),
            news: News::default(),
            check,
        }
    }

    /// `waker` is called when the disk has answered.
    pub(super) fn set_waker(&self, waker: Waker) {
        self.questions.set_waker(waker);
    }

    /// Have the local files among `keys` looked at in the background. Never touches the disk
    /// itself.
    pub(super) fn request(&self, keys: impl IntoIterator<Item = String>) {
        let files = keys
            .into_iter()
            .filter_map(|key| Some((key.clone(), Some(file_of(&key)?), key)));
        self.questions.ask(files);
    }

    pub(super) fn last(&self, key: &str) -> Option<Verdict> {
        self.take_answers().get(key).copied()
    }

    pub(super) fn is_gone(&self, key: &str) -> bool {
        self.last(key) == Some(Verdict::Gone)
    }

    /// Whether the media can be opened, as far as the disk has said.
    pub(super) fn is_available(&self, key: &str) -> bool {
        matches!(self.last(key), None | Some(Verdict::Present))
    }

    /// `key` plays or was just found, so it is there: what the disk has said before does not
    /// count any more.
    pub(super) fn is_there(&self, key: &str) {
        self.questions.retain(|asked| asked != key);
        if matches!(
            self.take_answers().remove(key),
            Some(Verdict::Gone | Verdict::Offline)
        ) {
            self.news.add();
        }
    }

    /// Look at `keys` once more, on a thread of its own, and return those still gone.
    /// `None` when the disk does not answer in time; that thread only answers, so what
    /// it finds afterwards goes nowhere and changes nothing. While it is still out, a
    /// further look is refused at once.
    pub(super) fn confirm(&self, keys: Vec<String>) -> Option<Vec<String>> {
        if self.confirming.swap(true, Ordering::AcqRel) {
            return None;
        }
        let (answer, wait) = mpsc::channel();
        let (looking, check) = (Looking(Arc::clone(&self.confirming)), self.check);
        thread::Builder::new()
            .name("okp-session-missing-confirm".to_owned())
            .spawn(move || {
                let gone = keys
                    .into_iter()
                    .filter(|key| check(key) == Some(Verdict::Gone))
                    .collect();
                drop(looking);
                let _ = answer.send(gone);
            })
            .ok()?;
        wait.recv_timeout(CONFIRM_TIMEOUT).ok()
    }

    /// True once after the disk changed answers, and not again right away.
    pub(super) fn take_changed(&self, now: Instant) -> bool {
        drop(self.take_answers());
        self.news.take(now)
    }

    /// When [`Self::take_changed`] is worth asking again.
    pub(super) fn next_report(&self) -> Option<Instant> {
        self.news.due()
    }

    /// What is known, with what the disk has said since.
    fn take_answers(&self) -> MutexGuard<'_, HashMap<String, Verdict>> {
        let mut known = lock(&self.known);
        for (key, found) in self.questions.take() {
            let Some(found) = found else {
                continue;
            };
            let before = known.insert(key, found);
            if before.unwrap_or(Verdict::Present) != found {
                self.news.add();
            }
        }
        known
    }
}

/// Allows the next last look when this one ends, however it ends.
struct Looking(Arc<AtomicBool>);

impl Drop for Looking {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// The file that only the disk can tell about: not an online or a network address.
fn file_of(key: &str) -> Option<PathBuf> {
    match PlaylistItem::from_history_key(key) {
        PlaylistItem::Local(file)
            if !okp_core::network_path::is_network(&file.to_string_lossy(), |_| None) =>
        {
            Some(file)
        }
        _ => None,
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn verdict(key: &str) -> Option<Verdict> {
    Some(if super::store::media_is_there(key)? {
        Verdict::Present
    } else if Places::of_this_system().is_gone(key) {
        Verdict::Gone
    } else {
        Verdict::Offline
    })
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

    fn wait_until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "{what}");
            thread::sleep(Duration::from_millis(2));
        }
    }

    const HOUR: Duration = Duration::from_secs(3600);

    /// A drive is back, and each of its films says so for itself.
    #[test]
    fn many_answers_make_few_reports_and_none_is_lost() {
        let files = MissingFiles::with_check(|_| Some(Verdict::Gone));
        let begun = Instant::now();
        let mut reports = 0;
        for film in 0..100 {
            files.request([format!("/{film}.mkv")]);
            assert!(files.questions.settle(Duration::from_secs(10)));
            // One every ten milliseconds.
            reports += usize::from(files.take_changed(begun + film * Duration::from_millis(10)));
        }
        assert_eq!(reports, 4, "at 0, 300, 600 and 900 ms");
        let due = files.next_report().expect("the last ones wait");
        assert_eq!(due, begun + Duration::from_millis(1200));
        assert!(files.take_changed(due));
        assert_eq!(files.next_report(), None);
        assert!(!files.take_changed(due + HOUR));
    }

    static RELEASED: AtomicBool = AtomicBool::new(false);
    static LOOKS: AtomicUsize = AtomicUsize::new(0);

    /// A disk that does not answer until it is released.
    fn sleeping_disk(_: &str) -> Option<Verdict> {
        LOOKS.fetch_add(1, Ordering::AcqRel);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !RELEASED.load(Ordering::Acquire) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(2));
        }
        Some(Verdict::Gone)
    }

    /// A shell asks on its UI thread with the session locked: neither the question nor
    /// a clean-up may wait for a disk that hangs.
    #[test]
    fn a_disk_that_hangs_holds_up_neither_the_answer_nor_the_clean_up() {
        let files = MissingFiles::with_check(sleeping_disk);
        let key = "/film.mkv".to_owned();
        let asked = Instant::now();
        files.request([key.clone()]);
        assert_eq!(files.last(&key), None);
        assert!(files.is_available(&key), "nobody has said otherwise");
        assert!(!files.take_changed(asked));
        assert!(asked.elapsed() < Duration::from_millis(500));
        assert_eq!(files.confirm(vec![key.clone()]), None);

        // Asking again and again piles up neither questions nor threads.
        let again = Instant::now();
        for _ in 0..200 {
            files.request([key.clone(), "/other.mkv".to_owned()]);
            assert_eq!(files.confirm(vec![key.clone()]), None);
        }
        assert!(again.elapsed() < Duration::from_millis(500));
        assert_eq!(LOOKS.load(Ordering::Acquire), 2, "one check, one last look");

        RELEASED.store(true, Ordering::Release);
        assert!(files.questions.settle(Duration::from_secs(10)));
        wait_until("the last look never ended", || {
            !files.confirming.load(Ordering::Acquire)
        });
        assert!(files.is_gone(&key) && files.is_gone("/other.mkv"));
        assert!(files.take_changed(again));
        assert!(!files.take_changed(again + HOUR), "said once");
        let looks = LOOKS.load(Ordering::Acquire);
        assert_eq!(looks, 5, "each file is looked at once more, not 200 times");
        assert_eq!(files.confirm(vec![key.clone()]), Some(vec![key]));
    }

    #[test]
    fn an_error_is_no_word_about_a_file() {
        static SAYS: AtomicUsize = AtomicUsize::new(0);
        let files = MissingFiles::with_check(|_| match SAYS.load(Ordering::Acquire) {
            0 => None,
            1 => Some(Verdict::Offline),
            _ => Some(Verdict::Present),
        });
        let key = "/film.mkv";
        let mut now = Instant::now();
        for (says, available, changed) in [
            (0, true, false),
            (1, false, true),
            (0, false, false), // still what the disk has said last
            (2, true, true),
            (2, true, false),
        ] {
            SAYS.store(says, Ordering::Release);
            files.request([key.to_owned()]);
            assert!(files.questions.settle(Duration::from_secs(10)));
            assert_eq!(files.is_available(key), available, "{says}");
            now += HOUR;
            assert_eq!(files.take_changed(now), changed, "{says}");
        }
    }

    #[test]
    fn a_file_that_plays_is_there_whatever_the_disk_has_said() {
        let files = MissingFiles::with_check(|_| Some(Verdict::Gone));
        let key = "/film.mkv";
        files.request([key.to_owned()]);
        assert!(files.questions.settle(Duration::from_secs(10)));
        let now = Instant::now();
        assert!(files.is_gone(key) && files.take_changed(now));
        files.is_there(key);
        assert!(files.is_available(key) && files.take_changed(now + HOUR));
        files.is_there(key);
        assert!(!files.take_changed(now + 2 * HOUR), "that is known");
    }

    #[test]
    fn only_files_on_a_disk_are_asked_about() {
        for key in ["https://example.com/film.mkv", r"\\server\share\film.mkv"] {
            assert_eq!(file_of(key), None, "{key}");
        }
        assert_eq!(file_of("/film.mkv"), Some("/film.mkv".into()));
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
