//! What the disk told of the media in Home, History and the search: whether the file is there,
//! its poster and the title in its tags. The window shows what is known and never waits
//! (#1649). The threads that ask are [`DiskQuestions`], in the shared session.
//!
//! An answer is about a file and not about a list. Every list is made from the history of its
//! moment, so a late answer neither replaces a newer list nor brings back what was removed.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::future::poll_fn;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Poll, Waker};
use std::time::{Duration, SystemTime};

use gtk::glib;
use okp_core::playlist::PlaylistItem;
use okp_core::recents_shelf::HistoryItem;
use okp_session::history::disk::DiskQuestions;
use okp_session::history::media_is_there;

use crate::thumbnails::PosterPermit;

/// Answers that come one by one are shown together this often.
const NEWS_EVERY: Duration = Duration::from_millis(50);

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Fact {
    pub(crate) available: bool,
    /// The poster and when it was written.
    pub(crate) poster: Option<(String, Option<SystemTime>)>,
    /// The title in the tags of a song, in place of this title that its file name gives.
    pub(crate) title: Option<(String, String)>,
}

impl Fact {
    fn apply(&self, item: &mut HistoryItem) -> bool {
        let poster = self.poster.clone();
        (item.poster_path, item.poster_modified) =
            poster.map_or((None, None), |(path, modified)| (Some(path), modified));
        if let Some((listed, title)) = &self.title
            && *listed == item.title
        {
            item.title.clone_from(title);
        }
        self.available
    }
}

pub(crate) type Question = (HistoryItem, PosterPermit);

/// Asks the disk for one item, on a thread. `None` when the disk has no answer but an error: what
/// was known stays.
fn look_at_disk((item, permit): &Question) -> Option<Fact> {
    let available = media_is_there(&item.path)?;
    if !available {
        return Some(Fact {
            available,
            poster: None,
            title: None,
        });
    }
    Some(Fact {
        available,
        poster: crate::thumbnails::find_poster(item, *permit),
        title: crate::thumbnails::tag_title(item).map(|title| (item.title.clone(), title)),
    })
}

#[cfg(test)]
type Look = Arc<dyn Fn(&Question) -> Fact + Send + Sync>;
#[cfg(test)]
thread_local! {
    static TEST_LOOK: RefCell<Option<Look>> = const { RefCell::new(None) };
}

/// The windows that `build` makes ask `look` in place of the disk.
#[cfg(test)]
pub(crate) fn with_look<T>(
    look: impl Fn(&Question) -> Fact + Send + Sync + 'static,
    build: impl FnOnce() -> T,
) -> T {
    TEST_LOOK.set(Some(Arc::new(look)));
    let built = build();
    TEST_LOOK.set(None);
    built
}

fn questions() -> DiskQuestions<Question, Option<Fact>> {
    #[cfg(test)]
    if let Some(look) = TEST_LOOK.with_borrow(Clone::clone) {
        return DiskQuestions::new(move |question| Some(look(question)));
    }
    DiskQuestions::new(look_at_disk)
}

type WhenTold = (Vec<String>, Box<dyn FnOnce()>);

pub(crate) struct DiskFacts {
    questions: DiskQuestions<Question, Option<Fact>>,
    told: RefCell<HashMap<String, Fact>>,
    /// Something was told that no list has shown yet.
    fresh: Cell<bool>,
    news: RefCell<Option<Box<dyn Fn()>>>,
    when_told: RefCell<Vec<WhenTold>>,
    /// Wakes the task that brings the news.
    waker: Arc<Mutex<Option<Waker>>>,
}

fn wake(waker: &Mutex<Option<Waker>>) {
    let waker = waker.lock().unwrap_or_else(PoisonError::into_inner).take();
    if let Some(waker) = waker {
        waker.wake();
    }
}

impl Drop for DiskFacts {
    fn drop(&mut self) {
        wake(&self.waker); // the task ends
    }
}

impl DiskFacts {
    pub(crate) fn new() -> Rc<Self> {
        let waker = Arc::new(Mutex::new(None));
        let questions = questions();
        let answered = Arc::clone(&waker);
        questions.set_waker(Arc::new(move || wake(&answered)));
        let facts = Rc::new(Self {
            questions,
            told: RefCell::default(),
            fresh: Cell::new(false),
            news: RefCell::default(),
            when_told: RefCell::default(),
            waker: Arc::clone(&waker),
        });
        glib::spawn_future_local(Self::bring_news(Rc::downgrade(&facts), waker));
        facts
    }

    async fn bring_news(facts: Weak<Self>, waker: Arc<Mutex<Option<Waker>>>) {
        loop {
            let next = poll_fn(|context| {
                // First the waker: an answer that comes now is not missed.
                *waker.lock().unwrap_or_else(PoisonError::into_inner) =
                    Some(context.waker().clone());
                match facts.upgrade() {
                    None => Poll::Ready(None),
                    Some(facts) if facts.has_news() => Poll::Ready(Some(facts)),
                    Some(_) => Poll::Pending,
                }
            });
            let Some(facts) = next.await else {
                return;
            };
            facts.take_in();
            if facts.fresh.replace(false)
                && let Some(news) = &*facts.news.borrow()
            {
                news();
            }
            for act in facts.those_told() {
                act();
            }
            drop(facts);
            glib::timeout_future(NEWS_EVERY).await;
        }
    }

    fn has_news(&self) -> bool {
        let told = |(keys, _): &WhenTold| self.is_told(keys);
        self.fresh.get() || self.questions.has_answers() || self.when_told.borrow().iter().any(told)
    }

    fn is_told(&self, keys: &[String]) -> bool {
        !keys.iter().any(|key| self.questions.awaits(key))
    }

    fn those_told(&self) -> Vec<Box<dyn FnOnce()>> {
        let waiting = self.when_told.take();
        let (told, waiting): (Vec<_>, Vec<_>) = waiting
            .into_iter()
            .partition(|(keys, _)| self.is_told(keys));
        self.when_told.replace(waiting);
        told.into_iter().map(|(_, act)| act).collect()
    }

    /// `news` is called when something was told that was not known.
    pub(crate) fn set_news(&self, news: impl Fn() + 'static) {
        self.news.replace(Some(Box::new(news)));
    }

    /// Call `act` once nothing about `items` is awaited any more.
    pub(crate) fn when_told(&self, items: &[HistoryItem], act: impl FnOnce() + 'static) {
        let keys = items.iter().map(|item| item.path.clone()).collect();
        self.when_told.borrow_mut().push((keys, Box::new(act)));
        wake(&self.waker);
    }

    /// Take in the answers that are there. A list that is about to be shown has them at once.
    pub(crate) fn take_in(&self) {
        let mut told = self.told.borrow_mut();
        for (key, answer) in self.questions.take() {
            let Some(mut fact) = answer else {
                continue;
            };
            // A file that is on its way to the Trash may be gone before its row is.
            if let Some(known) = told.get(&key).filter(|_| !fact.available) {
                fact.poster.clone_from(&known.poster);
                fact.title.clone_from(&known.title);
            }
            if told.get(&key) != Some(&fact) {
                told.insert(key, fact);
                self.fresh.set(true);
            }
        }
    }

    /// Put what is known of `item` into it. Whether its media can be opened: yes, until the disk
    /// says otherwise.
    pub(crate) fn apply(&self, item: &mut HistoryItem) -> bool {
        self.told
            .borrow()
            .get(&item.path)
            .is_none_or(|fact| fact.apply(item))
    }

    /// Ask the disk for `items`, as History lists them. Only the first of the same is asked.
    pub(crate) fn ask(&self, items: impl IntoIterator<Item = Question>) {
        let mut seen = HashSet::new();
        let new = items
            .into_iter()
            .filter(|(item, _)| seen.insert(item.path.clone()));
        self.questions.ask(new.map(|(item, permit)| {
            let file = match item.source() {
                PlaylistItem::Local(path) => Some(path),
                PlaylistItem::Url(_) => None, // its poster is in the cache
            };
            (item.path.clone(), file, (item, permit))
        }));
    }

    /// [`Self::ask`] for those of which nothing is known nor asked.
    pub(crate) fn ask_unknown(&self, items: impl IntoIterator<Item = Question>) {
        let unknown = |(item, _): &Question| {
            !self.told.borrow().contains_key(&item.path) && !self.questions.awaits(&item.path)
        };
        let items: Vec<_> = items.into_iter().filter(unknown).collect();
        self.ask(items);
    }

    /// History lists only `listed` now. What was told of other files is forgotten, and no poster
    /// is made of them, whether it was only asked for or is being made. What is shown now asks
    /// for its posters again.
    pub(crate) fn keep_only(&self, listed: &[HistoryItem]) {
        let listed: HashSet<&str> = listed.iter().map(|item| item.path.as_str()).collect();
        let mut told = self.told.borrow_mut();
        let before = told.len();
        told.retain(|key, _| listed.contains(key.as_str()));
        if self.questions.retain(|key| listed.contains(key)) || told.len() < before {
            crate::thumbnails::suspend_poster_generation();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{
        descendants_with_class, find_descendant, history_of, on_gtk_thread, settle_main_loop,
    };
    use crate::{EmptySurface, PlayerState, StatusToast, build_empty_surface, history};
    use gtk::prelude::*;
    use std::sync::mpsc;
    use std::time::Instant;

    /// A window over films on a disk that is silent until `disk` is dropped. "Two" is gone then.
    struct Player {
        window: gtk::ApplicationWindow,
        surface: EmptySurface,
        state: Rc<RefCell<PlayerState>>,
        toast: Rc<StatusToast>,
        asked: Arc<Mutex<Vec<Question>>>,
        disk: Option<mpsc::Sender<()>>,
        _root: tempfile::TempDir,
    }

    fn player() -> Player {
        let root = tempfile::tempdir().unwrap();
        let files = [("One", 900.0, 3), ("Two", 900.0, 2), ("Three", 900.0, 1)];
        let state = Rc::new(RefCell::new(PlayerState {
            history: history_of(root.path(), "a", &files),
            ..PlayerState::default()
        }));
        let toast = Rc::new(StatusToast::new());
        let window = gtk::ApplicationWindow::builder()
            .default_width(1000)
            .default_height(700)
            .build();
        let (disk, silent) = mpsc::channel::<()>();
        let silent = Mutex::new(silent);
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        let look = move |question: &Question| {
            seen.lock().unwrap().push(question.clone());
            let _ = silent.lock().unwrap().recv_timeout(Duration::from_secs(60));
            Fact {
                available: !question.0.path.ends_with("Two.mkv"),
                poster: None,
                title: None,
            }
        };
        let surface = with_look(look, || {
            build_empty_surface(&window, Rc::clone(&state), Rc::clone(&toast))
        });
        window.set_child(Some(surface.widget()));
        window.present();
        settle_main_loop(20);
        Player {
            window,
            surface,
            state,
            toast,
            asked,
            disk: Some(disk),
            _root: root,
        }
    }

    impl Player {
        fn texts(&self, class: &str) -> Vec<String> {
            texts(self.surface.widget().upcast_ref(), class)
        }

        fn home_lists(&self, title: &str) -> bool {
            matches!(
                &*self.surface.model.borrow(),
                Some(okp_core::recents_shelf::WelcomeShelf::Items(items))
                    if items.iter().any(|item| item.title == title)
            )
        }

        fn refresh(&self) {
            self.surface.mark_stale();
            self.surface
                .refresh_when_stale(&self.window, &self.state, Rc::clone(&self.toast));
            settle_main_loop(5);
        }
    }

    fn texts(widget: &gtk::Widget, class: &str) -> Vec<String> {
        descendants_with_class(widget, class)
            .into_iter()
            .filter_map(|label| label.downcast::<gtk::Label>().ok())
            .map(|label| label.text().to_string())
            .collect()
    }

    fn until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < deadline, "never happened: {what}");
            settle_main_loop(1);
        }
    }

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn home_history_and_the_search_are_there_while_the_disk_is_silent() {
        on_gtk_thread(|| {
            let mut player = player();
            let disk = player.disk.take();
            let first = player.asked.lock().unwrap()[0].clone();
            assert!(first.1.holds(), "a poster of Home may be made");
            assert!(player.home_lists("One") && player.home_lists("Three"));

            player.surface.show_history(
                &player.window,
                Rc::clone(&player.state),
                Rc::clone(&player.toast),
            );
            settle_main_loop(20);
            let titles = || player.texts("okp-history-row-title");
            assert_eq!(titles(), ["One", "Two", "Three"]);
            assert!(player.texts("okp-history-missing-label").is_empty());
            let heights = || -> Vec<i32> {
                let page = player.surface.widget().upcast_ref();
                let rows = descendants_with_class(page, "okp-history-row");
                rows.into_iter().map(|row| row.height()).collect()
            };
            let before = heights();

            let field = &player.surface.top_bar.command;
            let results: &gtk::Widget = field.results.upcast_ref();
            field.focus();
            let entry = find_descendant::<gtk::Entry>(player.surface.top_bar.bar.upcast_ref())
                .expect("the search field");
            entry.set_text("Tw");
            settle_main_loop(5);
            let found = || texts(results, "okp-cmdk-row-title");
            assert_eq!(found(), ["Two", "Open file…"]);
            let missing = || !descendants_with_class(results, "is-missing").is_empty();
            assert!(!missing());
            field.move_selection(1);
            let buttons = || descendants_with_class(results, "okp-cmdk-row");
            let pressed = buttons();

            // Removed before the disk has said anything about it.
            let gone = {
                let state = player.state.borrow();
                let mut items = state.history.search_including_missing("");
                items.pop().unwrap()
            };
            let removed = player
                .state
                .borrow_mut()
                .history
                .remove_source_persisted(&gone.source(), false);
            assert!(removed.unwrap());
            player.refresh();
            assert_eq!(titles(), ["One", "Two"]);
            assert!(
                !first.1.holds(),
                "a poster of the removed film could be made"
            );

            drop(disk);
            until("the disk has answered", || {
                player.texts("okp-history-missing-label") == ["Missing"]
            });
            settle_main_loop(20);
            assert_eq!(titles(), ["One", "Two"]);
            assert!(!player.surface.facts.told.borrow().contains_key(&gone.path));
            assert_eq!(heights(), before[..2], "a row changed its size");
            assert!(missing(), "the open results show the answer");
            assert_eq!(found(), ["Two", "Open file…"]);
            assert_eq!(buttons(), pressed, "a click on one of them is lost");
            let selected = descendants_with_class(results, "is-selected");
            assert_eq!(
                texts(&selected[0], "okp-cmdk-row-title"),
                ["Open file…"],
                "the choice of the viewer is kept"
            );
            player.window.destroy();
        });
    }

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn a_private_session_takes_back_what_was_asked_before_it() {
        on_gtk_thread(|| {
            let mut player = player();
            let before = player.asked.lock().unwrap()[0].1;
            assert!(before.holds());
            player.state.borrow_mut().private_session = true;
            player.refresh();
            assert!(!before.holds());
            drop(player.disk.take());
            until("all are asked again", || {
                player.asked.lock().unwrap().len() >= 6
            });
            // Home was asked for again in the private session, and History was never allowed.
            let asked = player.asked.lock().unwrap().clone();
            assert!(asked.iter().all(|(_, permit)| !permit.holds()));
            player.window.destroy();
        });
    }

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn an_error_of_the_disk_is_no_word_about_the_file() {
        on_gtk_thread(|| {
            let root = tempfile::tempdir().unwrap();
            let state = PlayerState {
                history: history_of(root.path(), "a", &[("One", 900.0, 1)]),
                ..PlayerState::default()
            };
            let item = state.history.search_including_missing("").remove(0);
            let film = std::path::PathBuf::from(&item.path);
            let facts = DiskFacts::new();
            let available = || {
                facts.ask([(item.clone(), PosterPermit::Never)]);
                until("the disk is asked", || !facts.questions.awaits(&item.path));
                facts.take_in();
                facts.apply(&mut item.clone())
            };
            assert!(available());
            // Not "no such file", but an error, as from a share whose server is gone.
            std::fs::remove_file(&film).unwrap();
            std::os::unix::fs::symlink(&film, &film).unwrap();
            assert!(available());
            std::fs::remove_file(&film).unwrap();
            assert!(!available());
            std::os::unix::fs::symlink(&film, &film).unwrap();
            assert!(!available(), "what was known stays");
        });
    }

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn a_page_built_after_the_answer_has_it_from_the_start() {
        on_gtk_thread(|| {
            let root = tempfile::tempdir().unwrap();
            let state = PlayerState {
                history: history_of(root.path(), "a", &[("One", 900.0, 1)]),
                ..PlayerState::default()
            };
            let look = |_: &Question| Fact {
                available: true,
                poster: Some(("/cache/poster.jpg".to_owned(), None)),
                title: None,
            };
            let facts = with_look(look, DiskFacts::new);
            crate::history_view::ask_disk_ahead(&facts, &state);
            let deadline = Instant::now() + Duration::from_secs(20);
            while !facts.questions.has_answers() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            }
            // The main loop has not run since.
            facts.take_in();
            let mut item = state.history.search_including_missing("").remove(0);
            assert!(facts.apply(&mut item));
            assert_eq!(item.poster_path.as_deref(), Some("/cache/poster.jpg"));
        });
    }

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn a_file_that_goes_keeps_its_poster_while_listed_and_leaves_no_new_one_after() {
        on_gtk_thread(|| {
            let root = tempfile::tempdir().unwrap();
            let state = PlayerState {
                history: history_of(root.path(), "a", &[("One", 900.0, 1)]),
                ..PlayerState::default()
            };
            let looks = std::sync::atomic::AtomicUsize::new(0);
            let look = move |_: &Question| {
                let there = looks.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
                Fact {
                    available: there,
                    poster: there.then(|| ("/cache/poster.jpg".to_owned(), None)),
                    title: None,
                }
            };
            let facts = with_look(look, DiskFacts::new);
            let listed = state.history.search_including_missing("");
            for available in [true, false] {
                let permit = PosterPermit::now(false);
                facts.ask(listed.iter().map(|item| (item.clone(), permit)));
                until("it is told", || !facts.questions.awaits(&listed[0].path));
                facts.take_in();
                let mut item = listed[0].clone();
                assert_eq!(facts.apply(&mut item), available);
                assert_eq!(item.poster_path.as_deref(), Some("/cache/poster.jpg"));
                facts.keep_only(&listed);
                assert!(permit.holds(), "nothing has left");
            }
            // The answer was there, and its poster may be in the making.
            let permit = PosterPermit::now(false);
            facts.keep_only(&[]);
            assert!(!permit.holds());
        });
    }

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn a_poster_that_comes_late_reaches_the_rows_that_are_not_shown_yet() {
        on_gtk_thread(|| {
            let root = tempfile::tempdir().unwrap();
            let names: Vec<_> = (0..40).map(|number| format!("Film {number}")).collect();
            let files: Vec<_> = names
                .iter()
                .enumerate()
                .map(|(at, name)| (name.as_str(), 900.0, at as i64))
                .collect();
            let state = Rc::new(RefCell::new(PlayerState {
                history: history_of(root.path(), "a", &files),
                ..PlayerState::default()
            }));
            let toast = Rc::new(StatusToast::new());
            let window = gtk::ApplicationWindow::builder().build();
            let (disk, silent) = mpsc::channel::<()>();
            let silent = Mutex::new(silent);
            // The film that was watched first is on the last page.
            let look = move |question: &Question| {
                let last = question.0.path.ends_with("Film 0.mkv");
                if last {
                    let silent = silent.lock().unwrap();
                    let _ = silent.recv_timeout(Duration::from_secs(60));
                }
                Fact {
                    available: true,
                    poster: last.then(|| ("/cache/poster.jpg".to_owned(), None)),
                    title: None,
                }
            };
            let surface = with_look(look, || {
                build_empty_surface(&window, Rc::clone(&state), Rc::clone(&toast))
            });
            window.set_child(Some(surface.widget()));
            window.present();
            surface.show_history(&window, Rc::clone(&state), Rc::clone(&toast));
            settle_main_loop(20);
            let last = || {
                let model = surface.history_model.borrow();
                let row = model.as_ref().unwrap().items.last().unwrap();
                row.item.poster_path.clone()
            };
            assert_eq!(last(), None);
            drop(disk);
            until("the page has the poster", || last().is_some());
            window.destroy();
        });
    }

    #[test]
    fn a_title_from_the_tags_is_not_put_over_a_newer_one() {
        let mut history = history::HistoryStore::default();
        history.record_source_with_title(
            &PlaylistItem::Local("/music/song.flac".into()),
            30.0,
            300.0,
            false,
            false,
            okp_core::nfo_metadata::HistoryTitleUpdate::Preserve,
        );
        let mut item = history.search_including_missing("").remove(0);
        let fact = Fact {
            available: true,
            poster: None,
            title: Some((item.title.clone(), "The Song".to_owned())),
        };
        assert!(fact.apply(&mut item));
        assert_eq!(item.title, "The Song");
        item.title = "Named meanwhile".to_owned();
        fact.apply(&mut item);
        assert_eq!(item.title, "Named meanwhile");
    }
}
