use super::*;
use std::collections::hash_map::Entry;

use okp_core::history::trash_unloads_current_source;

/// Shell seam for the one destructive History command. Production uses GIO's recoverable
/// desktop Trash operation; tests inject a deterministic adapter. There is intentionally no
/// permanent-delete fallback.
pub(crate) trait NativeTrash {
    fn move_to_trash(&self, path: &Path) -> Result<(), String>;
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct GioNativeTrash;

impl NativeTrash for GioNativeTrash {
    fn move_to_trash(&self, path: &Path) -> Result<(), String> {
        gtk::gio::File::for_path(path)
            .trash(None::<&gtk::gio::Cancellable>)
            .map_err(|error| error.to_string())
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum TrashHistoryResult {
    Cancelled,
    NotLocal,
    TrashFailed(String),
    Moved {
        unload_current: bool,
        history_removed: bool,
    },
    MovedButHistorySaveFailed {
        unload_current: bool,
        error: String,
    },
}

/// History after the desktop's Trash has answered. A native failure changes no History state. A
/// History save failure after Trash is necessarily partial and remains distinguishable so the UI
/// never claims full success.
fn record_trash_answer(
    history: &mut history::HistoryStore,
    source: &PlaylistItem,
    current_source: Option<&PlaylistItem>,
    answer: Result<(), String>,
) -> TrashHistoryResult {
    if let Err(error) = answer {
        return TrashHistoryResult::TrashFailed(error);
    }

    let unload_current = trash_unloads_current_source(source, current_source);
    // The session's `commit_trashed` rule, as on macOS: even when the write fails, a playing
    // source that left for the Trash stays out of the history while the shell unloads it.
    match history.commit_trashed(source, unload_current) {
        Ok(history_removed) => TrashHistoryResult::Moved {
            unload_current,
            history_removed,
        },
        Err(error) => TrashHistoryResult::MovedButHistorySaveFailed {
            unload_current,
            error: error.to_string(),
        },
    }
}

struct HistoryRemoval {
    removed: bool,
    subtitle_error: Option<std::io::Error>,
    pending_subtitles: Option<std::sync::mpsc::Receiver<std::io::Result<()>>>,
}

impl HistoryRemoval {
    fn message(&self) -> &'static str {
        if self.subtitle_error.is_some() {
            "Item is out of History, but saved subtitles could not be removed"
        } else if self.removed {
            "Removed from history"
        } else {
            "Already removed from history"
        }
    }
}

/// Remove `source` from History together with its poster and its place in a saved queue.
fn forget_history_source(
    state: &mut PlayerState,
    source: &PlaylistItem,
) -> std::io::Result<HistoryRemoval> {
    let active = current_history_source(state).as_ref() == Some(source);
    let removed = state.history.remove_source_persisted(source, active)?;
    let mut subtitle_error = None;
    let mut pending_subtitles = None;
    if let PlaylistItem::Url(location) = source
        && okp_core::jellyfin::is_direct_play(location)
    {
        let edition = state
            .server_film
            .subtitle_identity(location)
            .cloned()
            .or_else(|| {
                let library = state.library.upgrade()?;
                let reply = okp_core::jellyfin::subtitles(location, None)?;
                library.subtitle_edition(&okp_core::jellyfin::SubtitleListing::from_reply(&reply))
            });
        if let Some(edition) = edition {
            if active {
                state.server_film.suppress_stored(state.source_generation);
            }
            let reply = crate::file_choices::remove_stored_subtitles(
                state,
                edition.account,
                Some(edition.item),
            );
            match reply.try_recv() {
                Ok(result) => subtitle_error = result.err(),
                Err(std::sync::mpsc::TryRecvError::Empty) => pending_subtitles = Some(reply),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    subtitle_error = Some(std::io::Error::other("subtitle storage worker stopped"));
                }
            }
        }
    }
    if removed && active {
        state.pending_resume = None;
        state.pending_preferences = None;
    }
    crate::playlist_ops::keep_pictures_with_history(state);
    url_posters(state);
    if let Some(posters) = &state.url_posters {
        posters.source_removed(source, &state.history);
        if let (PlaylistItem::Local(path), Some(cache_dir)) = (source, posters.cache_dir()) {
            crate::thumbnails::forget_local_poster(cache_dir, path);
        }
    }
    crate::queue_resume::forget_source(state, source);
    if state.playlist.looks_for() == Some(source) {
        state.playlist.stop_opening(); // it would come back into History
    }
    Ok(HistoryRemoval {
        removed,
        subtitle_error,
        pending_subtitles,
    })
}

pub(crate) fn remove_history_source(
    surface: &EmptySurface,
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &Rc<StatusToast>,
    source: &PlaylistItem,
) {
    let outcome = forget_history_source(&mut state.borrow_mut(), source);

    match outcome {
        Ok(mut outcome) => {
            if let Some(error) = &outcome.subtitle_error {
                eprintln!("Failed to remove saved subtitles after History removal: {error}");
            }
            surface.mark_stale();
            if let Some(window) = surface
                .widget()
                .root()
                .and_downcast::<gtk::ApplicationWindow>()
            {
                surface.refresh(&window, state, Rc::clone(status_toast));
            }
            if let Some(reply) = outcome.pending_subtitles.take() {
                let toast = Rc::clone(status_toast);
                glib::spawn_future_local(async move {
                    outcome.subtitle_error = crate::file_choices::subtitle_storage_result(reply)
                        .await
                        .err();
                    if let Some(error) = &outcome.subtitle_error {
                        eprintln!(
                            "Failed to remove saved subtitles after History removal: {error}"
                        );
                    }
                    toast.show(outcome.message());
                });
            } else {
                status_toast.show(outcome.message());
            }
        }
        Err(error) => {
            eprintln!("Failed to persist History removal: {error}");
            status_toast.show("Could not save History; item was not removed");
        }
    }
}

#[allow(deprecated)]
pub(crate) fn open_move_to_trash_dialog(
    surface: EmptySurface,
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    source: PlaylistItem,
) {
    let PlaylistItem::Local(path) = &source else {
        status_toast.show("Only local files can be moved to Trash");
        return;
    };
    if state.borrow().trashing.contains_key(path) {
        status_toast.show(ALREADY_MOVING_TO_TRASH);
        return;
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("this file");
    let title = format!("Move “{file_name}” to Trash?");
    let dialog = gtk::Dialog::builder()
        .title("Move to Trash?") // the task bar shows it; the name is in the dialog
        .transient_for(parent)
        .modal(true)
        .build();
    window_frame::command(&dialog);
    dialog.add_button("Cancel", gtk::ResponseType::Cancel);
    dialog.add_button("Move to Trash", gtk::ResponseType::Accept);
    dialog.set_default_response(gtk::ResponseType::Cancel);

    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin_top(14);
    content.set_margin_end(14);
    content.set_margin_bottom(14);
    content.set_margin_start(14);
    content.append(&command_dialog_title(&title));
    let message = gtk::Label::new(Some(
        "The file can be recovered from your desktop Trash. Sidecars and other media stay in place.",
    ));
    message.set_xalign(0.0);
    message.set_wrap(true);
    content.append(&message);

    dialog.connect_response(move |dialog, response| {
        if response == gtk::ResponseType::Accept {
            glib::spawn_future_local(apply_confirmed_trash(
                surface.clone(),
                Rc::clone(&state),
                Rc::clone(&status_toast),
                source.clone(),
                GioNativeTrash,
            ));
        }
        dialog.close();
    });
    dialog.present();
}

pub(crate) const MOVING_TO_TRASH: &str = "Moving to Trash…";
const ALREADY_MOVING_TO_TRASH: &str = "Already moving to Trash";

/// Open `source` from a list, or say why not. Returns whether it is open now; one whose disk is
/// slow opens later and comes to the front by itself. The disk is not asked for a file that is on
/// its way to the Trash: it may be the one that does not answer.
pub(crate) fn open_listed(
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &StatusToast,
    source: &PlaylistItem,
) -> bool {
    if let PlaylistItem::Local(path) = source
        && state.borrow().trashing.contains_key(path)
    {
        status_toast.show(ALREADY_MOVING_TO_TRASH);
        return false;
    }
    let answer = open_history_source(state, source.clone());
    if let Some(notice) = answer.toast {
        status_toast.show(notice);
    }
    answer.played
}

/// Move `source` to the Trash and drop its poster and its place in a saved queue. `look` names
/// the posters while the file is still there. The file may be on a volume that does not answer,
/// so a thread asks and moves, and the window does not wait. Until the answer the file stays
/// wherever it is listed; `on_its_way` says that it has begun.
async fn trash_history_source(
    state: &RefCell<PlayerState>,
    source: &PlaylistItem,
    look: impl FnOnce(&Path) -> Vec<String> + Send + 'static,
    trash: impl NativeTrash + Send + 'static,
    on_its_way: impl FnOnce(),
) -> TrashHistoryResult {
    let PlaylistItem::Local(path) = source else {
        return TrashHistoryResult::NotLocal;
    };
    // Dropped once History has the answer: a player that closes waits for that.
    let (answered, answer) = mpsc::channel::<()>();
    // Confirmed again while its volume wakes up: the first one says how it ended.
    match state.borrow_mut().trashing.entry(path.clone()) {
        Entry::Occupied(_) => return TrashHistoryResult::Cancelled,
        Entry::Vacant(place) => place.insert(Some(answer)),
    };
    {
        // Clicked before, and its disk has not answered: it does not open any more.
        let playlist = &mut state.borrow_mut().playlist;
        if playlist.looks_for() == Some(source) {
            playlist.stop_opening();
        }
    }
    on_its_way();
    let asked = path.clone();
    // Without names the poster stays until History is cleared, as for a file already gone.
    let (posters, pictures, moved) = gtk::gio::spawn_blocking(move || {
        let pictures = crate::thumbnails::media_fingerprint(&asked);
        let posters = look(&asked);
        (posters, pictures, trash.move_to_trash(&asked))
    })
    .await
    .unwrap_or_else(|_| {
        let error = "the operation ended before its answer".to_owned();
        (Vec::new(), String::new(), Err(error))
    });

    let mut state = state.borrow_mut();
    state.trashing.remove(path);
    // What is open now, not what was open when the viewer confirmed.
    let current = current_history_source(&state);
    let result = record_trash_answer(&mut state.history, source, current.as_ref(), moved);
    if matches!(
        result,
        TrashHistoryResult::Moved { .. } | TrashHistoryResult::MovedButHistorySaveFailed { .. }
    ) {
        crate::playlist_ops::keep_pictures_with_history(&mut state); // none from here on
        if let Some(cache_dir) = url_posters(&mut state).cache_dir() {
            crate::thumbnails::forget_posters(cache_dir, &posters);
            crate::thumbnails::forget_media_pictures(cache_dir, &pictures);
        }
        // The queues that held it come back without it. Unlike what the viewer removes from
        // History it forgets none of them.
        crate::queue_resume::drop_file(&mut state, source);
        if let Some(write) = state.queue_resume.saved_without(path) {
            // The player closes, and waits for this too.
            let _ = thread::Builder::new()
                .name("okp-queue-without".to_owned())
                .spawn(move || {
                    write();
                    drop(answered);
                });
        }
        crate::queue_resume::file_left(&mut state, path);
    }
    result
}

/// On window close: what waits until the Trash has answered and History has the answers. The
/// caller waits for it only so long. A move that ends later leaves its file listed as missing.
pub(crate) fn finish_trash(state: &RefCell<PlayerState>) -> Option<thread::JoinHandle<()>> {
    // The files stay marked: until the end nothing asks their volume.
    let mut state = state.borrow_mut();
    let answers = state.trashing.values_mut().filter_map(Option::take);
    when_answered("okp-trash-shutdown", answers.collect())
}

/// A thread that ends when each of `answers` is disconnected, or none when nothing is waited for.
pub(crate) fn when_answered(
    name: &str,
    answers: Vec<mpsc::Receiver<()>>,
) -> Option<thread::JoinHandle<()>> {
    if answers.is_empty() {
        return None;
    }
    thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            for answer in answers {
                let _ = answer.recv();
            }
        })
        .ok()
}

async fn apply_confirmed_trash(
    surface: EmptySurface,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    source: PlaylistItem,
    trash: impl NativeTrash + Send + 'static,
) {
    let look = crate::thumbnails::local_poster_keys;
    let result = trash_history_source(&state, &source, look, trash, || {
        status_toast.show(MOVING_TO_TRASH);
        surface.mark_stale(); // its row says so
    })
    .await;
    match result {
        TrashHistoryResult::Moved {
            unload_current,
            history_removed,
        } => {
            reconcile_player_after_trash(&state, &source, unload_current);
            surface.mark_stale();
            status_toast.show(moved_to_trash_notice(history_removed));
        }
        TrashHistoryResult::MovedButHistorySaveFailed {
            unload_current,
            error,
        } => {
            reconcile_player_after_trash(&state, &source, unload_current);
            surface.mark_stale();
            eprintln!("File moved to Trash, but History persistence failed: {error}");
            status_toast.show("Moved to Trash, but could not save History");
        }
        TrashHistoryResult::TrashFailed(error) => {
            eprintln!("Native Trash operation failed: {error}");
            surface.mark_stale();
            status_toast.show("Could not move file to Trash; check file permissions");
        }
        TrashHistoryResult::Cancelled => status_toast.show(ALREADY_MOVING_TO_TRASH),
        TrashHistoryResult::NotLocal => {
            status_toast.show("Only local files can be moved to Trash");
        }
    }
}

/// Claim only the work this Trash did: a History record already gone before the confirmed
/// move (removed meanwhile from another window or row) is not reported as removed now (#807).
pub(crate) fn moved_to_trash_notice(history_removed: bool) -> &'static str {
    if history_removed {
        "Moved to Trash and removed from history"
    } else {
        "Moved to Trash"
    }
}

pub(crate) fn reconcile_player_after_trash(
    state: &Rc<RefCell<PlayerState>>,
    source: &PlaylistItem,
    unload_current: bool,
) {
    crate::queue_resume::drop_file(&mut state.borrow_mut(), source);
    if unload_current {
        let stop_result = {
            let state = state.borrow();
            state.mpv.as_ref().map(Mpv::stop)
        };
        if let Some(Err(error)) = stop_result {
            // The file is already in Trash, so the logical session must still retire even if
            // libmpv refuses its stop command. Advancing the generation drops late callbacks.
            eprintln!("Failed to stop media after moving it to Trash: {error}");
        }
        // What the viewer opened after they had confirmed goes on being read, and plays.
        if state.borrow().playlist.is_opening() {
            crate::playlist_ops::retire_all_but_a_read(state);
        } else {
            retire_loaded_media(state);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Answers when the test says so: with what it sends, or a refusal when it sends nothing.
    struct SlowTrash {
        asked: Arc<AtomicUsize>,
        answer: mpsc::Receiver<Result<(), String>>,
    }

    impl NativeTrash for SlowTrash {
        fn move_to_trash(&self, _path: &Path) -> Result<(), String> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            let answer = self.answer.recv_timeout(Duration::from_secs(60));
            answer.unwrap_or_else(|_| Err("trash unavailable".to_owned()))
        }
    }

    type Answer = mpsc::Sender<Result<(), String>>;

    fn slow_trash() -> (SlowTrash, Answer, Arc<AtomicUsize>) {
        let (send, answer) = mpsc::channel();
        let asked = Arc::new(AtomicUsize::new(0));
        let trash = SlowTrash {
            asked: Arc::clone(&asked),
            answer,
        };
        (trash, send, asked)
    }

    fn refusing_trash() -> SlowTrash {
        slow_trash().0
    }

    /// Begin to move `source`. Its result is there once the trash has answered.
    fn begin(
        context: &glib::MainContext,
        state: &Rc<RefCell<PlayerState>>,
        source: &PlaylistItem,
        trash: impl NativeTrash + Send + 'static,
    ) -> Rc<RefCell<Option<TrashHistoryResult>>> {
        let result = Rc::new(RefCell::new(None));
        let (state, source, ended) = (Rc::clone(state), source.clone(), Rc::clone(&result));
        context.spawn_local(async move {
            let answer =
                trash_history_source(&state, &source, |_: &Path| Vec::new(), trash, || {}).await;
            *ended.borrow_mut() = Some(answer);
        });
        result
    }

    fn until(context: &glib::MainContext, what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < deadline, "never happened: {what}");
            while context.iteration(false) {}
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn player_with(root: &Path, source: &PlaylistItem) -> Rc<RefCell<PlayerState>> {
        Rc::new(RefCell::new(PlayerState {
            history: seeded_store(root.join("history.json"), source),
            ..PlayerState::default()
        }))
    }

    fn seeded_store(path: PathBuf, source: &PlaylistItem) -> history::HistoryStore {
        let mut history = history::HistoryStore::open_test(path);
        history.record_source_with_title(
            source,
            30.0,
            300.0,
            false,
            false,
            okp_core::nfo_metadata::HistoryTitleUpdate::Preserve,
        );
        history
    }

    #[test]
    fn a_native_failure_leaves_history_unchanged() {
        let root = tempfile::tempdir().expect("temporary history directory");
        let source = PlaylistItem::Local(root.path().join("movie.mkv"));
        let mut history = seeded_store(root.path().join("history.json"), &source);
        assert_eq!(
            record_trash_answer(
                &mut history,
                &source,
                Some(&source),
                Err("trash unavailable".to_owned())
            ),
            TrashHistoryResult::TrashFailed("trash unavailable".to_owned())
        );
        assert_eq!(history.search_including_missing("").len(), 1);
        assert!(!history.is_source_suppressed(&source));
    }

    #[test]
    fn the_film_that_is_open_when_the_trash_answers_is_the_one_that_ends() {
        let film = PlaylistItem::Local(PathBuf::from("/media/film.mkv"));
        let other = PathBuf::from("/media/other.mkv");
        for (opened_meanwhile, ends) in [(None, true), (Some(other), false)] {
            let root = tempfile::tempdir().unwrap();
            let state = player_with(root.path(), &film);
            state.borrow_mut().current_file = Some(PathBuf::from("/media/film.mkv"));
            let context = glib::MainContext::new();
            let (trash, answer, asked) = slow_trash();
            let result = begin(&context, &state, &film, trash);
            until(&context, "the trash is asked", || {
                asked.load(Ordering::SeqCst) == 1
            });
            // Until the answer it is where it was.
            assert!(result.borrow().is_none());
            assert!(current_history_source(&state.borrow()) == Some(film.clone()));
            assert_eq!(state.borrow().history.search_including_missing("").len(), 1);

            if let Some(other) = opened_meanwhile {
                state.borrow_mut().current_file = Some(other);
            }
            answer.send(Ok(())).unwrap();
            until(&context, "the answer", || result.borrow().is_some());
            assert_eq!(
                result.take(),
                Some(TrashHistoryResult::Moved {
                    unload_current: ends,
                    history_removed: true,
                })
            );
            assert!(state.borrow().trashing.is_empty());
            assert!(
                state
                    .borrow()
                    .history
                    .search_including_missing("")
                    .is_empty()
            );
        }
    }

    #[test]
    fn a_film_forgotten_while_it_moves_does_not_come_back_with_the_answer() {
        let film = PlaylistItem::Local(PathBuf::from("/media/film.mkv"));
        type Forget = fn(&mut PlayerState, &PlaylistItem);
        let ways: [Forget; 2] = [
            |state, film| assert!(forget_history_source(state, film).unwrap().removed),
            |state, _| assert_eq!(clear_history_state(state).unwrap(), 1),
        ];
        for forget in ways {
            for private in [false, true] {
                for moved in [Ok(()), Err("trash unavailable".to_owned())] {
                    let root = tempfile::tempdir().unwrap();
                    let state = player_with(root.path(), &film);
                    let context = glib::MainContext::new();
                    let (trash, answer, asked) = slow_trash();
                    let result = begin(&context, &state, &film, trash);
                    until(&context, "the trash is asked", || {
                        asked.load(Ordering::SeqCst) == 1
                    });
                    state.borrow_mut().private_session = private;
                    state.borrow_mut().history.set_private(private);
                    forget(&mut state.borrow_mut(), &film);
                    answer.send(moved.clone()).unwrap();
                    until(&context, "the answer", || result.borrow().is_some());
                    let expected = match moved {
                        Ok(()) => TrashHistoryResult::Moved {
                            unload_current: false,
                            history_removed: false,
                        },
                        // The viewer is told of a refusal all the same.
                        Err(error) => TrashHistoryResult::TrashFailed(error),
                    };
                    assert_eq!(result.take(), Some(expected));
                    state.borrow_mut().history.set_private(false);
                    let left = state.borrow().history.search_including_missing("");
                    assert!(left.is_empty(), "{left:?}");
                }
            }
        }
    }

    #[test]
    fn a_player_that_closes_waits_until_history_has_the_answer() {
        let root = tempfile::tempdir().unwrap();
        let film = PlaylistItem::Local(PathBuf::from("/media/film.mkv"));
        let state = player_with(root.path(), &film);
        assert!(finish_trash(&state).is_none(), "nothing is on its way");

        let context = glib::MainContext::new();
        let (trash, answer, asked) = slow_trash();
        let result = begin(&context, &state, &film, trash);
        until(&context, "the trash is asked", || {
            asked.load(Ordering::SeqCst) == 1
        });
        let _ = state.borrow_mut().history.finish();
        let waits = finish_trash(&state).expect("a file is on its way");
        answer.send(Ok(())).unwrap();
        // The system has moved it, and the window's thread has not heard of it yet.
        thread::sleep(Duration::from_millis(50));
        assert!(!waits.is_finished());
        until(&context, "the answer", || result.borrow().is_some());
        waits.join().unwrap();
        let saved = history::HistoryStore::open_test(root.path().join("history.json"));
        assert!(saved.search_including_missing("").is_empty());
    }

    #[test]
    fn trash_notice_claims_history_removal_only_when_this_trash_removed_the_record() {
        let root = tempfile::tempdir().expect("temporary history directory");
        let source = PlaylistItem::Local(root.path().join("movie.mkv"));
        let mut recorded = seeded_store(root.path().join("history.json"), &source);
        let removed_now = record_trash_answer(&mut recorded, &source, None, Ok(()));
        assert_eq!(
            removed_now,
            TrashHistoryResult::Moved {
                unload_current: false,
                history_removed: true,
            }
        );
        assert_eq!(
            moved_to_trash_notice(true),
            "Moved to Trash and removed from history"
        );

        // The row was removed elsewhere between opening the menu and confirming.
        let mut already_gone = seeded_store(root.path().join("history-2.json"), &source);
        assert_eq!(
            already_gone.remove_source_persisted(&source, false).ok(),
            Some(true)
        );
        let TrashHistoryResult::Moved {
            history_removed, ..
        } = record_trash_answer(&mut already_gone, &source, None, Ok(()))
        else {
            panic!("the file still goes to Trash");
        };
        assert!(!history_removed);
        assert_eq!(moved_to_trash_notice(history_removed), "Moved to Trash");
    }

    #[test]
    fn bookmark_after_removing_the_playing_source_explains_reopen_not_private_session() {
        let root = tempfile::tempdir().expect("temporary history directory");
        let path = root.path().join("movie.mkv");
        let source = PlaylistItem::Local(path.clone());
        let mut history = seeded_store(root.path().join("history.json"), &source);
        assert_eq!(
            history.remove_source_persisted(&source, true).ok(),
            Some(true)
        );

        let notice_for = |history: &mut history::HistoryStore, private_session: bool| match history
            .add_bookmark_persisted(&source, 42.0, None, private_session)
        {
            Ok(okp_core::history::HistoryWriteResult::Suppressed) => {
                okp_core::history::bookmark_suppressed_notice(
                    private_session,
                    okp_core::history::BookmarkWrite::Add,
                )
            }
            other => panic!("bookmark must stay suppressed: {other:?}"),
        };
        assert_eq!(
            notice_for(&mut history, false),
            "Removed from history — reopen the file to save bookmarks"
        );
        assert_eq!(
            notice_for(&mut history, true),
            "Private session — bookmark not saved"
        );
        // Suppression did not resurrect the removed row.
        assert!(history.search("").is_empty());
    }

    #[test]
    fn url_never_reaches_the_native_trash_adapter() {
        let root = tempfile::tempdir().expect("temporary history directory");
        let source = PlaylistItem::Url("https://cdn.example.test/tmp/movie.mkv".to_owned());
        let state = player_with(root.path(), &source);
        let context = glib::MainContext::new();
        let (trash, _answer, asked) = slow_trash();
        let result = begin(&context, &state, &source, trash);
        until(&context, "the answer", || result.borrow().is_some());
        assert_eq!(result.take(), Some(TrashHistoryResult::NotLocal));
        assert_eq!(asked.load(Ordering::SeqCst), 0);
        assert_eq!(state.borrow().history.search("").len(), 1);
    }

    #[test]
    fn history_failure_after_trash_is_reported_as_partial_and_suppresses_active_source() {
        let source = PlaylistItem::Local(PathBuf::from("/media/movie.mkv"));
        let mut history = seeded_store(PathBuf::from("/dev/null/history.json"), &source);
        let result = record_trash_answer(&mut history, &source, Some(&source), Ok(()));
        assert!(matches!(
            result,
            TrashHistoryResult::MovedButHistorySaveFailed {
                unload_current: true,
                ..
            }
        ));
        assert_eq!(history.search("").len(), 1);
        assert!(history.is_source_suppressed(&source));
    }

    fn expired_jellyfin_subtitle(folder: &Path) -> (PlayerState, PlaylistItem, PathBuf) {
        use okp_core::jellyfin::{SubtitleChoices, SubtitleEdition, SubtitleOrigin};

        let location = "okpjellyfin://expired/Film.mkv";
        assert!(okp_core::jellyfin::subtitles(location, None).is_none());
        let source = PlaylistItem::Url(location.into());
        // Current builds don't track Direct Play in History. Seed a row left by an
        // older build so the removal path has a persisted entry to remove.
        let history_path = folder.join("history.json");
        let mut history = okp_core::history::History::default();
        history.files.insert(
            source.history_key(),
            okp_core::history::FileEntry::default(),
        );
        fs::write(&history_path, serde_json::to_vec(&history).unwrap()).unwrap();
        let mut state = PlayerState {
            history: history::HistoryStore::open_test(history_path),
            ..PlayerState::default()
        };
        let edition = SubtitleEdition {
            account: "profile".into(),
            item: "film".into(),
            edition: "cut".into(),
        };
        state.server_film.remember_identity(location, &edition);
        let store = SubtitleChoices::at(folder.join("jellyfin-subtitles.json"));
        let (open, _) = store
            .open_subtitle_edition(&edition, false)
            .unwrap()
            .unwrap();
        let input = folder.join("local.srt");
        fs::write(&input, b"1\n00:00:00,000 --> 00:00:04,000\nHello\n").unwrap();
        let stored = store
            .store_subtitle(&open, &input, SubtitleOrigin::Added, "", false)
            .unwrap()
            .unwrap()
            .path;
        state.server_film.memory.choices = store;
        (state, source, stored)
    }

    #[test]
    fn forgetting_an_expired_jellyfin_location_also_removes_its_stored_files() {
        let folder = tempfile::tempdir().unwrap();
        let (mut state, source, stored) = expired_jellyfin_subtitle(folder.path());
        let removal = forget_history_source(&mut state, &source).unwrap();
        assert!(removal.subtitle_error.is_none());
        assert!(!stored.exists());
    }

    #[test]
    fn forgetting_history_reports_subtitle_cleanup_failure_separately() {
        let folder = tempfile::tempdir().unwrap();
        let (mut state, source, stored) = expired_jellyfin_subtitle(folder.path());
        fs::write(folder.path().join("jellyfin-subtitles.json"), b"{broken").unwrap();
        let removal = forget_history_source(&mut state, &source).unwrap();
        assert!(state.history.search("").is_empty());
        assert!(removal.removed);
        assert!(removal.subtitle_error.is_some());
        assert_eq!(
            removal.message(),
            "Item is out of History, but saved subtitles could not be removed"
        );
        assert!(stored.exists());
    }

    #[test]
    fn delayed_subtitle_cleanup_leaves_gtk_responsive_and_reports_the_result() {
        let main = glib::MainContext::new();
        main.with_thread_default(|| {
            for corrupt in [false, true] {
                let folder = tempfile::tempdir().unwrap();
                let (mut state, source, stored) = expired_jellyfin_subtitle(folder.path());
                if corrupt {
                    fs::write(folder.path().join("jellyfin-subtitles.json"), b"{broken").unwrap();
                }
                state.server_film.memory.choices.use_background_storage();
                let (released, disk) = std::sync::mpsc::channel();
                state
                    .server_film
                    .memory
                    .choices
                    .on_storage_worker(move |_| {
                        let _ = disk.recv_timeout(Duration::from_secs(5));
                    });

                let mut removal = forget_history_source(&mut state, &source).unwrap();
                assert!(removal.removed);
                let reply = removal
                    .pending_subtitles
                    .take()
                    .expect("GTK must return before cleanup");
                assert!(stored.exists());

                let heartbeat = Rc::new(Cell::new(false));
                let tick = Rc::clone(&heartbeat);
                main.spawn_local(async move { tick.set(true) });
                while !heartbeat.get() {
                    main.iteration(true);
                }
                assert!(matches!(
                    reply.try_recv(),
                    Err(std::sync::mpsc::TryRecvError::Empty)
                ));
                released.send(()).unwrap();

                removal.subtitle_error = main
                    .block_on(crate::file_choices::subtitle_storage_result(reply))
                    .err();
                assert_eq!(removal.subtitle_error.is_some(), corrupt);
                assert_eq!(stored.exists(), corrupt);
                if corrupt {
                    assert_eq!(
                        removal.message(),
                        "Item is out of History, but saved subtitles could not be removed"
                    );
                }
            }
        })
        .unwrap();
    }

    #[test]
    fn local_and_online_posters_leave_with_their_entries() {
        let root = tempfile::tempdir().expect("temporary history directory");
        let posters = root.path().join(okp_core::url_poster::URL_POSTER_DIR);
        fs::create_dir(&posters).unwrap();
        let film = root.path().join("film.mkv");
        fs::write(&film, b"fixture").unwrap();
        let local = PlaylistItem::Local(film.clone());
        let online = PlaylistItem::Url("https://example.test/watch/802".to_owned());
        let modified = fs::metadata(&film).unwrap().modified().unwrap();
        let modified = modified.duration_since(std::time::UNIX_EPOCH).unwrap();
        let key = okp_core::poster_frame::poster_cache_key(
            &local.history_key(),
            7,
            modified.as_secs(),
            modified.subsec_nanos(),
        );
        let url_poster = okp_core::url_poster::url_poster_path(root.path(), &online.history_key());
        let own =
            [format!("{key}.p1600.jpg"), format!("{key}.none")].map(|name| posters.join(name));
        let other = posters.join("0123456789abcdef.p1600.jpg");
        let foreign = posters.join("notes.txt");
        for file in own.iter().chain([&url_poster, &other, &foreign]) {
            fs::write(file, b"fixture").unwrap();
        }

        let mut state = PlayerState {
            history: seeded_store(root.path().join("history.json"), &local),
            url_posters: Some(okp_session::url_poster::SessionUrlPosters::new(Some(
                root.path().to_owned(),
            ))),
            ..PlayerState::default()
        };
        assert!(forget_history_source(&mut state, &local).unwrap().removed);
        // A thread asks for the file, which may be on a volume that does not answer.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while own.iter().any(|file| file.exists()) {
            assert!(std::time::Instant::now() < deadline, "a poster stayed");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(url_poster.is_file() && other.is_file());
        forget_history_source(&mut state, &online).unwrap();
        assert!(!url_poster.exists() && other.is_file());

        fs::write(&url_poster, b"fixture").unwrap();
        let chapters = root
            .path()
            .join("chapter-thumbnails/0123456789abcdef/hover");
        fs::create_dir_all(&chapters).unwrap();
        fs::write(chapters.join("hover-5000.jpg"), b"fixture").unwrap();
        clear_history_state(&mut state).unwrap();
        assert!(!url_poster.exists() && !other.exists());
        assert!(!root.path().join("chapter-thumbnails").exists());
        assert!(foreign.is_file());
    }

    /// Takes the file out of its folder, as the desktop's Trash does.
    struct FolderTrash(PathBuf);

    impl NativeTrash for FolderTrash {
        fn move_to_trash(&self, path: &Path) -> Result<(), String> {
            let name = path.file_name().expect("a file");
            fs::rename(path, self.0.join(name)).map_err(|error| error.to_string())
        }
    }

    #[test]
    fn a_film_moved_to_the_trash_takes_its_poster_along_and_the_window_does_not_wait() {
        let root = tempfile::tempdir().expect("temporary history directory");
        let [posters, trash] =
            [okp_core::url_poster::URL_POSTER_DIR, "trash"].map(|name| root.path().join(name));
        fs::create_dir(&posters).unwrap();
        fs::create_dir(&trash).unwrap();
        let film = root.path().join("film.mkv");
        fs::write(&film, b"fixture").unwrap();
        let local = PlaylistItem::Local(film.clone());
        let modified = fs::metadata(&film).unwrap().modified().unwrap();
        let modified = modified.duration_since(std::time::UNIX_EPOCH).unwrap();
        let key = okp_core::poster_frame::poster_cache_key(
            &local.history_key(),
            7,
            modified.as_secs(),
            modified.subsec_nanos(),
        );
        let own =
            [format!("{key}.p1600.jpg"), format!("{key}.none")].map(|name| posters.join(name));
        let other = posters.join("0123456789abcdef.p1600.jpg");
        for file in own.iter().chain([&other]) {
            fs::write(file, b"fixture").unwrap();
        }
        let pictures = root
            .path()
            .join("chapter-thumbnails")
            .join(crate::thumbnails::media_fingerprint(&film));
        fs::create_dir_all(&pictures).unwrap();
        fs::write(pictures.join("chapter-0000-0.jpg"), b"fixture").unwrap();
        let state = Rc::new(RefCell::new(PlayerState {
            history: seeded_store(root.path().join("history.json"), &local),
            url_posters: Some(okp_session::url_poster::SessionUrlPosters::new(Some(
                root.path().to_owned(),
            ))),
            ..PlayerState::default()
        }));
        let context = glib::MainContext::new();

        // A file that stays keeps its poster.
        let refuses = refusing_trash();
        let look = crate::thumbnails::local_poster_keys;
        let kept = context.block_on(trash_history_source(&state, &local, look, refuses, || {}));
        assert_eq!(
            kept,
            TrashHistoryResult::TrashFailed("trash unavailable".to_owned())
        );
        assert!(own.iter().all(|file| file.is_file()));

        let (answer, answered) = mpsc::channel::<()>();
        let look = move |path: &Path| {
            let _ = answered.recv_timeout(Duration::from_secs(5));
            crate::thumbnails::local_poster_keys(path)
        };
        let result = Rc::new(RefCell::new(None));
        {
            let (state, result) = (Rc::clone(&state), Rc::clone(&result));
            context.spawn_local(async move {
                let trash = FolderTrash(trash);
                let moved = trash_history_source(&state, &local, look, trash, || {}).await;
                *result.borrow_mut() = Some(moved);
            });
        }
        while context.iteration(false) {}
        assert!(
            result.borrow().is_none() && film.is_file(),
            "the volume has not answered yet"
        );

        answer.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while result.borrow().is_none() {
            assert!(Instant::now() < deadline, "the film was never moved");
            context.iteration(false);
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(
            result.take(),
            Some(TrashHistoryResult::Moved {
                unload_current: false,
                history_removed: true,
            })
        );
        assert!(!film.exists());
        assert!(own.iter().all(|file| !file.exists()), "a poster stayed");
        assert!(!pictures.exists(), "a picture of its timeline stayed");
        assert!(other.is_file());
    }

    #[test]
    fn a_file_on_its_way_to_the_trash_is_not_sent_there_again() {
        let root = tempfile::tempdir().expect("temporary history directory");
        let trash = root.path().join("trash");
        fs::create_dir(&trash).unwrap();
        let film = root.path().join("film.mkv");
        fs::write(&film, b"fixture").unwrap();
        let local = PlaylistItem::Local(film.clone());
        let state = Rc::new(RefCell::new(PlayerState {
            history: seeded_store(root.path().join("history.json"), &local),
            ..PlayerState::default()
        }));
        let context = glib::MainContext::new();

        // Confirmed twice while the volume wakes up.
        let results = Rc::new(RefCell::new(Vec::new()));
        let mut volume = Vec::new();
        for _ in 0..2 {
            let (answer, answered) = mpsc::channel::<()>();
            volume.push(answer);
            let look = move |_: &Path| {
                let _ = answered.recv_timeout(Duration::from_secs(5));
                Vec::new()
            };
            let (state, results) = (Rc::clone(&state), Rc::clone(&results));
            let (local, trash) = (local.clone(), FolderTrash(trash.clone()));
            context.spawn_local(async move {
                let result = trash_history_source(&state, &local, look, trash, || {}).await;
                results.borrow_mut().push(result);
            });
        }
        while context.iteration(false) {}
        assert!(film.is_file(), "the volume has not answered yet");

        drop(volume);
        let deadline = Instant::now() + Duration::from_secs(10);
        while results.borrow().len() < 2 {
            assert!(Instant::now() < deadline, "the film was never moved");
            context.iteration(false);
            thread::sleep(Duration::from_millis(2));
        }
        // Only the move itself is told: the second one has nothing to report.
        assert_eq!(
            results.take(),
            [
                TrashHistoryResult::Cancelled,
                TrashHistoryResult::Moved {
                    unload_current: false,
                    history_removed: true,
                }
            ]
        );
        assert!(!film.exists());
    }

    #[test]
    fn a_forgotten_film_takes_its_place_and_its_queue_with_it() {
        type Forget = fn(&mut PlayerState, &PlaylistItem);
        let ways: [Forget; 2] = [
            |state, film| assert!(forget_history_source(state, film).unwrap().removed),
            |state, _| assert_eq!(clear_history_state(state).unwrap(), 1),
        ];
        for forget in ways {
            let root = tempfile::tempdir().expect("temporary history directory");
            let path = root.path().join("film.mkv");
            let film = PlaylistItem::Local(path.clone());
            let mut state = PlayerState {
                history: seeded_store(root.path().join("history.json"), &film),
                url_posters: Some(okp_session::url_poster::SessionUrlPosters::new(Some(
                    root.path().to_owned(),
                ))),
                current_file: Some(path),
                pending_resume: Some(PendingResume {
                    source_generation: 0,
                    target: launch_args::ResumeTarget {
                        seconds: 30.0,
                        origin: launch_args::ResumeOrigin::Remembered,
                    },
                }),
                pending_preferences: Some((film.clone(), history::PlaybackPreferences::default())),
                playlist: test_playlist(vec![film.clone()], Some(&film), false),
                ..PlayerState::default()
            };
            assert!(!state.playlist.is_kept_from_next_start());

            forget(&mut state, &film);

            assert_eq!(state.pending_resume, None);
            assert_eq!(state.pending_preferences, None);
            assert!(state.playlist.is_kept_from_next_start());
        }
    }

    #[test]
    fn automatic_playlist_loads_preserve_removal_guard_for_local_and_url() {
        let root = tempfile::tempdir().expect("temporary history directory");
        let local = root.path().join("movie.mp4");
        fs::write(&local, b"fixture").expect("local media identity");
        for (index, source) in [
            PlaylistItem::Local(local),
            PlaylistItem::Url("https://example.test/watch/803".to_owned()),
        ]
        .into_iter()
        .enumerate()
        {
            let mut history =
                seeded_store(root.path().join(format!("history-{index}.json")), &source);
            history.remove_source_persisted(&source, true).unwrap();
            let state = Rc::new(RefCell::new(PlayerState {
                history,
                ..PlayerState::default()
            }));

            // The actual EOF/repeat call chain must preserve the removal guard, including
            // the underlying path/URL loader and remember-loaded callbacks.
            assert!(load_playlist_item(&state, source.clone(), false));
            assert!(state.borrow().history.is_source_suppressed(&source));
            state.borrow_mut().history.record_source_opened(
                &source,
                None,
                false,
                okp_core::nfo_metadata::HistoryTitleUpdate::Preserve,
            );
            assert!(state.borrow().history.search("").is_empty());

            // A user-driven playlist selection follows the same route with explicit intent.
            assert!(load_playlist_item(&state, source.clone(), true));
            assert!(!state.borrow().history.is_source_suppressed(&source));
        }
    }

    #[test]
    fn successful_trash_unloads_only_matching_playback_and_prunes_inactive_queue_item() {
        let current = PlaylistItem::Local(PathBuf::from("/media/current.mkv"));
        let trashed = PlaylistItem::Local(PathBuf::from("/media/queued.mkv"));
        let retained = PlaylistItem::Local(PathBuf::from("/media/retained.mkv"));
        let state = Rc::new(RefCell::new(PlayerState {
            current_file: match &current {
                PlaylistItem::Local(path) => Some(path.clone()),
                PlaylistItem::Url(_) => None,
            },
            playlist: test_playlist(
                vec![current.clone(), trashed.clone(), retained.clone()],
                Some(&current),
                false,
            ),
            ..PlayerState::default()
        }));

        reconcile_player_after_trash(&state, &trashed, false);
        {
            let state = state.borrow();
            assert_eq!(current_history_source(&state), Some(current.clone()));
            assert_eq!(
                state.playlist.list().items(),
                &[current.clone(), retained.clone()]
            );
        }

        reconcile_player_after_trash(&state, &current, true);
        let state = state.borrow();
        assert!(current_history_source(&state).is_none());
        assert_eq!(
            state.playlist.list().items(),
            std::slice::from_ref(&retained)
        );
        assert_eq!(state.playlist.list().current_index(), None);
    }

    /// The row of a file on its way says so, and nothing asks for the file meanwhile.
    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn a_row_says_that_its_file_moves_until_the_trash_has_answered() {
        use crate::tests::{descendants_with_class, on_gtk_thread};
        on_gtk_thread(|| {
            for refused in [true, false] {
                let root = tempfile::tempdir().unwrap();
                let path = root.path().join("film.mkv");
                fs::write(&path, b"fixture").unwrap();
                let film = PlaylistItem::Local(path.clone());
                let state = player_with(root.path(), &film);
                let toast = Rc::new(StatusToast::new());
                let window = gtk::ApplicationWindow::builder().build();
                let surface = build_empty_surface(&window, Rc::clone(&state), Rc::clone(&toast));
                window.set_child(Some(surface.widget()));
                window.present();
                surface.show_history(&window, Rc::clone(&state), Rc::clone(&toast));
                let shows = |text: &str| {
                    let page = surface.widget();
                    ["okp-history-barely-label", "okp-history-progress-label"]
                        .into_iter()
                        .flat_map(|class| descendants_with_class(page.upcast_ref(), class))
                        .filter_map(|label| label.downcast::<gtk::Label>().ok())
                        .any(|label| label.text() == text)
                };
                let rows =
                    || descendants_with_class(surface.widget().upcast_ref(), "okp-history-row");
                let refresh = || {
                    surface.mark_stale();
                    surface.refresh_when_stale(&window, &state, Rc::clone(&toast));
                };
                assert!(!rows().is_empty() && !shows(MOVING_TO_TRASH));

                let context = glib::MainContext::default();
                let (trash, answer, asked) = slow_trash();
                glib::spawn_future_local(apply_confirmed_trash(
                    surface.clone(),
                    Rc::clone(&state),
                    Rc::clone(&toast),
                    film.clone(),
                    trash,
                ));
                until(&context, "the trash is asked", || {
                    asked.load(Ordering::SeqCst) == 1
                });
                assert_eq!(toast.label.text(), MOVING_TO_TRASH);
                refresh();
                assert!(shows(MOVING_TO_TRASH));

                // The file may be gone from the disk before the system has answered.
                let aside = root.path().join("aside");
                fs::rename(&path, &aside).unwrap();
                refresh();
                assert!(shows(MOVING_TO_TRASH) && !shows("Missing"));
                crate::tests::settle_main_loop(20);
                assert!(shows(MOVING_TO_TRASH) && !shows("Missing"));
                fs::rename(&aside, &path).unwrap();

                // Its row opens nothing, and does not ask the disk whether it is there.
                rows()[0]
                    .downcast_ref::<gtk::Button>()
                    .unwrap()
                    .emit_clicked();
                assert_eq!(toast.label.text(), ALREADY_MOVING_TO_TRASH);
                assert!(state.borrow().current_file.is_none());
                toast.show("");

                // Asked for once more: there is no second question.
                let question = || {
                    gtk::Window::list_toplevels()
                        .into_iter()
                        .filter_map(|window| window.downcast::<gtk::Window>().ok())
                        .any(|asks| asks.transient_for().as_ref() == Some(window.upcast_ref()))
                };
                open_move_to_trash_dialog(
                    surface.clone(),
                    &window,
                    Rc::clone(&state),
                    Rc::clone(&toast),
                    film.clone(),
                );
                assert!(!question());
                assert_eq!(toast.label.text(), ALREADY_MOVING_TO_TRASH);

                if refused {
                    drop(answer);
                    until(&context, "the refusal", || {
                        toast.label.text().starts_with("Could not move file")
                    });
                    refresh();
                    crate::tests::settle_main_loop(20);
                    assert!(!shows(MOVING_TO_TRASH) && !shows("Missing"));
                    assert!(!rows().is_empty());
                } else {
                    answer.send(Ok(())).unwrap();
                    until(&context, "the answer", || {
                        toast.label.text() == moved_to_trash_notice(true)
                    });
                    refresh();
                    assert!(rows().is_empty());
                }
                window.destroy();
            }
        });
    }

    #[test]
    fn a_film_that_reaches_the_trash_as_the_player_closes_leaves_the_rest_for_the_next_start() {
        for (moved, comes_back) in [(Ok(()), false), (Err("refused".to_owned()), true)] {
            let root = tempfile::tempdir().unwrap();
            let [path, plays] = ["film.mkv", "plays.mkv"].map(|name| root.path().join(name));
            fs::write(&path, b"fixture").unwrap();
            fs::write(&plays, b"fixture").unwrap();
            let film = PlaylistItem::Local(path);
            let state = player_with(root.path(), &film);
            {
                let mut state = state.borrow_mut();
                state
                    .queue_resume
                    .launch(Some(root.path()), false, false, true);
                state.queue_resume.player_ready();
                let front = PlaylistItem::Local(plays.clone());
                state.playlist =
                    test_playlist(vec![front.clone(), film.clone()], Some(&front), false);
                state.current_file = Some(plays);
                state.media_load_state = network_media::MediaLoadState::Playing;
                state.queue_resume.restoring(front, 30.0);
            }
            let context = glib::MainContext::new();
            let (trash, answer, asked) = slow_trash();
            let result = begin(&context, &state, &film, trash);
            until(&context, "the trash is asked", || {
                asked.load(Ordering::SeqCst) == 1
            });
            let grace = Duration::from_secs(20);
            let writer = crate::queue_resume::save_queue_for_next_start(&state, grace);
            writer.expect("the queue is saved").join().unwrap();
            let finish_writes = finish_trash(&state).expect("a file is on its way");
            answer.send(moved).unwrap();
            until(&context, "the answer", || result.borrow().is_some());
            // The rest comes back either way.
            let rows = || {
                let saved = okp_core::queue_resume::take(root.path()).unwrap();
                saved.map(|queue| queue.entries.len())
            };
            let left = if comes_back { 2 } else { 1 };
            finish_writes.join().unwrap();
            assert_eq!(rows(), Some(left));
        }
    }

    /// Says whether a file is there when the test sends it.
    pub(crate) struct SilentDisk(pub(crate) Mutex<mpsc::Receiver<Option<bool>>>);

    impl okp_session::playlist::FolderReader for SilentDisk {
        fn read_dir(&self, _: &Path) -> std::io::Result<Box<dyn Iterator<Item = PathBuf> + '_>> {
            Err(std::io::ErrorKind::NotFound.into())
        }

        fn is_dir(&self, _: &Path) -> bool {
            false
        }

        fn read_to_string(&self, _: &Path) -> std::io::Result<String> {
            Err(std::io::ErrorKind::NotFound.into())
        }

        fn file_is_there(&self, _: &Path) -> Option<bool> {
            let answers = self.0.lock().unwrap();
            answers
                .recv_timeout(Duration::from_secs(60))
                .unwrap_or(None)
        }
    }

    const FILM: &str = "/media/share/film.mkv";
    const OTHER: &str = "/media/share/other.mkv";

    /// "other" plays, and "film" is clicked in History on a disk that is silent.
    fn clicked(
        before: impl FnOnce(&Rc<RefCell<PlayerState>>),
    ) -> (
        tempfile::TempDir,
        Rc<RefCell<PlayerState>>,
        mpsc::Sender<Option<bool>>,
    ) {
        let (root, state, disk, _) = clicked_and_told(before);
        (root, state, disk)
    }

    /// [`clicked`], and whether the viewer was told of the wait already: the click itself takes
    /// over a second on a machine that is busy enough.
    fn clicked_and_told(
        before: impl FnOnce(&Rc<RefCell<PlayerState>>),
    ) -> (
        tempfile::TempDir,
        Rc<RefCell<PlayerState>>,
        mpsc::Sender<Option<bool>>,
        bool,
    ) {
        let root = tempfile::tempdir().unwrap();
        let film = PlaylistItem::Local(FILM.into());
        let state = player_with(root.path(), &film);
        let (disk, answers) = mpsc::channel();
        state.borrow_mut().playlist = SessionPlaylist::with_reader(
            Arc::new(|| {}),
            Arc::new(SilentDisk(Mutex::new(answers))),
        );
        load_media_path(&state, OTHER.into());
        crate::playlist_ops::settle_playlist(&state);
        before(&state);
        let chosen = state.borrow().last_choice.last();
        let asked = Instant::now();
        let answer = open_history_source(&state, film);
        assert!(!answer.played);
        if let Some(notice) = answer.toast {
            assert_eq!(notice, crate::playlist_ops::WAITING_FOR_DISK_NOTICE);
            assert!(asked.elapsed() >= Duration::from_secs(1), "told at once");
        }
        assert!(
            state.borrow().last_choice.has_later_than(chosen),
            "it is a choice"
        );
        assert_eq!(playing(&state), OTHER, "it plays on");
        (root, state, disk, answer.toast.is_some())
    }

    fn playing(state: &Rc<RefCell<PlayerState>>) -> String {
        let state = state.borrow();
        let file = state.current_file.as_ref();
        file.map_or_else(String::new, |file| file.display().to_string())
    }

    #[test]
    fn a_click_on_a_film_of_a_silent_disk_leaves_the_window_alone_and_opens_it_later() {
        let (_root, state, disk, mut told) = clicked_and_told(|_| {});
        let deadline = Instant::now() + Duration::from_secs(20);
        while !told {
            assert!(Instant::now() < deadline, "nobody says why nothing opens");
            thread::sleep(Duration::from_millis(5));
            let toast = crate::playlist_ops::poll_playlist(&state).toast;
            told = toast == Some(crate::playlist_ops::WAITING_FOR_DISK_NOTICE);
        }
        assert_eq!(crate::playlist_ops::poll_playlist(&state).toast, None);
        let click = state.borrow().last_choice.last();
        let shown = state.borrow().player_open_serial;
        disk.send(Some(true)).unwrap();
        assert_eq!(crate::playlist_ops::settle_playlist(&state), None);
        assert_eq!(playing(&state), FILM);
        let state = state.borrow();
        assert_ne!(state.player_open_serial, shown, "it comes to the front");
        assert!(state.last_choice.is_last(click), "the choice was the click");
        assert!(state.history.records(&PlaylistItem::Local(FILM.into())));
    }

    #[test]
    fn a_film_that_is_gone_is_said_to_be_gone_and_an_error_of_the_disk_is_not_that() {
        let (_root, state, disk) = clicked(|_| {});
        disk.send(Some(false)).unwrap();
        let toast = crate::playlist_ops::settle_playlist(&state);
        assert_eq!(toast, Some(MISSING_HISTORY_FILE_NOTICE));
        assert_eq!(playing(&state), OTHER);

        let (_root, state, disk) = clicked(|_| {});
        disk.send(None).unwrap();
        let toast = crate::playlist_ops::settle_playlist(&state);
        assert_ne!(toast, Some(MISSING_HISTORY_FILE_NOTICE));
        assert_eq!(playing(&state), FILM);
    }

    #[test]
    fn a_later_action_wins_over_a_film_whose_disk_answers_late() {
        let film = PlaylistItem::Local(FILM.into());
        type Act<'a> = &'a dyn Fn(&Rc<RefCell<PlayerState>>);
        let third: Act = &|state| load_media_path(state, "/media/share/third.mkv".into());
        let removed: Act = &|state| {
            assert!(
                forget_history_source(&mut state.borrow_mut(), &film)
                    .unwrap()
                    .removed
            );
        };
        let cleared: Act = &|state| {
            clear_history_state(&mut state.borrow_mut()).unwrap();
        };
        let library: Act = &|state| {
            crate::playlist_ops::choose(state);
        };
        let closed: Act = &|state| crate::playlist_ops::clear_loaded_media_state(state);
        for (what, act, plays) in [
            ("another file", third, "/media/share/third.mkv"),
            ("its row removed", removed, OTHER),
            ("History cleared", cleared, OTHER),
            ("a film of the library", library, OTHER),
            ("closed", closed, ""),
        ] {
            let (_root, state, disk) = clicked(|_| {});
            act(&state);
            assert!(!state.borrow().playlist.is_opening(), "{what}");
            disk.send(Some(true)).unwrap();
            thread::sleep(Duration::from_millis(50));
            crate::playlist_ops::settle_playlist(&state);
            assert_eq!(playing(&state), plays, "{what}");
            if what == "its row removed" {
                let state = state.borrow();
                assert!(
                    state.playlist.for_next_start().is_some(),
                    "it held no such row"
                );
            }
        }
    }

    #[test]
    fn a_film_on_its_way_to_the_trash_does_not_open_when_its_disk_answers() {
        let (_root, state, disk) = clicked(|_| {});
        let context = glib::MainContext::new();
        let (trash, answer, asked) = slow_trash();
        let result = begin(&context, &state, &PlaylistItem::Local(FILM.into()), trash);
        until(&context, "it is on its way", || {
            asked.load(Ordering::SeqCst) == 1
        });
        disk.send(Some(true)).unwrap();
        thread::sleep(Duration::from_millis(50));
        assert_eq!(crate::playlist_ops::settle_playlist(&state), None);
        assert_eq!(playing(&state), OTHER);
        answer.send(Ok(())).unwrap();
        until(&context, "the answer", || result.borrow().is_some());
        assert_eq!(playing(&state), OTHER);
    }

    const LIBRARY_FILM: &str = "okpjellyfin://fixture/Film.video";

    #[test]
    fn retry_of_a_library_film_wins_over_a_film_chosen_before_it() {
        let (_root, state, disk) = clicked(|_| {});
        state.borrow_mut().retry_load_source =
            Some(network_media::LoadFailureSource::url(LIBRARY_FILM));
        crate::playlist_ops::retry_failed_media(&state);
        assert!(state.borrow().playlist.looks_for().is_none());
        disk.send(Some(true)).unwrap();
        thread::sleep(Duration::from_millis(50));
        crate::playlist_ops::settle_playlist(&state);
        assert_ne!(playing(&state), FILM);
    }

    #[test]
    fn a_film_still_opens_when_the_library_takes_away_what_played() {
        let (_root, state, disk) = clicked(|_| {});
        {
            let mut state = state.borrow_mut();
            state.current_file = None;
            state.current_url = Some(LIBRARY_FILM.to_owned());
        }
        crate::music_lane::retire_jellyfin(&state);
        assert!(!has_loaded_media(&state));
        disk.send(Some(true)).unwrap();
        crate::playlist_ops::settle_playlist(&state);
        assert_eq!(playing(&state), FILM);
    }

    #[test]
    fn what_the_disk_says_at_the_end_of_a_film_is_still_said() {
        let (_root, state, disk) = clicked(|_| {});
        disk.send(Some(false)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        // Only the end of the film polls here.
        while state.borrow().playlist.looks_for().is_some() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(2));
            crate::playlist_ops::advance_playlist_on_eof(&state);
        }
        let toast = crate::playlist_ops::poll_playlist(&state).toast;
        assert_eq!(toast, Some(MISSING_HISTORY_FILE_NOTICE));
    }

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn close_in_an_empty_player_gives_up_a_film_whose_disk_is_silent() {
        crate::tests::on_gtk_thread(|| {
            let (_root, state, disk) = clicked(|_| {});
            state.borrow_mut().current_file = None;
            let toast = StatusToast::new();
            assert!(crate::playback::close_current_media(&state, &toast));
            assert!(!crate::playback::close_current_media(&state, &toast));
            disk.send(Some(true)).unwrap();
            thread::sleep(Duration::from_millis(50));
            crate::playlist_ops::settle_playlist(&state);
            assert_eq!(playing(&state), "");
        });
    }

    /// #1664: unlike that film, a folder is read and not looked for.
    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn close_in_an_empty_player_gives_up_a_folder_that_is_being_read() {
        crate::tests::on_gtk_thread(|| {
            let root = tempfile::tempdir().unwrap();
            let state = player_with(root.path(), &PlaylistItem::Local(FILM.into()));
            let films = root.path().join("films");
            fs::create_dir(&films).unwrap();
            fs::write(films.join("film.mkv"), b"fixture").unwrap();
            assert!(!has_loaded_media(&state));
            assert!(crate::load_selected_local_paths(&state, vec![films]));
            assert!(state.borrow().playlist.is_opening());
            assert!(state.borrow().playlist.looks_for().is_none());
            let toast = StatusToast::new();
            assert!(crate::playback::close_current_media(&state, &toast));
            assert_eq!(toast.label.text(), "No longer waiting for the disk");
            crate::playlist_ops::settle_playlist(&state);
            assert_eq!(playing(&state), "");
            assert!(!crate::playback::close_current_media(&state, &toast));
        });
    }

    #[test]
    fn a_film_clicked_in_a_private_session_stays_private_when_it_opens_after_it() {
        let private = |state: &Rc<RefCell<PlayerState>>, on: bool| {
            crate::playback::set_private_session(&mut state.borrow_mut(), on);
        };
        let (_root, state, disk) = clicked(|state| private(state, true));
        private(&state, false);
        disk.send(Some(true)).unwrap();
        crate::playlist_ops::settle_playlist(&state);
        assert_eq!(playing(&state), FILM);
        let state = state.borrow();
        assert!(crate::playlist_ops::names_nothing(&state));
        assert!(!state.history.records(&PlaylistItem::Local(FILM.into())));
        assert!(state.playlist.for_next_start().is_none());
    }

    /// The folder may have been read before the film was gone from it.
    #[test]
    fn a_folder_that_was_read_before_the_film_left_opens_without_it() {
        let root = tempfile::tempdir().unwrap();
        let [path, next] = ["1.mkv", "2.mkv"].map(|name| root.path().join(name));
        fs::write(&path, b"fixture").unwrap();
        fs::write(&next, b"fixture").unwrap();
        let film = PlaylistItem::Local(path.clone());
        let state = player_with(root.path(), &film);
        {
            let mut state = state.borrow_mut();
            state.current_file = Some(path);
            state.playlist = test_playlist(vec![film.clone()], Some(&film), false);
            let folder = PlaylistItem::Local(root.path().to_owned());
            state.playlist.open(&[folder], Vec::new());
            assert!(state.playlist.is_opening());
        }
        // The file is there for the whole test, so the read sees it whenever it looks.
        reconcile_player_after_trash(&state, &film, true);
        let deadline = Instant::now() + Duration::from_secs(20);
        let opened = loop {
            assert!(Instant::now() < deadline, "the folder never opened");
            let steps = state.borrow_mut().playlist.poll(None);
            if let Some(okp_session::playlist::Background::Open(open)) = steps.into_iter().next() {
                break open;
            }
            thread::sleep(Duration::from_millis(2));
        };
        assert_eq!(opened.item(), &PlaylistItem::Local(next));
        let mut state = state.borrow_mut();
        state
            .playlist
            .opened(opened, okp_session::playlist::OpenOutcome::Opened);
        assert!(!state.playlist.list().items().contains(&film));
    }

    /// The page of the last start waits while a folder is read over it, and the player closes.
    #[test]
    fn a_waiting_queue_under_a_folder_that_is_read_goes_only_with_its_own_file() {
        use okp_core::{media_lanes::MediaLane, playlist::Playlist};
        for own in [true, false] {
            let root = tempfile::tempdir().unwrap();
            let film = root.path().join("film.mkv");
            fs::write(&film, b"fixture").unwrap();
            let page = PlaylistItem::Url("https://www.youtube.com/watch?v=SameVideo01".to_owned());
            let film = PlaylistItem::Local(film);
            let list = Playlist::from_items(vec![page.clone(), film.clone()], Some(&page), false);
            let start = |side: &mut okp_core::queue_handoff::ShellQueueResume| {
                side.launch(Some(root.path()), false, false, true);
                side.player_ready();
            };
            let mut last = okp_core::queue_handoff::ShellQueueResume::default();
            start(&mut last);
            last.wait(page.clone(), 30.0);
            let front = okp_core::queue_handoff::FrontQueue {
                playlist: Some(&list),
                lane: MediaLane::Video,
                source: None,
                position: None,
                private_session: false,
                resume_enabled: true,
            };
            let grace = Duration::from_secs(20);
            let writer = last.quit(&front, grace).expect("the page is saved");
            writer.join().unwrap();

            let state = player_with(root.path(), &film);
            let mut player = state.borrow_mut();
            start(&mut player.queue_resume);
            while player.queue_resume.take().is_none() {
                assert!(player.queue_resume.is_reading(), "it did not come back");
                thread::sleep(Duration::from_millis(2));
            }
            player.queue_resume.wait(page.clone(), 30.0);
            player.playlist = list.into();
            let folder = PlaylistItem::Local(root.path().to_owned());
            player.playlist.open(&[folder], Vec::new());
            assert!(player.playlist.is_opening());
            drop(player);
            assert!(crate::queue_resume::save_queue_for_next_start(&state, grace).is_none());

            let gone = if own {
                film
            } else {
                PlaylistItem::Local(root.path().join("other.mkv"))
            };
            crate::queue_resume::forget_source(&mut state.borrow_mut(), &gone);
            let left = okp_core::queue_resume::latest(root.path()).is_some();
            assert_eq!(left, !own);
        }
    }

    /// #1652: the folder of a film was still being read when a song parked it.
    #[test]
    fn a_folder_read_under_a_song_does_not_bring_a_file_back() {
        let root = tempfile::tempdir().unwrap();
        let [plays, gone, other] = ["1.mkv", "2.mkv", "3.mkv"].map(|name| {
            let path = root.path().join(name);
            fs::write(&path, b"fixture").unwrap();
            path
        });
        let film = PlaylistItem::Local(plays.clone());
        let state = player_with(root.path(), &film);
        let opened = state
            .borrow_mut()
            .playlist
            .open(std::slice::from_ref(&film), Vec::new());
        let okp_session::playlist::Opening::Play(open) = opened else {
            panic!("one film plays at once");
        };
        let mut player = state.borrow_mut();
        let outcome = okp_session::playlist::OpenOutcome::Opened;
        player.playlist.opened(open, outcome);
        assert!(player.playlist.is_reading());
        player.current_file = Some(plays);
        player.lanes.set_loaded(true);
        let song = PlaylistItem::Local(root.path().join("song.flac"));
        crate::music_lane::park_for(&mut player, &song);
        let gone = PlaylistItem::Local(gone);
        crate::queue_resume::drop_file(&mut player, &gone);

        let parked = player.lanes.parked_mut().expect("the film is parked");
        let deadline = Instant::now() + Duration::from_secs(20);
        while parked.queue.is_reading() {
            assert!(Instant::now() < deadline, "the folder was never read");
            parked.queue.poll(None);
            thread::sleep(Duration::from_millis(2));
        }
        let left = [film, PlaylistItem::Local(other)];
        assert_eq!(parked.queue.list().items(), left);
    }

    /// #1652: a folder nobody waits for any more cost the title that waited under the song.
    #[test]
    fn a_waiting_queue_parked_while_a_folder_is_read_comes_back() {
        let root = tempfile::tempdir().unwrap();
        let page = PlaylistItem::Url("https://www.youtube.com/watch?v=SameVideo01".to_owned());
        let state = player_with(root.path(), &page);
        {
            let mut player = state.borrow_mut();
            let side = &mut player.queue_resume;
            side.launch(Some(root.path()), false, false, true);
            side.player_ready();
            side.wait(page.clone(), 30.0);
            player.current_url = Some("https://www.youtube.com/watch?v=SameVideo01".to_owned());
            player.playlist = test_playlist(vec![page.clone()], Some(&page), false);
            let folder = PlaylistItem::Local(root.path().to_owned());
            player.playlist.open(&[folder], Vec::new());
            assert!(player.playlist.is_opening());
            player.lanes.set_loaded(true);
            let song = PlaylistItem::Local(root.path().join("song.flac"));
            crate::music_lane::park_for(&mut player, &song);
            player.playlist = test_playlist(vec![song.clone()], Some(&song), false);
        }
        let grace = Duration::from_secs(20);
        let writer = crate::queue_resume::save_queue_for_next_start(&state, grace);
        writer.expect("a queue is saved").join().unwrap();
        let slot = okp_core::queue_resume::latest(root.path());
        assert_eq!(slot, Some(okp_core::queue_resume::Slot::YouTube));
    }

    /// The song that goes was never in the queue that waits under it.
    #[test]
    fn a_song_that_reaches_the_trash_as_the_player_closes_leaves_the_waiting_queue() {
        use okp_core::media_lanes::{MediaLane, ParkedLane};
        let root = tempfile::tempdir().unwrap();
        let song = PlaylistItem::Local(root.path().join("song.flac"));
        let page = PlaylistItem::Url("https://www.youtube.com/watch?v=SameVideo01".to_owned());
        let list = okp_core::playlist::Playlist::from_items(vec![page.clone()], Some(&page), false);
        let start = |side: &mut okp_core::queue_handoff::ShellQueueResume| {
            side.launch(Some(root.path()), false, false, true);
            side.player_ready();
        };
        // The last start was closed in the page.
        let mut last = okp_core::queue_handoff::ShellQueueResume::default();
        start(&mut last);
        last.wait(page.clone(), 30.0);
        let front = okp_core::queue_handoff::FrontQueue {
            playlist: Some(&list),
            lane: MediaLane::Video,
            source: None,
            position: None,
            private_session: false,
            resume_enabled: true,
        };
        let writer = last.quit(&front, Duration::from_secs(20));
        writer.expect("the page is saved").join().unwrap();

        let state = player_with(root.path(), &song);
        {
            let mut state = state.borrow_mut();
            let side = &mut state.queue_resume;
            start(side);
            while side.take().is_none() {
                assert!(side.is_reading(), "the page did not come back");
                thread::sleep(Duration::from_millis(2));
            }
            // It waits for Play, and the song was played over it.
            side.wait(page.clone(), 30.0);
            side.set_aside();
            state.lanes.started(
                MediaLane::Music,
                Some(ParkedLane {
                    lane: MediaLane::Video,
                    queue: test_playlist(vec![page.clone()], Some(&page), false),
                    position: 30.0,
                    arrived: false,
                    private: false,
                    paused: true,
                    title: "page".to_owned(),
                }),
            );
            state.playlist = test_playlist(vec![song.clone()], Some(&song), false);
        }
        let context = glib::MainContext::new();
        let (trash, answer, asked) = slow_trash();
        let result = begin(&context, &state, &song, trash);
        until(&context, "the trash is asked", || {
            asked.load(Ordering::SeqCst) == 1
        });
        let grace = Duration::from_secs(20);
        let writer = crate::queue_resume::save_queue_for_next_start(&state, grace);
        writer.expect("the queue is saved").join().unwrap();
        let saved = || okp_core::queue_resume::latest(root.path());
        let written = saved();
        assert!(written.is_some());
        answer.send(Ok(())).unwrap();
        until(&context, "the answer", || result.borrow().is_some());
        assert_eq!(saved(), written, "the queue that waits is gone");
    }

    /// #1652: one file in the Trash cost the whole of Up Next at the next start.
    #[test]
    fn a_queue_that_lost_a_file_to_the_trash_comes_back_with_the_others() {
        let film = |name: &str| PlaylistItem::Local(PathBuf::from("/media").join(name));
        let (plays, gone, other) = (film("plays.mkv"), film("gone.mkv"), film("other.mkv"));
        let root = tempfile::tempdir().unwrap();
        let state = player_with(root.path(), &gone);
        let rows = vec![plays.clone(), gone.clone(), other.clone()];
        state.borrow_mut().playlist = test_playlist(rows, Some(&plays), false);
        let context = glib::MainContext::new();
        let (trash, answer, _) = slow_trash();
        let result = begin(&context, &state, &gone, trash);
        answer.send(Ok(())).unwrap();
        until(&context, "the answer", || result.borrow().is_some());
        let mut state = state.borrow_mut();
        let list = state.playlist.for_next_start().expect("it comes back");
        assert_eq!(list.items(), [plays, other.clone()]);
        // What the viewer removes from History still takes its queue along.
        crate::queue_resume::forget_source(&mut state, &other);
        assert!(state.playlist.for_next_start().is_none());
    }

    /// The saved queue of the last start was not shown yet, or the folder of the open film is being
    /// read. Neither says that it holds the file.
    #[test]
    fn a_file_in_the_trash_costs_no_queue_that_is_still_being_read() {
        let root = tempfile::tempdir().unwrap();
        let [gone, plays, next] = ["1.mkv", "2.mkv", "3.mkv"].map(|name| {
            let path = root.path().join(name);
            fs::write(&path, b"fixture").unwrap();
            PlaylistItem::Local(path)
        });
        let profile = root.path().join("profile");
        let rows = vec![gone.clone(), plays.clone(), next.clone()];
        let list = okp_core::playlist::Playlist::from_items(rows, Some(&plays), false);
        let saved = okp_core::queue_resume::ResumeQueue::capture(&list, 30.0).unwrap();
        let context = glib::MainContext::new();
        let trashed = |state: &Rc<RefCell<PlayerState>>| {
            let (trash, answer, _) = slow_trash();
            let result = begin(&context, state, &gone, trash);
            answer.send(Ok(())).unwrap();
            until(&context, "the answer", || result.borrow().is_some());
        };

        okp_core::queue_resume::save(&profile, &saved).unwrap();
        let state = player_with(root.path(), &gone);
        let launch = |player: &mut PlayerState| {
            let queue = &mut player.queue_resume;
            queue.launch(Some(&profile), false, false, true);
        };
        launch(&mut state.borrow_mut());
        trashed(&state);
        let left = okp_core::queue_resume::take(&profile).unwrap();
        assert_eq!(left.expect("the others").entries, saved.entries[1..]);

        let state = player_with(root.path(), &gone);
        {
            let mut state = state.borrow_mut();
            let PlaylistItem::Local(file) = &plays else {
                unreachable!()
            };
            state.current_file = Some(file.clone());
            let opened = okp_session::playlist::OpenOutcome::Opened;
            state.playlist.followed_open(plays.clone(), opened);
            assert!(state.playlist.is_reading());
        }
        trashed(&state);
        crate::playlist_ops::settle_playlist(&state);
        let state = state.borrow();
        let list = state.playlist.for_next_start().expect("it comes back");
        assert_eq!(list.items(), [plays.clone(), next]);
    }

    #[test]
    fn a_folder_opened_while_the_film_moves_plays_after_it() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("folder");
        fs::create_dir(&folder).unwrap();
        let first = folder.join("a.mkv");
        fs::write(&first, b"fixture").unwrap();
        fs::write(folder.join("b.mkv"), b"fixture").unwrap();
        let path = root.path().join("film.mkv");
        let film = PlaylistItem::Local(path.clone());
        let state = player_with(root.path(), &film);
        {
            let mut state = state.borrow_mut();
            state.current_file = Some(path);
            state.playlist = test_playlist(vec![film.clone()], Some(&film), false);
            let opening = state
                .playlist
                .open(&[PlaylistItem::Local(folder)], Vec::new());
            assert!(matches!(opening, okp_session::playlist::Opening::Reading));
        }
        reconcile_player_after_trash(&state, &film, true);
        assert!(current_history_source(&state.borrow()).is_none());
        let deadline = Instant::now() + Duration::from_secs(20);
        let plays = loop {
            assert!(Instant::now() < deadline, "the folder never opened");
            let mut steps = state.borrow_mut().playlist.poll(None).into_iter();
            if let Some(step) = steps.next() {
                break step;
            }
            thread::sleep(Duration::from_millis(2));
        };
        let okp_session::playlist::Background::Open(open) = plays else {
            panic!("the folder was not opened");
        };
        assert_eq!(open.item(), &PlaylistItem::Local(first));
    }

    #[test]
    fn a_film_set_aside_behind_a_song_leaves_with_its_file() {
        let film = PlaylistItem::Local(PathBuf::from("/media/film.mkv"));
        let next = PlaylistItem::Local(PathBuf::from("/media/next.mkv"));
        use okp_core::media_lanes::{MediaLane, ParkedLane};
        for (private, place) in [(false, 2700.0), (true, 0.0)] {
            let player = Rc::new(RefCell::new(PlayerState::default()));
            player.borrow_mut().history.record_source_with_title(
                &next,
                2700.0,
                5400.0,
                false,
                false,
                okp_core::nfo_metadata::HistoryTitleUpdate::Preserve,
            );
            player.borrow_mut().private_session = private;
            let queue = test_playlist(vec![film.clone(), next.clone()], Some(&film), false);
            player.borrow_mut().lanes.started(
                MediaLane::Music,
                Some(ParkedLane {
                    lane: MediaLane::Video,
                    queue,
                    position: 30.0,
                    arrived: true,
                    private: false,
                    paused: false,
                    title: "film".to_owned(),
                }),
            );
            reconcile_player_after_trash(&player, &film, false);
            let state = player.borrow();
            let parked = state.lanes.parked().expect("the rest of the queue stays");
            assert_eq!(parked.queue.list().items(), std::slice::from_ref(&next));
            assert_eq!(parked.queue.list().current(), Some(&next));
            // Its own place, and not the one of the film that left.
            assert_eq!(parked.position, place);
            // It never was there, so the place goes with the history it came from.
            drop(state);
            crate::queue_resume::forget_places(&mut player.borrow_mut());
            let state = player.borrow();
            assert_eq!(state.lanes.parked().unwrap().position, 0.0);
        }
    }

    /// The task bar and the window list show the title, also after a private session.
    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn the_question_about_the_trash_names_the_file_only_inside_the_window() {
        use crate::tests::{descendants_with_class, on_gtk_thread, settle_main_loop};
        on_gtk_thread(|| {
            const FILM: &str = "a film nobody should see.mkv";
            let state = Rc::new(RefCell::new(PlayerState::default()));
            let toast = Rc::new(StatusToast::new());
            let parent = gtk::ApplicationWindow::builder().build();
            let surface = build_empty_surface(&parent, Rc::clone(&state), Rc::clone(&toast));
            parent.set_child(Some(surface.widget()));
            parent.present();
            let film = PlaylistItem::Local(PathBuf::from("/media").join(FILM));
            open_move_to_trash_dialog(surface, &parent, state, toast, film);
            settle_main_loop(20);

            let question = gtk::Window::list_toplevels()
                .into_iter()
                .filter_map(|window| window.downcast::<gtk::Window>().ok())
                .find(|window| {
                    window.is_visible()
                        && window.transient_for().as_ref() == Some(parent.upcast_ref())
                })
                .expect("the question is on screen");
            assert_eq!(question.title().as_deref(), Some("Move to Trash?"));
            let shown = descendants_with_class(question.upcast_ref(), "okp-command-dialog-title");
            let shown = shown[0].downcast_ref::<gtk::Label>().unwrap().text();
            assert!(shown.contains(FILM), "which file is not said: {shown}");
            question.destroy();
            parent.destroy();
        });
    }
}
