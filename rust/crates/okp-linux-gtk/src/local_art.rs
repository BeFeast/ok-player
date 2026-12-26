//! The pictures beside and inside local files, for the media panel of the desktop. The drive of a
//! file may be asleep, hang or be gone, so threads ask it, one for each volume, and the panel shows
//! what is known (#1663). It is drawn anew with every poll and takes a late picture then.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use okp_core::playlist::PlaylistItem;
use okp_session::history::disk::DiskQuestions;

pub(crate) struct LocalArt {
    questions: DiskQuestions<PathBuf, Option<String>>,
    known: RefCell<HashMap<String, Option<String>>>,
    /// The open that was last looked at: its picture may be a new one.
    open: RefCell<Option<(u64, String)>>,
}

impl Default for LocalArt {
    fn default() -> Self {
        Self::new(crate::mpris::find_local_art)
    }
}

impl LocalArt {
    /// `find` gives the address of the picture of a file. It runs on the thread of its volume.
    pub(crate) fn new(find: impl Fn(&Path) -> Option<String> + Send + Sync + 'static) -> Self {
        Self {
            questions: DiskQuestions::new(move |path: &PathBuf| find(path)),
            known: RefCell::default(),
            open: RefCell::default(),
        }
    }

    /// The picture of `path`, as far as it is known. Asks for it when nothing is.
    pub(crate) fn of(&self, path: &Path) -> Option<String> {
        self.of_while(path, || {})
    }

    /// `meanwhile`: the disk can answer at any moment, also in here.
    fn of_while(&self, path: &Path, meanwhile: impl FnOnce()) -> Option<String> {
        let key = key_of(path);
        // First this: what is not awaited any more has been answered, and is taken now.
        let awaited = self.questions.awaits(&key);
        meanwhile();
        self.known.borrow_mut().extend(self.questions.take());
        if let Some(art) = self.known.borrow().get(&key) {
            return art.clone();
        }
        if !awaited {
            self.ask(path, key);
        }
        None
    }

    /// [`Self::of`] for the file that is open since `generation`. It is looked at once more for
    /// each open, as it may have changed, and shows what was known until then.
    pub(crate) fn of_open(&self, path: &Path, generation: u64) -> Option<String> {
        let now = Some((generation, key_of(path)));
        if *self.open.borrow() != now {
            self.ask(path, key_of(path));
            self.open.replace(now);
        }
        self.of(path)
    }

    fn ask(&self, path: &Path, key: String) {
        self.questions
            .ask([(key, Some(path.to_owned()), path.to_owned())]);
    }
}

fn key_of(path: &Path) -> String {
    PlaylistItem::Local(path.to_owned()).history_key()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PlayerState;
    use crate::mpris::{mpris_app_icon_art_url, mpris_snapshot_from_state};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::{Duration, Instant};

    /// Each picture is found when the test sends its name.
    fn silent() -> (LocalArt, mpsc::Sender<&'static str>, Arc<AtomicUsize>) {
        let (disk, answers) = mpsc::channel::<&str>();
        let answers = Mutex::new(answers);
        let asked = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&asked);
        let art = LocalArt::new(move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            let answer = answers.lock().unwrap();
            answer
                .recv_timeout(Duration::from_secs(60))
                .ok()
                .map(str::to_owned)
        });
        (art, disk, asked)
    }

    fn until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < deadline, "never happened: {what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn the_media_panel_does_not_wait_for_a_silent_disk_and_takes_its_picture_later() {
        let (art, disk, asked) = silent();
        let film = PathBuf::from("/media/share/film.mkv");
        let mut state = PlayerState {
            local_art: art,
            current_file: Some(film.clone()),
            source_generation: 3,
            ..PlayerState::default()
        };
        // The disk answers only after this has returned.
        let snapshot = mpris_snapshot_from_state(&state, None);
        assert_eq!(snapshot.art_url, mpris_app_icon_art_url());
        mpris_snapshot_from_state(&state, None);
        until("the question", || asked.load(Ordering::SeqCst) == 1);

        disk.send("file:///one.jpg").unwrap();
        let shown = |state: &PlayerState| mpris_snapshot_from_state(state, None).art_url;
        until("the picture", || {
            shown(&state).as_deref() == Some("file:///one.jpg")
        });
        shown(&state);
        assert_eq!(asked.load(Ordering::SeqCst), 1, "it is known");

        // Opened anew it may have another one. The one before stays until the disk has said so.
        state.source_generation = 4;
        assert_eq!(shown(&state).as_deref(), Some("file:///one.jpg"));
        disk.send("file:///two.jpg").unwrap();
        until("the other picture", || {
            shown(&state).as_deref() == Some("file:///two.jpg")
        });

        // What a private session plays is not asked for.
        let before = asked.load(Ordering::SeqCst);
        state.private_session = true;
        state.current_file = Some("/media/share/private.mkv".into());
        state.source_generation = 5;
        assert_ne!(shown(&state).as_deref(), Some("file:///two.jpg"));
        assert!(!art_awaits(&state.local_art));
        assert_eq!(asked.load(Ordering::SeqCst), before);
    }

    #[test]
    fn a_picture_that_is_found_just_as_the_panel_asks_is_not_looked_for_again() {
        let (art, disk, asked) = silent();
        let film = Path::new("/media/share/film.mkv");
        assert_eq!(art.of(film), None);
        let shown = art.of_while(film, || {
            disk.send("file:///one.jpg").unwrap();
            assert!(art.questions.settle(Duration::from_secs(20)));
        });
        assert_eq!(shown.as_deref(), Some("file:///one.jpg"));
        assert!(!art.questions.awaits(&key_of(film)));
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    }

    fn art_awaits(art: &LocalArt) -> bool {
        art.questions
            .awaits(&key_of(Path::new("/media/share/private.mkv")))
    }
}
