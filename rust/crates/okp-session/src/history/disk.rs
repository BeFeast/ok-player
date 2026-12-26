//! Questions to the disk about remembered files, for a caller that must not wait: a drive that
//! sleeps, hangs or is gone answers late or never.
//!
//! Each volume has a thread of its own while something is asked of it, so a silent one keeps
//! nothing of the others back. A file has one question at a time. When it is asked for again
//! meanwhile, it is looked at once more afterwards, as the first answer may be older than that.
//! What to find out is up to the caller. Nothing waits for these threads, the exit included.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

/// Called when there is something to take.
type Waker = Arc<dyn Fn() + Send + Sync>;

/// As many links as Linux follows in one path.
const MOST_LINKS: usize = 40;
/// How often a question goes on to another volume before it is asked where it is.
const MOST_MOVES: u8 = 8;

/// Where a volume is mounted, and which mount that is. A share that hung may be mounted again at
/// the same place: that is another volume, and the old one goes on being silent.
pub type Volume = (PathBuf, u64);

/// The volume of `path`, by its names alone. Touches no disk but the table of the kernel.
#[must_use]
pub fn volume_of(path: &Path) -> Volume {
    Volumes::of_this_system().volume(path)
}

/// How far apart two reports of changed answers are at least.
const REPORT_EVERY: Duration = Duration::from_millis(300);

/// Whether an answer has changed that nobody was told about. A drive that is back answers for a
/// thousand files one by one, and a shell that hears of a change asks for all of its rows again.
#[derive(Debug, Default)]
pub(super) struct News(Mutex<(bool, Option<Instant>)>);

impl News {
    pub(super) fn add(&self) {
        lock(&self.0).0 = true;
    }

    /// True when there is something to report `now`: once for all that has changed since.
    pub(super) fn take(&self, now: Instant) -> bool {
        let mut news = lock(&self.0);
        let soon = news.1.is_some_and(|last| now < last + REPORT_EVERY);
        if !news.0 || soon {
            return false;
        }
        *news = (false, Some(now));
        true
    }

    /// When the change that waits can be reported.
    pub(super) fn due(&self) -> Option<Instant> {
        let news = lock(&self.0);
        news.0.then_some(news.1? + REPORT_EVERY)
    }
}

/// `Q` is what is asked about a file and `T` the answer.
pub struct DiskQuestions<Q, T> {
    shared: Arc<Shared<Q, T>>,
}

struct Shared<Q, T> {
    look: Box<dyn Fn(&Q) -> T + Send + Sync>,
    volumes: Box<dyn Fn() -> Volumes + Send + Sync>,
    waker: Mutex<Option<Waker>>,
    state: Mutex<State<Q, T>>,
    /// Told when nothing is awaited any more.
    settled: Condvar,
}

impl<Q, T> std::fmt::Debug for DiskQuestions<Q, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiskQuestions").finish_non_exhaustive()
    }
}

struct State<Q, T> {
    asked: HashMap<String, Asked<Q>>,
    /// What each volume is still to answer. It has a thread as long as it is in here.
    queues: HashMap<Volume, VecDeque<Question<Q>>>,
    told: Vec<(String, T)>,
    count: u64,
}

struct Asked<Q> {
    number: u64,
    /// The one that has the question.
    volume: Volume,
    after: Option<(Option<PathBuf>, Q)>,
}

struct Question<Q> {
    key: String,
    /// The one of [`Asked`], unless it was forgotten.
    number: u64,
    /// Where the volume is told from. A link on the way to the file replaces it.
    file: Option<PathBuf>,
    about: Q,
    moves: u8,
}

impl<Q: Send + 'static, T: Send + 'static> DiskQuestions<Q, T> {
    /// `look` finds out one answer. It runs on the threads of the volumes.
    pub fn new(look: impl Fn(&Q) -> T + Send + Sync + 'static) -> Self {
        Self::with_volumes(look, Volumes::of_this_system)
    }

    /// The volumes are those mounted at `places`, whatever this system has there.
    #[cfg(test)]
    pub(super) fn with_places(
        look: impl Fn(&Q) -> T + Send + Sync + 'static,
        places: &[&str],
    ) -> Self {
        let place = |path: &&str| Place {
            path: PathBuf::from(path),
            mount: 0,
            names: 0,
        };
        let volumes = Volumes(places.iter().map(place).collect());
        Self::with_volumes(look, move || volumes.clone())
    }

    fn with_volumes(
        look: impl Fn(&Q) -> T + Send + Sync + 'static,
        volumes: impl Fn() -> Volumes + Send + Sync + 'static,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                look: Box::new(look),
                volumes: Box::new(volumes),
                waker: Mutex::default(),
                state: Mutex::new(State {
                    asked: HashMap::new(),
                    queues: HashMap::new(),
                    told: Vec::new(),
                    count: 0,
                }),
                settled: Condvar::new(),
            }),
        }
    }

    /// `waker` is called on one of the threads when there are answers to [`Self::take`].
    pub fn set_waker(&self, waker: Arc<dyn Fn() + Send + Sync>) {
        *lock(&self.shared.waker) = Some(Arc::clone(&waker));
        if self.has_answers() {
            waker(); // they came before anybody listened
        }
    }

    /// Ask about each `(key, file, question)`. What has no file is asked together, as a volume
    /// of its own. Touches no disk itself.
    pub fn ask(&self, questions: impl IntoIterator<Item = (String, Option<PathBuf>, Q)>) {
        let volumes = (self.shared.volumes)();
        let mut state = lock(&self.shared.state);
        self.shared.leave_old_mounts(&mut state, &volumes);
        for (key, file, about) in questions {
            if let Some(asked) = state.asked.get_mut(&key)
                && volumes.has(&asked.volume)
            {
                asked.after = Some((file, about));
                continue;
            }
            self.shared.begin(&mut state, &volumes, key, file, about);
        }
    }

    /// The answers since the last call.
    pub fn take(&self) -> Vec<(String, T)> {
        std::mem::take(&mut lock(&self.shared.state).told)
    }

    pub fn has_answers(&self) -> bool {
        !lock(&self.shared.state).told.is_empty()
    }

    /// Wait until everything is answered, but not longer than `limit`. True when it is.
    pub fn settle(&self, limit: Duration) -> bool {
        let state = lock(&self.shared.state);
        let waits = |state: &mut State<Q, T>| !state.asked.is_empty();
        let waited = self.shared.settled.wait_timeout_while(state, limit, waits);
        !waited.unwrap_or_else(PoisonError::into_inner).1.timed_out()
    }

    /// Whether the answer about `key` is still to come.
    pub fn awaits(&self, key: &str) -> bool {
        lock(&self.shared.state).asked.contains_key(key)
    }

    /// Forget what `keep` does not name: an answer about it goes nowhere. True when one was
    /// still to come.
    pub fn retain(&self, keep: impl Fn(&str) -> bool) -> bool {
        let mut state = lock(&self.shared.state);
        let before = state.asked.len();
        state.asked.retain(|key, _| keep(key));
        state.told.retain(|(key, _)| keep(key));
        for queue in state.queues.values_mut() {
            queue.retain(|question| keep(&question.key));
        }
        state.asked.len() < before
    }
}

impl<Q: Send + 'static, T: Send + 'static> Shared<Q, T> {
    fn begin(
        self: &Arc<Self>,
        state: &mut State<Q, T>,
        volumes: &Volumes,
        key: String,
        file: Option<PathBuf>,
        about: Q,
    ) {
        state.count += 1;
        let number = state.count;
        let volume = file
            .as_deref()
            .map_or_else(Volume::default, |file| volumes.volume(file));
        let asked = Asked {
            number,
            volume: volume.clone(),
            after: None,
        };
        state.asked.insert(key.clone(), asked);
        let question = Question {
            key,
            number,
            file,
            about,
            moves: 0,
        };
        self.queue(state, volume, question);
    }

    /// What waits behind a mount that is gone is asked of the one in its place. The question that
    /// the old one has not answered goes on, and is asked anew when somebody asks again.
    fn leave_old_mounts(self: &Arc<Self>, state: &mut State<Q, T>, volumes: &Volumes) {
        let gone = |volume: &&Volume| !volumes.has(volume);
        let old: Vec<Volume> = state.queues.keys().filter(gone).cloned().collect();
        for volume in old {
            let waiting = state.queues.get_mut(&volume).map(std::mem::take);
            for question in waiting.into_iter().flatten() {
                let place = question.file.as_deref().map(|file| volumes.volume(file));
                self.queue(state, place.unwrap_or_default(), question);
            }
        }
    }

    fn queue(self: &Arc<Self>, state: &mut State<Q, T>, volume: Volume, question: Question<Q>) {
        if let Some(asked) = state.asked.get_mut(&question.key)
            && asked.number == question.number
        {
            asked.volume.clone_from(&volume);
        }
        if let Some(queue) = state.queues.get_mut(&volume) {
            queue.push_back(question);
            return;
        }
        let key = question.key.clone();
        state.queues.insert(volume.clone(), [question].into());
        let (shared, of) = (Arc::clone(self), volume.clone());
        let thread = thread::Builder::new()
            .name("okp-disk".to_owned())
            .spawn(move || shared.answer(&of));
        if thread.is_err() {
            // Asked again with the next list.
            state.queues.remove(&volume);
            state.asked.remove(&key);
        }
    }

    /// The thread of `volume`: answers what is asked of it and ends.
    fn answer(self: &Arc<Self>, volume: &Volume) {
        let volumes = (self.volumes)();
        loop {
            let mut question = {
                let mut state = lock(&self.state);
                let next = state.queues.get_mut(volume).and_then(VecDeque::pop_front);
                let Some(next) = next else {
                    state.queues.remove(volume);
                    return;
                };
                next
            };
            if question.moves < MOST_MOVES
                && let Some(file) = &question.file
                && let Some((other, file)) = volumes.behind_link(file, &volume.0, read_link)
            {
                question.file = Some(file);
                question.moves += 1;
                let other = volumes.numbered(other);
                self.queue(&mut lock(&self.state), other, question);
                continue;
            }
            let answer = catch_unwind(AssertUnwindSafe(|| (self.look)(&question.about)));
            let mut state = lock(&self.state);
            let Question { key, number, .. } = question;
            if state.asked.get(&key).map(|asked| asked.number) != Some(number) {
                continue; // forgotten
            }
            let after = state.asked.remove(&key).and_then(|asked| asked.after);
            let first = state.told.is_empty();
            let answered = answer.is_ok();
            if let Ok(answer) = answer {
                state.told.push((key.clone(), answer));
            }
            if let Some((file, about)) = after {
                self.begin(&mut state, &volumes, key, file, about);
            }
            if state.asked.is_empty() {
                self.settled.notify_all();
            }
            drop(state);
            if first && answered {
                let waker = lock(&self.waker).clone();
                if let Some(waker) = waker {
                    waker();
                }
            }
        }
    }
}

/// The places where volumes are mounted.
#[derive(Clone, Debug, Default)]
struct Volumes(Vec<Place>);

#[derive(Clone, Debug)]
struct Place {
    path: PathBuf,
    /// The number of the mount. Another one may have it once this one is gone for good.
    mount: u64,
    /// How many names below it make a share of its own. The desktop and the automounter have the
    /// shares of different servers at one place.
    names: usize,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Place {
    fn new(path: PathBuf, file_system: &[u8], mount: u64) -> Self {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let names = if name.starts_with("kio-fuse-") {
            2 // the protocol and the server
        } else {
            usize::from(name == "gvfs" || file_system == b"autofs")
        };
        Self { path, mount, names }
    }
}

impl Volumes {
    /// Read from the kernel: no disk is asked.
    #[cfg(target_os = "linux")]
    fn of_this_system() -> Self {
        Self::parse(&std::fs::read("/proc/self/mountinfo").unwrap_or_default())
    }

    /// What the kernel remembers of its mounts: with `MNT_NOWAIT` no disk is asked.
    #[cfg(target_os = "macos")]
    fn of_this_system() -> Self {
        use std::os::unix::ffi::OsStringExt;

        let text = |field: &[libc::c_char]| -> Vec<u8> {
            let bytes = field.iter().map(|byte| byte.cast_unsigned());
            bytes.take_while(|byte| *byte != 0).collect()
        };
        let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
        // A few more: another one may be mounted in between.
        let room = usize::try_from(count).unwrap_or(0) + 8;
        let mut mounts = Vec::<libc::statfs>::with_capacity(room);
        let size = libc::c_int::try_from(room * size_of::<libc::statfs>()).unwrap_or(0);
        // The kernel fills no more than fits into `size`, and says how many it has filled.
        let filled = unsafe { libc::getfsstat(mounts.as_mut_ptr(), size, libc::MNT_NOWAIT) };
        unsafe { mounts.set_len(usize::try_from(filled).unwrap_or(0).min(room)) };
        Self::mounted_at(mounts.iter().map(|mount| {
            let place = PathBuf::from(OsString::from_vec(text(&mount.f_mntonname)));
            // Two numbers of 32 bits. A share that is mounted again gets another pair.
            let number = unsafe { std::mem::transmute::<libc::fsid_t, u64>(mount.f_fsid) };
            (place, text(&mount.f_fstypename), number)
        }))
    }

    /// macOS shows the volume with the viewer's files as a part of the system's: what is mounted
    /// on it can be reached by a path with that volume in front and without it.
    #[cfg(target_os = "macos")]
    fn mounted_at(mounts: impl Iterator<Item = (PathBuf, Vec<u8>, u64)>) -> Self {
        let mut places = Vec::new();
        for (path, file_system, number) in mounts {
            if let Ok(plain) = path.strip_prefix("/System/Volumes/Data")
                && plain != Path::new("")
            {
                places.push(Place::new(Path::new("/").join(plain), &file_system, number));
            }
            places.push(Place::new(path, &file_system, number));
        }
        Self(places)
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn of_this_system() -> Self {
        Self::default()
    }

    /// The first field of a line is the number of the mount and the fifth the place, with blanks
    /// and backslashes as octal numbers. The kind of file system follows a dash.
    #[cfg(target_os = "linux")]
    fn parse(mountinfo: &[u8]) -> Self {
        use std::os::unix::ffi::OsStringExt;

        let plain = |field: &[u8]| {
            let mut bytes = Vec::new();
            let mut rest = field;
            while let Some((&first, after)) = rest.split_first() {
                let code = after
                    .get(..3)
                    .filter(|_| first == b'\\')
                    .and_then(|digits| std::str::from_utf8(digits).ok())
                    .and_then(|digits| u8::from_str_radix(digits, 8).ok());
                bytes.push(code.unwrap_or(first));
                rest = if code.is_some() { &after[3..] } else { after };
            }
            PathBuf::from(OsString::from_vec(bytes))
        };
        let places = mountinfo.split(|byte| *byte == b'\n').filter_map(|line| {
            let mut fields = line.split(|byte| *byte == b' ');
            let mount = std::str::from_utf8(fields.next()?).ok()?.parse().ok()?;
            let path = plain(fields.nth(3)?);
            let file_system = fields.skip_while(|field| *field != b"-").nth(1);
            Some(Place::new(path, file_system.unwrap_or_default(), mount))
        });
        Self(places.collect())
    }

    /// The mount that `path` is on. Of several at one place the last one hides the others.
    fn mounted(&self, path: &Path) -> Option<&Place> {
        let mounted = self.0.iter().filter(|place| path.starts_with(&place.path));
        mounted.max_by_key(|place| place.path.components().count())
    }

    fn volume(&self, path: &Path) -> Volume {
        self.numbered(self.of(path))
    }

    /// The volume at `place`, with the number that its mount has now.
    fn numbered(&self, place: PathBuf) -> Volume {
        let mount = self.mounted(&place).map_or(0, |place| place.mount);
        (place, mount)
    }

    /// Whether `volume` is still the one at its place.
    fn has(&self, volume: &Volume) -> bool {
        self.numbered(volume.0.clone()) == *volume
    }

    /// The place of the volume of `path`, by its names alone.
    fn of(&self, path: &Path) -> PathBuf {
        // macOS finds a volume by its name in any spelling, and the table has one of them. What is
        // not found there under `/Volumes` is a volume of its own all the same, mounted or not.
        let unknown = |place: &Place| {
            cfg!(target_os = "macos")
                && place.path == Path::new("/")
                && path.starts_with("/Volumes")
        };
        if let Some(place) = self.mounted(path).filter(|place| !unknown(place)) {
            let below = path.strip_prefix(&place.path).unwrap_or(Path::new(""));
            let share: PathBuf = below.components().take(place.names).collect();
            return if place.names == 0 {
                place.path.clone()
            } else {
                place.path.join(share)
            };
        }
        // Without a table: a drive or a share on Windows, and macOS when it does not give one.
        let names = if path.starts_with("/Volumes") { 3 } else { 1 };
        path.components().take(names).collect()
    }

    /// Where `file`, asked of `volume`, really is, when a link on the way leads to another
    /// volume: that one and the path there. Only `volume` itself is touched.
    fn behind_link(
        &self,
        file: &Path,
        volume: &Path,
        read_link: impl Fn(&Path) -> io::Result<PathBuf>,
    ) -> Option<(PathBuf, PathBuf)> {
        if !cfg!(unix) {
            return None;
        }
        let steps = |path: &Path| -> Vec<OsString> {
            let names = path.components().rev();
            names.map(|name| name.as_os_str().to_owned()).collect()
        };
        let mut rest = steps(file);
        let mut here = PathBuf::new();
        let mut links = 0;
        while let Some(name) = rest.pop() {
            match Path::new(&name).components().next() {
                Some(Component::Normal(_)) => {}
                Some(Component::ParentDir) => {
                    here.pop();
                    continue;
                }
                Some(Component::RootDir) => {
                    here = PathBuf::from("/");
                    continue;
                }
                _ => continue,
            }
            let next = here.join(&name);
            if self.of(&next) != volume {
                let whole: PathBuf = [next.as_os_str().to_owned()]
                    .into_iter()
                    .chain(rest.iter().rev().cloned())
                    .collect();
                let other = self.of(&whole);
                if other != volume {
                    return Some((other, whole));
                }
                here = next; // on the way to where the volume is mounted
                continue;
            }
            if next == volume {
                here = next;
                continue;
            }
            match read_link(&next) {
                Ok(target) => {
                    links += 1;
                    if links > MOST_LINKS {
                        return None;
                    }
                    rest.extend(steps(&target));
                }
                Err(_) => here = next,
            }
        }
        None
    }
}

fn read_link(path: &Path) -> io::Result<PathBuf> {
    std::fs::read_link(path)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::sync::mpsc;

    const PATIENCE: Duration = Duration::from_secs(20);

    fn volumes(places: &[&str]) -> Volumes {
        let place = |path: &&str| Place::new(PathBuf::from(path), b"", 0);
        Volumes(places.iter().map(place).collect())
    }

    /// `/nas/…` answers when the test says so, everything else at once. The answer is how often
    /// a file was looked at.
    struct Disk {
        questions: DiskQuestions<&'static str, usize>,
        begun: mpsc::Receiver<&'static str>,
        nas: mpsc::Sender<()>,
        woken: mpsc::Receiver<()>,
    }

    fn disk() -> Disk {
        let (begin, begun) = mpsc::channel();
        let (nas, answers) = mpsc::channel::<()>();
        let answers = Mutex::new(answers);
        let looks = Mutex::new(HashMap::new());
        let questions = DiskQuestions::with_volumes(
            move |file: &&'static str| {
                let _ = begin.send(*file);
                if file.starts_with("/nas") {
                    let _ = lock(&answers).recv_timeout(PATIENCE);
                }
                let mut looks = lock(&looks);
                let count = looks.entry(*file).or_insert(0);
                *count += 1;
                *count
            },
            || volumes(&["/", "/nas"]),
        );
        let (wake, woken) = mpsc::channel();
        questions.set_waker(Arc::new(move || {
            let _ = wake.send(());
        }));
        Disk {
            questions,
            begun,
            nas,
            woken,
        }
    }

    impl Disk {
        fn ask(&self, files: &[&'static str]) {
            let about = |file: &&'static str| ((*file).to_owned(), Some((*file).into()), *file);
            self.questions.ask(files.iter().map(about));
        }

        fn next(&self, count: usize) -> Vec<(String, usize)> {
            let mut told = Vec::new();
            while told.len() < count {
                self.woken.recv_timeout(PATIENCE).expect("an answer");
                told.extend(self.questions.take());
            }
            told.sort();
            told
        }
    }

    #[test]
    fn a_silent_volume_keeps_nothing_of_the_others_back() {
        let disk = disk();
        disk.ask(&["/nas/film", "/a", "/nas/other", "/b"]);
        assert_eq!(disk.next(2), [("/a".to_owned(), 1), ("/b".to_owned(), 1)]);
        assert!(disk.questions.awaits("/nas/film") && disk.questions.awaits("/nas/other"));
        assert!(!disk.questions.awaits("/a"));
        disk.nas.send(()).unwrap();
        disk.nas.send(()).unwrap();
        assert_eq!(disk.next(2).len(), 2);
    }

    #[test]
    fn a_file_asked_for_again_is_looked_at_once_more_and_not_twice_at_a_time() {
        let disk = disk();
        disk.ask(&["/nas/film"]);
        assert_eq!(disk.begun.recv_timeout(PATIENCE), Ok("/nas/film"));
        for _ in 0..3 {
            disk.ask(&["/nas/film"]);
        }
        assert!(disk.begun.try_recv().is_err());
        disk.nas.send(()).unwrap();
        assert_eq!(disk.next(1), [("/nas/film".to_owned(), 1)]);
        assert_eq!(disk.begun.recv_timeout(PATIENCE), Ok("/nas/film"));
        disk.nas.send(()).unwrap();
        assert_eq!(disk.next(1), [("/nas/film".to_owned(), 2)]);
        assert!(!disk.questions.awaits("/nas/film"));
    }

    #[test]
    fn an_answer_about_a_forgotten_file_goes_nowhere() {
        let disk = disk();
        disk.ask(&["/nas/film", "/nas/next"]);
        assert_eq!(disk.begun.recv_timeout(PATIENCE), Ok("/nas/film"));
        assert!(disk.questions.retain(|key| key == "/nas/next"));
        assert!(!disk.questions.retain(|_| true));
        // Listed anew before the old answer came: only the new one counts.
        disk.ask(&["/nas/film"]);
        for _ in 0..3 {
            disk.nas.send(()).unwrap();
        }
        let told = disk.next(2);
        assert_eq!(
            told,
            [("/nas/film".to_owned(), 2), ("/nas/next".to_owned(), 1)]
        );
    }

    #[test]
    fn a_share_that_is_mounted_again_at_its_place_does_not_wait_for_the_one_that_hangs() {
        use std::sync::atomic::{AtomicU64, Ordering};

        let mount = Arc::new(AtomicU64::new(7));
        let now = Arc::clone(&mount);
        let (hang, hung) = mpsc::channel::<()>();
        let hung = Mutex::new(Some(hung));
        let (begin, begun) = mpsc::channel();
        let questions = DiskQuestions::with_volumes(
            move |file: &&'static str| {
                let _ = begin.send(*file);
                let hung = lock(&hung).take(); // only the first question hangs
                hung.is_some_and(|hung| {
                    let _ = hung.recv_timeout(PATIENCE);
                    true
                })
            },
            move || {
                let nas = Place::new("/nas".into(), b"", now.load(Ordering::SeqCst));
                Volumes(vec![Place::new("/".into(), b"", 1), nas])
            },
        );
        let ask = |file: &'static str| {
            questions.ask([(file.to_owned(), Some(file.into()), file)]);
        };
        ask("/nas/film");
        assert_eq!(begun.recv_timeout(PATIENCE), Ok("/nas/film"));
        ask("/nas/next");
        mount.store(9, Ordering::SeqCst);
        // Any question finds it: what waited behind the old mount is asked of the new one.
        ask("/a");
        for _ in 0..2 {
            begun.recv_timeout(PATIENCE).expect("asked of the new one");
        }
        ask("/nas/film");
        assert_eq!(begun.recv_timeout(PATIENCE), Ok("/nas/film"));
        assert!(questions.settle(PATIENCE));
        let mut told = questions.take();
        told.sort_unstable();
        let new = ["/a", "/nas/film", "/nas/next"].map(|file| (file.to_owned(), false));
        assert_eq!(told, new);

        // The old one answers after all: nobody waits for that.
        drop(hang);
        let deadline = std::time::Instant::now() + PATIENCE;
        while !lock(&questions.shared.state).queues.is_empty() {
            assert!(std::time::Instant::now() < deadline, "its thread stays");
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(questions.take(), []);
    }

    /// #1674: a share that is mounted outside of `/Volumes` counted as the internal disk.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_volume_is_one_of_its_own_wherever_macos_has_mounted_it() {
        // On every Mac, and on another device than the system.
        assert_eq!(volume_of(Path::new("/dev/null")).0, Path::new("/dev"));
        assert_eq!(volume_of(Path::new("/etc/hosts")).0, Path::new("/"));

        let kind = |name: &str| name.as_bytes().to_vec();
        let volumes = Volumes::mounted_at(
            [
                ("/", kind("apfs"), 1),
                ("/System/Volumes/Data", kind("apfs"), 2),
                ("/System/Volumes/Data/home", kind("autofs"), 3),
                ("/Users/me/Films", kind("smbfs"), 4),
                ("/System/Volumes/Data/Users/me/Shows", kind("nfs"), 5),
                ("/Volumes/USB", kind("exfat"), 6),
                ("/Volumes/USB/inner", kind("apfs"), 7),
            ]
            .map(|(path, kind, number)| (PathBuf::from(path), kind, number))
            .into_iter(),
        );
        for (path, place, number) in [
            ("/Users/me/Movies/a.mkv", "/", 1),
            ("/Users/me/Films/a.mkv", "/Users/me/Films", 4),
            ("/Users/me/Films and more/a.mkv", "/", 1),
            ("/Users/me/Shows/a.mkv", "/Users/me/Shows", 5),
            (
                "/System/Volumes/Data/Users/me/b.mkv",
                "/System/Volumes/Data",
                2,
            ),
            ("/home/nas/a.mkv", "/home/nas", 3),
            ("/Volumes/USB/a.mkv", "/Volumes/USB", 6),
            ("/Volumes/USB/inner/a.mkv", "/Volumes/USB/inner", 7),
            // The same drive as History has it, and one that is not there.
            ("/Volumes/usb/a.mkv", "/Volumes/usb", 1),
            ("/Volumes/Away/a.mkv", "/Volumes/Away", 1),
        ] {
            let volume = volumes.volume(Path::new(path));
            assert_eq!(volume, (PathBuf::from(place), number), "{path}");
        }

        // While it is silent the internal disk answers.
        let (hang, wait) = mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        let look = move |path: &PathBuf| {
            if path.starts_with("/Users/me/Films") || path.starts_with("/Volumes/usb") {
                let _ = lock(&wait).recv();
            }
        };
        let questions = DiskQuestions::with_volumes(look, move || volumes.clone());
        let (wake, woken) = mpsc::channel();
        questions.set_waker(Arc::new(move || {
            let _ = wake.send(());
        }));
        let ask = [
            "/Users/me/Films/a.mkv",
            "/Volumes/usb/a.mkv",
            "/Users/me/Movies/b.mkv",
        ]
        .map(|path| (path.to_owned(), Some(PathBuf::from(path)), path.into()));
        questions.ask(ask);
        woken.recv_timeout(PATIENCE).expect("the internal disk");
        assert_eq!(
            questions.take(),
            [("/Users/me/Movies/b.mkv".to_owned(), ())]
        );
        drop(hang);
        assert!(questions.settle(PATIENCE));
    }

    #[test]
    fn a_wait_for_all_ends_with_the_last_answer_or_at_its_limit() {
        let disk = disk();
        assert!(disk.questions.settle(Duration::ZERO), "nothing is asked");
        disk.ask(&["/a", "/nas/film"]);
        assert!(!disk.questions.settle(Duration::from_millis(20)));
        disk.nas.send(()).unwrap();
        assert!(disk.questions.settle(PATIENCE));
        assert_eq!(disk.questions.take().len(), 2);
    }

    #[test]
    fn a_look_that_fails_does_not_stop_the_next_one() {
        let questions = DiskQuestions::new(|fail: &bool| assert!(!fail, "broken file"));
        let (wake, woken) = mpsc::channel();
        questions.set_waker(Arc::new(move || {
            let _ = wake.send(());
        }));
        questions.ask([
            ("bad".to_owned(), None, true),
            ("good".to_owned(), None, false),
        ]);
        woken.recv_timeout(PATIENCE).unwrap();
        assert_eq!(questions.take(), [("good".to_owned(), ())]);
        assert!(!questions.awaits("bad"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_table_of_the_kernel_names_the_volume_of_a_path() {
        let table = "22 1 8:2 / / rw - ext4 /dev/sda2 rw\n\
                     40 22 0:44 / /mnt/My\\040Films rw - nfs4 server:/films rw\n\
                     41 22 8:3 / /home rw - ext4 /dev/sda3 rw";
        let table = [
            table.as_bytes(),
            b"\n50 22 0:50 / /mnt/\xff rw - nfs4 server:/odd rw",
            b"\n51 22 0:51 / /run/user/1000/gvfs rw - fuse.gvfsd-fuse gvfsd-fuse rw",
            b"\n52 22 0:52 / /run/user/1000/kio-fuse-ab rw shared:9 - fuse.kio-fuse kio-fuse rw",
            b"\n53 22 0:53 / /net rw shared:10 master:1 - autofs auto.net rw",
            b"\n54 22 0:54 / /mnt/home-nas rw - autofs systemd-1 rw",
            b"\n55 54 0:55 / /mnt/home-nas rw - nfs4 server:/ rw",
        ]
        .concat();
        let volumes = Volumes::parse(&table);
        let of = |path: &str| volumes.of(Path::new(path));
        assert_eq!(of("/mnt/My Films/a.mkv"), Path::new("/mnt/My Films"));
        assert_eq!(of("/mnt/My Films 2/a.mkv"), Path::new("/"));
        assert_eq!(of("/home/user/a.mkv"), Path::new("/home"));
        assert_eq!(
            volumes.volume(Path::new("/home/user/a.mkv")),
            ("/home".into(), 41)
        );
        assert_eq!(
            volumes.volume(Path::new("/mnt/home-nas/a.mkv")),
            ("/mnt/home-nas".into(), 55)
        );
        let gvfs = Path::new("/run/user/1000/gvfs");
        assert_eq!(
            of("/run/user/1000/gvfs/smb-share:a/b.mkv"),
            gvfs.join("smb-share:a")
        );
        assert_eq!(of("/run/user/1000/gvfs"), gvfs);
        // The shares of two servers, also where the names do not say it.
        let kio = Path::new("/run/user/1000/kio-fuse-ab");
        for share in ["smb/nas", "sftp/nas", "sftp/other"] {
            assert_eq!(volumes.of(&kio.join(share).join("b.mkv")), kio.join(share));
        }
        assert_eq!(of("/run/user/1000/kio-fuse-ab/smb"), kio.join("smb"));
        assert_eq!(of("/net/nas/films/a.mkv"), Path::new("/net/nas"));
        assert_eq!(of("/net/other/a.mkv"), Path::new("/net/other"));
        // It is mounted, so all of it is one share.
        assert_eq!(of("/mnt/home-nas/films/a.mkv"), Path::new("/mnt/home-nas"));
    }

    #[test]
    fn a_link_is_followed_to_the_volume_it_leads_to_and_that_one_is_not_touched() {
        let volumes = volumes(&["/", "/home", "/mnt/nas"]);
        let links = [
            ("/home/user/Videos", "/mnt/nas/films"),
            ("/home/user/Near", "../user/Films"),
            ("/home/user/Round", "Round"),
            ("/mnt/nas/films/back", "/home/user/Films"),
        ];
        let touched = RefCell::new(Vec::new());
        let read = |path: &Path| {
            touched.borrow_mut().push(path.to_owned());
            let link = links.iter().find(|(link, _)| Path::new(link) == path);
            link.map(|(_, target)| PathBuf::from(target))
                .ok_or_else(|| io::ErrorKind::InvalidInput.into())
        };
        let behind = |file: &str, volume: &str| {
            touched.borrow_mut().clear();
            let place = volumes.behind_link(Path::new(file), Path::new(volume), read);
            for path in touched.borrow().iter() {
                assert_eq!(volumes.of(path), Path::new(volume), "{path:?} was touched");
            }
            place
        };
        assert_eq!(
            behind("/home/user/Videos/a.mkv", "/home"),
            Some(("/mnt/nas".into(), "/mnt/nas/films/a.mkv".into()))
        );
        assert_eq!(behind("/home/user/Films/a.mkv", "/home"), None);
        assert_eq!(behind("/home/user/Near/a.mkv", "/home"), None);
        assert_eq!(behind("/home/user/Round/a.mkv", "/home"), None);
        assert_eq!(behind("/mnt/nas/films/a.mkv", "/mnt/nas"), None);
        assert_eq!(
            behind("/mnt/nas/films/back/a.mkv", "/mnt/nas"),
            Some(("/home".into(), "/home/user/Films/a.mkv".into()))
        );
    }

    #[test]
    fn a_film_behind_a_link_is_asked_of_the_volume_that_holds_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (home, nas) = (root.join("home"), root.join("nas"));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&nas).unwrap();
        std::os::unix::fs::symlink(&nas, home.join("Videos")).unwrap();
        let (release, held) = mpsc::channel::<()>();
        let held = Mutex::new(held);
        let places = [PathBuf::from("/"), home.clone(), nas];
        let places = places.map(|path| Place::new(path, b"", 0));
        let questions = DiskQuestions::with_volumes(
            move |silent: &bool| {
                if *silent {
                    let _ = lock(&held).recv_timeout(PATIENCE);
                }
            },
            move || Volumes(places.to_vec()),
        );
        let (wake, woken) = mpsc::channel();
        questions.set_waker(Arc::new(move || {
            let _ = wake.send(());
        }));
        questions.ask([
            ("nas".to_owned(), Some(home.join("Videos/a.mkv")), true),
            ("home".to_owned(), Some(home.join("b.mkv")), false),
        ]);
        woken.recv_timeout(PATIENCE).unwrap();
        assert_eq!(questions.take(), [("home".to_owned(), ())]);
        assert!(questions.awaits("nas"));
        drop(release);
        woken.recv_timeout(PATIENCE).unwrap();
        assert_eq!(questions.take(), [("nas".to_owned(), ())]);
    }
}
