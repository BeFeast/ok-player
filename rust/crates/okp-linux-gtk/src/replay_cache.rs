use super::*;

use okp_core::replay_cache::{AcquiredReplay, DEFAULT_REPLAY_CACHE_CAPACITY_BYTES};
use okp_session::replay_cache::SessionReplayCache;

/// The shell's handle on the session's replay cache (#993). It keeps the cache's
/// enabled and private flags in step with the shell's settings and Private session,
/// which the shell owns, and otherwise forwards: what is cached, when, and every
/// status line come from [`SessionReplayCache`].
pub(crate) struct ReplayCacheRuntime {
    cache: SessionReplayCache,
    /// The status line last printed for `OKP_DEBUG_INTERACTIONS`.
    reported_status: Option<String>,
}

impl Default for ReplayCacheRuntime {
    fn default() -> Self {
        let mut runtime = Self::new(
            thumbnails::cache_base(),
            find_executable(youtube_open::YOUTUBE_RESOLVER),
        );
        if let Some(folder) = crate::settings::settings_path().parent() {
            runtime.cache.replay_library.load_settings(folder);
        }
        runtime
    }
}

impl ReplayCacheRuntime {
    /// A cache under `<cache_dir>/replay-cache` that saves through `yt_dlp`.
    pub(crate) fn new(cache_dir: PathBuf, yt_dlp: Option<PathBuf>) -> Self {
        Self {
            cache: SessionReplayCache::new(
                Some(cache_dir),
                true,
                DEFAULT_REPLAY_CACHE_CAPACITY_BYTES,
                yt_dlp,
                // The shell polls the cache on its own timer.
                Arc::new(|| {}),
            ),
            reported_status: None,
        }
    }

    /// A cache under `cache_dir` that behaves as if `yt-dlp` were installed, so a test can
    /// see which stream gets armed on a host without it. Its downloads fail at once.
    #[cfg(test)]
    pub(crate) fn with_tool_for_tests(cache_dir: PathBuf) -> Self {
        Self::new(cache_dir, Some(PathBuf::from("/bin/false")))
    }

    /// A cache under `cache_dir` with no `yt-dlp`.
    #[cfg(test)]
    pub(crate) fn without_tool_for_tests(cache_dir: PathBuf) -> Self {
        Self::new(cache_dir, None)
    }

    fn sync(&mut self, enabled: bool, private_session: bool) {
        if self.cache.is_enabled() != enabled {
            self.cache.set_enabled(enabled);
        }
        self.cache.set_private(private_session);
    }

    pub(crate) fn status_label(&self) -> String {
        self.cache.status_label()
    }

    pub(crate) fn is_downloading(&self) -> bool {
        self.cache.is_downloading()
    }

    pub(crate) fn offer_stream(
        &mut self,
        url: String,
        source_generation: u64,
        enabled: bool,
        private_session: bool,
        format_selector: Option<String>,
    ) {
        self.sync(enabled, private_session);
        self.cache
            .offer_stream(url, source_generation, format_selector);
    }

    pub(crate) fn source_changed(&mut self) {
        self.cache.source_changed();
    }

    /// The stream armed for a background replay download, if any.
    #[cfg(test)]
    pub(crate) fn armed_url(&self) -> Option<&str> {
        self.cache.armed_url()
    }

    /// The session cache itself, for shared session policy such as the queue
    /// prefetch (#1242).
    pub(crate) fn session_cache(&mut self) -> &mut SessionReplayCache {
        &mut self.cache
    }

    pub(crate) fn acquire(
        &mut self,
        source_url: &str,
        format_selector: Option<&str>,
    ) -> Option<AcquiredReplay> {
        self.cache.acquire(source_url, format_selector)
    }

    /// The saved copy a History reopen of `source_url` plays; see
    /// [`SessionReplayCache::open_replay`]. The setting and the private session are the
    /// shell's as of now, not of the last poll.
    pub(crate) fn history_replay(
        &mut self,
        source_url: &str,
        format_selector: Option<&str>,
        enabled: bool,
        private_session: bool,
    ) -> Option<AcquiredReplay> {
        self.sync(enabled, private_session);
        self.cache.open_replay(source_url, format_selector)
    }

    /// Drop the cached file the engine refused and stop re-caching that selection for the
    /// rest of the session.
    pub(crate) fn reject(&mut self, source_url: &str) {
        self.cache.invalidate(source_url);
    }

    fn poll(
        &mut self,
        source_generation: u64,
        current_url: Option<&str>,
        duration: Option<f64>,
        playing: bool,
        enabled: bool,
        private_session: bool,
    ) -> Vec<String> {
        self.sync(enabled, private_session);
        // The engine's ytdl hook does not report liveness; `yt-dlp` rejects live
        // sources before saving anything.
        self.cache
            .poll(source_generation, current_url, duration, playing, false)
            .notices
    }

    pub(crate) fn set_tools(&mut self, executable: Option<PathBuf>, js_runtime: Vec<String>) {
        self.cache.set_tools(executable, js_runtime);
    }

    pub(crate) fn set_youtube_cookies(
        &mut self,
        cookies: Option<&okp_core::youtube_access::ExternalCookies>,
    ) {
        self.cache.set_youtube_cookies(cookies);
    }

    fn set_enabled(&mut self, enabled: bool) {
        self.cache.set_enabled(enabled);
    }

    pub(crate) fn set_private(&mut self, private_session: bool) {
        self.cache.set_private(private_session);
    }

    fn cancel_active(&mut self) -> bool {
        self.cache.cancel_active()
    }

    fn clear(&mut self) -> Result<String, String> {
        self.cache.clear()
    }

    fn shutdown(&mut self) {
        self.cache.shutdown();
    }
}

/// Print a changed Settings status line for `OKP_DEBUG_INTERACTIONS`.
fn report_replay_cache_status(state: &Rc<RefCell<PlayerState>>) {
    if env::var_os("OKP_DEBUG_INTERACTIONS").is_none() {
        return;
    }
    let mut state = state.borrow_mut();
    let status = state.replay_cache.status_label();
    if state.replay_cache.reported_status.as_ref() != Some(&status) {
        eprintln!("interaction: replay-cache-status={status}");
        state.replay_cache.reported_status = Some(status);
    }
}

pub(crate) fn replay_progress_position(state: &PlayerState, position: Option<f64>) -> Option<f64> {
    if state.pending_resume.is_some() {
        None
    } else {
        position
    }
}

pub(crate) fn replay_history_suppressed(state: &PlayerState) -> bool {
    crate::playlist_ops::current_history_source(state)
        .is_some_and(|source| state.history.is_source_suppressed(&source))
}

pub(crate) fn poll_replay_cache(state: &Rc<RefCell<PlayerState>>, status_toast: &StatusToast) {
    {
        let mut st = state.borrow_mut();
        let yt_dlp = st
            .url_resolver
            .discover()
            .or_else(|| find_executable(youtube_open::YOUTUBE_RESOLVER));
        let js_runtime = st.url_resolver.js_runtime_args();
        let cookies = st.settings.youtube_external_cookies();
        st.replay_cache.set_tools(yt_dlp, js_runtime);
        st.replay_cache.set_youtube_cookies(cookies.as_ref());
    }
    report_replay_cache_status(state);
    let snapshot = {
        let state = state.borrow();
        (
            state.source_generation,
            state.current_url.clone(),
            state
                .mpv
                .as_ref()
                .and_then(|mpv| mpv.observed_playback_state().duration),
            state.media_load_state == network_media::MediaLoadState::Playing,
            state.settings.replay_cache_enabled(),
            state.private_session,
        )
    };
    let notices = state.borrow_mut().replay_cache.poll(
        snapshot.0,
        snapshot.1.as_deref(),
        snapshot.2,
        snapshot.3,
        snapshot.4,
        snapshot.5,
    );
    {
        let mut state = state.borrow_mut();
        let observed = state
            .mpv
            .as_ref()
            .map(|mpv| mpv.observed_playback_with_diagnostics());
        let playback = observed.as_ref().map(|(playback, _)| playback);
        let blocked = crate::playlist_ops::names_nothing(&state)
            || replay_history_suppressed(&state)
            || state.opening_from_private
            || state.replay_authenticated
            || !state.settings.replay_cache_enabled()
            || snapshot
                .1
                .as_deref()
                .is_some_and(|url| state.url_resolver.isolates_replay(url));
        let generation = state.source_generation;
        let position = replay_progress_position(&state, playback.and_then(|p| p.time_pos));
        let resume_pending = state.pending_resume.is_some();
        let playing = snapshot.3
            && !resume_pending
            && observed.as_ref().is_some_and(|(p, d)| {
                !p.paused && !d.core_idle && !d.paused_for_cache && !d.seeking
            });
        state
            .replay_cache
            .cache
            .poll_replay_library(okp_session::replay_library::Sample {
                generation,
                url: snapshot.1.as_deref(),
                position,
                duration: snapshot.2,
                playing,
                excluded: blocked || playback.is_some_and(|p| p.seekable == Some(false)),
            });
    }
    if let Some(notice) = state
        .borrow_mut()
        .replay_cache
        .cache
        .replay_library
        .take_notice()
    {
        status_toast.show(notice);
    }
    report_replay_cache_status(state);
    if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
        for notice in &notices {
            eprintln!("interaction: replay-cache-notice={notice}");
        }
    }
    for notice in notices {
        status_toast.show(&notice);
    }
}

pub(crate) fn set_replay_cache_enabled(
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &StatusToast,
    enabled: bool,
) {
    let mut state = state.borrow_mut();
    state.settings.set_replay_cache_enabled(enabled);
    if let Err(error) = state.settings.save() {
        eprintln!("Failed to save replay-cache setting: {error}");
        status_toast.show("Could not save replay-cache setting");
        return;
    }
    state.replay_cache.set_enabled(enabled);
    status_toast.show(if enabled {
        "Replay cache on"
    } else {
        "Replay cache off"
    });
}

pub(crate) fn cancel_replay_cache_download(
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &StatusToast,
) -> bool {
    let cancelled = state.borrow_mut().replay_cache.cancel_active();
    if cancelled {
        status_toast.show("Canceling replay download…");
    }
    cancelled
}

pub(crate) fn clear_replay_cache(state: &Rc<RefCell<PlayerState>>, status_toast: &StatusToast) {
    let cleared = state.borrow_mut().replay_cache.clear();
    match cleared {
        Ok(notice) => status_toast.show(&notice),
        Err(error) => {
            eprintln!("Failed to clear replay cache: {error}");
            status_toast.show("Could not clear replay cache");
        }
    }
}

/// Follow a Private session toggle at once: entering it cancels a replay download.
pub(crate) fn set_replay_cache_private_session(
    state: &Rc<RefCell<PlayerState>>,
    private_session: bool,
) {
    state.borrow_mut().replay_cache.set_private(private_session);
}

pub(crate) fn shutdown_replay_cache(state: &Rc<RefCell<PlayerState>>) {
    state.borrow_mut().replay_cache.shutdown();
}

pub(crate) fn append_library_actions(
    rows: &gtk::Box,
    focus_rows: &Rc<RefCell<Vec<gtk::Button>>>,
    popover: &gtk::Popover,
    parent: &gtk::ApplicationWindow,
    state: &Rc<RefCell<PlayerState>>,
) {
    use okp_core::replay_library::State;
    use okp_session::replay_library::Action;

    let (url, saved) = {
        let state = state.borrow();
        if crate::playlist_ops::names_nothing(&state) || !state.settings.replay_cache_enabled() {
            return;
        }
        let Some(url) = state.current_url.clone() else {
            return;
        };
        match state
            .replay_cache
            .cache
            .replay_library
            .video(&url)
            .map(|video| video.state)
        {
            Some(State::Ready) => (url, false),
            Some(State::Saved) => (url, true),
            _ => return,
        }
    };
    let label = gtk::Label::new(Some(if saved {
        "Saved in YouTube Library"
    } else {
        "On Replay Server"
    }));
    label.set_xalign(0.0);
    rows.append(&label);
    for (title, action) in [
        ("Save to YouTube Library", Action::Save),
        ("Delete from Replay Server…", Action::Delete),
    ] {
        if saved && matches!(action, Action::Save) {
            continue;
        }
        let row = gtk::Button::with_label(title);
        let state = Rc::clone(state);
        let url = url.clone();
        let popover = popover.clone();
        let parent = parent.clone();
        row.connect_clicked(move |_| {
            popover.popdown();
            let state = Rc::clone(&state);
            let url = url.clone();
            let submit = move || {
                let mut state = state.borrow_mut();
                if !crate::playlist_ops::names_nothing(&state) {
                    state
                        .replay_cache
                        .cache
                        .replay_library
                        .manage_copy(&url, action);
                }
            };
            if matches!(action, Action::Delete) {
                gtk::AlertDialog::builder()
                    .modal(true)
                    .message("Delete this video from the replay server?")
                    .detail("The shared copy will be removed for every device.")
                    .buttons(["Cancel", "Delete"])
                    .cancel_button(0)
                    .default_button(0)
                    .build()
                    .choose(
                        Some(&parent),
                        None::<&gtk::gio::Cancellable>,
                        move |choice| {
                            if choice == Ok(1) {
                                submit();
                            }
                        },
                    );
            } else {
                submit();
            }
        });
        rows.append(&row);
        focus_rows.borrow_mut().push(row);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::HistoryStore;
    use okp_core::media_download::{DownloadJobId, DownloadedMedia};
    use okp_core::replay_cache::ReplayCache;

    #[test]
    fn a_rejected_cached_selection_is_not_armed_again_this_session() {
        let root = tempfile::tempdir().unwrap();
        let mut runtime = ReplayCacheRuntime::with_tool_for_tests(root.path().to_path_buf());
        let url = "https://example.com/watch?v=1";
        let best = Some("best".to_owned());

        runtime.offer_stream(url.to_owned(), 1, true, false, best.clone());
        assert_eq!(runtime.armed_url(), Some(url));

        // The engine refused the copy History handed out for this selection.
        complete(&root.path().join("replay-cache"), url, best.as_deref());
        assert!(runtime.acquire(url, best.as_deref()).is_some());
        runtime.reject(url);
        runtime.offer_stream(url.to_owned(), 2, true, false, best.clone());
        assert_eq!(
            runtime.armed_url(),
            None,
            "same selection must not re-cache"
        );

        // A different selector is a different file and may be cached.
        runtime.offer_stream(url.to_owned(), 3, true, false, Some("worst".to_owned()));
        assert_eq!(runtime.armed_url(), Some(url));
        runtime.offer_stream(url.to_owned(), 4, true, false, None);
        assert_eq!(runtime.armed_url(), Some(url));
        // Other URLs are unaffected.
        runtime.offer_stream("https://example.com/other".to_owned(), 5, true, false, best);
        assert_eq!(runtime.armed_url(), Some("https://example.com/other"));
    }

    /// The Settings status line and what gets armed follow the shell's settings and
    /// Private session, and a missing `yt-dlp`, exactly as before the session owned them.
    #[test]
    fn status_follows_settings_private_session_and_yt_dlp() {
        let root = tempfile::tempdir().unwrap();
        let url = "https://cdn.example.test/clip.mp4";

        let mut missing = ReplayCacheRuntime::without_tool_for_tests(root.path().join("a"));
        assert_eq!(missing.status_label(), "yt-dlp is not installed");
        missing.offer_stream(url.to_owned(), 1, true, false, None);
        assert_eq!(missing.armed_url(), None);
        assert_eq!(missing.status_label(), "yt-dlp is not installed");

        let mut runtime = ReplayCacheRuntime::with_tool_for_tests(root.path().join("b"));
        assert_eq!(runtime.status_label(), "Ready for eligible public videos");
        runtime.offer_stream(url.to_owned(), 1, true, false, None);
        assert_eq!(
            runtime.armed_url(),
            Some(url),
            "direct files are cached too"
        );
        runtime.offer_stream(url.to_owned(), 2, false, false, None);
        assert_eq!(runtime.armed_url(), None);
        assert_eq!(runtime.status_label(), "Replay cache is off");
        runtime.offer_stream(url.to_owned(), 3, true, true, None);
        assert_eq!(runtime.armed_url(), None);
        assert_eq!(runtime.status_label(), "Paused for private session");
        runtime.poll(3, Some(url), Some(30.0), true, true, false);
        assert_eq!(runtime.status_label(), "Ready for eligible public videos");
        assert!(!runtime.is_downloading());
        assert!(!root.path().join("b/replay-cache").exists());
    }

    fn complete(root: &Path, url: &str, format: Option<&str>) -> PathBuf {
        let cache = ReplayCache::open(root, 1024).unwrap();
        let staging = cache
            .begin_download_for_format(url, DownloadJobId(1), format)
            .unwrap();
        let media = staging
            .download_target()
            .staging_directory
            .join("media.mp4");
        fs::write(&media, b"complete").unwrap();
        cache
            .complete_download(staging, DownloadedMedia::new(media, 8).unwrap(), 1)
            .unwrap()
            .path
    }

    #[test]
    fn cached_fallback_preserves_history_title_and_current_decoder_notices() {
        let root = tempfile::tempdir().unwrap();
        let url = "https://example.com/episode";
        let physical = root.path().join("cached.mp4");
        let mut history = HistoryStore::open_test(root.path().join("history.json"));
        history.record_source_opened(
            &PlaylistItem::Url(url.into()),
            Some(30.0),
            false,
            okp_core::nfo_metadata::HistoryTitleUpdate::Set("Original episode title".into()),
        );
        let state = Rc::new(RefCell::new(PlayerState {
            history,
            current_url: Some(url.into()),
            replay_engine_path: Some(physical.clone()),
            url_history_load_confirmed: true,
            mpv: Some(Mpv::new().expect("libmpv is required by the existing GTK suite")),
            replay_cache: ReplayCacheRuntime::without_tool_for_tests(root.path().join("cache")),
            ..PlayerState::default()
        }));
        let messages = ["vd: Failed to initialize a decoder for codec h264".to_owned()];
        assert!(runtime_decoder_notice(&state, None, physical.to_str(), &messages).is_some());
        assert!(runtime_decoder_notice(&state, None, Some("/stale.mp4"), &messages).is_none());
        assert!(!fallback_cached_replay_to_url(&state, Some("/stale.mp4")));
        assert!(fallback_cached_replay_to_url(&state, physical.to_str()));
        assert_eq!(state.borrow().current_url.as_deref(), Some(url));
        assert!(state.borrow().replay_engine_path.is_none());
        state.borrow_mut().history.written();
        let persisted = fs::read_to_string(root.path().join("history.json")).unwrap();
        assert!(persisted.contains("Original episode title"));
    }

    #[test]
    fn cached_fallback_does_not_restore_an_explicitly_removed_history_row() {
        let root = tempfile::tempdir().unwrap();
        let url = "https://example.com/removed";
        let source = PlaylistItem::Url(url.into());
        let mut history = HistoryStore::open_test(root.path().join("history.json"));
        history.record_source_opened(
            &source,
            Some(30.0),
            false,
            okp_core::nfo_metadata::HistoryTitleUpdate::Set("Removed".into()),
        );
        history.remove_source_persisted(&source, true).unwrap();
        let physical = root.path().join("cached.mp4");
        let state = Rc::new(RefCell::new(PlayerState {
            history,
            current_url: Some(url.into()),
            replay_engine_path: Some(physical.clone()),
            replay_cache: ReplayCacheRuntime::without_tool_for_tests(root.path().join("cache")),
            ..PlayerState::default()
        }));
        assert!(fallback_cached_replay_to_url(&state, physical.to_str()));
        state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        history_media_loaded(&state);
        assert!(state.borrow().history.is_source_suppressed(&source));
        assert!(state.borrow().history.search("").is_empty());
    }

    #[test]
    fn history_replay_keeps_url_title_and_path_bound_poster_after_another_source() {
        let root = tempfile::tempdir().unwrap();
        let url = "https://example.com/episode";
        let path = complete(&root.path().join("replay-cache"), url, None);
        let history_path = root.path().join("history.json");
        let mut history = HistoryStore::open_test(history_path.clone());
        history.record_source_opened(
            &PlaylistItem::Url(url.into()),
            Some(100.0),
            false,
            okp_core::nfo_metadata::HistoryTitleUpdate::Set("Original episode".into()),
        );
        history.save();
        history.written();
        let mut settings = settings::SettingsStore::default();
        settings.set_replay_cache_enabled(true);
        let state = Rc::new(RefCell::new(PlayerState {
            history,
            settings,
            replay_cache: ReplayCacheRuntime::without_tool_for_tests(root.path().to_path_buf()),
            ..PlayerState::default()
        }));
        remember_loaded_url(&state, "https://example.com/previous".into());
        assert!(load_history_url(&state, url.into()));
        assert_eq!(state.borrow().current_url.as_deref(), Some(url));
        assert!(state.borrow().current_file.is_none());
        assert_eq!(state.borrow().replay_engine_path.as_ref(), Some(&path));
        assert!(!current_engine_path_matches(
            &state,
            "https://example.com/previous"
        ));
        assert!(current_engine_path_matches(&state, path.to_str().unwrap()));
        state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        history_media_loaded(&state);
        record_ready_url_poster(&state, Some("https://example.com/previous"));
        assert!(!may_capture_url_poster(&state.borrow()));
        record_ready_url_poster(&state, path.to_str());
        assert!(may_capture_url_poster(&state.borrow()));
        state.borrow_mut().history.written();
        let history = fs::read_to_string(history_path).unwrap();
        assert!(history.contains(url));
        assert!(history.contains("Original episode"));
        assert!(!history.contains(path.to_str().unwrap()));
        fs::remove_file(path).unwrap();
        assert!(load_history_url(&state, url.into()));
        assert!(state.borrow().replay_engine_path.is_none());
        assert_eq!(state.borrow().current_url.as_deref(), Some(url));
    }

    #[test]
    fn a_history_reopen_plays_the_saved_copy_only_while_caching_is_on() {
        // #993: the session's History reopen rule. The setting counts as of the reopen, not as
        // of the last poll that synced it into the cache.
        let root = tempfile::tempdir().unwrap();
        let url = "https://example.com/episode";
        let path = complete(&root.path().join("replay-cache"), url, None);
        let mut settings = settings::SettingsStore::default();
        settings.set_replay_cache_enabled(false);
        let state = Rc::new(RefCell::new(PlayerState {
            history: HistoryStore::open_test(root.path().join("history.json")),
            settings,
            replay_cache: ReplayCacheRuntime::without_tool_for_tests(root.path().to_path_buf()),
            ..PlayerState::default()
        }));

        assert!(load_history_url(&state, url.into()));
        assert_eq!(state.borrow().current_url.as_deref(), Some(url));
        assert!(
            state.borrow().replay_engine_path.is_none(),
            "caching off: the reopen streams"
        );

        state.borrow_mut().settings.set_replay_cache_enabled(true);
        assert!(load_history_url(&state, url.into()));
        assert_eq!(state.borrow().replay_engine_path.as_ref(), Some(&path));

        // Any other open of the same URL streams.
        load_media_url(&state, url.into());
        assert!(state.borrow().replay_engine_path.is_none());
    }

    #[test]
    fn private_history_open_does_not_acquire_or_start_persistent_cache() {
        // A copy saved before the private session is not played in it.
        let saved = tempfile::tempdir().unwrap();
        let url = "https://example.com/private-session";
        complete(&saved.path().join("replay-cache"), url, None);
        let root = tempfile::tempdir().unwrap();
        let open = |cache: &tempfile::TempDir, private_session| {
            let mut settings = settings::SettingsStore::default();
            settings.set_replay_cache_enabled(true);
            let state = Rc::new(RefCell::new(PlayerState {
                private_session,
                settings,
                history: HistoryStore::open_test(root.path().join("history.json")),
                replay_cache: ReplayCacheRuntime::with_tool_for_tests(cache.path().to_path_buf()),
                ..PlayerState::default()
            }));
            assert!(load_history_url(&state, url.into()));
            state
        };
        assert!(open(&saved, false).borrow().replay_engine_path.is_some());
        assert!(open(&saved, true).borrow().replay_engine_path.is_none());

        // Nothing is saved, and the open that offered the stream is the one that is polled.
        let state = open(&root, true);
        let mut state = state.borrow_mut();
        assert!(state.replay_engine_path.is_none());
        let generation = state.source_generation;
        state
            .replay_cache
            .poll(generation, Some(url), Some(30.0), true, true, true);
        assert!(!state.replay_cache.is_downloading());
        assert!(!root.path().join("replay-cache").exists());
    }

    #[test]
    fn history_replay_uses_saved_video_title_instead_of_replay_cache_job_filename() {
        let root = tempfile::tempdir().unwrap();
        let url = "https://example.com/episode";
        let mut settings = settings::SettingsStore::default();
        settings.set_replay_cache_enabled(true);
        let path = complete(&root.path().join("replay-cache"), url, None);
        let history_path = root.path().join("history.json");
        let mut history = HistoryStore::open_test(history_path);
        history.record_source_opened(
            &PlaylistItem::Url(url.into()),
            Some(120.0),
            false,
            okp_core::nfo_metadata::HistoryTitleUpdate::Set("Explaining Rust Lifetimes".into()),
        );
        history.save();
        history.written();

        let state = Rc::new(RefCell::new(PlayerState {
            history,
            settings,
            replay_cache: ReplayCacheRuntime::without_tool_for_tests(root.path().to_path_buf()),
            ..PlayerState::default()
        }));

        assert!(load_history_url(&state, url.into()));
        assert_eq!(state.borrow().replay_engine_path.as_ref(), Some(&path));
        assert_eq!(
            state.borrow().resolved_url_title.as_deref(),
            Some("Explaining Rust Lifetimes")
        );
        assert_eq!(
            nfo_title::current_media_title(&state.borrow()),
            "Explaining Rust Lifetimes"
        );
        assert!(
            !nfo_title::current_media_title(&state.borrow()).contains("job-"),
            "replay cache filename must never leak into the player title"
        );

        // Even if resolved_url_title is cleared during replay-cache playback,
        // current_media_title still falls back to saved history title, never job-*.
        state.borrow_mut().resolved_url_title = None;
        assert_eq!(
            nfo_title::current_media_title(&state.borrow()),
            "Explaining Rust Lifetimes"
        );
    }

    #[test]
    fn resolved_url_title_beats_generic_url_fallback_and_private_session_hides_history_title() {
        let root = tempfile::tempdir().unwrap();
        let url = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
        let mut history = HistoryStore::open_test(root.path().join("history.json"));
        history.record_source_opened(
            &PlaylistItem::Url(url.into()),
            Some(45.0),
            false,
            okp_core::nfo_metadata::HistoryTitleUpdate::Set("Persistent History Title".into()),
        );
        history.save();
        history.written();

        let mut state = PlayerState {
            history,
            current_url: Some(url.to_owned()),
            resolved_url_title: Some("Guest Resolved Title".to_owned()),
            ..PlayerState::default()
        };
        assert_eq!(
            nfo_title::current_media_title(&state),
            "Guest Resolved Title"
        );

        // Negative control: Private Session must never leak a persistent history title.
        state.private_session = true;
        state.history.set_private(true);
        state.resolved_url_title = None;
        assert_ne!(
            nfo_title::current_media_title(&state),
            "Persistent History Title"
        );
    }
}
