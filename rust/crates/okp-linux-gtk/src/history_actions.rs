use super::*;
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

/// Execute the confirmed operation in its irreversible order: native Trash first, History
/// persistence second. A native failure changes no History state. A History save failure after
/// Trash is necessarily partial and remains distinguishable so the UI never claims full success.
pub(crate) fn move_history_source_to_trash(
    history: &mut history::HistoryStore,
    source: &PlaylistItem,
    current_source: Option<&PlaylistItem>,
    confirmed: bool,
    trash: &impl NativeTrash,
) -> TrashHistoryResult {
    if !confirmed {
        return TrashHistoryResult::Cancelled;
    }
    let PlaylistItem::Local(path) = source else {
        return TrashHistoryResult::NotLocal;
    };

    if let Err(error) = trash.move_to_trash(path) {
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

/// Remove `source` from History together with its poster and its place in a saved queue.
fn forget_history_source(state: &mut PlayerState, source: &PlaylistItem) -> std::io::Result<bool> {
    let active = current_history_source(state).as_ref() == Some(source);
    let removed = state.history.remove_source_persisted(source, active)?;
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
    Ok(removed)
}

pub(crate) fn remove_history_source(
    surface: &EmptySurface,
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &Rc<StatusToast>,
    source: &PlaylistItem,
) {
    let outcome = forget_history_source(&mut state.borrow_mut(), source);

    match outcome {
        Ok(true) => {
            surface.mark_stale();
            if let Some(window) = surface
                .widget()
                .root()
                .and_downcast::<gtk::ApplicationWindow>()
            {
                surface.refresh(&window, state, Rc::clone(status_toast));
            }
            status_toast.show("Removed from history");
        }
        Ok(false) => {
            // Nothing changed now: the page still listed what was already gone.
            surface.mark_stale();
            status_toast.show("Already removed from history");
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
            ));
        }
        dialog.close();
    });
    dialog.present();
}

/// Move `source` to the Trash and drop its poster and its place in a saved queue. `look` names
/// the posters while the file is still there. The file may be on a volume that does not answer,
/// so a thread asks for it and the window does not wait.
async fn trash_history_source(
    state: &RefCell<PlayerState>,
    source: &PlaylistItem,
    look: impl FnOnce(&Path) -> Vec<String> + Send + 'static,
    trash: &impl NativeTrash,
) -> TrashHistoryResult {
    let PlaylistItem::Local(path) = source else {
        return TrashHistoryResult::NotLocal;
    };
    // Confirmed again while its volume wakes up: the first one says how it ended.
    if !state.borrow_mut().trashing.insert(path.clone()) {
        return TrashHistoryResult::Cancelled;
    }
    let asked = path.clone();
    // Without names the poster stays until History is cleared, as for a file already gone.
    let (posters, pictures) = gtk::gio::spawn_blocking(move || {
        let pictures = crate::thumbnails::media_fingerprint(&asked);
        (look(&asked), pictures)
    })
    .await
    .unwrap_or_default();

    let mut state = state.borrow_mut();
    state.trashing.remove(path);
    let current = current_history_source(&state);
    let result =
        move_history_source_to_trash(&mut state.history, source, current.as_ref(), true, trash);
    if matches!(
        result,
        TrashHistoryResult::Moved { .. } | TrashHistoryResult::MovedButHistorySaveFailed { .. }
    ) {
        crate::playlist_ops::keep_pictures_with_history(&mut state); // none from here on
        if let Some(cache_dir) = url_posters(&mut state).cache_dir() {
            crate::thumbnails::forget_posters(cache_dir, &posters);
            crate::thumbnails::forget_media_pictures(cache_dir, &pictures);
        }
        crate::queue_resume::forget_source(&mut state, source);
    }
    result
}

async fn apply_confirmed_trash(
    surface: EmptySurface,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    source: PlaylistItem,
) {
    let look = crate::thumbnails::local_poster_keys;
    let result = trash_history_source(&state, &source, look, &GioNativeTrash).await;
    match result {
        TrashHistoryResult::Moved {
            unload_current,
            history_removed,
        } => {
            reconcile_player_after_trash(&state, &source, unload_current);
            // A removed entry comes back as the history's `changed` event; a file that left
            // for the Trash without one is shown missing on the next rebuild.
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
            status_toast.show("Could not move file to Trash; check file permissions");
        }
        TrashHistoryResult::Cancelled => {}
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
    crate::queue_resume::drop_from_put_away(&mut state.borrow_mut(), source);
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
        state
            .borrow_mut()
            .playlist
            .remove_unavailable_source(source);
        retire_loaded_media(state);
        return;
    }

    state
        .borrow_mut()
        .playlist
        .remove_unavailable_source(source);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct FakeTrash<'a> {
        calls: &'a Cell<usize>,
        result: Result<(), &'static str>,
    }

    impl NativeTrash for FakeTrash<'_> {
        fn move_to_trash(&self, _path: &Path) -> Result<(), String> {
            self.calls.set(self.calls.get() + 1);
            self.result.map_err(str::to_owned)
        }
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
    fn cancellation_and_native_failure_leave_history_unchanged() {
        let root = tempfile::tempdir().expect("temporary history directory");
        let source = PlaylistItem::Local(root.path().join("movie.mkv"));
        let mut history = seeded_store(root.path().join("history.json"), &source);
        let calls = Cell::new(0);
        let successful = FakeTrash {
            calls: &calls,
            result: Ok(()),
        };

        assert_eq!(
            move_history_source_to_trash(&mut history, &source, None, false, &successful),
            TrashHistoryResult::Cancelled
        );
        assert_eq!(calls.get(), 0);
        assert_eq!(history.search("").len(), 1);

        let failing = FakeTrash {
            calls: &calls,
            result: Err("trash unavailable"),
        };
        assert_eq!(
            move_history_source_to_trash(&mut history, &source, None, true, &failing),
            TrashHistoryResult::TrashFailed("trash unavailable".to_owned())
        );
        assert_eq!(calls.get(), 1);
        assert_eq!(history.search("").len(), 1);
        assert!(!history.is_source_suppressed(&source));
    }

    #[test]
    fn trash_notice_claims_history_removal_only_when_this_trash_removed_the_record() {
        let root = tempfile::tempdir().expect("temporary history directory");
        let source = PlaylistItem::Local(root.path().join("movie.mkv"));
        let calls = Cell::new(0);
        let trash = FakeTrash {
            calls: &calls,
            result: Ok(()),
        };

        let mut recorded = seeded_store(root.path().join("history.json"), &source);
        let removed_now = move_history_source_to_trash(&mut recorded, &source, None, true, &trash);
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
        } = move_history_source_to_trash(&mut already_gone, &source, None, true, &trash)
        else {
            panic!("the file still goes to Trash");
        };
        assert!(!history_removed);
        assert_eq!(moved_to_trash_notice(history_removed), "Moved to Trash");
        assert_eq!(calls.get(), 2);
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
        let mut history = seeded_store(root.path().join("history.json"), &source);
        let calls = Cell::new(0);
        let trash = FakeTrash {
            calls: &calls,
            result: Ok(()),
        };

        assert_eq!(
            move_history_source_to_trash(&mut history, &source, Some(&source), true, &trash),
            TrashHistoryResult::NotLocal
        );
        assert_eq!(calls.get(), 0);
        assert_eq!(history.search("").len(), 1);
    }

    #[test]
    fn history_failure_after_trash_is_reported_as_partial_and_suppresses_active_source() {
        let source = PlaylistItem::Local(PathBuf::from("/media/movie.mkv"));
        let mut history = seeded_store(PathBuf::from("/dev/null/history.json"), &source);
        let calls = Cell::new(0);
        let trash = FakeTrash {
            calls: &calls,
            result: Ok(()),
        };

        let result =
            move_history_source_to_trash(&mut history, &source, Some(&source), true, &trash);
        assert!(matches!(
            result,
            TrashHistoryResult::MovedButHistorySaveFailed {
                unload_current: true,
                ..
            }
        ));
        assert_eq!(calls.get(), 1);
        assert_eq!(history.search("").len(), 1);
        assert!(history.is_source_suppressed(&source));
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
        assert!(forget_history_source(&mut state, &local).unwrap());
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
        let refuses = FakeTrash {
            calls: &Cell::new(0),
            result: Err("trash unavailable"),
        };
        let look = crate::thumbnails::local_poster_keys;
        let kept = context.block_on(trash_history_source(&state, &local, look, &refuses));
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
                let moved = trash_history_source(&state, &local, look, &FolderTrash(trash)).await;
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
                let result = trash_history_source(&state, &local, look, &trash).await;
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
            |state, film| assert!(forget_history_source(state, film).unwrap()),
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
