//! Watch history for a session: resume on open, progress saving, per-file
//! memory and the private session, kept in the [`HistoryStore`] file under the
//! shell's data directory.
//!
//! Lifted from the GTK shell's orchestration (`playlist_ops.rs`: resume on open,
//! per-file preferences, progress and finishing; `playback.rs`: the private
//! session), so a shell over the session does no history file IO and holds no
//! history rules of its own:
//!
//! - An open that names no start position starts where the core resume rule
//!   allows (past the opening part, before the last 30 s or 5%, unfinished), and a
//!   `resumed` event follows once the media has loaded.
//! - Progress is saved every [`PROGRESS_SAVE_INTERVAL`] while playing, and on
//!   pause, close, opening the next media, the session closing and the engine
//!   quitting. Playing to the end marks the entry finished.
//! - The audio and subtitle track, subtitle delay, volume and speed a shell sets
//!   are remembered for that media and applied when it is opened again. They
//!   are written with the next save, or [`PROGRESS_SAVE_INTERVAL`] after the
//!   first unsaved one, so a slider sending many values writes once.
//! - While the private session is on, nothing new is recorded and nothing
//!   remembered is applied. Queries hide all previously watched items.
//!
//! The file is written on a thread of its own (`writer.rs`); the session lock
//! is held only to serialise the document.

pub mod disk;
mod karaoke_badges;
mod missing;
mod shell;
mod store;
#[cfg(test)]
mod tests;
mod wire;
mod writer;

pub(crate) use karaoke_badges::KaraokeBadges;
pub use okp_core::settings::HistoryRetention;
pub use shell::{ShellHistory, apply_mpv_file_choices, mpv_file_choices};
pub use store::{HISTORY_FILE_NAME, HistoryPageRow, HistoryStore, OpenRestore, media_is_there};
pub use wire::{
    HistoryAction, HistoryActionResult, HistoryBucket, HistoryEntry, HistoryEvent, HistoryQuery,
    HistoryQueryResult, HistoryRetentionOption, HistorySection, HistoryState,
};

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use okp_core::hand_picked_tracks::{HandPickedTracks, PickedTracks};
use okp_core::history::{HistoryMarks, HistoryOpenIntent, Preferences};
use okp_core::history_format::{self, LocalDateTime};
use okp_core::nfo_metadata::HistoryTitleUpdate;
use okp_core::player::{
    EndReason, PlaybackStatus, PlayerMachine, TrackInfo, TrackKind as CoreTrackKind,
};
use okp_core::playlist::PlaylistItem;
use okp_core::recents_shelf::{HistoryItem, WelcomeShelf};
use okp_core::watch_activity::{Edit, HistoryCandidate, PreviewGuard, WatchFeed, WatchRow};
use okp_mpv::SeekUnderWay;

use crate::coalesce::Coalescer;
use crate::engine::Engine;
use crate::protocol::{Command, ErrorKind, Event, MediaSource, TrackKind};
use missing::MissingFiles;
pub(crate) use writer::Waker;
use writer::Writer;

/// How often progress is saved while media plays: the GTK shell's cadence.
pub const PROGRESS_SAVE_INTERVAL: Duration = Duration::from_secs(10);

/// The history side of one session.
pub(crate) struct SessionHistory {
    store: HistoryStore,
    snapshot_titles: Option<mpsc::Receiver<BTreeMap<String, String>>>,
    /// Writes the history file; `None` keeps the history in memory only.
    writer: Option<Writer>,
    /// Called after each write; kept so a restarted writer calls it too.
    waker: Option<Waker>,
    /// The session records the delay of each subtitle of the open file itself.
    pub(crate) own_delays: bool,
    private_session: bool,
    retention: HistoryRetention,
    resume_enabled: bool,
    current: Option<Current>,
    /// The engine refused an open, so the history follows nothing. What was open then is in
    /// front still, and this is how that came about.
    behind_refusal: Option<OpenedAs>,
    /// The remembered position [`SessionHistory::prepare`] gave the open being
    /// dispatched.
    prepared_resume: Option<f64>,
    /// The last save failed and has been reported.
    save_failing: bool,
    /// When the oldest change still waiting for a save was recorded.
    unsaved_since: Option<Instant>,
    /// Which remembered files are gone, found out in the background.
    missing: MissingFiles,
}

/// What the engine's latest report means for the media the history follows.
pub(crate) struct Report<'a> {
    /// The current media has just finished loading.
    pub(crate) loaded: bool,
    /// The end of file that ended the current media carried an error.
    pub(crate) end_failed: bool,
    /// The decoder still reports the position where the private session ended.
    pub(crate) hold_playhead: bool,
    /// See [`EngineReport::arriving`].
    pub(crate) arriving: Option<SeekUnderWay>,
    /// The engine's title for the current media.
    pub(crate) title: Option<&'a str>,
}

/// What the engine reports about the current media, in the terms the history
/// rules use: one shape for the session (read from its state machine) and for a
/// shell that drives its own engine ([`ShellHistory::refresh`]).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EngineReport {
    /// The current media has just finished loading.
    pub loaded: bool,
    pub status: PlaybackStatus,
    pub time_pos: Option<f64>,
    /// `time_pos` is the target of a seek that is under way. A server can keep it waiting for long and
    /// then be gone, so it is no place yet, unless the viewer leaves the media now: see
    /// [`SeekUnderWay::is_place_on_leaving`].
    pub arriving: Option<SeekUnderWay>,
    pub duration: Option<f64>,
    /// Why the current media ended, once it has (`status` is `Ended`).
    pub end_reason: Option<EndReason>,
    /// The end of file that ended the current media carried an error.
    pub end_failed: bool,
    /// The title progress writes carry for the current media, when known; the
    /// last one given stands until another is.
    pub title: Option<HistoryTitleUpdate>,
}

/// What following the current media asks of the caller.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Followed {
    /// The media has just loaded: apply these remembered choices to it.
    pub apply: Option<Preferences>,
    /// It was watched to the end and is now marked finished. Holds the duration
    /// its entry keeps, or `None` when no entry changed (a private session, a
    /// source never listed).
    pub finished: Option<Option<f64>>,
}

/// The media the history follows: the one the last accepted open named.
struct Current {
    source: PlaylistItem,
    /// The engine has loaded it.
    loaded: bool,
    /// It was loaded paused and by nobody's choice, as the queue of the last start is. It is no
    /// view, and nothing is stored about it, until the viewer presses Play.
    awaiting_play: bool,
    /// Play arrived before the restored row loaded. List it on the first successful load.
    played_before_load: bool,
    /// The player has paused it for that, and not the viewer.
    held: bool,
    /// The viewer had removed it from History before it began to wait.
    was_removed: bool,
    /// What the viewer has chosen for it before that.
    choices: Preferences,
    /// A private session has begun since it opened. What is chosen from then on is told to nobody.
    passed_private: bool,
    /// A public local video may keep recording if this very open survives the switch.
    resume_public_history: bool,
    /// The clock at the private boundary. Wait for public playback before sampling again.
    private_exit_playhead: Option<Option<f64>>,
    /// The length the engine has told before that.
    duration: Option<f64>,
    /// The remembered position it was opened at, announced once it has loaded.
    resumed_at: Option<f64>,
    /// Remembered tracks and subtitle delay, applied once it has loaded.
    file_choices: Option<Preferences>,
    /// The same once it has loaded, for the delays of its subtitles.
    loaded_choices: Option<Preferences>,
    /// The last position and duration seen while it played.
    sample: Option<(f64, f64)>,
    /// The target of the seek that is under way, with the duration.
    target: Option<(SeekUnderWay, f64, f64)>,
    preview: PreviewGuard,
    /// The title a progress write carries.
    title: HistoryTitleUpdate,
    last_saved: Instant,
    /// Its end has been recorded; nothing more is saved for it.
    ended: bool,
    /// The open continues the page the viewer was already watching: it is not a
    /// new open of it, and what the viewer hid stays hidden.
    continues_page: bool,
    /// The place and duration that open was asked to start at, when a seek asked
    /// for it. It is the viewer's place even if the page never loads.
    asked_place: Option<(f64, f64)>,
    /// An ordinary queue moved on to it: what a private session left on it goes once it loads.
    reached: bool,
    /// How it was opened.
    intent: HistoryOpenIntent,
    /// History had an entry for it then. A private session does not look.
    known: bool,
}

/// How a source came to be open, for a shell that sets it aside before it has come to anything
/// and brings it back later. The return is no open of the viewer's, and no turn of a queue.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenedAs {
    source: PlaylistItem,
    intent: HistoryOpenIntent,
    /// An ordinary queue came to it, and it has not loaded yet, or not played.
    reached: bool,
    /// It waited for the viewer to press Play.
    awaits_play: bool,
    /// The pause in which it waited was the player's own.
    held: bool,
    /// It was removed from History before it began to wait.
    was_removed: bool,
    /// It was of a private session by then.
    passed_private: bool,
    /// What the viewer has chosen for it before that, which is stored nowhere.
    choices: Preferences,
}

impl OpenedAs {
    /// It waited in a pause of the player's own.
    #[must_use]
    pub fn was_held(&self) -> bool {
        self.awaits_play && self.held
    }

    /// Its queue is one of a private session by now: that it came to the source ends nothing.
    pub fn in_private_queue(&mut self) {
        self.reached = false;
    }
}

impl Current {
    fn opened_as(&self) -> OpenedAs {
        OpenedAs {
            source: self.source.clone(),
            intent: self.intent,
            reached: self.reached,
            awaits_play: self.awaiting_play,
            held: self.held,
            was_removed: self.was_removed,
            passed_private: self.passed_private,
            choices: self.choices.clone(),
        }
    }

    /// Nothing the history knew about it is applied or announced once it has loaded.
    fn forget_remembered(&mut self) {
        self.resumed_at = None;
        self.file_choices = None;
        self.known = false;
    }
}

/// The title a progress write carries for the engine's `title`: the engine's
/// title for a URL; a local file keeps whatever the history already holds.
fn engine_title_update(source: &PlaylistItem, title: &str) -> HistoryTitleUpdate {
    match source {
        PlaylistItem::Url(url) if !title.trim().is_empty() && title != url => {
            HistoryTitleUpdate::Set(title.to_owned())
        }
        _ => HistoryTitleUpdate::Preserve,
    }
}

impl SessionHistory {
    /// The history kept in `data_dir`.
    #[cfg(test)]
    pub(crate) fn open(data_dir: &Path) -> Self {
        Self::open_with_retention(data_dir, HistoryRetention::default())
    }

    /// The history kept in `data_dir`, applying `retention` on startup.
    pub(crate) fn open_with_retention(data_dir: &Path, retention: HistoryRetention) -> Self {
        Self::with_store_and_retention(HistoryStore::open(data_dir), retention)
    }

    #[cfg(test)]
    pub(crate) fn with_store(store: HistoryStore) -> Self {
        Self::with_store_and_retention(store, HistoryRetention::default())
    }

    pub(crate) fn with_store_and_retention(
        mut store: HistoryStore,
        retention: HistoryRetention,
    ) -> Self {
        let mut save_failing = false;
        let mut unsaved_since = None;
        if retention.days() > 0 && store.prune_older_than_persisted(retention.days()).is_err() {
            save_failing = true;
            unsaved_since = Some(Instant::now());
        }
        store.recover_youtube_titles(&BTreeMap::new());
        let writer = store.take_file().map(Writer::start);
        Self {
            store,
            snapshot_titles: None,
            writer,
            waker: None,
            own_delays: false,
            private_session: false,
            retention,
            resume_enabled: true,
            current: None,
            behind_refusal: None,
            prepared_resume: None,
            save_failing,
            unsaved_since,
            missing: MissingFiles::new(),
        }
    }

    pub(crate) fn store(&self) -> &HistoryStore {
        &self.store
    }

    /// Checkpoint an uninterrupted local file while it is still public.
    /// Returns whether this decoder can record again when it returns.
    pub(crate) fn checkpoint_public_local(
        &mut self,
        source: &PlaylistItem,
        queue: &mut Coalescer,
    ) -> bool {
        let was_public = self.current.as_ref().is_some_and(|current| {
            current.source == *source && current.loaded && !current.passed_private
        }) && self.store.records(source);
        if was_public {
            self.save_progress(queue, Instant::now());
            if let Some(writer) = &self.writer {
                writer.wait_idle();
            }
            self.collect(queue);
        }
        was_public
    }

    /// The same decoder is public again. Wait for a public sample before
    /// writing its position; the caller holds the playhead until then.
    pub(crate) fn return_public_local(&mut self, source: &PlaylistItem) {
        if let Some(current) = self.current.as_mut().filter(|item| item.source == *source)
            && !self.store.marks(source).removed
        {
            self.store.release_private(source);
            current.passed_private = false;
            current.sample = None;
            current.target = None;
            current.preview = PreviewGuard::new(self.store.resume_position_for_source(source));
        }
    }

    /// Navigation within a guest queue can outlive the private-mode toggle.
    pub(crate) fn suppress_guest_item(&mut self, source: &PlaylistItem) {
        self.store.suppress_private(source);
        if let Some(behind) = &mut self.behind_refusal
            && behind.source == *source
        {
            behind.reached = false;
        }
        if let Some(current) = self.current.as_mut()
            && current.source == *source
        {
            current.reached = false;
            // What is chosen for it is of that session too, also once the session is over.
            current.passed_private = true;
            current.choices = Preferences::default();
            current.forget_remembered();
        }
    }

    /// An open that is none of the viewer's leaves `source` as it was before.
    pub(crate) fn restore_marks(&mut self, source: &PlaylistItem, marks: HistoryMarks) {
        self.store.restore_marks(source, marks);
    }

    pub(crate) fn can_resume(&self) -> bool {
        self.resume_enabled && !self.private_session
    }

    /// Whether what was open before a private session may come back.
    pub(crate) fn resumes_public_media(&self) -> bool {
        self.resume_enabled
    }

    pub(crate) fn defer_restored_open(&mut self) {
        if let Some(current) = &mut self.current
            && !std::mem::replace(&mut current.awaiting_play, true)
        {
            current.was_removed = self.store.marks(&current.source).removed;
        }
    }

    /// The viewer pressed Play on a restored queue, or on what waited in one: it counts as opened
    /// now, as if it had just loaded. What has not loaded yet counts once it has.
    pub(crate) fn play_restored(&mut self, queue: &mut Coalescer, now: Instant) {
        let private_session = self.private_session;
        let Some(current) = self.current.as_mut().filter(|now| now.awaiting_play) else {
            return;
        };
        current.awaiting_play = false;
        current.last_saved = now;
        // To play it is a choice of its own, newer than the one that took it out of History.
        if !current.was_removed && !current.passed_private && !private_session {
            self.store.played_after_removal(&current.source);
        }
        if !current.loaded {
            current.played_before_load = true;
            return;
        }
        if std::mem::take(&mut current.reached) {
            self.store.queue_reached(&current.source);
        }
        self.store.confirmed_open(&current.source, private_session);
        if matches!(current.source, PlaylistItem::Url(_)) || !self.store.knows(&current.source) {
            self.store.record_source_opened(
                &current.source,
                current.duration,
                private_session,
                current.title.clone(),
            );
        }
        let choices = std::mem::take(&mut current.choices);
        self.store
            .record_source_preferences(&current.source, choices, private_session);
        self.flush(queue);
    }

    /// Whether a picture of `source` may be stored for History: History records it, and it is not
    /// new there while it waits for Play.
    pub(crate) fn keeps_pictures_of(&self, source: &PlaylistItem) -> bool {
        let waits = self
            .current
            .as_ref()
            .is_some_and(|current| current.awaiting_play && current.source == *source);
        self.store.records(source) && (!waits || self.store.knows(source))
    }

    /// Whether the viewer has chosen something for what is loaded and waits for Play.
    pub(crate) fn waits_with_choices(&self) -> bool {
        self.current.as_ref().is_some_and(|item| {
            item.awaiting_play && item.loaded && !item.passed_private && !item.choices.is_empty()
        })
    }

    pub(crate) fn hold_for_play(&mut self) {
        self.defer_restored_open();
        if let Some(current) = &mut self.current {
            current.held = true;
        }
    }

    pub(crate) fn release_hold(&mut self) {
        if let Some(current) = &mut self.current {
            current.held = false;
        }
        if let Some(behind) = &mut self.behind_refusal {
            behind.held = false;
        }
    }

    /// Also when something else was refused at once: the engine still has what waits.
    pub(crate) fn is_held(&self) -> bool {
        match &self.current {
            Some(current) => current.awaiting_play && current.held,
            None => self.behind_refusal.as_ref().is_some_and(OpenedAs::was_held),
        }
    }

    pub(crate) fn awaiting_play(&self) -> bool {
        self.current.as_ref().is_some_and(|item| item.awaiting_play)
    }

    /// Enable or disable automatic resume on future opens.
    pub(crate) fn set_resume_enabled(&mut self, enabled: bool) -> bool {
        if self.resume_enabled == enabled {
            return false;
        }
        self.resume_enabled = enabled;
        true
    }

    /// Have `waker` called after each write of the history file, so the
    /// session collects the outcome without waiting for other news.
    pub(crate) fn set_waker(&mut self, waker: Waker) {
        if let Some(writer) = &self.writer {
            writer.set_waker(Waker::clone(&waker));
        }
        self.missing.set_waker(Waker::clone(&waker));
        self.store.set_files_waker(Waker::clone(&waker));
        self.waker = Some(waker);
    }

    /// True once after a background check found a file gone or back.
    pub(crate) fn take_missing_changed(&mut self, now: Instant) -> bool {
        self.store.take_file_answers() | self.missing.take_changed(now)
    }

    /// When the next change of that kind can be told, if one waits.
    pub(crate) fn next_missing_report(&self) -> Option<Instant> {
        self.missing.next_report()
    }

    /// Only check this profile's saved copies when History itself couldn't
    /// supply the name. Never resolve an original playlist or contact YouTube.
    pub(crate) fn load_snapshot_titles(&mut self, config_dir: &Path) {
        use okp_core::playlist_library::{PlaylistContent, PlaylistLibrary, PlaylistSource};
        let Some(library) = PlaylistLibrary::new(config_dir) else {
            return;
        };
        if self.private_session {
            return;
        }
        let pages = self.store.document().missing_youtube_pages();
        if pages.is_empty() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        let wake = self.waker.clone();
        let started = std::thread::Builder::new()
            .name("okp-history-titles".to_owned())
            .spawn(move || {
                let mut titles = BTreeMap::new();
                for playlist in library.list().unwrap_or_default() {
                    let PlaylistContent::Snapshot { entries } = playlist.content else {
                        continue;
                    };
                    for entry in entries {
                        if let PlaylistSource::YouTube { url } = entry.source
                            && pages.contains(&url)
                            && okp_core::youtube_access::is_saved_video_title(&entry.label)
                        {
                            titles.insert(url, entry.label);
                        }
                    }
                }
                if sender.send(titles).is_ok()
                    && let Some(wake) = wake
                {
                    wake();
                }
            });
        if started.is_ok() {
            self.snapshot_titles = Some(receiver);
        }
    }

    /// Read the history file again, as the History page's Try again does after
    /// it could not be read. Whatever is queued is written first; changes not
    /// yet handed to the writer are dropped with the old document.
    pub(crate) fn retry_read(&mut self, queue: &mut Coalescer) {
        if let Some(file) = self.writer.take().and_then(Writer::stop) {
            self.store.put_file(file);
        }
        self.store.retry_read();
        self.save_failing = false;
        self.unsaved_since = None;
        self.writer = self.store.take_file().map(Writer::start);
        if let Some(waker) = &self.waker {
            self.store.set_files_waker(Waker::clone(waker));
            if let Some(writer) = &self.writer {
                writer.set_waker(Waker::clone(waker));
            }
        }
        queue.push_once(Event::History {
            event: HistoryEvent::Changed {},
        });
    }

    /// When the next timed save falls due, if a change is waiting for one.
    pub(crate) fn next_save(&self) -> Option<Instant> {
        self.unsaved_since
            .map(|since| since + PROGRESS_SAVE_INTERVAL)
    }

    /// The command to validate and forward in place of `command`: an open that
    /// names no start position starts at the remembered one, if the resume rule
    /// allows it and the private session is off.
    ///
    /// An open first saves the progress of the media it replaces, so reopening
    /// the media that is playing resumes where it is now.
    pub(crate) fn prepare<'c>(
        &mut self,
        command: &'c Command,
        queue: &mut Coalescer,
    ) -> Cow<'c, Command> {
        let Command::Open {
            source,
            resume_from,
            audio_track,
            subtitle_track,
        } = command
        else {
            self.prepared_resume = None;
            return Cow::Borrowed(command);
        };
        let Some(position) = self.prepare_open(&source.to_item(), *resume_from, queue) else {
            return Cow::Borrowed(command);
        };
        Cow::Owned(Command::Open {
            source: source.clone(),
            resume_from: Some(position),
            audio_track: *audio_track,
            subtitle_track: *subtitle_track,
        })
    }

    /// Get ready to open `source`: save the progress of the media it replaces,
    /// and say where it starts when `start` names no position. That is the
    /// remembered position, if the resume rule allows it and the private session
    /// is off; it is announced (`resumed`) once the media has loaded.
    pub(crate) fn prepare_open(
        &mut self,
        source: &PlaylistItem,
        start: Option<f64>,
        queue: &mut Coalescer,
    ) -> Option<f64> {
        self.prepared_resume = None;
        self.save_on_leaving(queue, Instant::now());
        if start.is_some() {
            return None;
        }
        let position = self
            .store
            .restore_for_open(source, self.private_session, self.resume_enabled)
            .resume_from?;
        self.prepared_resume = Some(position);
        Some(position)
    }

    /// What `source` will get of its subtitles once it has loaded, told before the engine has it:
    /// the choices that [`Self::open_dispatched`] would find now, and over them what the queue gives
    /// it. `hand_picked` has been told of this open already.
    pub(crate) fn will_give(
        &self,
        source: &PlaylistItem,
        hand_picked: HandPickedTracks,
    ) -> okp_mpv::AskGiven {
        let waited = self.current.as_ref();
        let waited = waited
            .filter(|it| it.source == *source)
            .map(|it| &it.choices);
        let behind = self.behind_refusal.as_ref();
        let behind = behind
            .filter(|it| it.source == *source)
            .map(|it| &it.choices);
        let mut choices = self
            .store
            .restore_for_open(source, self.private_session, self.resume_enabled)
            .choices
            .unwrap_or_default();
        if !self.private_session
            && let Some(waited) = waited.or(behind)
        {
            choices.merge(waited.clone());
        }
        let known = !self.private_session && self.store.knows(source);
        let own = known.then(|| {
            let own = self.store.playback_preferences_for_source(source);
            own.unwrap_or_default()
        });
        std::sync::Arc::new(move |tracks| {
            let tracks: Vec<_> = tracks.iter().map(crate::tracks::core_track).collect();
            let of_file = |choices: &Preferences| {
                FileChoices::for_loaded_file(choices, |kind, id| {
                    let mut tracks = tracks.iter();
                    tracks.any(|track| track.kind == kind && track.id == id)
                })
            };
            let own = own.as_ref().map(|own| {
                let own = of_file(own);
                PickedTracks {
                    audio: own.audio,
                    subtitle: own.subtitle,
                    secondary_subtitle: own.secondary_subtitle,
                }
            });
            let picked = hand_picked.clone().loaded(&tracks, own);
            let picked = picked.fitting(&tracks);
            let choices = of_file(&choices);
            [
                picked.subtitle.or(choices.subtitle),
                picked.secondary_subtitle.or(choices.secondary_subtitle),
            ]
        })
    }

    /// Follow an open of `source` the engine was handed (`accepted`) or that
    /// failed: the history now follows `source`, or nothing. Returns the choices
    /// remembered for it; the rest of them are applied once it has loaded.
    pub(crate) fn open_dispatched(
        &mut self,
        source: PlaylistItem,
        accepted: bool,
        intent: HistoryOpenIntent,
    ) -> Option<Preferences> {
        let resumed_at = self.prepared_resume.take();
        // `prepare_open` saved the progress of the media this replaces.
        let replaced = self.current.take();
        if !accepted {
            if let Some(replaced) = replaced {
                self.behind_refusal = Some(replaced.opened_as());
            }
            return None;
        }
        let behind = self.behind_refusal.take();
        if self.private_session {
            // It says nothing about what the viewer removed: that stays out after the session.
            self.store.suppress_private(&source);
        } else {
            self.store.begin_source_open(&source, intent);
        }
        let replaced = replaced.filter(|replaced| replaced.source == source);
        // The viewer clicked the row that waited. What they had chosen for it goes with it, until it
        // has loaded and that is written down. So it does when an open of it was refused in between.
        let behind = behind.filter(|behind| behind.source == source);
        let choices = replaced
            .as_ref()
            .map(|waited| waited.choices.clone())
            .or_else(|| behind.map(|behind| behind.choices))
            .filter(|_| !self.private_session)
            .unwrap_or_default();
        let reached = !self.private_session
            && match replaced {
                // Not another entry: only one that is still on its way goes on being reached.
                Some(replaced) => replaced.reached && intent != HistoryOpenIntent::Explicit,
                None => intent == HistoryOpenIntent::QueueAdvance,
            };
        let mut remembered = self
            .store
            .restore_for_open(&source, self.private_session, self.resume_enabled)
            .choices;
        if !choices.is_empty() {
            let remembered = remembered.get_or_insert_default();
            remembered.merge(choices.clone());
        }
        let known = !self.private_session && self.store.knows(&source);
        self.current = Some(Current {
            preview: PreviewGuard::new(if self.private_session {
                None
            } else {
                self.store.resume_position_for_source(&source)
            }),
            source,
            loaded: false,
            awaiting_play: false,
            played_before_load: false,
            held: false,
            was_removed: false,
            choices,
            passed_private: self.private_session,
            resume_public_history: false,
            private_exit_playhead: None,
            duration: None,
            resumed_at,
            file_choices: remembered.clone(),
            loaded_choices: None,
            sample: None,
            target: None,
            title: HistoryTitleUpdate::Preserve,
            last_saved: Instant::now(),
            ended: false,
            continues_page: false,
            asked_place: None,
            reached,
            intent,
            known,
        });
        remembered
    }

    /// How the media the history follows came to be open.
    pub(crate) fn opened_as(&self) -> Option<OpenedAs> {
        let current = self.current.as_ref().map(Current::opened_as);
        current.or_else(|| self.behind_refusal.clone())
    }

    /// What was set aside is open again: it goes on as it was `opened` at first. The first video
    /// of a page that was not read yet opens as the page did, and a file that an ordinary queue
    /// had come to loses the mark of a private session once it loads. What waited for Play waits
    /// again. Nothing changes when another source is open.
    pub(crate) fn returned_as(&mut self, opened: &OpenedAs) {
        if let Some(current) = self.current.as_mut()
            && current.source == opened.source
        {
            current.intent = opened.intent;
            current.reached = opened.reached && !self.private_session;
            current.awaiting_play = opened.awaits_play;
            current.held = opened.held;
            current.was_removed = opened.was_removed;
            current.passed_private |= opened.passed_private;
            // The viewer can have opened the same file in public meanwhile, which took its mark away.
            // The place it comes back to is still that of the session.
            if opened.passed_private {
                self.store.suppress_private(&current.source);
            }
            if !self.private_session && !opened.choices.is_empty() {
                current.choices = opened.choices.clone();
                let applied = current.file_choices.get_or_insert_default();
                applied.merge(opened.choices.clone());
            }
        }
    }

    /// The tracks that History has for the open media, which has loaded with `tracks`, when it had
    /// an entry for it before that opened. They can be none.
    pub(crate) fn own_tracks(&self, tracks: &[TrackInfo]) -> Option<PickedTracks> {
        let current = self.current.as_ref().filter(|current| current.known)?;
        let choices = self.store.playback_preferences_for_source(&current.source);
        let own = FileChoices::for_loaded_file(&choices.unwrap_or_default(), |kind, id| {
            tracks
                .iter()
                .any(|track| track.kind == kind && track.id == id)
        });
        Some(PickedTracks {
            audio: own.audio,
            subtitle: own.subtitle,
            secondary_subtitle: own.secondary_subtitle,
        })
    }

    /// How the media the history follows was opened. The first video of a playlist page opens
    /// in the place of the page, and in the same way.
    pub(crate) fn current_intent(&self) -> HistoryOpenIntent {
        self.opened_as()
            .map_or(HistoryOpenIntent::Explicit, |opened| opened.intent)
    }

    /// The open just dispatched continues the page that was playing, as a copy that
    /// ran out or a stream that failed does. `asked_place` is the position and the
    /// duration when a seek of the viewer's asked for that place.
    pub(crate) fn continues_same_page(&mut self, asked_place: Option<(f64, f64)>) {
        if let Some(current) = self.current.as_mut() {
            current.continues_page = true;
            current.asked_place = asked_place;
        }
    }

    /// The position History keeps for `source`.
    pub(crate) fn saved_position(&self, source: &PlaylistItem) -> Option<f64> {
        self.store.resume_position_for_source(source)
    }

    /// Whether the row of `source` is hidden from History.
    #[cfg(test)]
    pub(crate) fn hidden_from_history(&self, source: &PlaylistItem) -> Option<bool> {
        self.store.hidden_from_history(source)
    }

    /// Record a choice the user made for the media the history follows (a
    /// track, a delay, the speed). It is written with the next save, not now: a
    /// slider or a held key sends many.
    pub(crate) fn record_choice(&mut self, choice: Preferences, now: Instant) {
        if let Some(current) = &mut self.current {
            if current.awaiting_play {
                if !current.passed_private {
                    current.choices.merge(choice);
                }
                return;
            }
            // It is newer than what is carried to the load. What a private session chooses is not
            // carried: `choices` has only what is the viewer's own in public.
            let public = !current.passed_private && !self.private_session;
            if public && !current.loaded && !current.choices.is_empty() {
                current.choices.merge(choice.clone());
                let applied = current.file_choices.get_or_insert_default();
                applied.merge(choice.clone());
            }
            self.store
                .record_source_preferences(&current.source, choice, self.private_session);
            if self.store.is_dirty() {
                self.unsaved_since.get_or_insert(now);
            }
        }
    }

    /// Follow up a command the state machine accepted. `forwarded` says whether
    /// the engine took it.
    pub(crate) fn dispatched(
        &mut self,
        command: &Command,
        forwarded: bool,
        intent: HistoryOpenIntent,
        machine: &PlayerMachine,
        engine: &dyn Engine,
        queue: &mut Coalescer,
    ) {
        if let Command::Open { source, .. } = command {
            let remembered = self.open_dispatched(source.to_item(), forwarded, intent);
            // Volume and speed are engine-global, so they can be set before the
            // media loads and it starts with them.
            if let Some(remembered) = remembered {
                if let Some(volume) = remembered.volume.filter(|volume| volume.is_finite()) {
                    forward(engine, &Command::SetVolume { volume }, queue);
                }
                if let Some(speed) = remembered.speed.filter(|speed| speed.is_finite()) {
                    forward(engine, &Command::SetSpeed { speed }, queue);
                }
            }
            return;
        }
        self.prepared_resume = None;
        let now = Instant::now();
        let choice = match command {
            Command::Open { .. } => return,
            Command::Close {} => {
                self.save_on_leaving(queue, now);
                self.current = None;
                self.behind_refusal = None;
                return;
            }
            Command::SetPaused { .. } | Command::TogglePause {} => {
                if machine.status() == PlaybackStatus::Paused {
                    self.save_progress(queue, now);
                } else if forwarded && machine.status() == PlaybackStatus::Playing {
                    self.play_restored(queue, now);
                }
                return;
            }
            Command::SetVolume { volume } => Preferences {
                volume: Some(*volume),
                ..Preferences::default()
            },
            Command::SetSpeed { speed } => Preferences {
                speed: Some(*speed),
                ..Preferences::default()
            },
            Command::SelectTrack {
                kind: TrackKind::Audio,
                id,
            } => Preferences {
                audio_enabled: Some(id.is_some()),
                audio_track_id: *id,
                ..Preferences::default()
            },
            Command::SelectTrack {
                kind: TrackKind::Subtitle,
                id,
            } => Preferences {
                subtitle_enabled: Some(id.is_some()),
                subtitle_track_id: *id,
                ..Preferences::default()
            },
            Command::SetSubtitleDelay { seconds } => Preferences {
                subtitle_delay: Some(*seconds),
                ..Preferences::default()
            },
            Command::SetSubtitleScale { scale } => Preferences {
                subtitle_scale: Some(*scale),
                ..Preferences::default()
            },
            Command::AudioSettings {
                action: crate::protocol::AudioSettingsAction::SetDelay { seconds },
            } => Preferences {
                audio_delay: Some(*seconds),
                ..Preferences::default()
            },
            // An invoked registry command arrives here as the command it stands
            // for, a playlist item as the `open` that plays it, and a volume
            // nudge or mute toggle as the `set_volume` or `set_mute` it became.
            Command::Seek { .. }
            | Command::SetMute { .. }
            | Command::History { .. }
            | Command::InvokeCommand { .. }
            | Command::Playlist { .. }
            | Command::NudgeVolume { .. }
            | Command::ToggleMute {}
            // An added subtitle file is not remembered by path yet.
            | Command::AddSubtitle { .. }
            | Command::NudgeSubtitleScale { .. }
            | Command::SetAppearanceTheme { .. }
            | Command::SetPlaybackSettings { .. }
            | Command::AudioSettings { .. }
            | Command::Lyrics { .. }
            | Command::Karaoke { .. }
            | Command::ConfigureUrlResolver { .. }
            | Command::PrefetchUrl { .. }
            | Command::CancelUrlOpen { .. }
            | Command::RestoreQueue {}
            | Command::PlayOn { .. }
            | Command::DiscardQueueResume {}
            | Command::CloseForQuit { .. }
            | Command::HandleLink { .. }
            | Command::HandleLaunchArgs { .. }
            | Command::SetUriSchemeHandling { .. }
            | Command::Chapters { .. }
            | Command::SelectCaption { .. }
            | Command::ReplayCache { .. }
            | Command::SeekDetails { .. }
            | Command::Screenshot { .. }
            | Command::ClipExport { .. }
            | Command::VideoSettings { .. }
            | Command::SetMpvConfig { .. }
            | Command::EditShortcuts { .. }
            | Command::Subtitles { .. }
            | Command::SaveVideo { .. }
            | Command::YoutubeAccess { .. } => return,
        };
        // The value the shell just set, not the engine's next report of it,
        // which may still hold the previous value. It is written with the next
        // save, not now: a slider or a held key sends many.
        if forwarded && !(self.own_delays && matches!(command, Command::SetSubtitleDelay { .. })) {
            self.record_choice(choice, now);
        }
    }

    pub(crate) fn take_loaded_choices(&mut self) -> Option<Preferences> {
        self.current.as_mut()?.loaded_choices.take()
    }

    /// Record a per-file secondary subtitle selection for the currently loaded media.
    pub(crate) fn record_secondary_subtitle(&mut self, id: Option<i64>, now: Instant) {
        let choice = Preferences {
            secondary_subtitle_enabled: Some(id.is_some()),
            secondary_subtitle_track_id: id,
            ..Preferences::default()
        };
        self.record_choice(choice, now);
    }

    pub(crate) fn remembered_video_geometry(
        &self,
    ) -> Option<okp_core::video_geometry::VideoGeometry> {
        if self.private_session {
            return None;
        }
        self.current.as_ref()?.file_choices.as_ref()?.video_geometry
    }

    pub(crate) fn record_video_geometry(
        &mut self,
        geometry: okp_core::video_geometry::VideoGeometry,
        now: Instant,
    ) {
        let choice = Preferences {
            video_geometry: Some(geometry),
            ..Preferences::default()
        };
        self.record_choice(choice, now);
    }

    /// Fold in the session state after the engine's latest report, collect
    /// what the writer did, and save if a change has waited long enough. Returns the second
    /// subtitle, or none, that came back with a file that has loaded.
    pub(crate) fn refresh(
        &mut self,
        report: Report<'_>,
        machine: &PlayerMachine,
        engine: &dyn Engine,
        queue: &mut Coalescer,
        now: Instant,
        before_subtitles: &mut dyn FnMut(&FileChoices),
    ) -> Option<Option<i64>> {
        let snapshot = machine.snapshot();
        let title = match (&self.current, report.title) {
            (Some(current), Some(title)) => Some(engine_title_update(&current.source, title)),
            _ => None,
        };
        let observed = EngineReport {
            loaded: report.loaded,
            status: snapshot.status,
            time_pos: snapshot.time_pos.filter(|_| !report.hold_playhead),
            arriving: report.arriving,
            duration: snapshot.duration,
            end_reason: snapshot.end_reason,
            end_failed: report.end_failed,
            title,
        };
        let followed = self.observe(observed, queue, now);
        if let Some(mut choices) = followed.apply {
            if let Some(current) = &mut self.current
                && !crate::session::is_server_film(&current.source)
            {
                // Each subtitle gets its own (#1880).
                current.loaded_choices = Some(choices.clone());
                choices.subtitle_delay = None;
            }
            return apply_file_choices(&choices, &snapshot.tracks, engine, queue, before_subtitles);
        }
        None
    }

    /// Collect what the writer did, follow the current media through what the
    /// engine reports, and save if a change has waited long enough. The shared
    /// half of [`SessionHistory::refresh`] and [`ShellHistory::refresh`].
    pub(crate) fn observe(
        &mut self,
        observed: EngineReport,
        queue: &mut Coalescer,
        now: Instant,
    ) -> Followed {
        self.collect(queue);
        let followed = self.follow_current(observed, queue, now);
        if self.next_save().is_some_and(|due| now >= due) {
            self.flush(queue);
        }
        followed
    }

    fn follow_current(
        &mut self,
        observed: EngineReport,
        queue: &mut Coalescer,
        now: Instant,
    ) -> Followed {
        let EngineReport {
            loaded,
            status,
            time_pos,
            arriving,
            duration,
            end_reason,
            end_failed,
            title,
        } = observed;
        let mut followed = Followed::default();
        let private_session = self.private_session;
        let Some(current) = self.current.as_mut() else {
            return followed;
        };
        if current.awaiting_play && (loaded || current.loaded) {
            // For the moment it plays.
            if let Some(title) = &title {
                current.title = title.clone();
            }
            current.duration = duration.or(current.duration);
        }
        if loaded && !current.loaded {
            current.loaded = true;
            self.missing.is_there(&current.source.history_key());
            current.last_saved = now;
            followed.apply = current.file_choices.take();
            // Restore tracks and geometry immediately. Even a late EOF must
            // leave recency, progress and dismissals intact until Play.
            if current.awaiting_play {
                return followed;
            }
            // From here the reported positions are the viewer's place.
            current.asked_place = None;
            if std::mem::take(&mut current.reached) {
                self.store.queue_reached(&current.source);
            }
            if !current.continues_page {
                self.store.confirmed_open(&current.source, private_session);
            }
            if let Some(position) = current.resumed_at.take() {
                queue.push(Event::History {
                    event: HistoryEvent::Resumed { position },
                });
                queue.push(Event::Notice {
                    text: crate::status::resumed_notice(position),
                });
            }
            current.title = title.clone().unwrap_or(HistoryTitleUpdate::Preserve);
            let list_now = matches!(current.source, PlaylistItem::Url(_))
                || current.played_before_load && !self.store.knows(&current.source);
            if list_now {
                // A live stream may never report a duration, so a URL is recorded
                // as soon as it opens rather than at its first progress save.
                let update = current.title.clone();
                self.store
                    .record_source_opened(&current.source, duration, private_session, update);
            }
            let choices = std::mem::take(&mut current.choices);
            self.store
                .record_source_preferences(&current.source, choices, private_session);
            // A short load can close in this same report. Record the end for
            // this source before the playlist opens the next one.
            if status != PlaybackStatus::Ended {
                if list_now {
                    self.flush(queue);
                } else if self.store.is_dirty() {
                    self.unsaved_since.get_or_insert(now);
                }
                return followed;
            }
        }
        if !current.loaded || current.awaiting_play || current.ended {
            return followed;
        }
        if let Some(title) = title {
            current.title = title;
        }
        match status {
            PlaybackStatus::Playing | PlaybackStatus::Paused => {
                if let Some(at_exit) = current.private_exit_playhead {
                    if status != PlaybackStatus::Playing
                        || arriving.is_some()
                        || time_pos.is_none_or(|position| {
                            !position.is_finite() || Some(position) == at_exit
                        })
                    {
                        return followed;
                    }
                    current.private_exit_playhead = None;
                }
                if let (Some(position), Some(duration)) = (time_pos, duration)
                    && position.is_finite()
                    && duration.is_finite()
                    && duration > 0.0
                {
                    current.target = arriving.map(|seek| (seek, position, duration));
                    if arriving.is_none() {
                        current
                            .preview
                            .observe(now, position, status == PlaybackStatus::Playing);
                        current.sample = Some((position, duration));
                    }
                }
                if status == PlaybackStatus::Playing
                    && now >= current.last_saved + PROGRESS_SAVE_INTERVAL
                {
                    self.save_progress(queue, now);
                }
            }
            PlaybackStatus::Ended => {
                // Judged by the end of file itself: the machine's last error may
                // be any earlier failure, such as a refused seek.
                let watched_to_the_end = end_reason == Some(EndReason::Eof) && !end_failed;
                if watched_to_the_end {
                    current.ended = true;
                    let source = current.source.clone();
                    // A short video can finish before its first periodic save.
                    // Preserve the last actual sample through the usual private
                    // and removal guards. EOF alone never creates a record.
                    if current.sample.is_some() {
                        self.store.record_sample(
                            &source,
                            current.sample,
                            private_session,
                            current.title.clone(),
                        );
                    }
                    followed.finished =
                        Some(self.store.mark_source_finished(&source, private_session));
                    self.flush(queue);
                } else {
                    self.save_progress(queue, now);
                    if let Some(current) = self.current.as_mut() {
                        current.ended = true;
                    }
                }
            }
            PlaybackStatus::Idle | PlaybackStatus::Opening => {}
        }
        followed
    }

    /// Save the current media's progress and everything else unsaved because
    /// the session is closing, and wait until the file is written.
    pub(crate) fn quit(&mut self, queue: &mut Coalescer) {
        self.save_on_leaving(queue, Instant::now());
        if let Some(writer) = &self.writer {
            writer.wait_idle();
        }
    }

    /// The connection was lost, and the open media was last played at `place`. What was seen of it
    /// later is the target of a seek that never arrived.
    pub(crate) fn cut_short(&mut self, place: f64) {
        let Some(current) = self.current.as_mut() else {
            return;
        };
        current.target = None;
        if let Some((position, _)) = current.sample.as_mut().filter(|_| place.is_finite()) {
            *position = place;
        }
    }

    /// [`Self::save_progress`] when the viewer leaves the current media: closes it, opens another or
    /// quits. The clock can be ahead of the picture then.
    fn save_on_leaving(&mut self, queue: &mut Coalescer, now: Instant) {
        let mut played = None;
        if let Some(current) = self.current.as_mut()
            && let Some((seek, position, duration)) = current.target
            && seek.is_place_on_leaving(now)
        {
            played = Some((current.sample, current.preview.clone()));
            current.preview.observe(now, position, false);
            current.sample = Some((position, duration));
        }
        self.save_progress(queue, now);
        // A window that was to close can stay, and then the server can turn out to be gone.
        if let Some(current) = self.current.as_mut()
            && let Some((sample, preview)) = played
        {
            (current.sample, current.preview) = (sample, preview);
        }
    }

    /// Record where the current media is, if it has loaded and has not ended,
    /// and save everything unsaved.
    fn save_progress(&mut self, queue: &mut Coalescer, now: Instant) {
        if let Some(current) = self.current.as_mut() {
            current.last_saved = now;
            if current.loaded
                && !current.awaiting_play
                && !current.ended
                && current.private_exit_playhead.is_none()
            {
                if let Some((position, _)) = current.sample
                    && current.preview.protects(position)
                {
                    self.store
                        .record_preview(&current.source, position, self.private_session);
                } else {
                    self.store.record_sample(
                        &current.source,
                        current.sample,
                        self.private_session,
                        current.title.clone(),
                    );
                    if !self.private_session && current.sample.is_some() {
                        current.preview = PreviewGuard::new(
                            self.store.resume_position_for_source(&current.source),
                        );
                    }
                }
            } else if !current.loaded
                && let Some(place) = current.asked_place.take()
            {
                // The page was still opening at the place a seek asked for.
                self.store.record_sample(
                    &current.source,
                    Some(place),
                    self.private_session,
                    HistoryTitleUpdate::Preserve,
                );
            }
        }
        self.flush(queue);
    }

    /// Hand what changed to the writer and tell the shell. Only the document is
    /// made here; the writer thread writes it.
    fn flush(&mut self, queue: &mut Coalescer) {
        self.unsaved_since = None;
        if !self.store.is_dirty() {
            return;
        }
        queue.push_once(Event::History {
            event: HistoryEvent::Changed {},
        });
        match self.store.take_unsaved() {
            Ok(Some(document)) => {
                if let Some(writer) = &self.writer {
                    writer.submit(document);
                }
            }
            Ok(None) => {}
            Err(error) => self.save_result(Err(error), queue),
        }
    }

    /// Fold in what the writer has done since the last look.
    fn collect(&mut self, queue: &mut Coalescer) {
        if self.store.take_file_answers() {
            queue.push_once(Event::History {
                event: HistoryEvent::Changed {},
            });
        }
        if let Some(titles) = self
            .snapshot_titles
            .as_ref()
            .and_then(|rx| rx.try_recv().ok())
        {
            self.snapshot_titles = None;
            if !self.private_session
                && !titles.is_empty()
                && self.store.recover_youtube_titles(&titles)
            {
                queue.push_once(Event::History {
                    event: HistoryEvent::Changed {},
                });
            }
        }
        let Some(outcome) = self.writer.as_ref().and_then(Writer::take_outcome) else {
            return;
        };
        if outcome.moved_aside {
            // The page reports where the unreadable file went.
            queue.push_once(Event::History {
                event: HistoryEvent::Changed {},
            });
        }
        self.save_result(outcome.result, queue);
    }

    /// Report a failed save once until one succeeds. The history is kept, and
    /// written again with the next save.
    fn save_result(&mut self, result: io::Result<()>, queue: &mut Coalescer) {
        match result {
            Ok(()) => self.save_failing = false,
            Err(error) => {
                self.store.mark_unsaved();
                self.unsaved_since.get_or_insert_with(Instant::now);
                if !std::mem::replace(&mut self.save_failing, true) {
                    queue.push(Event::History {
                        event: HistoryEvent::SaveFailed {
                            message: format!("the history could not be saved: {error}"),
                        },
                    });
                }
            }
        }
    }

    /// Where the file that could not be read was moved, once it has been.
    fn unreadable_copy(&self) -> Option<PathBuf> {
        match &self.writer {
            Some(writer) => writer.kept(),
            None => self.store.unreadable_copy().map(Path::to_path_buf),
        }
    }

    #[cfg(test)]
    pub(crate) fn probe(&self) -> Option<writer::Probe> {
        self.writer.as_ref().map(Writer::probe)
    }

    /// Whether the private session is currently enabled.
    #[must_use]
    pub(crate) fn is_private(&self) -> bool {
        self.private_session
    }

    /// Whether watch history is backed by a persistent on-disk `history.json` writer.
    #[must_use]
    pub(crate) fn has_persistent_store(&self) -> bool {
        self.writer.is_some()
    }

    /// Remembered title for an online URL in watch history, if present.
    #[must_use]
    pub(crate) fn title_for_url(&self, url: &str) -> Option<String> {
        self.store
            .search("")
            .into_iter()
            .find(|item| item.path == url)
            .map(|item| item.title)
    }

    /// Rename the open URL without recording a new open or a progress sample.
    pub(crate) fn enrich_current_url_title(
        &mut self,
        url: &str,
        title: &str,
        queue: &mut Coalescer,
    ) {
        if let Some(current) = &mut self.current
            && matches!(&current.source, PlaylistItem::Url(key) if key == url)
        {
            current.title = engine_title_update(&current.source, title);
            if current.loaded
                && !current.awaiting_play
                && self
                    .store
                    .enrich_url_title(&current.source, title, self.private_session)
            {
                self.flush(queue);
            }
        }
    }

    /// Look up the actual metadata, never the fallback produced for a card.
    pub(crate) fn saved_youtube_title(&self, url: &str) -> Option<&str> {
        if self.private_session {
            return None;
        }
        self.store
            .document()
            .files
            .get(url)
            .filter(|entry| !entry.view.hidden_from_history)
            .and_then(|entry| entry.title.as_deref())
            .filter(|title| okp_core::youtube_access::is_video_title(title))
    }

    /// Look up the saved metadata title for any URL in history, never a card
    /// fallback or raw address, and never in Private Session.
    pub(crate) fn saved_url_title(&self, url: &str) -> Option<&str> {
        if self.private_session {
            return None;
        }
        let title = self
            .store
            .document()
            .files
            .get(url)
            .filter(|entry| !entry.view.hidden_from_history)
            .and_then(|entry| entry.title.as_deref())
            .map(str::trim)
            .filter(|title| !title.is_empty())?;
        if okp_core::youtube_open::is_youtube_url(url) {
            okp_core::youtube_access::is_video_title(title).then_some(title)
        } else {
            (!crate::media_info::is_address(title)).then_some(title)
        }
    }

    pub(crate) fn visible_youtube_titles(&self) -> BTreeMap<String, String> {
        if self.private_session {
            return BTreeMap::new();
        }
        self.store.document().known_youtube_titles()
    }

    /// Sorted `(time, custom_title)` bookmarks persisted for `source`.
    #[must_use]
    pub(crate) fn bookmarks_for(&self, source: &PlaylistItem) -> Vec<(f64, Option<String>)> {
        self.store.named_bookmarks(source)
    }

    /// Persist a bookmark at `time` (optionally named) for `source`. Rolls back on IO failure
    /// and never mutates in Private Session.
    pub(crate) fn add_bookmark(
        &mut self,
        source: &PlaylistItem,
        time: f64,
        title: Option<&str>,
        queue: &mut Coalescer,
    ) -> crate::chapters::ChaptersActionResult {
        use crate::chapters::ChaptersActionResult;
        use okp_core::history::HistoryWriteResult;

        self.collect(queue);
        let writer = self.writer.as_ref();
        match self
            .store
            .add_bookmark_with(source, time, title, self.private_session, |document| {
                writer.map_or(Ok(()), |writer| writer.write_now(document))
            }) {
            Ok(HistoryWriteResult::Changed) => {
                self.save_failing = false;
                self.unsaved_since = None;
                queue.push_once(Event::History {
                    event: HistoryEvent::Changed {},
                });
                let clock = okp_core::time_code::format_clock(time);
                let message = match title.and_then(okp_core::bookmarks::normalize_title) {
                    Some(clean) => format!("Bookmarked “{clean}” at {clock}"),
                    None => format!("Bookmarked {clock}"),
                };
                ChaptersActionResult::Done { message }
            }
            Ok(HistoryWriteResult::Unchanged) => ChaptersActionResult::Unchanged {
                message: "Bookmark already here".to_owned(),
            },
            Ok(HistoryWriteResult::Suppressed) => ChaptersActionResult::Suppressed {
                message: okp_core::history::bookmark_suppressed_notice(
                    self.private_session,
                    okp_core::history::BookmarkWrite::Add,
                )
                .to_owned(),
            },
            Err(error) => {
                self.store.mark_unsaved();
                self.unsaved_since.get_or_insert_with(Instant::now);
                ChaptersActionResult::Failed {
                    message: format!("Couldn’t save bookmark: {error}"),
                }
            }
        }
    }

    /// Persist a bookmark rename for `source`. Rolls back on IO failure and never mutates
    /// in Private Session.
    pub(crate) fn rename_bookmark(
        &mut self,
        source: &PlaylistItem,
        time: f64,
        title: &str,
        queue: &mut Coalescer,
    ) -> crate::chapters::ChaptersActionResult {
        use crate::chapters::ChaptersActionResult;
        use okp_core::history::HistoryWriteResult;

        self.collect(queue);
        let writer = self.writer.as_ref();
        match self.store.rename_bookmark_with(
            source,
            time,
            title,
            self.private_session,
            |document| writer.map_or(Ok(()), |writer| writer.write_now(document)),
        ) {
            Ok(HistoryWriteResult::Changed) => {
                self.save_failing = false;
                self.unsaved_since = None;
                queue.push_once(Event::History {
                    event: HistoryEvent::Changed {},
                });
                ChaptersActionResult::Done {
                    message: "Bookmark renamed".to_owned(),
                }
            }
            Ok(HistoryWriteResult::Unchanged) => ChaptersActionResult::Unchanged {
                message: "Bookmark name unchanged".to_owned(),
            },
            Ok(HistoryWriteResult::Suppressed) => ChaptersActionResult::Suppressed {
                message: okp_core::history::bookmark_suppressed_notice(
                    self.private_session,
                    okp_core::history::BookmarkWrite::Rename,
                )
                .to_owned(),
            },
            Err(error) => {
                self.store.mark_unsaved();
                self.unsaved_since.get_or_insert_with(Instant::now);
                ChaptersActionResult::Failed {
                    message: format!("Couldn’t save bookmark: {error}"),
                }
            }
        }
    }

    /// Persist a bookmark deletion for `source`. Allowed in Private Session; rolls back on IO failure.
    pub(crate) fn remove_bookmark(
        &mut self,
        source: &PlaylistItem,
        time: f64,
        queue: &mut Coalescer,
    ) -> crate::chapters::ChaptersActionResult {
        use crate::chapters::ChaptersActionResult;

        self.collect(queue);
        let writer = self.writer.as_ref();
        match self.store.remove_bookmark_with(source, time, |document| {
            writer.map_or(Ok(()), |writer| writer.write_now(document))
        }) {
            Ok(true) => {
                self.save_failing = false;
                self.unsaved_since = None;
                queue.push_once(Event::History {
                    event: HistoryEvent::Changed {},
                });
                ChaptersActionResult::Done {
                    message: "Bookmark removed".to_owned(),
                }
            }
            Ok(false) => ChaptersActionResult::Unchanged {
                message: String::new(),
            },
            Err(error) => {
                self.store.mark_unsaved();
                self.unsaved_since.get_or_insert_with(Instant::now);
                ChaptersActionResult::Failed {
                    message: format!("Couldn’t remove bookmark: {error}"),
                }
            }
        }
    }

    /// Carry out a history action.
    pub(crate) fn act(
        &mut self,
        action: &HistoryAction,
        queue: &mut Coalescer,
    ) -> HistoryActionResult {
        match action {
            HistoryAction::SetPrivate { enabled } => {
                if self.private_session == *enabled {
                    return HistoryActionResult::Unchanged {};
                }
                self.private_session = *enabled;
                if let Some(behind) = &mut self.behind_refusal {
                    behind.reached = false;
                }
                if *enabled && let Some(current) = self.current.as_mut() {
                    // Saving a guest sample after switching back would reveal it.
                    // Only a public continuation or later public open can release the guard.
                    self.store.suppress_private(&current.source);
                    current.reached = false;
                    current.passed_private = true;
                    // Nothing remembered is applied to media opened just before.
                    current.forget_remembered();
                }
                queue.push(Event::History {
                    event: HistoryEvent::PrivateSession { enabled: *enabled },
                });
                HistoryActionResult::Done {}
            }
            HistoryAction::SetContinueHidden { .. }
            | HistoryAction::SetHistoryHidden { .. }
            | HistoryAction::SetCategory { .. }
            | HistoryAction::SetRemoteHidden { .. } => {
                if self.private_session {
                    return HistoryActionResult::Unchanged {};
                }
                self.collect(queue);
                let writer = self.writer.as_ref();
                let result = self.store.edit_document(
                    |history| match action {
                        HistoryAction::SetContinueHidden { source, hidden } => history.edit_view(
                            &source.to_item().history_key(),
                            Edit::ContinueHidden(*hidden),
                        ),
                        HistoryAction::SetHistoryHidden { source, hidden } => history.edit_view(
                            &source.to_item().history_key(),
                            Edit::HistoryHidden(*hidden),
                        ),
                        HistoryAction::SetCategory { source, category } => history
                            .edit_view(&source.to_item().history_key(), Edit::Category(*category)),
                        HistoryAction::SetRemoteHidden {
                            id,
                            updated_at_unix,
                            from_history,
                            hidden,
                        } => history.remote_dismissals.set_hidden(
                            id,
                            *updated_at_unix,
                            *from_history,
                            *hidden,
                        ),
                        _ => false,
                    },
                    |document| writer.map_or(Ok(()), |writer| writer.write_now(document)),
                );
                match result {
                    Ok(true) => {
                        self.save_failing = false;
                        self.unsaved_since = None;
                        queue.push_once(Event::History {
                            event: HistoryEvent::Changed {},
                        });
                        HistoryActionResult::Done {}
                    }
                    Ok(false) => HistoryActionResult::Unchanged {},
                    Err(error) => HistoryActionResult::Failed {
                        message: format!("the history could not be saved: {error}"),
                    },
                }
            }
            HistoryAction::Remove { source } => {
                let source = source.to_item();
                let active = self
                    .current
                    .as_ref()
                    .is_some_and(|current| current.source == source);
                self.collect(queue);
                // The shell is told whether the removal was saved, so this one
                // write is waited for. It carries every unsaved change with it.
                let writer = self.writer.as_ref();
                let removed = self.store.remove_source_with(&source, active, |document| {
                    writer.map_or(Ok(()), |writer| writer.write_now(document))
                });
                match removed {
                    Ok(true) => {
                        if active && let Some(current) = self.current.as_mut() {
                            current.forget_remembered();
                        }
                        self.save_failing = false;
                        self.unsaved_since = None;
                        queue.push_once(Event::History {
                            event: HistoryEvent::Changed {},
                        });
                        HistoryActionResult::Done {}
                    }
                    Ok(false) => HistoryActionResult::Unchanged {},
                    Err(error) => {
                        // Changes made before the removal may not be on disk.
                        self.store.mark_unsaved();
                        self.unsaved_since.get_or_insert_with(Instant::now);
                        HistoryActionResult::Failed {
                            message: format!("the history could not be saved: {error}"),
                        }
                    }
                }
            }
            HistoryAction::Relocate { source, to } => {
                if self.private_session {
                    return HistoryActionResult::Unchanged {};
                }
                let (from, to) = (source.to_item(), to.to_item());
                let failed = |message: &str| HistoryActionResult::Failed {
                    message: message.to_owned(),
                };
                let PlaylistItem::Local(chosen) = &to else {
                    return failed("The chosen file is not there.");
                };
                if !okp_core::media_formats::is_media(to.history_key()) {
                    return failed("The chosen file is not a video or audio file.");
                }
                match self.missing.is_chosen_there(chosen.clone()) {
                    Some(true) => {}
                    Some(false) => return failed("The chosen file is not there."),
                    None => return failed("The disk of the chosen file did not answer."),
                }
                self.collect(queue);
                let active = self.current.as_ref().is_some_and(|c| c.source == from);
                let writer = self.writer.as_ref();
                let moved = self.store.relocate_with(&from, &to, active, |document| {
                    writer.map_or(Ok(()), |writer| writer.write_now(document))
                });
                if matches!(moved, Ok(true)) {
                    self.missing.is_there(&to.history_key());
                }
                self.saved_edit(moved, queue)
            }
            HistoryAction::RemoveMissing { sources } => {
                if self.private_session {
                    return HistoryActionResult::Unchanged {};
                }
                // Only what the user was shown and confirmed, and only if still gone.
                let mut keys = self.store.local_keys();
                let confirmed: BTreeSet<_> = sources
                    .iter()
                    .map(|source| source.to_item().history_key())
                    .collect();
                keys.retain(|key| confirmed.contains(key));
                let Some(missing::LastLook { gone, in_doubt }) = self.missing.confirm(keys) else {
                    return HistoryActionResult::Failed {
                        message: "the disk did not answer in time; nothing was removed".to_owned(),
                    };
                };
                if gone.is_empty() && in_doubt {
                    return HistoryActionResult::Failed {
                        message: "it is not certain that these files are gone; nothing was removed"
                            .to_owned(),
                    };
                }
                self.collect(queue);
                let active = self.current.as_ref().map(|current| current.source.clone());
                let writer = self.writer.as_ref();
                let removed = self
                    .store
                    .remove_keys_with(&gone, active.as_ref(), |document| {
                        writer.map_or(Ok(()), |writer| writer.write_now(document))
                    });
                self.saved_edit(removed.map(|count| count > 0), queue)
            }
            HistoryAction::Clear {} => self.clear(queue),
            HistoryAction::SetRetention { retention } => {
                self.apply_retention(*retention, false, queue)
            }
            HistoryAction::CommitTrashed { source } => {
                let item = source.to_item();
                if !matches!(item, PlaylistItem::Local(_)) {
                    return HistoryActionResult::Failed {
                        message: "Only local files can be moved to Trash.".to_owned(),
                    };
                }
                let active = self
                    .current
                    .as_ref()
                    .is_some_and(|current| current.source == item);
                self.commit_trashed(&item, active, queue)
            }
            // Carried out by the session: an open that may play the replay cache.
            HistoryAction::Open { .. } => HistoryActionResult::Failed {
                message: "History Open is handled by the session".to_owned(),
            },
        }
    }

    /// Report an edit that was written at once, or rolled back when it could not be.
    fn saved_edit(
        &mut self,
        result: io::Result<bool>,
        queue: &mut Coalescer,
    ) -> HistoryActionResult {
        match result {
            Ok(true) => {
                self.save_failing = false;
                self.unsaved_since = None;
                queue.push_once(Event::History {
                    event: HistoryEvent::Changed {},
                });
                HistoryActionResult::Done {}
            }
            Ok(false) => HistoryActionResult::Unchanged {},
            Err(error) => {
                // Changes made before this edit may not be on disk.
                self.store.mark_unsaved();
                self.unsaved_since.get_or_insert_with(Instant::now);
                HistoryActionResult::Failed {
                    message: format!("the history could not be saved: {error}"),
                }
            }
        }
    }

    /// Update the active retention policy after settings persistence and prune
    /// entries strictly older than the selected window.
    pub(crate) fn apply_retention(
        &mut self,
        retention: HistoryRetention,
        setting_changed: bool,
        queue: &mut Coalescer,
    ) -> HistoryActionResult {
        self.collect(queue);
        let changed = setting_changed || self.retention != retention;
        self.retention = retention;
        let writer = self.writer.as_ref();
        match self
            .store
            .prune_older_than_with(retention.days(), |document| {
                writer.map_or(Ok(()), |writer| writer.write_now(document))
            }) {
            Ok(removed) => {
                if removed > 0 {
                    self.save_failing = false;
                    self.unsaved_since = None;
                }
                if changed || removed > 0 {
                    queue.push_once(Event::History {
                        event: HistoryEvent::Changed {},
                    });
                    HistoryActionResult::Done {}
                } else {
                    HistoryActionResult::Unchanged {}
                }
            }
            Err(error) => {
                self.store.mark_unsaved();
                self.unsaved_since.get_or_insert_with(Instant::now);
                if changed {
                    queue.push_once(Event::History {
                        event: HistoryEvent::Changed {},
                    });
                }
                HistoryActionResult::Failed {
                    message: format!("the history could not be saved: {error}"),
                }
            }
        }
    }

    /// Clear all watch-history rows without deleting media files.
    pub(crate) fn clear(&mut self, queue: &mut Coalescer) -> HistoryActionResult {
        self.collect(queue);
        let active_source = self.current.as_ref().map(|current| current.source.clone());
        let writer = self.writer.as_ref();
        match self.store.clear_with(active_source.as_ref(), |document| {
            writer.map_or(Ok(()), |writer| writer.write_now(document))
        }) {
            Ok(true) => {
                if let Some(current) = self.current.as_mut() {
                    current.forget_remembered();
                }
                self.save_failing = false;
                self.unsaved_since = None;
                queue.push_once(Event::History {
                    event: HistoryEvent::Changed {},
                });
                HistoryActionResult::Done {}
            }
            Ok(false) => HistoryActionResult::Unchanged {},
            Err(error) => {
                self.store.mark_unsaved();
                self.unsaved_since.get_or_insert_with(Instant::now);
                HistoryActionResult::Failed {
                    message: format!("the history could not be saved: {error}"),
                }
            }
        }
    }

    /// Commit the history half of a confirmed native Trash operation. If
    /// `unload_current` is true, the active source stays suppressed even when
    /// persisting `history.json` fails so unloading cannot resurrect the row.
    pub(crate) fn commit_trashed(
        &mut self,
        source: &PlaylistItem,
        unload_current: bool,
        queue: &mut Coalescer,
    ) -> HistoryActionResult {
        match self.commit_trashed_entry(source, unload_current, queue) {
            Ok(true) => HistoryActionResult::Done {},
            Ok(false) if unload_current => HistoryActionResult::Done {},
            Ok(false) => HistoryActionResult::Unchanged {},
            Err(error) => HistoryActionResult::Failed {
                message: format!("Moved to Trash, but the history could not be saved: {error}"),
            },
        }
    }

    /// [`SessionHistory::commit_trashed`] that says whether the entry was still
    /// listed (`Ok(true)`) and hands back a failed write.
    pub(crate) fn commit_trashed_entry(
        &mut self,
        source: &PlaylistItem,
        unload_current: bool,
        queue: &mut Coalescer,
    ) -> io::Result<bool> {
        self.collect(queue);
        let writer = self.writer.as_ref();
        match self
            .store
            .remove_source_with(source, unload_current, |document| {
                writer.map_or(Ok(()), |writer| writer.write_now(document))
            }) {
            Ok(true) => {
                self.save_failing = false;
                self.unsaved_since = None;
                queue.push_once(Event::History {
                    event: HistoryEvent::Changed {},
                });
                Ok(true)
            }
            Ok(false) => {
                if unload_current {
                    self.store.suppress_source(source);
                }
                Ok(false)
            }
            Err(error) => {
                if unload_current {
                    self.store.suppress_source(source);
                }
                self.store.mark_unsaved();
                self.unsaved_since.get_or_insert_with(Instant::now);
                Err(error)
            }
        }
    }

    pub(crate) fn forget_current_if(&mut self, source: &PlaylistItem) {
        self.behind_refusal
            .take_if(|behind| behind.source == *source);
        if self
            .current
            .as_ref()
            .is_some_and(|current| current.source == *source)
        {
            self.current = None;
        }
    }

    /// Answer a history query.
    pub(crate) fn query(&self, query: &HistoryQuery) -> HistoryQueryResult {
        if self.private_session {
            match query {
                HistoryQuery::WelcomeShelf { .. } | HistoryQuery::ContinueWatching { .. } => {
                    return HistoryQueryResult::WelcomeShelf {
                        private_session: true,
                        entries: Vec::new(),
                    };
                }
                HistoryQuery::Page { .. }
                | HistoryQuery::PageWindow { .. }
                | HistoryQuery::Timeline { .. } => {
                    return HistoryQueryResult::Page {
                        private_session: true,
                        read_failed: false,
                        unreadable_copy: None,
                        summary: String::new(),
                        end_cap: String::new(),
                        sections: Vec::new(),
                    };
                }
                HistoryQuery::Privacy {}
                | HistoryQuery::Missing {}
                | HistoryQuery::LibraryMarks { .. } => {}
            }
        }
        let now = self.store.now_unix();
        match query {
            HistoryQuery::LibraryMarks { paths } => HistoryQueryResult::LibraryMarks {
                private_session: self.private_session,
                marks: if self.private_session {
                    Vec::new()
                } else {
                    okp_core::local_catalog::library_marks(
                        self.store.document(),
                        paths,
                        self.resume_enabled,
                    )
                },
            },
            HistoryQuery::ContinueWatching {
                limit,
                utc_offset_seconds: offset,
                remote,
            } => {
                let rows = self
                    .feed(remote, now, *offset)
                    .shelf(*limit as usize, |path| self.store.is_listed(path));
                let now_local = local_datetime(now, *offset);
                HistoryQueryResult::WelcomeShelf {
                    private_session: false,
                    entries: rows
                        .into_iter()
                        .map(|row| self.activity_entry(row, now_local, *offset, true))
                        .collect(),
                }
            }
            HistoryQuery::Timeline {
                search,
                utc_offset_seconds: offset,
                limit,
                category,
                remote,
                missing,
            } => {
                let feed = self.feed(remote, now, *offset);
                let limit = (*limit).max(1) as usize;
                let timeline = if *missing {
                    feed.missing_timeline(search, *category, limit, &|key| {
                        self.missing.is_gone(key)
                    })
                } else {
                    feed.timeline(search, *category, limit)
                };
                let now_local = local_datetime(now, *offset);
                if !*missing {
                    let local = timeline.rows.iter().filter(|row| row.remote_id.is_none());
                    self.missing.request(local.map(|row| row.item.path.clone()));
                }
                let entries = timeline.rows.into_iter().map(|row| {
                    let available = !*missing
                        && (row.remote_id.is_some() || self.missing.is_available(&row.item.path));
                    self.activity_entry(row, now_local, *offset, available)
                });
                self.page(entries, now_local, *offset, timeline.more, timeline.filters)
            }
            HistoryQuery::WelcomeShelf {
                limit,
                utc_offset_seconds,
            } => {
                let items = match self.store.welcome_shelf(*limit as usize) {
                    WelcomeShelf::Empty => Vec::new(),
                    WelcomeShelf::Items(items) => items,
                };
                let now_local = local_datetime(now, *utc_offset_seconds);
                HistoryQueryResult::WelcomeShelf {
                    private_session: self.private_session,
                    entries: items
                        .iter()
                        .map(|item| self.entry(item, now_local, *utc_offset_seconds))
                        .collect(),
                }
            }
            HistoryQuery::Page {
                search,
                utc_offset_seconds,
            }
            | HistoryQuery::PageWindow {
                search,
                utc_offset_seconds,
                ..
            } => {
                let now_local = local_datetime(now, *utc_offset_seconds);
                let (rows, has_more) = if let HistoryQuery::PageWindow { limit, .. } = query {
                    let limit = Some((*limit).max(1) as usize);
                    let available = |key: &str| self.missing.is_available(key);
                    let (rows, has_more) = self.store.page_rows(search, limit, available);
                    self.missing
                        .request(rows.iter().map(|row| row.item.path.clone()));
                    (rows, has_more)
                } else {
                    let rows = self
                        .store
                        .search(search)
                        .into_iter()
                        .map(|item| HistoryPageRow {
                            item,
                            available: true,
                        })
                        .collect();
                    (rows, false)
                };
                let entries = rows.iter().map(|row| {
                    let mut entry = self.entry(&row.item, now_local, *utc_offset_seconds);
                    if !row.available {
                        entry.available = Some(false);
                        entry.resume_from = None;
                    }
                    entry
                });
                self.page(
                    entries,
                    now_local,
                    *utc_offset_seconds,
                    has_more,
                    String::new(),
                )
            }
            HistoryQuery::Missing {} => HistoryQueryResult::Missing {
                count: if self.private_session {
                    0
                } else {
                    {
                        let mut keys = self.store.local_keys();
                        self.missing.request(keys.clone());
                        keys.retain(|key| self.missing.is_gone(key));
                        keys.len() as u64
                    }
                },
            },
            HistoryQuery::Privacy {} => HistoryQueryResult::Privacy {
                private_session: self.private_session,
                retention: self.retention,
                retention_options: HistoryRetentionOption::all(),
                cleared: self.store.was_cleared(),
                entry_count: if self.private_session {
                    0
                } else {
                    self.store.entry_count() as u64
                },
            },
        }
    }

    fn feed<'a>(&'a self, remote: &'a [HistoryCandidate], now: i64, offset: i32) -> WatchFeed<'a> {
        WatchFeed {
            history: self.store.document(),
            remote,
            now,
            utc_offset_seconds: offset,
            retention_days: self.retention.days(),
        }
    }

    fn activity_entry(
        &self,
        row: WatchRow,
        now: LocalDateTime,
        offset: i32,
        available: bool,
    ) -> HistoryEntry {
        let mut entry = self.entry(&row.item, now, offset);
        let item_path = row.item.path.clone();
        if row.remote_id.is_some() {
            entry.source = MediaSource::url(row.item.path);
        }
        entry.category = Some(row.category);
        entry.remote_id = row.remote_id;
        entry.series_id = row.series_id;
        entry.device = row.device;
        entry.group = row.group;
        entry.next_episode = row.next_episode.then_some(true);
        entry.hidden_from_continue = row.hidden_from_continue.then_some(true);
        entry.recent = row.recent.then_some(true);
        entry.available = (!available).then_some(false);
        entry.offline = (!available && !self.missing.is_gone(&item_path)).then_some(true);
        entry.resume_from = if self.resume_enabled && available {
            row.resume_from
        } else {
            None
        };
        entry.preview_from = row.preview_from;
        entry
    }

    fn page(
        &self,
        entries: impl Iterator<Item = HistoryEntry>,
        now: LocalDateTime,
        offset: i32,
        more: bool,
        filters: String,
    ) -> HistoryQueryResult {
        let mut sections: Vec<HistorySection> = Vec::new();
        for entry in entries {
            let bucket =
                history_format::bucket_for(local_datetime(entry.updated_at_unix, offset), now);
            if let Some(section) = sections.last_mut().filter(|section| {
                // Verified copies can be watched on different days. Keep
                // the card under its newest date and each event's own label.
                section.bucket == bucket.into()
                    || entry.group.is_some()
                        && section
                            .entries
                            .last()
                            .is_some_and(|last| last.group == entry.group)
            }) {
                section.entries.push(entry);
            } else {
                sections.push(HistorySection {
                    bucket: bucket.into(),
                    header: history_format::bucket_header(bucket).to_owned(),
                    entries: vec![entry],
                });
            }
        }
        HistoryQueryResult::Page {
            private_session: false,
            read_failed: self.store.read_failed(),
            unreadable_copy: self
                .unreadable_copy()
                .map(|path| path.to_string_lossy().into_owned()),
            summary: if filters.is_empty() {
                history_format::retention_summary(self.retention)
            } else {
                filters
            },
            end_cap: if more {
                String::new()
            } else {
                history_format::retention_end_cap(self.retention)
            },
            sections,
        }
    }

    fn entry(
        &self,
        item: &HistoryItem,
        now_local: LocalDateTime,
        utc_offset_seconds: i32,
    ) -> HistoryEntry {
        let source = item.source();
        HistoryEntry {
            source: MediaSource::from_item(&source),
            title: item.title.clone(),
            location: item.location.clone(),
            position: item.position,
            duration: item.duration,
            progress: item.progress,
            state: item.state_kind.into(),
            state_label: item.state_label.clone(),
            when_label: history_format::when_label(
                local_datetime(item.updated_at_unix, utc_offset_seconds),
                now_local,
            ),
            updated_at_unix: item.updated_at_unix,
            resume_from: if self.private_session || !self.resume_enabled {
                None
            } else {
                self.store.resume_position_for_source(&source)
            },
            available: None,
            offline: None,
            karaoke: None,
            category: None,
            preview_from: None,
            group: None,
            hidden_from_continue: None,
            recent: None,
            remote_id: None,
            series_id: None,
            next_episode: None,
            device: None,
        }
    }
}

/// Remembered selections and settings to apply once the engine has loaded a file.
/// A missing selection leaves the engine's own choice in place.
#[derive(Debug, Default)]
pub struct FileChoices {
    pub audio: Option<Option<i64>>,
    pub subtitle: Option<Option<i64>>,
    pub secondary_subtitle: Option<Option<i64>>,
    pub subtitle_delay: Option<f64>,
    pub subtitle_scale: Option<f64>,
    pub audio_delay: Option<f64>,
    pub speed: Option<f64>,
    pub video_geometry: Option<okp_core::video_geometry::VideoGeometry>,
}

impl FileChoices {
    pub fn for_loaded_file(
        choices: &Preferences,
        mut has_track: impl FnMut(CoreTrackKind, i64) -> bool,
    ) -> Self {
        let mut select = |kind, enabled, id| match (enabled, id) {
            (Some(false), _) => Some(None),
            (Some(true), Some(id)) if has_track(kind, id) => Some(Some(id)),
            _ => None,
        };
        Self {
            audio: select(
                CoreTrackKind::Audio,
                choices.audio_enabled,
                choices.audio_track_id,
            ),
            subtitle: select(
                CoreTrackKind::Subtitle,
                choices.subtitle_enabled,
                choices.subtitle_track_id,
            ),
            secondary_subtitle: select(
                CoreTrackKind::Subtitle,
                choices.secondary_subtitle_enabled,
                choices
                    .secondary_subtitle_track_id
                    .filter(|id| choices.subtitle_track_id != Some(*id)),
            ),
            subtitle_delay: choices.subtitle_delay.filter(|value| value.is_finite()),
            subtitle_scale: choices.subtitle_scale.filter(|value| value.is_finite()),
            audio_delay: choices.audio_delay.filter(|value| value.is_finite()),
            speed: choices.speed.filter(|value| value.is_finite()),
            video_geometry: choices.video_geometry,
        }
    }
}

/// Returns the second subtitle, or none, that the engine has taken.
fn apply_file_choices(
    choices: &Preferences,
    tracks: &[TrackInfo],
    engine: &dyn Engine,
    queue: &mut Coalescer,
    before_subtitles: &mut dyn FnMut(&FileChoices),
) -> Option<Option<i64>> {
    let choices = FileChoices::for_loaded_file(choices, |kind, id| {
        tracks
            .iter()
            .any(|track| track.kind == kind && track.id == id)
    });
    before_subtitles(&choices);
    for (kind, selection) in [
        (TrackKind::Audio, choices.audio),
        (TrackKind::Subtitle, choices.subtitle),
    ] {
        if let Some(id) = selection {
            forward(engine, &Command::SelectTrack { kind, id }, queue);
        }
    }
    let mut second = choices.secondary_subtitle;
    if let Some(target) = second
        && let Err(message) = engine.select_secondary_subtitle(target)
    {
        second = None;
        queue.push(Event::Error {
            kind: ErrorKind::CommandFailed,
            message,
            request_id: None,
        });
    }
    if let Some(seconds) = choices.subtitle_delay {
        forward(engine, &Command::SetSubtitleDelay { seconds }, queue);
    }
    if let Some(scale) = choices.subtitle_scale {
        forward(engine, &Command::SetSubtitleScale { scale }, queue);
    }
    if let Some(seconds) = choices.audio_delay {
        forward(
            engine,
            &Command::AudioSettings {
                action: crate::protocol::AudioSettingsAction::SetDelay { seconds },
            },
            queue,
        );
    }
    second
}

/// Hand the engine a command the session issues on its own behalf.
fn forward(engine: &dyn Engine, command: &Command, queue: &mut Coalescer) {
    if let Err(message) = engine.forward(command, 0) {
        queue.push(Event::Error {
            kind: ErrorKind::CommandFailed,
            message,
            request_id: None,
        });
    }
}

/// The civil date and time `utc_offset_seconds` from UTC at Unix time `unix`.
fn local_datetime(unix: i64, utc_offset_seconds: i32) -> LocalDateTime {
    let local = unix.saturating_add(i64::from(utc_offset_seconds));
    let seconds = local.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(local.div_euclid(86_400));
    LocalDateTime::new(
        year,
        month,
        day,
        (seconds / 3_600) as u32,
        (seconds % 3_600 / 60) as u32,
    )
}

/// Year, month and day of the date `days` after 1970-01-01 (Howard Hinnant's
/// `civil_from_days`, the inverse of the `days_from_civil` okp-core uses).
fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year as i32, month as u32, day as u32)
}
