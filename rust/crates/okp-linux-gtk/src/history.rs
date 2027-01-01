//! The GTK shell's watch history: the `okp-session` [`ShellHistory`] over the Linux XDG
//! state directory.
//!
//! The store, its file format, every history rule, the writer thread and the history
//! events live in `okp_session::history`, as on macOS; this module only says where the
//! file is on Linux. Opens, progress, pauses, the end of file and per-file choices go
//! through the session's rules ([`HistoryStore::prepare`], [`HistoryStore::dispatched`],
//! [`HistoryStore::refresh`], [`HistoryStore::choose`]); reads go to the session store
//! (`Deref`/`DerefMut`).
//! Everything that writes the file is shadowed here, so no call can write it from the
//! GTK main thread: [`HistoryStore::save`] hands the document to the writer thread, and
//! the `*_persisted` calls wait for their own write on it, as macOS does.
//!
//! [`ShellHistory`]: okp_session::history::ShellHistory

use std::ffi::OsString;
use std::io;
use std::ops::{Deref, DerefMut};
use std::path::PathBuf;

use okp_core::history::{HistoryOpenIntent, HistoryWriteResult};
use okp_core::playlist::PlaylistItem;
use okp_session::history::{
    EngineReport, Followed, HistoryEvent, HistoryRetention, OpenedAs, ShellHistory,
};

pub use okp_core::history::Preferences as PlaybackPreferences;

/// The session history over `$XDG_STATE_HOME/ok-player/history.json`.
#[derive(Debug)]
pub struct HistoryStore(ShellHistory);

impl Default for HistoryStore {
    fn default() -> Self {
        // Test players must never read or overwrite the desktop user's history.
        // Persistence tests explicitly open a file inside their own directory.
        #[cfg(test)]
        {
            Self(ShellHistory::in_memory())
        }
        #[cfg(not(test))]
        {
            Self::open()
        }
    }
}

impl HistoryStore {
    /// Open the history file in the XDG state directory.
    #[cfg(not(test))]
    pub fn open() -> Self {
        Self(ShellHistory::open_path(
            history_path(),
            HistoryRetention::Forever,
        ))
    }

    /// Open the history document at `path`.
    #[cfg(test)]
    pub(crate) fn open_test(path: PathBuf) -> Self {
        Self(ShellHistory::open_path(path, HistoryRetention::Forever))
    }

    /// Hand what changed to the writer thread (tests that record into the store directly).
    /// A failed write is reported by [`HistoryStore::poll_events`].
    #[cfg(test)]
    pub fn save(&mut self) {
        self.0.save();
    }

    /// The history events since the last call (`changed`, `save_failed`, `resumed`).
    pub fn poll_events(&mut self) -> Vec<HistoryEvent> {
        self.0.poll()
    }

    /// Turn the private session on or off; see [`ShellHistory::set_private`].
    pub fn set_private(&mut self, enabled: bool) {
        self.0.set_private(enabled);
    }

    pub fn prepare_private_local(&mut self, source: &PlaylistItem) -> bool {
        self.0.prepare_private_local(source)
    }

    pub fn resume_public_local(&mut self, playhead: Option<f64>, choices: PlaybackPreferences) {
        if self.0.resume_public_local(playhead) {
            self.0.keep_choice_baseline(choices);
        }
    }

    /// Get ready to open `source`; see [`ShellHistory::prepare`].
    pub fn prepare(
        &mut self,
        source: &PlaylistItem,
        start: Option<f64>,
        resume_enabled: bool,
    ) -> Option<f64> {
        self.0.set_resume_enabled(resume_enabled);
        self.0.prepare(source, start)
    }

    /// Say how the load of `source` went; see [`ShellHistory::dispatched`].
    pub fn dispatched(&mut self, source: PlaylistItem, loaded: bool, intent: HistoryOpenIntent) {
        self.0.dispatched(source, loaded, intent);
    }

    /// How the open media came to be open; see [`ShellHistory::opened_as`].
    pub fn opened_as(&self) -> Option<OpenedAs> {
        self.0.opened_as()
    }

    /// What was parked is back; see [`ShellHistory::returned_as`].
    pub fn returned_as(&mut self, opened: &OpenedAs) {
        self.0.returned_as(opened);
    }

    /// How the open media was opened; see [`ShellHistory::current_intent`].
    pub fn current_intent(&self) -> HistoryOpenIntent {
        self.0.current_intent()
    }

    /// Keep `source` out as something of a private session; see
    /// [`ShellHistory::suppress_private`].
    pub fn suppress_private(&mut self, source: &PlaylistItem) {
        self.0.suppress_private(source);
    }

    /// Bring back the queue of the last start; see [`ShellHistory::restored`].
    pub fn restored(
        &mut self,
        playlist: &mut okp_session::playlist::SessionPlaylist,
        queue: okp_core::queue_resume::ResumeQueue,
        jellyfin_rows: Vec<String>,
    ) {
        self.0.restored(playlist, queue, jellyfin_rows);
    }

    /// The restored item loads only now; see [`ShellHistory::restored_item_loads`].
    pub fn restored_item_loads(&mut self) {
        self.0.restored_item_loads();
    }

    /// It waits in a pause of the player's own; see [`ShellHistory::holds_for_play`].
    pub fn holds_for_play(&mut self) {
        self.0.holds_for_play();
    }

    /// See [`ShellHistory::release_hold`].
    pub fn release_hold(&mut self) {
        self.0.release_hold();
    }

    /// See [`ShellHistory::is_held`].
    pub fn is_held(&self) -> bool {
        self.0.is_held()
    }

    /// Whether a restored item still waits for Play; see
    /// [`ShellHistory::awaiting_play`].
    pub fn awaiting_play(&self) -> bool {
        self.0.awaiting_play()
    }

    /// Whether a picture of `source` may be stored; see [`ShellHistory::keeps_pictures_of`].
    pub fn keeps_pictures_of(&self, source: &PlaylistItem) -> bool {
        self.0.keeps_pictures_of(source)
    }

    /// Get the remembered choices for a repeat from the start.
    pub fn repeat_choices(&self, source: &PlaylistItem) -> Option<PlaybackPreferences> {
        self.0.repeat_choices(source)
    }

    /// Report what the engine shows; see [`ShellHistory::refresh`].
    pub fn refresh(&mut self, report: EngineReport) -> Followed {
        self.0.refresh(report)
    }

    /// The tracks History has for the open media; see [`ShellHistory::own_tracks`].
    pub fn own_tracks(
        &self,
        tracks: &[okp_core::player::TrackInfo],
    ) -> Option<okp_core::hand_picked_tracks::PickedTracks> {
        self.0.own_tracks(tracks)
    }

    /// Record a choice the user made; see [`ShellHistory::choose`].
    pub fn choose(&mut self, choice: PlaybackPreferences) {
        self.0.choose(choice);
    }

    /// Record the choices the engine shows; see [`ShellHistory::observe_choices`].
    pub fn observe_choices(&mut self, choices: PlaybackPreferences) {
        self.0.observe_choices(choices);
    }

    /// See [`ShellHistory::waits_with_choices`].
    pub fn waits_with_choices(&self) -> bool {
        self.0.waits_with_choices()
    }

    /// Save the progress of the open media now; see [`ShellHistory::save_progress`].
    pub fn save_progress(&mut self) {
        self.0.save_progress();
    }

    /// See [`ShellHistory::cut_short`].
    pub fn cut_short(&mut self, place: f64) {
        self.0.cut_short(place);
    }

    /// The open media closed; see [`ShellHistory::close`].
    pub fn close(&mut self) {
        self.0.close();
    }

    /// Whether the open media has loaded and not ended; see
    /// [`ShellHistory::follows_loaded`].
    pub fn follows_loaded(&self) -> bool {
        self.0.follows_loaded()
    }

    /// Save and wait until the file is written: the shell is closing.
    pub fn finish(&mut self) -> Vec<HistoryEvent> {
        self.0.finish()
    }

    /// Forget `source`, waiting for the write; see [`ShellHistory::remove_source`].
    pub fn remove_source_persisted(
        &mut self,
        source: &PlaylistItem,
        active: bool,
    ) -> io::Result<bool> {
        self.0.remove_source(source, active)
    }

    /// The history half of a confirmed move to Trash; see
    /// [`ShellHistory::commit_trashed`].
    pub fn commit_trashed(
        &mut self,
        source: &PlaylistItem,
        unload_current: bool,
    ) -> io::Result<bool> {
        self.0.commit_trashed(source, unload_current)
    }

    /// Clear the history, waiting for the write.
    pub fn clear_persisted(&mut self, active_source: Option<&PlaylistItem>) -> io::Result<usize> {
        self.0.clear(active_source)
    }

    /// Prune entries older than `days`, waiting for the write.
    pub fn prune_older_than_persisted(&mut self, days: i64) -> io::Result<usize> {
        self.0.prune_older_than(days)
    }

    /// Add a bookmark, waiting for the write.
    pub fn add_bookmark_persisted(
        &mut self,
        source: &PlaylistItem,
        time: f64,
        title: Option<&str>,
        private_session: bool,
    ) -> io::Result<HistoryWriteResult> {
        self.0.add_bookmark(source, time, title, private_session)
    }

    /// Remove a bookmark, waiting for the write.
    pub fn remove_bookmark_persisted(
        &mut self,
        source: &PlaylistItem,
        time: f64,
    ) -> io::Result<bool> {
        self.0.remove_bookmark(source, time)
    }

    /// Read the file again after it could not be read (Try again).
    pub fn retry_read(&mut self) {
        self.0.retry_read();
    }

    pub(crate) fn enrich_current_url_title(&mut self, url: &str, title: &str) {
        self.0.enrich_current_url_title(url, title);
    }

    /// Saved metadata title for a URL in watch history, or `None` in Private
    /// Session or when no usable title was recorded.
    #[must_use]
    pub fn saved_url_title(&self, url: &str) -> Option<&str> {
        self.0.saved_url_title(url)
    }

    /// Wait until every handed-over change is on disk (tests read the file).
    #[cfg(test)]
    pub(crate) fn written(&mut self) {
        let _ = self.0.finish();
    }
}

impl Deref for HistoryStore {
    type Target = okp_session::history::HistoryStore;

    fn deref(&self) -> &Self::Target {
        self.0.store()
    }
}

impl DerefMut for HistoryStore {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0.store_mut()
    }
}

/// Log what the writer thread reported and say whether the History page, the Recents shelf
/// and Continue watching should be rebuilt: after `changed` (anything that changed what they
/// list, including the user's own History actions), a failed save and the private session
/// turning on or off. A failed save is reported once until a save succeeds (the session's
/// rule); the change stays and is written with the next save.
pub(crate) fn report_history_events(events: Vec<HistoryEvent>) -> bool {
    let mut changed = false;
    for event in events {
        match event {
            HistoryEvent::SaveFailed { message } => {
                eprintln!("Failed to save history: {message}");
                changed = true;
            }
            HistoryEvent::Resumed { .. } => {}
            _ => changed = true,
        }
    }
    changed
}

/// The folder of the history file, where the Jellyfin core keeps the places in films, one
/// file per account. Test players keep none unless a test names a folder.
pub(crate) fn viewing_directory() -> Option<PathBuf> {
    #[cfg(test)]
    {
        None
    }
    #[cfg(not(test))]
    {
        history_path()
            .parent()
            .filter(|dir| dir.is_absolute())
            .map(PathBuf::from)
    }
}

#[cfg(not(test))]
fn history_path() -> PathBuf {
    history_path_from(std::env::var_os("XDG_STATE_HOME"), std::env::var_os("HOME"))
}

/// `$XDG_STATE_HOME/ok-player/history.json`, else `~/.local/state/ok-player/history.json`,
/// else a file in the working directory.
fn history_path_from(state_home: Option<OsString>, home: Option<OsString>) -> PathBuf {
    let identity = okp_core::AppIdentity::linux();
    if let Some(state_home) = state_home.filter(|value| !value.is_empty()) {
        return identity
            .dir_under(&PathBuf::from(state_home))
            .join(okp_session::history::HISTORY_FILE_NAME);
    }
    if let Some(home) = home.filter(|value| !value.is_empty()) {
        return identity
            .dir_under(&PathBuf::from(home).join(".local/state"))
            .join(okp_session::history::HISTORY_FILE_NAME);
    }
    PathBuf::from("ok-player-history.json")
}

#[cfg(test)]
mod tests {
    use super::*;
    use okp_core::history::{History, HistoryWriteResult};
    use okp_core::nfo_metadata::HistoryTitleUpdate;
    use okp_core::playlist::PlaylistItem;
    use std::fs;

    #[test]
    fn default_test_history_never_leaks_into_another_player() {
        let mut history = HistoryStore::default();
        let item = PlaylistItem::Url("https://example.invalid/history-isolation".into());
        history.record_source_with_title(
            &item,
            120.0,
            600.0,
            false,
            false,
            HistoryTitleUpdate::Preserve,
        );
        history.save();
        history.written();
        assert_eq!(history.search_including_missing("").len(), 1);
        assert!(
            HistoryStore::default()
                .search_including_missing("")
                .is_empty()
        );
    }

    /// A `history.json` as the Linux build wrote it before the store moved to
    /// okp-session: media under `/home/example/Videos`, plus the fields other builds
    /// put in the shared schema (bookmark labels, per-file volume, chapters, posters).
    fn history_before_the_session_store() -> String {
        fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/history-before-session-store.json"
        ))
        .expect("the pre-change Linux history fixture")
    }

    #[test]
    fn welcome_and_history_rebuild_after_changed_a_failed_save_and_the_private_session() {
        assert!(!report_history_events(Vec::new()));
        assert!(!report_history_events(vec![HistoryEvent::Resumed {
            position: 120.0
        }]));
        assert!(report_history_events(vec![HistoryEvent::Changed {}]));
        assert!(report_history_events(vec![HistoryEvent::SaveFailed {
            message: "disk full".to_owned()
        }]));
        assert!(report_history_events(vec![HistoryEvent::PrivateSession {
            enabled: true
        }]));
    }

    #[test]
    fn a_history_file_from_before_the_session_store_loads_and_round_trips_byte_for_byte() {
        let fixture = history_before_the_session_store();
        let parsed = History::load(&fixture).expect("the pre-change document loads");
        assert_eq!(
            String::from_utf8(serde_json::to_vec_pretty(&parsed).expect("serialise")).unwrap(),
            fixture,
            "the fixture is exactly what the Linux build wrote, and the shared schema writes it back"
        );

        let root = tempfile::tempdir().expect("temporary state directory");
        let media = root.path().join("Videos");
        let episode = media.join("Severance/Season 02/Severance S02E03.mkv");
        let chapters = media.join("chapters.mkv");
        let gone = media.join("gone.mkv");
        fs::create_dir_all(episode.parent().expect("episode folder")).expect("media folders");
        for path in [
            &episode,
            &chapters,
            &media.join("barely.webm"),
            &media.join("finished.mp4"),
        ] {
            fs::write(path, b"media").expect("media fixture");
        }
        let text = fixture.replace("/home/example/Videos", &media.to_string_lossy());
        let path = history_path_from(Some(root.path().join("state").into()), None);
        fs::create_dir_all(path.parent().expect("state dir")).expect("state dir");
        fs::write(&path, &text).expect("history file");
        let episode = PlaylistItem::Local(episode);
        let chapters = PlaylistItem::Local(chapters);
        let original = History::load(&text).expect("relocated document loads");

        let mut history = HistoryStore::open_test(path.clone());

        // Everything the Linux build remembered reads back.
        assert!(!history.read_failed());
        assert_eq!(history.entry_count(), 8);
        assert_eq!(history.resume_position_for_source(&episode), Some(1325.5));
        assert_eq!(history.bookmarks(&episode), vec![600.0, 1200.25]);
        assert_eq!(
            history.named_bookmarks(&episode),
            vec![(600.0, Some("Cold open".to_owned())), (1200.25, None)]
        );
        assert_eq!(
            history.playback_preferences_for_source(&episode),
            Some(original.files[&episode.history_key()].preferences.clone())
        );
        assert_eq!(
            history
                .playback_preferences_for_source(&episode)
                .and_then(|preferences| preferences.volume),
            Some(80.0),
            "a per-file volume another build recorded survives on Linux"
        );
        let listed: Vec<_> = history
            .search("")
            .iter()
            .map(|row| row.path.clone())
            .collect();
        assert_eq!(listed.len(), 7);
        assert!(!listed.contains(&gone.to_string_lossy().into_owned()));
        assert_eq!(history.search_including_missing("").len(), 8);

        // The shell's writes touch only what they change; every other byte stays.
        history.record_source_with_title(
            &episode,
            1400.0,
            3120.0,
            false,
            false,
            HistoryTitleUpdate::Preserve,
        );
        history.save();
        assert_eq!(
            history
                .add_bookmark_persisted(&chapters, 90.0, None, false)
                .expect("bookmark save"),
            HistoryWriteResult::Changed
        );
        assert!(
            history
                .remove_bookmark_persisted(&episode, 1200.25)
                .expect("bookmark removal save")
        );

        history.written();
        let written = fs::read_to_string(&path).expect("written history");
        let reloaded = History::load(&written).expect("the written document loads");
        let mut expected = original;
        {
            let entry = expected
                .files
                .get_mut(&episode.history_key())
                .expect("episode");
            entry.position = 1400.0;
            entry.updated_at_unix = reloaded.files[&episode.history_key()].updated_at_unix;
            entry.bookmarks = vec![600.0];
        }
        {
            let entry = expected
                .files
                .get_mut(&chapters.history_key())
                .expect("chapters entry");
            entry.bookmarks = vec![90.0];
            entry.updated_at_unix = reloaded.files[&chapters.history_key()].updated_at_unix;
        }
        assert_eq!(
            String::from_utf8(serde_json::to_vec_pretty(&expected).expect("serialise")).unwrap(),
            written,
            "only the changed fields differ from the file the Linux build wrote"
        );
        assert!(
            !path.with_extension("json.tmp").exists(),
            "the atomic write leaves no temporary file"
        );
    }

    #[test]
    fn the_history_file_stays_where_the_linux_build_has_always_kept_it() {
        assert_eq!(
            history_path_from(Some("/state".into()), Some("/home/user".into())),
            PathBuf::from("/state/ok-player/history.json")
        );
        assert_eq!(
            history_path_from(Some("".into()), Some("/home/user".into())),
            PathBuf::from("/home/user/.local/state/ok-player/history.json")
        );
        assert_eq!(
            history_path_from(None, Some("/home/user".into())),
            PathBuf::from("/home/user/.local/state/ok-player/history.json")
        );
        assert_eq!(
            history_path_from(None, None),
            PathBuf::from("ok-player-history.json")
        );
    }
}
