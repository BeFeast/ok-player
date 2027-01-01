//! The watch history for a shell that drives its own engine (the GTK shell, #993):
//! the session's history store, written on the history writer thread, with the
//! session's history events.
//!
//! A shell over [`crate::Session`] gets all of this through the session. A shell
//! that still owns its player follows the session's history rules through the
//! same code the session runs, in the shape [`crate::playlist::SessionPlaylist`]
//! gives Up Next: it asks before it opens ([`ShellHistory::prepare`]: the
//! progress of the media being replaced is saved, and the remembered start
//! position comes back), loads the media itself, says how that went
//! ([`ShellHistory::dispatched`]), and reports what its engine shows
//! ([`ShellHistory::refresh`]: the load, progress, pauses, the end of file). The
//! history saves progress every [`super::PROGRESS_SAVE_INTERVAL`] while playing,
//! on pause and when the media is replaced or closed, marks media watched to the
//! end finished, and hands back the remembered per-file choices once the media
//! has loaded. Choices the user makes go in with [`ShellHistory::choose`].
//!
//! Every write goes to the history writer thread; [`ShellHistory::poll`] says
//! what happened (`changed`, `save_failed`, `resumed`). Removing, clearing,
//! Trash, retention and bookmarks wait for their own write, as on macOS, so a
//! shell reports them only once they are on disk.

use std::io;
use std::path::PathBuf;

use std::time::Instant;

use okp_core::hand_picked_tracks::PickedTracks;
use okp_core::history::{HistoryOpenIntent, HistoryWriteResult, Preferences};
use okp_core::player::{PlaybackStatus, TrackInfo};
use okp_core::playlist::PlaylistItem;
use okp_core::queue_resume::ResumeQueue;
use okp_mpv::Mpv;

use super::{
    EngineReport, FileChoices, Followed, HistoryAction, HistoryEvent, HistoryRetention,
    HistoryStore, OpenedAs, SessionHistory, Writer,
};
use crate::coalesce::Coalescer;
use crate::playlist::SessionPlaylist;
use crate::protocol::Event;

/// The remembered choices that fit the tracks of the open file.
pub fn mpv_file_choices(mpv: &Mpv, preferences: &Preferences) -> FileChoices {
    let tracks = mpv.observed_tracks();
    FileChoices::for_loaded_file(preferences, |kind, id| {
        tracks
            .iter()
            .any(|track| track.kind == kind && track.id == id)
    })
}

/// Apply remembered per-file choices for a shell driving libmpv directly.
/// Volume belongs to the shell's global playback settings.
pub fn apply_mpv_file_choices(
    mpv: &Mpv,
    preferences: &Preferences,
    video_available: bool,
) -> Result<(), okp_mpv::MpvError> {
    let preferences = mpv_file_choices(mpv, preferences);

    if let Some(selection) = preferences.audio {
        mpv.select_audio(selection)?;
    }
    if let Some(selection) = preferences.subtitle {
        mpv.select_subtitle(selection)?;
    }
    if let Some(selection) = preferences.secondary_subtitle {
        mpv.select_secondary_subtitle(selection)?;
    }
    if let Some(delay) = preferences.subtitle_delay {
        mpv.set_subtitle_delay(delay)?;
    }
    if let Some(scale) = preferences.subtitle_scale {
        mpv.set_subtitle_scale(scale)?;
    }
    if let Some(delay) = preferences.audio_delay {
        mpv.set_audio_delay(delay)?;
    }
    if let Some(speed) = preferences.speed {
        mpv.set_speed(speed)?;
    }
    if video_available && let Some(geometry) = preferences.video_geometry {
        mpv.apply_video_geometry(geometry)?;
    }

    Ok(())
}

/// The history of one shell process; see the module documentation.
pub struct ShellHistory {
    history: SessionHistory,
    queue: Coalescer,
    /// The status the last [`ShellHistory::refresh`] reported, to save on pause.
    status: PlaybackStatus,
    /// The choices [`ShellHistory::observe_choices`] last recorded for the media
    /// the history follows.
    observed_choices: Option<Preferences>,
}

impl std::fmt::Debug for ShellHistory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellHistory")
            .field("store", &self.history.store)
            .finish_non_exhaustive()
    }
}

impl ShellHistory {
    /// The history document at `path`, pruned to `retention` on startup.
    #[must_use]
    pub fn open_path(path: PathBuf, retention: HistoryRetention) -> Self {
        Self::with_store(HistoryStore::open_path(path), retention)
    }

    /// A history that is never written, for tests.
    #[must_use]
    pub fn in_memory() -> Self {
        Self::with_store(HistoryStore::in_memory(), HistoryRetention::default())
    }

    fn with_store(store: HistoryStore, retention: HistoryRetention) -> Self {
        Self {
            history: SessionHistory::with_store_and_retention(store, retention),
            queue: Coalescer::new(),
            status: PlaybackStatus::Idle,
            observed_choices: None,
        }
    }

    /// Turn the private session on or off: while it is on nothing new is
    /// recorded and nothing remembered is applied, even to media opened just
    /// before.
    pub fn set_private(&mut self, enabled: bool) {
        let _ = self
            .history
            .act(&HistoryAction::SetPrivate { enabled }, &mut self.queue);
    }

    /// Mark the public local video that can resume history if it keeps playing in place.
    pub fn prepare_private_local(&mut self, source: &PlaylistItem) -> bool {
        let history = &mut self.history;
        let Some(current) = history.current.as_mut().filter(|current| {
            &current.source == source
                && matches!(source, PlaylistItem::Local(_))
                && !current.passed_private
                && history.store.records(source)
        }) else {
            return false;
        };
        current.resume_public_history = true;
        true
    }

    /// Resume recording for the same open, starting with the next public playhead sample.
    pub fn resume_public_local(&mut self, playhead: Option<f64>) -> bool {
        let history = &mut self.history;
        if history.private_session {
            return false;
        }
        let Some(current) = &mut history.current else {
            return false;
        };
        if !std::mem::take(&mut current.resume_public_history)
            || history.store.marks(&current.source).removed
        {
            return false;
        }
        history.store.queue_reached(&current.source);
        current.passed_private = false;
        current.sample = None;
        current.target = None;
        current.ended = false;
        current.private_exit_playhead = Some(playhead);
        current.preview = super::PreviewGuard::new(None);
        true
    }

    /// Whether opens start at the remembered position (the Resume playback
    /// setting).
    pub fn set_resume_enabled(&mut self, enabled: bool) {
        self.history.set_resume_enabled(enabled);
    }

    /// Get ready to open `source`: the progress of the media it replaces is
    /// saved, and the position it starts at comes back when `start` names none
    /// (the remembered one, by the resume rule; `resumed` follows once it has
    /// loaded). Then load it and call [`ShellHistory::dispatched`].
    pub fn prepare(&mut self, source: &PlaylistItem, start: Option<f64>) -> Option<f64> {
        self.history.prepare_open(source, start, &mut self.queue)
    }

    /// Say how the load of `source` went: `loaded` when the engine took it, and
    /// the history follows it from now on; otherwise the history follows
    /// nothing. `intent` says whether the user chose it (an explicit reopen
    /// lists a removed source again) or it came on its own, and then whether an
    /// ordinary queue moved on to it.
    pub fn dispatched(&mut self, source: PlaylistItem, loaded: bool, intent: HistoryOpenIntent) {
        self.status = PlaybackStatus::Opening;
        self.observed_choices = None;
        let _ = self.history.open_dispatched(source, loaded, intent);
    }

    /// How the open media came to be open, for a shell that sets it aside; see
    /// [`ShellHistory::returned_as`].
    #[must_use]
    pub fn opened_as(&self) -> Option<OpenedAs> {
        self.history.opened_as()
    }

    /// What was set aside is open again, and goes on as it was `opened` at first. Nothing
    /// changes when another source is open.
    pub fn returned_as(&mut self, opened: &OpenedAs) {
        self.history.returned_as(opened);
    }

    /// How the open media was opened, for the first video of a playlist page that opens in its
    /// place.
    #[must_use]
    pub fn current_intent(&self) -> HistoryOpenIntent {
        self.history.current_intent()
    }

    /// `source` is of a private session, which may be over: History learns nothing of it until
    /// the viewer opens it, or an ordinary queue comes to it.
    pub fn suppress_private(&mut self, source: &PlaylistItem) {
        self.history.suppress_guest_item(source);
    }

    /// Fill `playlist` with the queue the last start left, after its current item
    /// was loaded paused and reported with [`ShellHistory::dispatched`]. The item
    /// counts as opened, and its progress is saved, only once it plays.
    pub fn restored(
        &mut self,
        playlist: &mut SessionPlaylist,
        queue: ResumeQueue,
        jellyfin_rows: Vec<String>,
    ) {
        self.restored_item_loads();
        playlist.restored(queue, jellyfin_rows, &self.history);
    }

    /// The current item was loaded paused by nobody's choice: that of a restored queue
    /// only now, when its account was there, or what follows a withdrawn row and waits.
    /// It counts as opened once it plays, as in [`ShellHistory::restored`].
    pub fn restored_item_loads(&mut self) {
        self.history.defer_restored_open();
    }

    /// As [`ShellHistory::restored_item_loads`], and the player has paused it for that. The viewer
    /// has paused nothing.
    pub fn holds_for_play(&mut self) {
        self.history.hold_for_play();
    }

    /// The viewer has pressed Play or Pause, or the player has ended its own pause: from now on the
    /// pause is the viewer's.
    pub fn release_hold(&mut self) {
        self.history.release_hold();
    }

    /// Whether the open media waits for Play in a pause that is the player's own. Such a pause ends
    /// with what waits in it.
    #[must_use]
    pub fn is_held(&self) -> bool {
        self.history.is_held()
    }

    /// Whether the open media came back with the queue of the last start and
    /// has not been played yet.
    #[must_use]
    pub fn awaiting_play(&self) -> bool {
        self.history.awaiting_play()
    }

    /// Whether a picture of `source` may be stored on the disk. One that waits for Play leaves
    /// none unless History has it already.
    #[must_use]
    pub fn keeps_pictures_of(&self, source: &PlaylistItem) -> bool {
        self.history.keeps_pictures_of(source)
    }

    /// The choices to reapply for Repeat One. The shell replays from the start.
    pub fn repeat_choices(&self, source: &PlaylistItem) -> Option<Preferences> {
        self.history
            .store
            .restore_for_open(source, self.history.private_session, false)
            .choices
    }

    /// Report what the engine shows of the media the history follows: the load
    /// (`loaded` once), position and status on every look, the end of file.
    /// Progress is saved every [`super::PROGRESS_SAVE_INTERVAL`] while playing
    /// and when it pauses. Returns the remembered choices to apply once it has
    /// loaded, and whether it was marked finished.
    pub fn refresh(&mut self, report: EngineReport) -> Followed {
        self.refresh_at(report, Instant::now())
    }

    fn refresh_at(&mut self, report: EngineReport, now: Instant) -> Followed {
        let paused =
            self.status == PlaybackStatus::Playing && report.status == PlaybackStatus::Paused;
        self.status = report.status;
        if report.status == PlaybackStatus::Playing {
            self.history.play_restored(&mut self.queue, now);
        }
        let followed = self.history.observe(report, &mut self.queue, now);
        if paused {
            self.history.save_progress(&mut self.queue, now);
        }
        followed
    }

    /// Update the current URL's title after enrichment without recording another open.
    pub fn enrich_current_url_title(&mut self, url: &str, title: &str) {
        self.history
            .enrich_current_url_title(url, title, &mut self.queue);
    }

    /// The tracks that History has for the open media, which has loaded with `tracks`. None when it
    /// did not know it.
    #[must_use]
    pub fn own_tracks(&self, tracks: &[TrackInfo]) -> Option<PickedTracks> {
        self.history.own_tracks(tracks)
    }

    /// Record choices the user made for the media the history follows; they are
    /// written with the next save.
    pub fn choose(&mut self, choice: Preferences) {
        self.history.record_choice(choice, Instant::now());
    }

    /// Remember the engine's current choices as a comparison point without recording them.
    pub fn keep_choice_baseline(&mut self, choices: Preferences) {
        self.observed_choices = Some(choices);
    }

    /// Record the choices the engine shows for the loaded media (its tracks,
    /// delays, speed) when they changed since the last look, so that a shell
    /// that looks every few seconds remembers them without a write each time.
    /// They are written with the next save.
    pub fn observe_choices(&mut self, choices: Preferences) {
        if self.waits_with_choices() {
            self.choose(choices);
            return;
        }
        if !self.follows_loaded() || self.observed_choices.as_ref() == Some(&choices) {
            return;
        }
        let mut changed = choices.clone();
        if let Some(previous) = self.observed_choices.replace(choices) {
            if previous.speed == changed.speed {
                changed.speed = None;
            }
            if previous.subtitle_scale == changed.subtitle_scale {
                changed.subtitle_scale = None;
            }
        }
        self.choose(changed);
    }

    /// Save the progress of the media the history follows now (the shell is
    /// about to restart, or the window closes).
    pub fn save_progress(&mut self) {
        self.history
            .save_on_leaving(&mut self.queue, Instant::now());
    }

    /// The connection was lost at `place`, which is saved now.
    pub fn cut_short(&mut self, place: f64) {
        self.history.cut_short(place);
        self.save_progress();
    }

    /// The media closed: save its progress and follow nothing.
    pub fn close(&mut self) {
        self.history
            .save_on_leaving(&mut self.queue, Instant::now());
        self.history.current = None;
        self.history.behind_refusal = None;
        self.status = PlaybackStatus::Idle;
        self.observed_choices = None;
    }

    /// Whether the media the history follows has loaded and is still playing
    /// or paused, so progress and choices recorded for it count. A restored item
    /// that still waits for Play does not.
    #[must_use]
    pub fn follows_loaded(&self) -> bool {
        self.history
            .current
            .as_ref()
            .is_some_and(|current| current.loaded && !current.ended && !current.awaiting_play)
    }

    /// Whether the viewer has chosen something for a loaded item that waits for Play. An engine can
    /// tell the choice later than it was made, so the shell then reports
    /// [`ShellHistory::observe_choices`] on every look, and before it sets the item aside.
    #[must_use]
    pub fn waits_with_choices(&self) -> bool {
        self.history.waits_with_choices()
    }

    /// The store, for reads.
    #[must_use]
    pub fn store(&self) -> &HistoryStore {
        &self.history.store
    }

    /// Saved metadata title for a URL in watch history, or `None` in Private
    /// Session or when no usable title was recorded.
    #[must_use]
    pub fn saved_url_title(&self, url: &str) -> Option<&str> {
        self.history.saved_url_title(url)
    }

    /// The store, to record progress, opens and per-file choices. What changed is
    /// written by the next [`ShellHistory::save`].
    pub fn store_mut(&mut self) -> &mut HistoryStore {
        &mut self.history.store
    }

    /// Hand what changed to the writer thread. Returns at once; a failed write
    /// comes back from [`ShellHistory::poll`] as `save_failed`.
    pub fn save(&mut self) {
        self.history.collect(&mut self.queue);
        self.history.flush(&mut self.queue);
    }

    /// What happened since the last call: `changed` after every handed-over
    /// change, `save_failed` once while writes keep failing. A change left
    /// unsaved by a failed write is saved again once
    /// [`super::PROGRESS_SAVE_INTERVAL`] has passed, as the session does.
    pub fn poll(&mut self) -> Vec<HistoryEvent> {
        self.history.collect(&mut self.queue);
        if self
            .history
            .next_save()
            .is_some_and(|due| std::time::Instant::now() >= due)
        {
            self.history.flush(&mut self.queue);
        }
        self.queue
            .drain()
            .into_iter()
            .filter_map(|event| match event {
                Event::History { event } => Some(event),
                _ => None,
            })
            .collect()
    }

    /// Save the progress of the media the history follows and everything else,
    /// wait until the file is written and report what happened, as the session
    /// does when it closes.
    pub fn finish(&mut self) -> Vec<HistoryEvent> {
        self.save_progress();
        self.save();
        if let Some(writer) = &self.history.writer {
            writer.wait_idle();
        }
        self.poll()
    }

    /// Forget `source` and wait for the write. `active` says it is playing:
    /// its later incidental saves are suppressed until it is opened again.
    pub fn remove_source(&mut self, source: &PlaylistItem, active: bool) -> io::Result<bool> {
        let result =
            self.write_through(|store, write| store.remove_source_with(source, active, write));
        if matches!(result, Ok(true)) {
            if let Some(current) = self.history.current.as_mut()
                && current.source == *source
            {
                current.forget_remembered();
            }
            self.changed();
        }
        result
    }

    /// The history half of a confirmed move to Trash, by the session's
    /// `commit_trashed` rule: `Ok(true)` when the entry was still listed. A
    /// playing source stays out of the history even when the write fails.
    pub fn commit_trashed(
        &mut self,
        source: &PlaylistItem,
        unload_current: bool,
    ) -> io::Result<bool> {
        self.history
            .commit_trashed_entry(source, unload_current, &mut self.queue)
    }

    /// Clear every entry, keeping `active_source` out until it is opened again,
    /// and wait for the write. Returns how many entries went.
    pub fn clear(&mut self, active_source: Option<&PlaylistItem>) -> io::Result<usize> {
        let result =
            self.write_through(|store, write| store.clear_counted_with(active_source, write));
        if matches!(result, Ok(removed) if removed > 0) {
            if let Some(current) = self.history.current.as_mut() {
                current.forget_remembered();
            }
            self.changed();
        }
        result
    }

    /// Prune entries older than `days` and wait for the write.
    pub fn prune_older_than(&mut self, days: i64) -> io::Result<usize> {
        let result = self.write_through(|store, write| store.prune_older_than_with(days, write));
        if matches!(result, Ok(removed) if removed > 0) {
            self.changed();
        }
        result
    }

    /// Add a bookmark and wait for the write.
    pub fn add_bookmark(
        &mut self,
        source: &PlaylistItem,
        time: f64,
        title: Option<&str>,
        private_session: bool,
    ) -> io::Result<HistoryWriteResult> {
        let result = self.write_through(|store, write| {
            store.add_bookmark_with(source, time, title, private_session, write)
        });
        if matches!(result, Ok(HistoryWriteResult::Changed)) {
            self.changed();
        }
        result
    }

    /// Remove the bookmark nearest `time` and wait for the write.
    pub fn remove_bookmark(&mut self, source: &PlaylistItem, time: f64) -> io::Result<bool> {
        if self.history.private_session {
            return Ok(false);
        }
        let result =
            self.write_through(|store, write| store.remove_bookmark_with(source, time, write));
        if matches!(result, Ok(true)) {
            self.changed();
        }
        result
    }

    /// Read the file again after it could not be read (Try again).
    pub fn retry_read(&mut self) {
        self.history.retry_read(&mut self.queue);
    }

    /// Run one waited-for write: anything the writer finished before is
    /// collected first, so the result is this write's.
    fn write_through<T>(
        &mut self,
        change: impl FnOnce(&mut HistoryStore, &dyn Fn(Vec<u8>) -> io::Result<()>) -> io::Result<T>,
    ) -> io::Result<T> {
        self.history.collect(&mut self.queue);
        let writer: Option<&Writer> = self.history.writer.as_ref();
        let write = |document: Vec<u8>| writer.map_or(Ok(()), |writer| writer.write_now(document));
        let result = change(&mut self.history.store, &write);
        match &result {
            Ok(_) => {
                self.history.save_failing = false;
                self.history.unsaved_since = None;
            }
            Err(_) => {
                // Written again with the next timed save, as the session does.
                self.history.store.mark_unsaved();
                self.history
                    .unsaved_since
                    .get_or_insert_with(std::time::Instant::now);
            }
        }
        result
    }

    fn changed(&mut self) {
        self.queue.push_once(Event::History {
            event: HistoryEvent::Changed {},
        });
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Duration;

    use okp_core::nfo_metadata::HistoryTitleUpdate;
    use okp_core::player::EndReason;

    use super::super::PROGRESS_SAVE_INTERVAL;
    use okp_test_fixtures::unique_temp_dir;

    use super::*;
    use okp_mpv::SeekUnderWay;

    fn local(path: &str) -> PlaylistItem {
        PlaylistItem::Local(PathBuf::from(path))
    }

    fn record(history: &mut ShellHistory, source: &PlaylistItem, position: f64) {
        history.store_mut().record_source_with_title(
            source,
            position,
            600.0,
            false,
            false,
            HistoryTitleUpdate::Preserve,
        );
    }

    #[test]
    fn a_save_is_written_by_the_writer_thread_and_reported_as_changed() {
        let root = unique_temp_dir("okp-shell-history-save");
        let path = root.path().join("history.json");
        let mut history = ShellHistory::open_path(path.clone(), HistoryRetention::Forever);
        let movie = local("/media/movie.mkv");
        record(&mut history, &movie, 120.0);
        history.save();
        assert_eq!(history.finish(), vec![HistoryEvent::Changed {}]);
        assert_eq!(
            HistoryStore::open_path(path).resume_position_for_source(&movie),
            Some(120.0)
        );
        assert!(history.poll().is_empty(), "nothing new after the write");
    }

    #[test]
    fn a_failing_save_is_reported_once_and_the_change_is_kept() {
        let mut history = ShellHistory::open_path(
            super::super::store::unwritable_path(),
            HistoryRetention::Forever,
        );
        let movie = local("/media/movie.mkv");
        record(&mut history, &movie, 120.0);
        history.save();
        let events = history.finish();
        assert!(
            matches!(
                events.as_slice(),
                [HistoryEvent::Changed {}, HistoryEvent::SaveFailed { .. }]
            ),
            "{events:?}"
        );
        record(&mut history, &movie, 130.0);
        history.save();
        assert_eq!(history.finish(), vec![HistoryEvent::Changed {}]);
        assert_eq!(
            history.store().resume_position_for_source(&movie),
            Some(130.0)
        );
    }

    #[test]
    fn waited_writes_are_on_disk_when_they_return() {
        let root = unique_temp_dir("okp-shell-history-waited");
        let path = root.path().join("history.json");
        let mut history = ShellHistory::open_path(path.clone(), HistoryRetention::Forever);
        let movie = local("/media/movie.mkv");
        let other = local("/media/other.mkv");
        record(&mut history, &movie, 120.0);
        record(&mut history, &other, 60.0);
        assert_eq!(
            history.add_bookmark(&movie, 30.0, None, false).unwrap(),
            HistoryWriteResult::Changed
        );
        assert_eq!(
            HistoryStore::open_path(path.clone()).bookmarks(&movie),
            vec![30.0]
        );
        assert!(history.remove_bookmark(&movie, 30.0).unwrap());
        assert!(
            HistoryStore::open_path(path.clone())
                .bookmarks(&movie)
                .is_empty()
        );
        assert!(history.remove_source(&other, false).unwrap());
        assert_eq!(HistoryStore::open_path(path.clone()).entry_count(), 1);
        assert_eq!(history.clear(Some(&movie)).unwrap(), 1);
        assert_eq!(HistoryStore::open_path(path).entry_count(), 0);
        // The playing file stays out after Clear until it is opened again.
        record(&mut history, &movie, 140.0);
        assert_eq!(history.store().entry_count(), 0);
        assert!(history.poll().contains(&HistoryEvent::Changed {}));
    }

    #[test]
    fn trash_says_whether_the_entry_was_listed_and_keeps_a_playing_source_out() {
        let root = unique_temp_dir("okp-shell-history-trash");
        let mut history =
            ShellHistory::open_path(root.path().join("history.json"), HistoryRetention::Forever);
        let movie = local("/media/movie.mkv");
        record(&mut history, &movie, 120.0);
        assert!(history.commit_trashed(&movie, false).unwrap());
        assert!(!history.commit_trashed(&movie, false).unwrap());
        // It plays, but nothing of it has been saved yet.
        assert!(!history.commit_trashed(&movie, true).unwrap());
        record(&mut history, &movie, 140.0);
        assert_eq!(history.store().entry_count(), 0);

        let mut failing = ShellHistory::open_path(
            super::super::store::unwritable_path(),
            HistoryRetention::Forever,
        );
        record(&mut failing, &movie, 120.0);
        assert!(failing.commit_trashed(&movie, true).is_err());
        assert_eq!(
            failing.store().entry_count(),
            1,
            "the failed removal rolls back"
        );
        assert!(failing.store().is_source_suppressed(&movie));
    }

    #[test]
    fn a_failed_waited_write_is_saved_again_by_the_timed_save() {
        let mut history = ShellHistory::open_path(
            super::super::store::unwritable_path(),
            HistoryRetention::Forever,
        );
        let movie = local("/media/movie.mkv");
        record(&mut history, &movie, 120.0);
        assert!(history.history.next_save().is_none());
        assert!(history.remove_source(&movie, false).is_err());
        assert!(
            history.history.next_save().is_some(),
            "a failed write schedules the next timed save"
        );
    }

    #[test]
    fn try_again_reads_the_file_once_it_can_be_read_and_writes_go_on() {
        let root = unique_temp_dir("okp-shell-history-retry");
        let path = root.path().join("history.json");
        fs::write(&path, b"not json").expect("corrupt fixture");
        let mut history = ShellHistory::open_path(path.clone(), HistoryRetention::Forever);
        assert!(history.store().read_failed());

        let mut repaired = HistoryStore::open_path(root.path().join("repaired.json"));
        repaired.record_source_with_title(
            &local("/media/movie.mkv"),
            120.0,
            600.0,
            false,
            false,
            HistoryTitleUpdate::Preserve,
        );
        repaired.save().expect("repaired document");
        fs::copy(root.path().join("repaired.json"), &path).expect("repair the file");

        history.retry_read();
        assert!(!history.store().read_failed());
        assert_eq!(history.store().entry_count(), 1);
        let other = local("/media/other.mkv");
        record(&mut history, &other, 60.0);
        history.save();
        let _ = history.finish();
        let reloaded = HistoryStore::open_path(path);
        assert_eq!(reloaded.entry_count(), 2);
        assert_eq!(reloaded.resume_position_for_source(&other), Some(60.0));
    }

    fn playing(at: f64) -> EngineReport {
        EngineReport {
            status: PlaybackStatus::Playing,
            time_pos: Some(at),
            duration: Some(600.0),
            ..EngineReport::default()
        }
    }

    fn loaded() -> EngineReport {
        EngineReport {
            loaded: true,
            ..playing(0.0)
        }
    }

    /// Open `source` the way a shell does: ask, load, say it loaded, report the load.
    fn open(history: &mut ShellHistory, source: &PlaylistItem) -> (Option<f64>, Followed) {
        let start = history.prepare(source, None);
        history.dispatched(source.clone(), true, HistoryOpenIntent::Explicit);
        (start, history.refresh(loaded()))
    }

    #[test]
    fn an_open_resumes_at_the_remembered_position_and_hands_back_the_choices_on_load() {
        let mut history = ShellHistory::in_memory();
        let movie = local("/media/movie.mkv");
        record(&mut history, &movie, 120.0);
        let choices = Preferences {
            subtitle_delay: Some(0.25),
            ..Preferences::default()
        };
        history
            .store_mut()
            .record_source_preferences(&movie, choices.clone(), false);

        let start = history.prepare(&movie, None);
        assert_eq!(start, Some(120.0));
        history.dispatched(movie.clone(), true, HistoryOpenIntent::Explicit);
        assert!(!history.follows_loaded(), "not loaded yet");
        let followed = history.refresh(loaded());
        assert_eq!(followed.apply, Some(choices));
        assert!(history.follows_loaded());
        assert!(
            history
                .poll()
                .contains(&HistoryEvent::Resumed { position: 120.0 })
        );

        // A launch that names its own start gets no remembered position.
        assert_eq!(history.prepare(&movie, Some(30.0)), None);
        // Neither does any launch while the Resume playback setting is off.
        history.set_resume_enabled(false);
        assert_eq!(history.prepare(&movie, None), None);
        history.set_resume_enabled(true);
        assert_eq!(history.prepare(&movie, None), Some(120.0));
    }

    #[test]
    fn progress_is_saved_every_interval_while_playing_and_on_pause() {
        let mut history = ShellHistory::in_memory();
        let movie = local("/media/movie.mkv");
        let start = Instant::now();
        history.prepare(&movie, None);
        history.dispatched(movie.clone(), true, HistoryOpenIntent::Explicit);
        let _ = history.refresh_at(loaded(), start);

        let _ = history.refresh_at(playing(5.0), start + Duration::from_secs(5));
        assert_eq!(
            history.store().resume_position_for_source(&movie),
            None,
            "nothing is saved before the interval"
        );
        let _ = history.refresh_at(playing(70.0), start + PROGRESS_SAVE_INTERVAL);
        assert_eq!(
            history.store().resume_position_for_source(&movie),
            Some(70.0)
        );

        let _ = history.refresh_at(playing(75.0), start + Duration::from_secs(11));
        let paused = EngineReport {
            status: PlaybackStatus::Paused,
            ..playing(80.0)
        };
        let _ = history.refresh_at(paused, start + Duration::from_secs(12));
        assert_eq!(
            history.store().resume_position_for_source(&movie),
            Some(80.0),
            "a pause saves at once"
        );
    }

    /// #1762: the server hangs on a seek for longer than two saves are apart, and is gone then.
    #[test]
    fn the_target_of_a_seek_is_no_place_before_it_is_reached() {
        let film = PlaylistItem::Url("https://example.org/film.mp4".into());
        let at = |status, at| EngineReport {
            status,
            time_pos: Some(at),
            duration: Some(7200.0),
            ..EngineReport::default()
        };
        let place = |history: &ShellHistory| history.store().resume_position_for_source(&film);
        for pauses in [false, true] {
            let mut history = ShellHistory::in_memory();
            let start = Instant::now();
            let after = |seconds| start + Duration::from_secs(seconds);
            history.prepare(&film, None);
            history.dispatched(film.clone(), true, HistoryOpenIntent::Explicit);
            let _ = history.refresh_at(loaded(), start);
            let _ = history.refresh_at(at(PlaybackStatus::Playing, 600.0), after(1));
            for seconds in 2..30 {
                let paused = pauses && seconds > 4;
                let status = [PlaybackStatus::Playing, PlaybackStatus::Paused][usize::from(paused)];
                let waits = EngineReport {
                    arriving: Some(SeekUnderWay::since(after(seconds))),
                    ..at(status, 3600.0)
                };
                let _ = history.refresh_at(waits, after(seconds));
            }
            assert_eq!(place(&history), Some(600.0), "pauses {pauses}");
            history.cut_short(600.0);
            assert_eq!(place(&history), Some(600.0), "pauses {pauses}");
        }
        // One that arrives is a place, on a pause too.
        for status in [PlaybackStatus::Playing, PlaybackStatus::Paused] {
            let mut history = ShellHistory::in_memory();
            let start = Instant::now();
            let after = |seconds| start + Duration::from_secs(seconds);
            history.prepare(&film, None);
            history.dispatched(film.clone(), true, HistoryOpenIntent::Explicit);
            let _ = history.refresh_at(loaded(), start);
            let _ = history.refresh_at(at(PlaybackStatus::Playing, 600.0), after(1));
            let _ = history.refresh_at(at(status, 600.0), after(2));
            let waits = EngineReport {
                arriving: Some(SeekUnderWay::since(after(3))),
                ..at(status, 3600.0)
            };
            let _ = history.refresh_at(waits, after(3));
            let _ = history.refresh_at(at(status, 3600.0), after(20));
            history.save_progress();
            assert_eq!(place(&history), Some(3600.0), "{status:?}");
            // A short look back, and a break there, leave it alone.
            let _ = history.refresh_at(at(PlaybackStatus::Playing, 100.0), after(21));
            let _ = history.refresh_at(at(PlaybackStatus::Playing, 101.0), after(22));
            history.cut_short(101.0);
            assert_eq!(place(&history), Some(3600.0), "{status:?}");
        }
    }

    #[test]
    fn a_shell_that_leaves_during_a_seek_saves_its_target_until_the_server_should_have_answered() {
        let film = PlaylistItem::Url("https://example.org/film.mp4".into());
        for leaves in ["close", "window", "another"] {
            for (waited, place) in [
                (Duration::ZERO, 3600.0),
                (SeekUnderWay::ANSWERS_WITHIN, 600.0),
            ] {
                let mut history = ShellHistory::in_memory();
                let report = |at| EngineReport {
                    status: PlaybackStatus::Paused,
                    time_pos: Some(at),
                    duration: Some(7200.0),
                    ..EngineReport::default()
                };
                history.prepare(&film, None);
                history.dispatched(film.clone(), true, HistoryOpenIntent::Explicit);
                let _ = history.refresh(loaded());
                let _ = history.refresh(report(600.0));
                let _ = history.refresh(EngineReport {
                    arriving: Some(SeekUnderWay::since(Instant::now() - waited)),
                    ..report(3600.0)
                });
                match leaves {
                    "close" => history.close(),
                    "window" => history.save_progress(),
                    _ => drop(history.prepare(&local("/media/other.mkv"), None)),
                }
                let kept =
                    |history: &ShellHistory| history.store().resume_position_for_source(&film);
                assert_eq!(kept(&history), Some(place), "{leaves} {waited:?}");
                if leaves == "window" {
                    // It stays open after all, and the connection breaks.
                    history.cut_short(600.0);
                    assert_eq!(kept(&history), Some(600.0), "{waited:?}");
                }
            }
        }
    }

    #[test]
    fn the_next_open_saves_where_the_replaced_media_was() {
        let mut history = ShellHistory::in_memory();
        let movie = local("/media/movie.mkv");
        let other = local("/media/other.mkv");
        let _ = open(&mut history, &movie);
        let _ = history.refresh(playing(90.0));
        assert_eq!(history.store().resume_position_for_source(&movie), None);

        let (start, _) = open(&mut history, &other);
        assert_eq!(start, None);
        assert_eq!(
            history.store().resume_position_for_source(&movie),
            Some(90.0)
        );
        // Closing saves too, and the history then follows nothing.
        let _ = history.refresh(playing(45.0));
        history.close();
        assert_eq!(
            history.store().resume_position_for_source(&other),
            Some(45.0)
        );
        assert!(!history.follows_loaded());
    }

    #[test]
    fn the_end_of_file_marks_the_media_finished_and_the_next_open_starts_at_zero() {
        let mut history = ShellHistory::in_memory();
        let movie = local("/media/movie.mkv");
        let _ = open(&mut history, &movie);
        let _ = history.refresh(playing(300.0));
        history.save_progress();
        assert_eq!(
            history.store().resume_position_for_source(&movie),
            Some(300.0)
        );

        let followed = history.refresh(EngineReport {
            status: PlaybackStatus::Ended,
            end_reason: Some(EndReason::Eof),
            ..EngineReport::default()
        });
        assert_eq!(followed.finished, Some(Some(600.0)));
        assert!(!history.follows_loaded());
        assert_eq!(history.prepare(&movie, None), None);
    }

    #[test]
    fn an_end_of_file_with_an_error_keeps_the_position() {
        let mut history = ShellHistory::in_memory();
        let movie = local("/media/movie.mkv");
        let _ = open(&mut history, &movie);
        let _ = history.refresh(playing(300.0));
        let followed = history.refresh(EngineReport {
            status: PlaybackStatus::Ended,
            end_reason: Some(EndReason::Eof),
            end_failed: true,
            ..EngineReport::default()
        });
        assert_eq!(followed.finished, None);
        assert_eq!(
            history.store().resume_position_for_source(&movie),
            Some(300.0)
        );
    }

    #[test]
    fn a_refused_open_follows_nothing() {
        let mut history = ShellHistory::in_memory();
        let movie = local("/media/movie.mkv");
        history.prepare(&movie, None);
        history.dispatched(movie.clone(), false, HistoryOpenIntent::Explicit);
        let followed = history.refresh(loaded());
        assert_eq!(followed, Followed::default());
        let _ = history.refresh(playing(90.0));
        history.save_progress();
        assert_eq!(history.store().entry_count(), 0);
    }

    /// What a film that is still loading gets once it has loaded, after `forget`.
    fn applied_after(forget: impl FnOnce(&mut ShellHistory, &PlaylistItem)) -> (bool, bool) {
        let mut history = ShellHistory::in_memory();
        let movie = local("/media/movie.mkv");
        record(&mut history, &movie, 120.0);
        record(&mut history, &local("/media/other.mkv"), 60.0);
        let choices = Preferences {
            speed: Some(1.5),
            ..Preferences::default()
        };
        history
            .store_mut()
            .record_source_preferences(&movie, choices, false);
        assert_eq!(history.prepare(&movie, None), Some(120.0));
        history.dispatched(movie.clone(), true, HistoryOpenIntent::Explicit);

        forget(&mut history, &movie);

        let choices = history.refresh(loaded()).apply.is_some();
        let resumed = |event: &HistoryEvent| matches!(event, HistoryEvent::Resumed { .. });
        (choices, history.poll().iter().any(resumed))
    }

    #[test]
    fn a_film_cleared_from_history_while_it_loads_gets_nothing_back() {
        let after_clear = applied_after(|history, movie| {
            assert_eq!(history.clear(Some(movie)).unwrap(), 2);
        });
        assert_eq!(after_clear, (false, false));
    }

    #[test]
    fn a_film_removed_from_history_while_it_loads_gets_nothing_back() {
        let after_remove = applied_after(|history, movie| {
            assert!(history.remove_source(movie, true).unwrap());
        });
        assert_eq!(after_remove, (false, false));

        let after_removing_another = applied_after(|history, _| {
            let other = local("/media/other.mkv");
            assert!(history.remove_source(&other, false).unwrap());
        });
        assert_eq!(after_removing_another, (true, true));
    }

    #[test]
    fn a_public_local_open_resumes_history_only_after_public_playback() {
        let mut history = ShellHistory::in_memory();
        let movie = local("/media/movie.mkv");
        open(&mut history, &movie);
        history.refresh(playing(37.0));
        let track = |id| Preferences {
            audio_enabled: Some(true),
            audio_track_id: Some(id),
            ..Preferences::default()
        };
        let saved_track = |history: &ShellHistory| {
            history
                .store()
                .playback_preferences_for_source(&movie)
                .and_then(|choices| choices.audio_track_id)
        };
        history.choose(track(2));
        assert!(history.prepare_private_local(&movie));
        history.save_progress();
        assert_eq!(
            history.store().resume_position_for_source(&movie),
            Some(37.0)
        );

        history.set_private(true);
        history.refresh(playing(70.0));
        history.choose(track(9));
        history.save_progress();
        assert_eq!(
            history.store().resume_position_for_source(&movie),
            Some(37.0)
        );
        let empty = history.refresh(EngineReport {
            status: PlaybackStatus::Ended,
            end_reason: Some(EndReason::Eof),
            ..EngineReport::default()
        });
        assert_eq!(empty.finished, Some(None));

        history.set_private(false);
        assert!(history.resume_public_local(Some(70.0)));
        assert_eq!(saved_track(&history), Some(2));
        history.choose(track(4));
        assert_eq!(saved_track(&history), Some(4));
        assert!(!history.store().is_source_suppressed(&movie));
        history.refresh(EngineReport {
            status: PlaybackStatus::Paused,
            ..playing(70.0)
        });
        history.save_progress();
        assert_eq!(
            history.store().resume_position_for_source(&movie),
            Some(37.0)
        );
        assert_eq!(
            history.add_bookmark(&movie, 70.0, None, false).unwrap(),
            HistoryWriteResult::Changed
        );
        history.refresh(playing(72.0));
        history.save_progress();
        assert_eq!(
            history.store().resume_position_for_source(&movie),
            Some(72.0)
        );
        let finished = history.refresh(EngineReport {
            status: PlaybackStatus::Ended,
            end_reason: Some(EndReason::Eof),
            ..EngineReport::default()
        });
        assert!(finished.finished.flatten().is_some());
    }

    #[test]
    fn a_public_local_open_can_resume_history_while_waiting_for_play() {
        let mut history = ShellHistory::in_memory();
        let movie = local("/media/movie.mkv");
        record(&mut history, &movie, 37.0);
        history.dispatched(movie.clone(), true, HistoryOpenIntent::Automatic);
        history.restored_item_loads();
        history.refresh(EngineReport {
            status: PlaybackStatus::Paused,
            ..loaded()
        });
        assert!(history.prepare_private_local(&movie));
        history.set_private(true);
        history.set_private(false);
        assert!(history.resume_public_local(Some(37.0)));
        assert!(history.awaiting_play());
        assert!(!history.store().is_source_suppressed(&movie));
        assert_eq!(
            history.store().resume_position_for_source(&movie),
            Some(37.0)
        );
    }

    #[test]
    fn private_local_history_does_not_release_a_guest_or_a_removed_open() {
        let movie = local("/media/movie.mkv");
        for guest in [true, false] {
            let mut history = ShellHistory::in_memory();
            if !guest {
                record(&mut history, &movie, 37.0);
            }
            history.set_private(guest);
            open(&mut history, &movie);
            assert_eq!(history.prepare_private_local(&movie), !guest);
            history.set_private(true);
            if !guest {
                assert!(history.remove_source(&movie, true).unwrap());
            }
            history.set_private(false);
            assert!(!history.resume_public_local(Some(37.0)));
            assert!(history.store().is_source_suppressed(&movie));
        }
    }

    #[test]
    fn a_private_session_records_nothing_and_applies_nothing() {
        let mut history = ShellHistory::in_memory();
        let movie = local("/media/movie.mkv");
        record(&mut history, &movie, 120.0);
        history.store_mut().record_source_preferences(
            &movie,
            Preferences {
                speed: Some(1.5),
                ..Preferences::default()
            },
            false,
        );
        history.set_private(true);
        let (start, followed) = open(&mut history, &movie);
        assert_eq!(start, None);
        assert_eq!(followed.apply, None);
        let _ = history.refresh(playing(300.0));
        history.save_progress();
        assert_eq!(
            history.store().resume_position_for_source(&movie),
            Some(120.0)
        );

        history.close();
        history.set_private(false);
        let (start, followed) = open(&mut history, &movie);
        assert_eq!(start, Some(120.0));
        assert!(followed.apply.is_some());
    }

    #[test]
    fn a_url_is_recorded_as_soon_as_it_loads_with_the_title_the_shell_gives() {
        let mut history = ShellHistory::in_memory();
        let url = PlaylistItem::Url("https://example.com/live".to_owned());
        history.prepare(&url, None);
        history.dispatched(url.clone(), true, HistoryOpenIntent::Explicit);
        let _ = history.refresh(EngineReport {
            loaded: true,
            status: PlaybackStatus::Playing,
            title: Some(HistoryTitleUpdate::Set("Live channel".to_owned())),
            ..EngineReport::default()
        });
        assert_eq!(history.store().entry_count(), 1);
        assert_eq!(
            history
                .history
                .title_for_url("https://example.com/live")
                .as_deref(),
            Some("Live channel")
        );
    }

    #[test]
    fn observed_choices_are_recorded_only_when_loaded_and_when_they_change() {
        let mut history = ShellHistory::in_memory();
        let movie = local("/media/movie.mkv");
        let choices = Preferences {
            speed: Some(1.25),
            ..Preferences::default()
        };
        history.prepare(&movie, None);
        history.dispatched(movie.clone(), true, HistoryOpenIntent::Explicit);
        history.observe_choices(choices.clone());
        assert_eq!(history.store().entry_count(), 0, "not loaded yet");

        let _ = history.refresh(loaded());
        history.observe_choices(choices.clone());
        history.save();
        assert_eq!(
            history.store().playback_preferences_for_source(&movie),
            Some(choices.clone())
        );
        let _ = history.poll();
        history.observe_choices(choices);
        history.save();
        assert!(
            !history.poll().contains(&HistoryEvent::Changed {}),
            "unchanged choices are not written again"
        );
    }

    /// #1655: the engine shows the choice a moment after the viewer made it.
    #[test]
    fn the_last_look_at_what_waits_for_play_tells_what_was_chosen() {
        let speed = |speed: f64| Preferences {
            speed: Some(speed),
            ..Preferences::default()
        };
        let mut history = ShellHistory::in_memory();
        let movie = local("/media/movie.mkv");
        history.prepare(&movie, None);
        history.dispatched(movie.clone(), true, HistoryOpenIntent::QueueAdvance);
        history.restored_item_loads();
        let _ = history.refresh(EngineReport {
            status: PlaybackStatus::Paused,
            ..loaded()
        });
        history.observe_choices(speed(1.25));
        assert!(!history.waits_with_choices(), "the viewer chose nothing");
        history.choose(speed(1.0));
        assert!(history.waits_with_choices());
        history.observe_choices(speed(1.5));
        assert_eq!(history.store().entry_count(), 0, "nobody has played it");
        let _ = history.refresh(EngineReport {
            status: PlaybackStatus::Playing,
            ..loaded()
        });
        let stored = history.store().playback_preferences_for_source(&movie);
        assert_eq!(stored, Some(speed(1.5)));
    }

    /// #1059: a path that is not UTF-8 keeps its exact bytes through the writer thread.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_non_utf8_path_keeps_its_bytes_through_the_writer() {
        use std::os::unix::ffi::OsStrExt;

        let root = unique_temp_dir("okp-shell-history-non-utf8");
        let path = root.path().join("history.json");
        let first = PlaylistItem::Local(
            root.path()
                .join(std::ffi::OsStr::from_bytes(b"song\xe9.mkv")),
        );
        let second = PlaylistItem::Local(
            root.path()
                .join(std::ffi::OsStr::from_bytes(b"song\xe8.mkv")),
        );
        let mut history = ShellHistory::open_path(path.clone(), HistoryRetention::Forever);
        record(&mut history, &first, 120.0);
        record(&mut history, &second, 240.0);
        history.save();
        let _ = history.finish();
        let reloaded = HistoryStore::open_path(path);
        assert_eq!(reloaded.resume_position_for_source(&first), Some(120.0));
        assert_eq!(reloaded.resume_position_for_source(&second), Some(240.0));
    }

    #[test]
    fn saved_url_title_returns_metadata_and_respects_private_session_and_filters() {
        let mut history = ShellHistory::in_memory();
        let yt = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
        let web = "https://example.com/lectures/1";
        let raw_addr = "https://example.com/raw";
        let yt_generic = "https://www.youtube.com/watch?v=abcdefghijk";

        history.store_mut().record_source_opened(
            &PlaylistItem::Url(yt.into()),
            Some(100.0),
            false,
            okp_core::nfo_metadata::HistoryTitleUpdate::Set("Real YouTube Talk".into()),
        );
        history.store_mut().record_source_opened(
            &PlaylistItem::Url(web.into()),
            Some(100.0),
            false,
            okp_core::nfo_metadata::HistoryTitleUpdate::Set("Lecture 1: Systems".into()),
        );
        history.store_mut().record_source_opened(
            &PlaylistItem::Url(raw_addr.into()),
            Some(100.0),
            false,
            okp_core::nfo_metadata::HistoryTitleUpdate::Set(raw_addr.into()),
        );
        history.store_mut().record_source_opened(
            &PlaylistItem::Url(yt_generic.into()),
            Some(100.0),
            false,
            okp_core::nfo_metadata::HistoryTitleUpdate::Set("videoplayback".into()),
        );

        assert_eq!(history.saved_url_title(yt), Some("Real YouTube Talk"));
        assert_eq!(history.saved_url_title(web), Some("Lecture 1: Systems"));
        assert_eq!(history.saved_url_title(raw_addr), None);
        assert_eq!(history.saved_url_title(yt_generic), None);

        // Negative control: Private Session hides all saved history titles.
        history.set_private(true);
        assert_eq!(history.saved_url_title(yt), None);
        assert_eq!(history.saved_url_title(web), None);
    }
}
