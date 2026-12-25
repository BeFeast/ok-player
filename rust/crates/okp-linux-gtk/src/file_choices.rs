//! What the viewer chose for the file that is open: its tracks, delays and A-B loop (#1662).
//!
//! They belong to that file. libmpv starts every file with its own
//! (`okp_core::hand_picked_tracks::PER_FILE_OPTIONS`), and History is told what the viewer chose,
//! never what the engine happens to show: that could be another file's, or of a private session.
//! A track that was picked by hand goes on along the queue by the rules of
//! `okp_core::hand_picked_tracks`.
//!
//! The engine forgets the choices also when it loads the same file once more: a stream that broke
//! off, Retry, a repeat, a film that comes back from under a song. They are kept here for that,
//! and only in memory, because History may know nothing of the file.

use super::*;
use okp_core::hand_picked_tracks::{HandPickedTracks, Opens, PickedTracks, TrackSlot};
use okp_core::history::{HistoryOpenIntent, Preferences};
use okp_core::player::TrackInfo;
use okp_session::history::tracks_of;
use std::sync::Arc;

#[derive(Debug, Default)]
pub(crate) struct ViewerChoices {
    hand_picked: HandPickedTracks,
    file: OfFile,
    /// The file these are about comes back from under the other lane, with these.
    returns: Option<OfFile>,
}

/// The choices for the one file.
#[derive(Debug, Default)]
struct OfFile {
    /// The engine has loaded it. Whatever loads now is the same file once more.
    loaded: bool,
    /// The engine has it now. What is told to an empty engine would begin every file from then on.
    in_engine: bool,
    /// It is of a private session, or some of them were made in one.
    private: bool,
    chosen: Preferences,
    /// Tracks picked while it was loading.
    early: Vec<(TrackSlot, Option<i64>)>,
    ab_loop: AbLoopState,
}

impl ViewerChoices {
    /// For a queue that is brought back: its picks go with it. What was chosen for its file is
    /// given back as that opens.
    /// `same_file`: it is the one that was open there.
    pub(crate) fn coming_back(self, same_file: bool) -> Self {
        Self {
            hand_picked: self.hand_picked,
            file: OfFile::default(),
            returns: same_file.then_some(self.file),
        }
    }

    /// The queue is back. Its file may still wait for an account: then it keeps what was chosen,
    /// and another one does not come back in its place.
    pub(crate) fn came_back(&mut self) {
        if let Some(file) = self.returns.take() {
            self.file = OfFile {
                loaded: false,
                in_engine: false,
                ..file
            };
        }
    }

    /// Nothing is open. The queue may stay, and its picks with it.
    pub(crate) fn file_gone(&mut self) {
        self.hand_picked.file_gone();
        self.file = OfFile::default();
    }

    /// The queue is gone too.
    pub(crate) fn closed(&mut self) {
        self.hand_picked.closed();
        self.file = OfFile::default();
    }

    /// The file is loaded once more, although nothing of it has failed.
    pub(crate) fn loads_again(&mut self) {
        self.file.in_engine = false;
    }
}

/// What of `choices` belongs to one file.
fn per_file(choices: &Preferences) -> Preferences {
    Preferences {
        audio_enabled: choices.audio_enabled,
        audio_track_id: choices.audio_track_id,
        subtitle_enabled: choices.subtitle_enabled,
        subtitle_track_id: choices.subtitle_track_id,
        secondary_subtitle_enabled: choices.secondary_subtitle_enabled,
        secondary_subtitle_track_id: choices.secondary_subtitle_track_id,
        subtitle_delay: choices.subtitle_delay,
        audio_delay: choices.audio_delay,
        ..Preferences::default()
    }
}

/// Whether what the viewer chooses now is of a private session, which may be over.
fn in_private(state: &PlayerState) -> bool {
    state.playlist.is_private() || names_nothing(state)
}

/// `source` opens in the place of what was open, which `state` still shows. `private`: it opens in
/// a private session, or as something of one.
pub(crate) fn opens(
    state: &mut PlayerState,
    source: &PlaylistItem,
    intent: HistoryOpenIntent,
    private: bool,
) {
    let private = private
        || state.private_session
        || state.opening_from_private
        || state.queue_step && state.playlist.is_private();
    // The player loads it again, or the viewer does after a failure.
    let again = (intent != HistoryOpenIntent::Explicit
        || state.media_load_state == network_media::MediaLoadState::Failed)
        && current_history_source(state)
            .is_some_and(|open| crate::queue_resume::same_title(&open, source));
    let queue_step = state.queue_step;
    let choices = &mut state.choices;
    let returned = choices.returns.take();
    let opens = if returned.is_some() || again {
        Opens::Again
    } else if queue_step {
        Opens::InQueue
    } else {
        Opens::NewQueue
    };
    choices.hand_picked.opening(opens, private);
    let known = returned.is_some() || again && (private || !choices.file.private);
    let file = returned.unwrap_or_else(|| std::mem::take(&mut choices.file));
    choices.file = if known {
        OfFile {
            loaded: false,
            in_engine: false,
            ..file
        }
    } else {
        OfFile {
            private,
            ..OfFile::default()
        }
    };
}

/// The card of `row` comes to the front, and nothing opens yet.
pub(crate) fn waits_in_front(state: &mut PlayerState, row: &PlaylistItem) {
    if !current_history_source(state)
        .is_some_and(|open| crate::queue_resume::same_title(&open, row))
    {
        state.choices.file = OfFile::default();
    }
}

/// All that decides what a file starts with, once its tracks are known.
#[derive(Clone)]
struct Start {
    hand_picked: HandPickedTracks,
    /// What History has for the file, when it knew it.
    known: Option<Preferences>,
    /// What it is given of that.
    remembered: Preferences,
    /// What the viewer has chosen since it was opened.
    chosen: Preferences,
    /// It has loaded before.
    again: bool,
    /// A link names the audio, or the subtitles, for this open: that wins over the picks.
    named: (bool, bool),
}

impl Start {
    fn of(state: &PlayerState, remembered: Option<Preferences>) -> Self {
        let named = state
            .pending_launch_tracks
            .as_ref()
            .filter(|named| named.source_generation == state.source_generation);
        Self {
            hand_picked: state.choices.hand_picked.clone(),
            known: state.history.own_choices(),
            remembered: remembered.unwrap_or_default(),
            chosen: state.choices.file.chosen.clone(),
            again: state.choices.file.loaded,
            named: named.map_or((false, false), |it| {
                (it.audio.is_some(), it.subtitle.is_some())
            }),
        }
    }

    /// The picks that the file is given, and all its choices with them.
    fn choices(&mut self, tracks: &[TrackInfo]) -> (Preferences, Preferences) {
        let mut all = self.remembered.clone();
        let mut given = Preferences::default();
        if !self.again {
            let (audio, subtitle) = self.named;
            let without_named = |picks: PickedTracks| PickedTracks {
                audio: picks.audio.filter(|_| !audio),
                subtitle: picks.subtitle.filter(|_| !subtitle),
                ..picks
            };
            let known = self.known.as_ref();
            let known = known.map(|own| without_named(tracks_of(own, tracks)));
            let picks = without_named(self.hand_picked.loaded(tracks, known));
            let chosen = &self.chosen;
            // The viewer was faster.
            let picks = PickedTracks {
                audio: picks.audio.filter(|_| chosen.audio_enabled.is_none()),
                subtitle: picks.subtitle.filter(|_| chosen.subtitle_enabled.is_none()),
                secondary_subtitle: picks
                    .secondary_subtitle
                    .filter(|_| chosen.secondary_subtitle_enabled.is_none()),
            };
            given = picks.fitting(tracks).into();
            all.merge(given.clone());
        }
        all.merge(self.chosen.clone());
        (given, all)
    }

    /// The same as options of the engine.
    fn options(mut self, tracks: &[Track], ab_loop: AbLoopState) -> Vec<(&'static str, String)> {
        let tracks: Vec<_> = tracks.iter().map(okp_session::core_track).collect();
        let (_, all) = self.choices(&tracks);
        let its_tracks = tracks_of(&all, &tracks);
        let id = |id: Option<i64>| id.map_or_else(|| "no".to_owned(), |id| id.to_string());
        let number = |value: f64| value.is_finite().then(|| value.to_string());
        [
            ("aid", its_tracks.audio.map(id)),
            ("sid", its_tracks.subtitle.map(id)),
            ("secondary-sid", its_tracks.secondary_subtitle.map(id)),
            ("sub-delay", all.subtitle_delay.and_then(number)),
            ("audio-delay", all.audio_delay.and_then(number)),
            ("ab-loop-a", ab_loop.a.and_then(number)),
            ("ab-loop-b", ab_loop.b.and_then(number)),
        ]
        .into_iter()
        .filter_map(|(option, value)| Some((option, value?)))
        .collect()
    }
}

/// Say what the open file starts with, or starts with once more. The engine asks as it opens the
/// file, before a sound of it: by the time [`loaded`] hears of that, it plays already.
pub(crate) fn tell_engine(state: &PlayerState) {
    let Some(mpv) = state.mpv.as_ref() else {
        return;
    };
    let start = Start::of(state, state.history.remembered());
    let ab_loop = state.choices.file.ab_loop;
    mpv.files_start_with(Arc::new(move |tracks| {
        start.clone().options(tracks, ab_loop)
    }));
}

/// The engine has loaded `source`, maybe once more. `remembered` is what History has for it. All
/// that is to be applied now waits in `pending_preferences`.
pub(crate) fn loaded(
    state: &mut PlayerState,
    source: PlaylistItem,
    remembered: Option<Preferences>,
) {
    let tracks: Vec<_> = state
        .mpv
        .as_ref()
        .map(Mpv::observed_tracks)
        .unwrap_or_default()
        .iter()
        .map(okp_session::core_track)
        .collect();
    // A repeat has asked History already.
    let waiting = state.pending_preferences.take();
    let waiting = waiting.filter(|(of, _)| *of == source).map(|(_, it)| it);
    let mut start = Start::of(state, remembered.or(waiting));
    let again = start.again;
    let (given, mut choices) = start.choices(&tracks);
    state.choices.hand_picked = start.hand_picked;
    if !given.is_empty() {
        state.history.choose(given); // they are its own from now on
    }
    let private = in_private(state);
    for (slot, id) in std::mem::take(&mut state.choices.file.early) {
        state.choices.hand_picked.picked(slot, id, private);
    }
    state.choices.file.loaded = true;
    state.choices.file.in_engine = true;
    state.choices.file.chosen = per_file(&choices);
    let ab_loop = state.choices.file.ab_loop;
    if ab_loop.is_active()
        && let Some(Err(error)) = state.mpv.as_ref().map(|mpv| mpv.restore_ab_loop(ab_loop))
    {
        eprintln!("Failed to restore the A-B loop: {error}");
    }
    tell_engine(state); // for the next time it loads this file
    if choices.is_empty() {
        return;
    }
    if again && choices.video_geometry.is_none() {
        choices.video_geometry = Some(state.video_transform); // the picture stays as it is
    }
    state.pending_preferences = Some((source, choices));
}

/// Whether the engine has the open file, and not the one before or none. At the end of a queue it
/// lets go of the file by itself.
pub(crate) fn engine_has_it(state: &PlayerState) -> bool {
    let has_a_file = |mpv: &Mpv| !mpv.observed_tracks().is_empty();
    state.choices.file.in_engine
        && state.media_load_state == network_media::MediaLoadState::Playing
        && state.mpv.as_ref().is_some_and(has_a_file)
}

/// Tell the engine what the viewer chose for the open file. One that is still to load gets it as
/// it starts. Returns whether the choice counts: not when nothing is open.
fn carry_out(
    state: &PlayerState,
    command: impl FnOnce(&Mpv) -> Result<(), okp_mpv::MpvError>,
) -> bool {
    let Some(mpv) = state.mpv.as_ref() else {
        return false;
    };
    if current_history_source(state).is_none() {
        return false;
    }
    if engine_has_it(state)
        && let Err(error) = command(mpv)
    {
        eprintln!("mpv command failed: {error}");
        return false;
    }
    true
}

/// The first or the second subtitles of the open file, as chosen or as the engine shows them.
fn subtitle(state: &PlayerState, second: bool) -> Option<i64> {
    let chosen = &state.choices.file.chosen;
    let (enabled, id) = if second {
        (
            chosen.secondary_subtitle_enabled,
            chosen.secondary_subtitle_track_id,
        )
    } else {
        (chosen.subtitle_enabled, chosen.subtitle_track_id)
    };
    if enabled == Some(false) || id.is_some() {
        return id;
    }
    let mpv = state.mpv.as_ref().filter(|_| engine_has_it(state))?;
    let (tracks, secondary) = mpv.observed_tracks_and_secondary_subtitle();
    if second {
        return secondary;
    }
    let mut tracks = tracks.iter().filter(|t| t.kind == TrackKind::Subtitle);
    let first = tracks.find(|track| track.selected && Some(track.id) != secondary);
    first.map(|track| track.id)
}

/// The viewer picks track `id`, or turns `slot` off.
pub(crate) fn pick_track(
    state: &Rc<RefCell<PlayerState>>,
    slot: TrackSlot,
    id: Option<i64>,
) -> bool {
    let state = &mut *state.borrow_mut();
    // One track is not both: the engine would say yes, and leave it where it was.
    if slot == TrackSlot::SecondarySubtitle && id.is_some() && id == subtitle(state, false) {
        return false;
    }
    let frees = slot == TrackSlot::Subtitle && id.is_some() && id == subtitle(state, true);
    let picked = carry_out(state, |mpv| match slot {
        TrackSlot::Audio => mpv.select_audio(id),
        TrackSlot::Subtitle if frees => {
            mpv.select_secondary_subtitle(None)?;
            mpv.select_subtitle(id).inspect_err(|_| {
                let _ = mpv.select_secondary_subtitle(id);
            })
        }
        TrackSlot::Subtitle => mpv.select_subtitle(id),
        TrackSlot::SecondarySubtitle => mpv.select_secondary_subtitle(id),
    });
    if picked {
        let private = in_private(state);
        if engine_has_it(state) {
            state.choices.hand_picked.picked(slot, id, private);
        } else {
            state.choices.file.early.push((slot, id));
        }
        let mut choice = Preferences::from(PickedTracks::only(slot, id));
        if frees {
            choice.merge(PickedTracks::only(TrackSlot::SecondarySubtitle, None).into());
        }
        chose(state, choice);
    }
    picked
}

/// The viewer moves the subtitles of the open file by `seconds` in all.
pub(crate) fn set_subtitle_delay(state: &Rc<RefCell<PlayerState>>, seconds: f64) -> bool {
    let choice = Preferences {
        subtitle_delay: finite_option(seconds),
        ..Preferences::default()
    };
    let state = &mut *state.borrow_mut();
    let set = carry_out(state, |mpv| mpv.set_subtitle_delay(seconds));
    if set {
        chose(state, choice);
    }
    set
}

/// The same for its sound.
pub(crate) fn set_audio_delay(state: &Rc<RefCell<PlayerState>>, seconds: f64) -> bool {
    let choice = Preferences {
        audio_delay: finite_option(seconds),
        ..Preferences::default()
    };
    let state = &mut *state.borrow_mut();
    let set = carry_out(state, |mpv| mpv.set_audio_delay(seconds));
    if set {
        chose(state, choice);
    }
    set
}

/// The viewer chose this for the open file. History hears of it with its next save.
pub(crate) fn chose(state: &mut PlayerState, choice: Preferences) {
    if current_history_source(state).is_none() {
        return;
    }
    let own = per_file(&choice);
    if !own.is_empty() {
        state.choices.file.private |= in_private(state);
        state.choices.file.chosen.merge(own);
    }
    state.history.choose(choice);
    tell_engine(state);
}

/// A link named these tracks for this open only: History does not hear of them.
pub(crate) fn named_by_link(state: &mut PlayerState, slot: TrackSlot, id: Option<i64>) {
    let named = PickedTracks::only(slot, id);
    state.choices.file.chosen.merge(named.into());
    tell_engine(state);
}

/// The viewer added a file of subtitles to the open file.
pub(crate) fn subtitle_added(state: &mut PlayerState) {
    let private = in_private(state);
    state.choices.hand_picked.subtitle_added(private);
    let chosen = &mut state.choices.file.chosen;
    (chosen.subtitle_enabled, chosen.subtitle_track_id) = (None, None);
    state.history.subtitle_added();
    tell_engine(state);
}

/// The viewer set, moved or cleared the A-B loop.
pub(crate) fn looped(state: &mut PlayerState, ab_loop: AbLoopState) {
    state.ab_loop = ab_loop;
    state.choices.file.private |= in_private(state);
    state.choices.file.ab_loop = ab_loop;
    tell_engine(state);
}

/// The subtitle delay of the open file. The engine reports a new one later.
pub(crate) fn subtitle_delay(state: &PlayerState) -> f64 {
    let chosen = state.choices.file.chosen.subtitle_delay;
    chosen.unwrap_or_else(|| observed(state, Mpv::observed_subtitle_delay))
}

/// The audio delay of the open file.
pub(crate) fn audio_delay(state: &PlayerState) -> f64 {
    let chosen = state.choices.file.chosen.audio_delay;
    chosen.unwrap_or_else(|| observed(state, Mpv::observed_audio_delay))
}

fn observed(state: &PlayerState, delay: impl FnOnce(&Mpv) -> f64) -> f64 {
    let mpv = state.mpv.as_ref().filter(|_| engine_has_it(state));
    mpv.map_or(0.0, delay)
}

/// Keep `row` at the delay of the open file, whichever that is: `show` runs when the window comes
/// up, and when another file or another way changes the delay. It is told whether there is a file.
pub(crate) fn follow_delay(
    row: &impl IsA<gtk::Widget>,
    state: &Rc<RefCell<PlayerState>>,
    delay: fn(&PlayerState) -> f64,
    show: impl Fn(f64, bool) + 'static,
) {
    let state = Rc::clone(state);
    let shown = Cell::new(None);
    let look = Rc::new(move || {
        let now = {
            let state = state.borrow();
            let open = current_history_source(&state).is_some();
            (state.source_generation, delay(&state), open)
        };
        if shown.replace(Some(now)) != Some(now) {
            show(now.1, now.2);
        }
    });
    look();
    row.connect_map(move |row| {
        look();
        let (look, row) = (Rc::clone(&look), row.downgrade());
        glib::timeout_add_local(Duration::from_millis(200), move || {
            if !row.upgrade().is_some_and(|row| row.is_mapped()) {
                return glib::ControlFlow::Break;
            }
            look();
            glib::ControlFlow::Continue
        });
    });
}
