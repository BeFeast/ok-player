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
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use okp_core::drive;
use okp_core::playlist::PlaylistItem;

use super::disk::{DiskQuestions, News};
use super::writer::Waker;

/// How long a clean-up waits for the last look at the files it is about to forget, and Find File
/// for one at the file that was chosen.
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(1);

/// What the last look before a clean-up has found.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct LastLook {
    pub(super) gone: Vec<String>,
    /// Some are neither gone nor there: their drive is away, or gave an error.
    pub(super) in_doubt: bool,
}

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
    /// Tells of the file that Find File has got. `None` as for `check`.
    pub(super) look_at_chosen: fn(&Path) -> Option<bool>,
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
            look_at_chosen: super::store::file_is_there,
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

    /// Whether `file`, which the viewer has just chosen, is there. Looked at on a thread of its
    /// own: `None` when its disk does not answer in time, or only with an error. Each choice has
    /// its own look: one drive that hangs keeps nobody from choosing a file on another.
    pub(super) fn is_chosen_there(&self, file: PathBuf) -> Option<bool> {
        let (answer, wait) = mpsc::channel();
        let look = self.look_at_chosen;
        thread::Builder::new()
            .name("okp-session-found-file".to_owned())
            .spawn(move || {
                let _ = answer.send(look(&file));
            })
            .ok()?;
        wait.recv_timeout(CONFIRM_TIMEOUT).ok()?
    }

    /// Look at `keys` once more, on a thread of its own, and return those still gone.
    /// `None` when the disk does not answer in time; that thread only answers, so what
    /// it finds afterwards goes nowhere and changes nothing. While it is still out, a
    /// further look is refused at once.
    pub(super) fn confirm(&self, keys: Vec<String>) -> Option<LastLook> {
        if self.confirming.swap(true, Ordering::AcqRel) {
            return None;
        }
        let (answer, wait) = mpsc::channel();
        let (looking, check) = (Looking(Arc::clone(&self.confirming)), self.check);
        thread::Builder::new()
            .name("okp-session-missing-confirm".to_owned())
            .spawn(move || {
                let mut found = LastLook {
                    gone: Vec::new(),
                    in_doubt: false,
                };
                for key in keys {
                    match check(&key) {
                        Some(Verdict::Gone) => found.gone.push(key),
                        Some(Verdict::Present) => {}
                        Some(Verdict::Offline) | None => found.in_doubt = true,
                    }
                }
                drop(looking);
                let _ = answer.send(found);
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
    if super::store::media_is_there(key)? {
        return Some(Verdict::Present);
    }
    Some(match PlaylistItem::from_history_key(key) {
        PlaylistItem::Local(file) if drive::is_there(&file) => Verdict::Gone,
        _ => Verdict::Offline,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    use super::*;
    use crate::WAIT_LIMIT;

    fn wait_until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + WAIT_LIMIT;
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
    static ANSWERS: AtomicUsize = AtomicUsize::new(0);

    /// A disk that does not answer until it is released.
    fn sleeping_disk(_: &str) -> Option<Verdict> {
        LOOKS.fetch_add(1, Ordering::AcqRel);
        let deadline = Instant::now() + WAIT_LIMIT;
        while !RELEASED.load(Ordering::Acquire) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(2));
        }
        ANSWERS.fetch_add(1, Ordering::AcqRel);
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
        assert_eq!(files.confirm(vec![key.clone()]), None);
        assert_eq!(ANSWERS.load(Ordering::Acquire), 0, "the disk still hangs");
        wait_until("both looks began", || LOOKS.load(Ordering::Acquire) == 2);

        // Asking again and again piles up neither questions nor threads.
        let again = Instant::now();
        let rounds = (0..200).map(|_| {
            let round = Instant::now();
            files.request([key.clone(), "/other.mkv".to_owned()]);
            assert_eq!(files.confirm(vec![key.clone()]), None);
            round.elapsed()
        });
        // A busy host holds up some of them, and a wait that is built in all of them.
        let fastest = rounds.min().expect("a round");
        assert!(fastest < Duration::from_millis(100), "{fastest:?}");
        assert_eq!(ANSWERS.load(Ordering::Acquire), 0, "the disk still hangs");
        assert_eq!(LOOKS.load(Ordering::Acquire), 2, "one check, one last look");

        RELEASED.store(true, Ordering::Release);
        assert!(files.questions.settle(WAIT_LIMIT));
        wait_until("the last look never ended", || {
            !files.confirming.load(Ordering::Acquire)
        });
        assert!(files.is_gone(&key) && files.is_gone("/other.mkv"));
        assert!(files.take_changed(again));
        assert!(!files.take_changed(again + HOUR), "said once");
        let looks = LOOKS.load(Ordering::Acquire);
        assert_eq!(looks, 5, "each file is looked at once more, not 200 times");
        // The limit of one is short for a thread that has yet to begin.
        wait_until("a disk that answers is heard", || {
            files.confirm(vec![key.clone()]).is_some_and(|found| {
                assert_eq!(found.gone, [key.as_str()]);
                true
            })
        });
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
}
