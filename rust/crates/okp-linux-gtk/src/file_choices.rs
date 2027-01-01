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
use okp_core::file_subtitle_delays::{FileSubtitleDelays, Shown};
use okp_core::hand_picked_tracks::{
    HandPickedTracks, Opens, PickedTracks, SubtitleWish, TrackSlot,
};
use okp_core::history::{HistoryOpenIntent, Preferences};
use okp_core::jellyfin::{
    OpenTrack, Playing, StoredSubtitle, SubtitleAction, SubtitleEdition, SubtitleFilm,
    SubtitleListing, SubtitleLoader, SubtitleLoads, SubtitleMemory, SubtitleOrigin,
    SubtitleRequest,
};
use okp_core::media_lanes::MediaLane;
use okp_core::subtitle_kind::SubtitleKind;
use okp_session::text_direction::{Choice, TextDirection};
use okp_session::youtube_captions::YoutubeCaptions;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};

#[derive(Debug, Default)]
pub(crate) struct ViewerChoices {
    hand_picked: HandPickedTracks,
    file: OfFile,
    /// The file these are about comes back from under the other lane.
    returns: bool,
    /// The film of a server that opens next is loaded with its subtitles, or with none.
    named: bool,
}

/// The choices for the one file.
#[derive(Debug, Default)]
struct OfFile {
    /// The engine has loaded it. Whatever loads now is the same file once more.
    loaded: bool,
    /// The rules for the subtitles of a server have seen it, and have it when it loads once more.
    /// The player can tell of one load twice before that: they still have the film from before.
    seen: bool,
    /// Some of them were made in a private session.
    private: bool,
    chosen: Preferences,
    /// The second subtitle that came along the queue, for the rules of a server.
    carried_second: Option<Option<i64>>,
    /// The first subtitle, or none, that a film of a server was given as it loaded, and for how many more
    /// polls that holds. The engine tells of it a moment later, and until then the second one would take
    /// the same track for free.
    given_first: Option<(Option<i64>, u32)>,
    /// The row before in the queue was a film of a server too.
    follows: bool,
    ab_loop: AbLoopState,
    added: AddedSubtitles,
    /// The delay of each subtitle. The film of a server has rules of its own.
    delays: Option<FileSubtitleDelays>,
    /// The first and the second subtitle that the engine was asked for, and for how many more polls
    /// that holds.
    delay_waits: [Option<(Option<i64>, u32)>; 2],
    /// The viewer has asked for another subtitle, and it is not seen yet.
    another_chosen: bool,
    /// What YouTube has for it. The texts that were read are among the added files, and both wait
    /// together while a song plays over the video.
    youtube: YoutubeCaptions,
}

/// The files of subtitles that the viewer added, a text of Scribe among them. The engine drops
/// them when it loads the same page once more, and may give them other numbers then.
#[derive(Debug, Default)]
struct AddedSubtitles {
    /// In the order of the menu.
    files: Vec<PathBuf>,
    /// The ones of them that are on.
    first: Option<PathBuf>,
    second: Option<PathBuf>,
}

impl AddedSubtitles {
    /// The viewer turned to `file` in `slot`, or to something that is none of these files.
    fn pick(&mut self, slot: TrackSlot, file: Option<PathBuf>) {
        let file = file.filter(|file| self.files.contains(file));
        match slot {
            TrackSlot::Audio => {}
            TrackSlot::Subtitle => self.first = file,
            TrackSlot::SecondarySubtitle => self.second = file,
        }
    }

    /// Add them to the page that `mpv` has loaded once more, turn on the ones that were on, and
    /// name their tracks in `choices`. A file that is gone is left out, and nothing is on in its
    /// place.
    fn give_back(&mut self, mpv: &Mpv, choices: &mut Preferences) {
        let mut tracks = Vec::new();
        for file in self.files.iter().filter(|file| file.is_file()) {
            match mpv.give_back_subtitle_file(file) {
                Ok(Some(id)) => tracks.push((file.clone(), id)),
                Ok(None) => eprintln!("An added subtitle file did not open again"),
                Err(error) => eprintln!("Failed to add a subtitle file again: {error}"),
            }
        }
        let track = |on: &mut Option<PathBuf>| {
            let file = on.take()?;
            let found = tracks.iter().find(|(path, _)| *path == file);
            let id = found.map(|(_, id)| *id);
            *on = id.is_some().then_some(file);
            Some(id)
        };
        // Not left to `choices` alone: what applies them passes over a track that the engine has
        // not reported yet, and these are too new for that.
        let turn_on = |id: Option<i64>, select: fn(&Mpv, Option<i64>) -> _| {
            if id.is_some()
                && let Err(error) = select(mpv, id)
            {
                eprintln!("Failed to turn on an added subtitle file again: {error}");
            }
            id.map(|_| true)
        };
        if let Some(id) = track(&mut self.first) {
            choices.subtitle_enabled = turn_on(id, Mpv::select_subtitle);
            choices.subtitle_track_id = id;
        }
        if let Some(id) = track(&mut self.second) {
            choices.secondary_subtitle_enabled = turn_on(id, Mpv::select_secondary_subtitle);
            choices.secondary_subtitle_track_id = id;
        }
    }
}

impl OfFile {
    /// Keep the file and the viewer's choice in memory, without changing settings or History.
    fn remember_subtitle(&mut self, file: &Path, private: bool, select: bool) {
        self.private |= private;
        if !self.added.files.iter().any(|added| added == file) {
            self.added.files.push(file.to_owned());
        }
        if select {
            self.given_first = None;
            self.another_chosen = true;
            self.first_has_no_number();
            self.added.first = Some(file.to_owned());
        }
    }

    /// The first subtitle is no track that keeps its number: a file of the server is there only some
    /// time after the film, and has another number in the engine each time.
    fn first_has_no_number(&mut self) {
        let chosen = &mut self.chosen;
        (chosen.subtitle_enabled, chosen.subtitle_track_id) = (None, None);
    }
}

/// The files of a film that a song has parked. They wait with it, and go with it.
#[derive(Debug)]
pub(crate) struct ParkedSubtitles {
    film: String,
    pub(crate) loader: SubtitleLoader,
}

/// The film of a server that is open: what it says of its subtitles, and which it begins with.
#[derive(Debug, Default)]
pub(crate) struct ServerFilm {
    pub(crate) memory: SubtitleMemory,
    /// Each load has its own number, also of the same address.
    opening: u64,
    again: bool,
    /// The first subtitle, or Off, came along the queue.
    carried: bool,
    listing: Option<SubtitleListing>,
    /// What the rules were told last, for a choice while the film does not play.
    last: Option<Playing>,
    /// So often it was asked and did not answer.
    asked: u32,
    stored: Option<StoredOpening>,
    /// The copy in the store of a file that the viewer added, by the film and that file. A film that
    /// loads again still has the file itself, and does not get the copy beside it.
    copies: std::collections::HashMap<(String, PathBuf), PathBuf>,
    /// Files that were added while nobody could say yet whose film it is, with the opening and the private
    /// sessions so far.
    late: Vec<(u64, u64, StoreImport)>,
    known_items: VecDeque<(String, SubtitleEdition)>,
    stored_suppressed: Option<u64>,
}

impl ServerFilm {
    /// How many polls the film has to tell of its subtitles. Without an answer the files that
    /// come are all there is to go by.
    const ATTEMPTS: u32 = 20;

    pub(crate) fn close_stored(&mut self) {
        self.stored = None;
    }

    pub(crate) fn finish_storage(&mut self) -> Option<std::thread::JoinHandle<()>> {
        self.close_stored();
        self.memory.choices.finish_background_storage()
    }

    /// The history is cleared: nothing from before it is kept after it.
    pub(crate) fn forget_late(&mut self) {
        self.late.clear();
    }

    pub(crate) fn subtitle_identity(&self, location: &str) -> Option<&SubtitleEdition> {
        self.known_items
            .iter()
            .rev()
            .find_map(|(url, edition)| (url == location).then_some(edition))
    }

    pub(crate) fn remember_identity(&mut self, location: &str, edition: &SubtitleEdition) {
        if self.subtitle_identity(location) != Some(edition) {
            self.known_items.retain(|(url, _)| url != location);
            if self.known_items.len() >= 1_000 {
                self.known_items.pop_front();
            }
            self.known_items
                .push_back((location.to_owned(), edition.clone()));
        }
    }

    pub(crate) fn suppress_stored(&mut self, source_generation: u64) {
        self.close_stored();
        self.late.clear();
        self.stored_suppressed = Some(source_generation);
    }

    fn loaded(&mut self, again: bool, carried: bool) {
        self.opening += 1;
        (self.again, self.carried) = (again, carried);
        (self.listing, self.asked) = (None, 0);
    }

    /// It answers from the moment the engine has opened the stream, and without the network.
    fn ask(&mut self, film: &str) {
        if self.listing.is_none() {
            let reply = okp_core::jellyfin::subtitles(film, None);
            self.asked += 1;
            self.listing = reply
                .map(|reply| SubtitleListing::from_reply(&reply))
                .or_else(|| (self.asked >= Self::ATTEMPTS).then(SubtitleListing::default));
        }
    }
}

impl ViewerChoices {
    #[cfg(test)]
    pub(crate) fn follows_the_rule(&self) -> bool {
        self.hand_picked.gave_last()
    }

    /// The engine is about to load `url`. Whether that names its subtitles is known only before.
    pub(crate) fn loads(&mut self, url: &str) {
        self.named = okp_core::jellyfin::names_subtitles(url);
    }

    pub(crate) fn youtube_captions(&self) -> &YoutubeCaptions {
        &self.file.youtube
    }

    pub(crate) fn youtube_captions_mut(&mut self) -> &mut YoutubeCaptions {
        &mut self.file.youtube
    }

    /// Whether AV1 was chosen for the open video, or H.264 again.
    pub(crate) fn av1(&self) -> Option<bool> {
        self.file.chosen.av1
    }

    /// For a queue that is brought back: its picks go with it. What was chosen for its file is
    /// given back once that is open.
    /// `same_file`: it is the one that was open there.
    pub(crate) fn split(self, same_file: bool) -> (Self, impl FnOnce(&mut PlayerState)) {
        let Self {
            hand_picked, file, ..
        } = self;
        let queue = Self {
            hand_picked,
            file: OfFile::default(),
            returns: same_file,
            named: false,
        };
        (queue, move |state: &mut PlayerState| {
            state.choices.file = OfFile {
                loaded: false,
                ..file
            };
        })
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
        av1: choices.av1,
        ..Preferences::default()
    }
}

/// A film of a server is open. It has rules of its own for its subtitles.
fn has_film_of_server(state: &PlayerState) -> bool {
    let open = state.current_url.as_deref();
    open.is_some_and(okp_core::jellyfin::is_direct_play)
}

/// Whether what the viewer chooses now is of a private session, which may be over.
pub(crate) fn in_private(state: &PlayerState) -> bool {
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
    state.server_film.close_stored();
    crate::av1_choice::opens(state);
    if again {
        state.server_subtitles.loads_again();
    } else {
        state.server_subtitles.clear();
    }
    let queue_step = state.queue_step;
    let before = state.current_url.as_deref();
    // A film that the viewer opens in the Library loads as a row of its new queue too.
    let step = queue_step && !state.lane_opening;
    let follows = step && before.is_some_and(okp_core::jellyfin::is_direct_play);
    let choices = &mut state.choices;
    let returns = std::mem::take(&mut choices.returns);
    // A lane says itself what it opens: a song leaves the film under it as it is.
    if !(returns || again || queue_step || state.lane_opening) {
        state.server_film.memory.breaks_off();
    }
    let opens = if returns || again {
        Opens::Again
    } else if queue_step {
        Opens::InQueue
    } else {
        Opens::NewQueue
    };
    choices.hand_picked.opening(opens, private);
    if std::mem::take(&mut choices.named) {
        choices.hand_picked.subtitles_are_named();
    }
    if again && (private || !choices.file.private) {
        choices.file.loaded = false;
    } else {
        choices.file = OfFile {
            follows,
            ..OfFile::default()
        };
    }
}

/// The subtitles for a file that neither its queue nor History says anything about. The settings
/// keep them, for both queues and for the next start.
fn follow_settings(state: &mut PlayerState) {
    let languages = crate::mpv_bridge::subtitle_languages(&state.settings);
    let last = state.settings.last_subtitle_choice();
    let wish = SubtitleWish::new(last, languages.as_deref());
    state.choices.hand_picked.set_wish(wish);
}

/// After a choice of the viewer: the settings have the last one.
fn save_last_subtitle(state: &mut PlayerState) {
    let Some(last) = state.choices.hand_picked.take_unsaved() else {
        return;
    };
    state.settings.set_last_subtitle_choice(&last);
    if let Err(error) = state.settings.save() {
        eprintln!("Failed to save the last choice of subtitles: {error}");
    }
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
    let again = std::mem::replace(&mut state.choices.file.loaded, true);
    // A repeat has asked History already.
    let waiting = state.pending_preferences.take();
    let waiting = waiting.filter(|(of, _)| *of == source).map(|(_, it)| it);
    let mut choices = remembered.or(waiting).unwrap_or_default();
    let mut named_by_link = false;
    if !again {
        // What a link names for this open wins over the picks.
        let named = state
            .pending_launch_tracks
            .as_ref()
            .filter(|named| named.source_generation == state.source_generation);
        let (audio, subtitle) = named.map_or((false, false), |it| {
            (it.audio.is_some(), it.subtitle.is_some())
        });
        let without_named = |picks: PickedTracks| PickedTracks {
            audio: picks.audio.filter(|_| !audio),
            subtitle: picks.subtitle.filter(|_| !subtitle),
            ..picks
        };
        let known = state.history.own_tracks(&tracks).map(without_named);
        follow_settings(state);
        let mut given = without_named(state.choices.hand_picked.loaded(&tracks, known));
        if has_film_of_server(state) {
            // The engine would refuse a track that it has turned on as the first. The rules wait.
            // The queue tells of it once: a film that loads again still has it.
            let second = given.secondary_subtitle.take();
            state.choices.file.carried_second = second.or(state.choices.file.carried_second);
            let polls = ServerFilm::ATTEMPTS;
            state.choices.file.given_first = given.subtitle.map(|first| (first, polls));
        }
        named_by_link = subtitle;
        let mut given = given.fitting(&tracks);
        // The second subtitle was chosen for this file, and the first one only by the rule.
        let second = known.and_then(|own| own.secondary_subtitle).flatten();
        if second.is_some()
            && state.choices.hand_picked.gave_last()
            && given.subtitle == Some(second)
        {
            given.subtitle = Some(None);
        }
        let its_own = if state.choices.hand_picked.gave_last() {
            // Not a choice for this file: the next one counts for it as well.
            PickedTracks {
                subtitle: None,
                ..given
            }
        } else {
            given
        };
        let its_own = Preferences::from(its_own);
        if !its_own.is_empty() {
            state.history.choose(its_own); // they are its own from now on
        }
        choices.merge(given.into());
    }
    choices.merge(state.choices.file.chosen.clone());
    // A local film or a Jellyfin film can have files from a drive that is no longer
    // answering. Restore them asynchronously, once per load even with two FileLoaded events.
    if matches!(source, PlaylistItem::Local(_)) || has_film_of_server(state) {
        let added = &state.choices.file.added;
        if !again && !added.files.is_empty() {
            let (files, first) = (added.files.clone(), added.first.clone());
            crate::playlist_ops::restore_subtitles(state, files, first);
        }
    } else if let Some(mpv) = state.mpv.as_ref() {
        state.choices.file.added.give_back(mpv, &mut choices);
    }
    if !has_film_of_server(state) && state.lanes.active() == MediaLane::Video {
        let kept = choices.clone();
        (choices.subtitle_delay, choices.subtitle_delay_of) = (None, None);
        choices.subtitle_delays = None;
        // What the engine was asked for before this load says nothing now.
        state.choices.file.chosen.subtitle_delay = None;
        if let Some(delays) = &mut state.choices.file.delays {
            delays.loads_again();
        } else {
            let delays = with_shown(state, |shown| FileSubtitleDelays::loaded(&kept, shown));
            state.choices.file.delays = delays;
        }
    }
    state.choices.file.chosen = per_file(&choices);
    // Also when the film loads once more: what came along the queue is among them. Off holds before
    // the film has any subtitles: the files of its server come later.
    let carried = named_by_link
        || state.choices.file.chosen.subtitle_enabled.is_some()
            && !state.choices.hand_picked.gave_last()
        || state.choices.hand_picked.subtitles_stay_off();
    // The choices go with their film: Retry, or a song that played over it, leaves them.
    let once_more = state.choices.file.seen;
    state.server_film.loaded(once_more, carried);
    if !once_more
        && std::mem::take(&mut state.choices.file.follows)
        && let Some(film) = state.current_url.as_deref()
    {
        state.server_film.memory.follow(film);
    }
    let ab_loop = state.choices.file.ab_loop;
    if ab_loop.is_active()
        && let Some(Err(error)) = state.mpv.as_ref().map(|mpv| mpv.restore_ab_loop(ab_loop))
    {
        eprintln!("Failed to restore the A-B loop: {error}");
    }
    if choices.is_empty() {
        return;
    }
    if again && choices.video_geometry.is_none() {
        choices.video_geometry = Some(state.video_transform); // the picture stays as it is
    }
    state.pending_preferences = Some((source, choices));
}

/// The viewer picks track `id`, or turns `slot` off.
pub(crate) fn pick_track(
    state: &Rc<RefCell<PlayerState>>,
    slot: TrackSlot,
    id: Option<i64>,
) -> bool {
    let (first, second) = match slot {
        TrackSlot::Audio => (None, None),
        TrackSlot::Subtitle => (Some(id), None),
        TrackSlot::SecondarySubtitle => (None, Some(id)),
    };
    before_subtitles(&mut state.borrow_mut(), first, second);
    let picked = with_mpv(state, |mpv| match slot {
        TrackSlot::Audio => mpv.select_audio(id),
        TrackSlot::Subtitle => mpv.select_subtitle(id),
        TrackSlot::SecondarySubtitle => mpv.select_secondary_subtitle(id),
    });
    if picked {
        let mut state = state.borrow_mut();
        if slot == TrackSlot::Subtitle {
            crate::playlist_ops::supersede_subtitle_import(&mut state);
            state.choices.file.given_first = None;
            state.choices.file.youtube.forget(); // the later choice counts
        }
        let private = in_private(&state);
        state.choices.hand_picked.picked(slot, id, private);
        let file = id.and_then(|id| subtitle_file(&state, id));
        state.choices.file.added.pick(slot, file);
        let is_second = slot == TrackSlot::SecondarySubtitle && has_film_of_server(&state);
        let of_server = slot != TrackSlot::Audio && id.is_some_and(|id| is_of_server(&state, id));
        if is_second || of_server {
            // History keeps a track by its number in the engine, which this one has only now.
            state.choices.file.private |= private;
            if is_second {
                state.choices.file.carried_second = None;
            } else if slot == TrackSlot::Subtitle {
                state.choices.file.first_has_no_number();
            }
        } else {
            chose(&mut state, PickedTracks::only(slot, id).into());
        }
        if slot != TrackSlot::Audio {
            state.choices.file.another_chosen = true;
            let place = usize::from(slot == TrackSlot::SecondarySubtitle);
            state.choices.file.delay_waits[place] = Some((id, ServerFilm::ATTEMPTS));
            follow_delays(&mut state);
        }
        match slot {
            TrackSlot::Audio => {}
            TrackSlot::Subtitle => {
                if !private {
                    chosen_last(&mut state, id);
                }
                asked_for(&mut state, SubtitleRequest::Track(id));
                if has_film_of_server(&state) && state.server_film.memory.second_gave_way() {
                    state.choices.hand_picked.second_gave_way();
                    state.choices.file.carried_second = None;
                }
            }
            TrackSlot::SecondarySubtitle => asked_for(&mut state, SubtitleRequest::Second(id)),
        }
    }
    picked
}

/// Subtitle track `id`, or Off, is what the next films get.
fn chosen_last(state: &mut PlayerState, id: Option<i64>) {
    follow_settings(state);
    let tracks = state.mpv.as_ref().map(Mpv::observed_tracks);
    let tracks = tracks.unwrap_or_default();
    let mut subtitles = tracks.iter().filter(|it| it.kind == TrackKind::Subtitle);
    let track = subtitles.find(|track| Some(track.id) == id);
    if id.is_none() || track.is_some() {
        let track = track.map(okp_session::core_track);
        state.choices.hand_picked.chose(track.as_ref());
        save_last_subtitle(state);
    }
}

/// The text of YouTube in `file`, which the viewer chose, is there and on. Its language is what the next
/// films get.
pub(crate) fn caption_added(state: &mut PlayerState, file: &Path) {
    let Some((_, language)) = okp_core::youtube_captions::named(file) else {
        return;
    };
    if in_private(state) {
        return;
    }
    follow_settings(state);
    state.choices.hand_picked.chose_language(&language);
    save_last_subtitle(state);
}

/// The file of subtitle track `id`, when it has one of its own.
fn subtitle_file(state: &PlayerState, id: i64) -> Option<PathBuf> {
    let tracks = state.mpv.as_ref()?.observed_tracks();
    let mut subtitles = tracks.iter().filter(|it| it.kind == TrackKind::Subtitle);
    let file = subtitles.find(|track| track.id == id)?;
    file.external_filename.as_deref().map(PathBuf::from)
}

/// Whether subtitle track `id` is one of the files of the server.
fn is_of_server(state: &PlayerState, id: i64) -> bool {
    let file = subtitle_file(state, id);
    let file = file.as_deref().and_then(Path::to_str);
    file.is_some_and(|file| state.server_subtitles.index_of(file).is_some())
}

/// The engine has loaded the open media. When that is a film of a Jellyfin server, its subtitle
/// files are asked for, but never in a private session. A film that loads again in one still has the
/// files from before it: see [`opens`].
pub(crate) fn ask_for_server_subtitles(state: &mut PlayerState) {
    match loads(state) {
        SubtitleLoads::Yes => {
            if let Some(film) = &state.current_url {
                state.server_subtitles.begin(film);
            }
        }
        SubtitleLoads::NotNow => {}
        SubtitleLoads::No => state.server_subtitles.clear(),
    }
}

/// A song takes the place of the film, whose files wait with it.
pub(crate) fn park_server_subtitles(state: &mut PlayerState) {
    let mut loader = std::mem::take(&mut state.server_subtitles);
    loader.stop();
    let film = state.current_url.clone();
    let film = film.filter(|film| okp_core::jellyfin::is_direct_play(film));
    state.parked_subtitles = film.map(|film| ParkedSubtitles { film, loader });
}

/// The files of a parked film go when it is not the one that would come back. One of the last start
/// can wait there for its account to sign in again, but its files are of the account that has gone.
/// One that was opened since keeps its files when the server has ended the sign-in: it is still the
/// same viewing, and only the same account brings it back. Sign out ends it.
pub(crate) fn drop_files_of_gone_film(state: &mut PlayerState) {
    let row = state.lanes.parked().map(|parked| parked.queue.list());
    let row = row.and_then(|list| list.current());
    let waits = |film: &str| {
        let film = PlaylistItem::Url(film.to_owned());
        row.is_some_and(|row| {
            matches!(row, PlaylistItem::Url(url) if okp_core::jellyfin::is_direct_play(url)
                && !okp_core::jellyfin::is_resume_placeholder(url))
                && crate::queue_resume::same_title(row, &film)
        })
    };
    if state
        .parked_subtitles
        .as_ref()
        .is_some_and(|files| !waits(&files.film))
    {
        state.parked_subtitles = None;
    }
}

/// A private session is over, and the film that is open may lack files because of it.
pub(crate) fn ask_for_the_other_server_subtitles(state: &mut PlayerState) {
    // One that is still loading asks for its files when it has loaded.
    if state.mpv.is_some()
        && state.media_load_state == network_media::MediaLoadState::Playing
        && loads(state) == SubtitleLoads::Yes
        && let Some(film) = &state.current_url
    {
        state.server_subtitles.resume(film);
    }
}

/// Only the session itself forbids it, as on macOS. What was open in one stays out of History
/// afterwards, but its server knows of the film anyway.
fn loads(state: &PlayerState) -> SubtitleLoads {
    let film = state.current_url.as_deref();
    if !film.is_some_and(okp_core::jellyfin::is_direct_play)
        || !state.settings.subtitle_auto_load_external()
    {
        SubtitleLoads::No
    } else if state.private_session {
        SubtitleLoads::NotNow
    } else {
        SubtitleLoads::Yes
    }
}

/// What the engine shows of the subtitles of the open file. None for a film of a server, which has
/// rules of its own, and while a file loads.
fn with_shown<T>(state: &mut PlayerState, then: impl FnOnce(&Shown) -> T) -> Option<T> {
    if state.lanes.active() != MediaLane::Video
        || has_film_of_server(state)
        || !state.choices.file.loaded
    {
        return None;
    }
    let (tracks, mut second) = state.mpv.as_ref()?.observed_tracks_and_secondary_subtitle();
    let mut on = tracks.iter().filter(|track| track.selected);
    let first = on.find(|track| track.kind == TrackKind::Subtitle && Some(track.id) != second);
    let mut first = first.map(|track| track.id);
    // The engine tells of what it was asked for a moment later.
    let waits = &mut state.choices.file.delay_waits;
    let is_off = matches!(waits[0], Some((None, polls)) if polls > 0)
        && (first.is_some() || tracks.iter().all(|it| it.kind != TrackKind::Subtitle));
    for (shown, waits) in [&mut first, &mut second].into_iter().zip(waits) {
        match waits {
            // Without any track, Off looks as if it had come already.
            Some((asked, polls)) if (*asked != *shown || is_off) && *polls > 0 => *shown = *asked,
            _ => *waits = None,
        }
    }
    if second == first {
        second = None;
    }
    let delay = subtitle_delay(state);
    let tracks: Vec<_> = tracks
        .into_iter()
        .filter(|track| track.kind == TrackKind::Subtitle)
        .map(open_track)
        .collect();
    Some(then(&Shown {
        film: state.current_file.as_deref(),
        tracks: &tracks,
        first,
        second,
        is_off,
        delay,
        private: in_private(state),
    }))
}

fn open_track(track: okp_mpv::Track) -> OpenTrack {
    OpenTrack {
        id: track.id,
        rank: SubtitleKind {
            forced: track.forced,
            hearing_impaired: track.hearing_impaired,
        }
        .rank(),
        language: track.lang,
        file: track.external_filename.filter(|_| track.external),
    }
}

/// The subtitle that is on gets its own delay (#1880). Runs with every engine poll.
pub(crate) fn follow_delays(state: &mut PlayerState) {
    if state.media_load_state != network_media::MediaLoadState::Playing
        || state.pending_preferences.is_some()
    {
        return;
    }
    let Some(mut delays) = state.choices.file.delays.take() else {
        return;
    };
    let chosen = state.choices.file.another_chosen;
    let answer = with_shown(state, |shown| delays.look(shown, chosen));
    state.choices.file.delays = Some(delays);
    let answer = answer.unwrap_or_default();
    if let Some(keep) = answer.keep {
        state.choices.file.another_chosen = false;
        state.history.choose(keep);
    }
    if let (Some(delay), Some(mpv)) = (answer.delay, state.mpv.as_ref()) {
        match mpv.set_subtitle_delay(delay) {
            Ok(()) => state.choices.file.chosen.subtitle_delay = Some(delay),
            Err(error) => eprintln!("Failed to give the subtitle its delay: {error}"),
        }
        refresh_delay_labels(state);
    }
}

/// One poll has passed since the viewer asked for another subtitle.
pub(crate) fn delay_waited(state: &mut PlayerState) {
    for (_, polls) in state.choices.file.delay_waits.iter_mut().flatten() {
        *polls = polls.saturating_sub(1);
    }
}

/// See [`FileSubtitleDelays::differs`].
pub(crate) fn delay_is_not_of_what_is_on(state: &mut PlayerState, delay: f64) -> bool {
    let Some(delays) = state.choices.file.delays.take() else {
        return false;
    };
    let differs = with_shown(state, |shown| delays.differs(delay, shown));
    state.choices.file.delays = Some(delays);
    differs.unwrap_or(false)
}

/// The viewer moved the subtitle that is on: what History is to keep of it. None when the rules of
/// a file do not hold.
fn delay_moved(state: &mut PlayerState, delay: f64) -> Option<Preferences> {
    let mut delays = state.choices.file.delays.take()?;
    // A file that was just added comes on next, and is the one that is meant.
    let added = crate::playlist_ops::pending_subtitle_choice(state)
        .and_then(|(path, _)| path.to_str())
        .map(str::to_owned);
    let keep = with_shown(state, |shown| match &added {
        Some(file) => delays.moved_for_added(file, delay, shown),
        None => delays.moved(delay, shown),
    });
    state.choices.file.delays = Some(delays);
    keep.map(Option::unwrap_or_default)
}

/// Give the engine the files that have come, and the film the subtitles it begins with. Runs with
/// every engine poll.
pub(crate) fn add_server_subtitles(state: &mut PlayerState) {
    drop_files_of_gone_film(state);
    if state.private_session {
        state.server_subtitles.stop();
    }
    if state.media_load_state != network_media::MediaLoadState::Playing {
        return;
    }
    if !state.choices.file.loaded {
        return; // the engine still has the film before
    }
    if state.server_subtitles.is_unchecked()
        && let Some(film) = state.current_url.as_deref()
    {
        state.server_film.ask(film);
        if let Some(listing) = &state.server_film.listing {
            let tracks = listing.tracks.as_ref().map(|tracks| {
                let named = tracks.iter().map(|it| (it.index, it.language.as_str()));
                named.collect::<Vec<_>>()
            });
            state.server_subtitles.keep_only(tracks.as_deref());
        }
    }
    if state.server_subtitles.is_busy() {
        hand_over(state);
    }
    if let Some(mut now) = playing(state) {
        restore_stored(state, &mut now);
        now.stored_pending = stored_pending(state);
        let actions = state.server_film.memory.observe(&now);
        state.server_film.last = Some(now);
        carry_out(state, actions);
    }
}

#[derive(Debug)]
struct StoredOpening {
    opening: u64,
    location: String,
    edition: SubtitleEdition,
    private_switches: u64,
    reading: bool,
    cancelled: Arc<AtomicBool>,
    imports: Sender<StoreImport>,
    results: Receiver<StoredResult>,
}

#[derive(Debug)]
struct StoreImport {
    path: PathBuf,
    origin: SubtitleOrigin,
    language: String,
}

#[derive(Debug)]
enum StoredResult {
    Restored(Vec<StoredSubtitle>),
    Saved {
        source: PathBuf,
        file: StoredSubtitle,
    },
}

impl Drop for StoredOpening {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

impl StoredOpening {
    fn start(
        choices: &okp_core::jellyfin::SubtitleChoices,
        now: &Playing,
        edition: SubtitleEdition,
        private_switches: u64,
        already: Vec<(PathBuf, PathBuf)>,
    ) -> Self {
        // Earlier removals must be visible before this opening can read or import files.
        let (ready, ordered) = mpsc::channel();
        choices.on_storage_worker(move |_| {
            let _ = ready.send(());
        });
        let choices = choices.storage_handle();
        let (imports, work) = mpsc::channel::<StoreImport>();
        let (answer, results) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        let wanted = edition.clone();
        std::thread::spawn(move || {
            let current = || !stop.load(Ordering::Acquire);
            if ordered.recv().is_err() || !current() {
                return;
            }
            let (open, mut files) = match choices.open_subtitle_edition_while(&wanted, current) {
                Ok(Some(open)) => open,
                Ok(None) => return,
                Err(error) => {
                    eprintln!("Could not open stored subtitles: {error}");
                    return;
                }
            };
            // The film gets these from where the viewer has them, unless they are gone from there.
            files.retain(|file| {
                !already
                    .iter()
                    .any(|(source, copy)| *copy == file.path && source.is_file())
            });
            if answer.send(StoredResult::Restored(files)).is_err() {
                return;
            }
            for StoreImport {
                path,
                origin,
                language,
            } in work
            {
                if !current() {
                    break;
                }
                match choices.store_subtitle_while(&open, &path, origin, &language, current) {
                    Ok(Some(file)) => {
                        if answer
                            .send(StoredResult::Saved { source: path, file })
                            .is_err()
                        {
                            break;
                        }
                    }
                    Ok(None) => {}
                    Err(error) => eprintln!("Could not store external subtitles: {error}"),
                }
            }
        });
        Self {
            opening: now.opening,
            location: now.location.clone(),
            edition,
            private_switches,
            reading: true,
            cancelled,
            imports,
            results,
        }
    }
}

fn stored_edition(state: &PlayerState, now: &Playing) -> Option<SubtitleEdition> {
    if in_private(state) || state.server_film.stored_suppressed == Some(state.source_generation) {
        return None;
    }
    let SubtitleFilm::Known(key) = &now.film else {
        return None;
    };
    let edition = state
        .library
        .upgrade()?
        .subtitle_edition(now.listing.as_ref()?)?;
    (edition.key() == *key).then_some(edition)
}

fn start_stored(state: &mut PlayerState, now: &Playing) {
    let Some(edition) = stored_edition(state, now) else {
        state.server_film.close_stored();
        return;
    };
    let film = &mut state.server_film;
    film.remember_identity(&now.location, &edition);
    if film.stored.as_ref().is_some_and(|open| {
        open.opening == now.opening
            && open.location == now.location
            && open.edition == edition
            && open.private_switches == state.private_switches
    }) {
        return;
    }
    let key = edition.key();
    let added = state.choices.file.added.files.iter();
    let already = added.filter_map(|source| {
        let copy = film.copies.get(&(key.clone(), source.clone()))?;
        Some((source.clone(), copy.clone()))
    });
    film.stored = Some(StoredOpening::start(
        &film.memory.choices,
        now,
        edition,
        state.private_switches,
        already.collect(),
    ));
    let late = std::mem::take(&mut film.late);
    if let Some(open) = &film.stored {
        for (opening, switches, import) in late {
            if opening == now.opening && switches == state.private_switches {
                let _ = open.imports.send(import);
            }
        }
    }
}

fn restore_stored(state: &mut PlayerState, now: &mut Playing) {
    start_stored(state, now);
    while let Some(open) = state.server_film.stored.as_mut() {
        match open.results.try_recv() {
            Ok(StoredResult::Restored(files)) => {
                open.reading = false;
                let cancelled = open.cancelled.clone();
                for file in files {
                    crate::playlist_ops::restore_stored_subtitle(state, file, cancelled.clone());
                }
            }
            Ok(StoredResult::Saved { source, file }) => {
                let key = open.edition.key();
                state
                    .server_film
                    .memory
                    .choices
                    .stored_subtitle_saved(&key, file.id);
                let stored = file.path;
                let copy = (key, source.clone());
                state.server_film.copies.insert(copy, stored.clone());
                // The import reply recorded the viewer's choice. The track list can
                // still show the previous selection while the engine publishes its update.
                if crate::playlist_ops::pending_subtitle_choice(state).is_none()
                    && state.choices.file.added.first.as_ref() == Some(&source)
                {
                    subtitle_restored(state, &stored);
                    if let Some(updated) = playing(state) {
                        *now = updated;
                    }
                }
            }
            Err(error) => {
                if error == mpsc::TryRecvError::Disconnected {
                    open.reading = false;
                }
                break;
            }
        }
    }
}

pub(crate) fn keep_external_subtitle(
    state: &mut PlayerState,
    path: &Path,
    origin: SubtitleOrigin,
    language: &str,
    private: bool,
) {
    if private || in_private(state) || !has_film_of_server(state) {
        return;
    }
    // An import can finish on the same poll as the engine's FileLoaded reply.
    if let Some(now) = playing(state) {
        start_stored(state, &now);
        let import = StoreImport {
            path: path.to_owned(),
            origin,
            language: language.to_owned(),
        };
        if let Some(open) = &state.server_film.stored {
            let _ = open.imports.send(import);
        } else if now.film == SubtitleFilm::Unknown {
            let turn = (now.opening, state.private_switches);
            state.server_film.late.push((turn.0, turn.1, import));
        }
    }
}

fn hand_over(state: &mut PlayerState) {
    let Some(mpv) = state.mpv.as_ref() else {
        return;
    };
    let tracks = mpv.observed_tracks();
    let id_of = |path: &Path| {
        let mut tracks = tracks.iter();
        let file = |it: &str| Path::new(it) == path;
        let track = tracks.find(|it| it.external_filename.as_deref().is_some_and(file));
        track.map(|track| track.id)
    };
    if let Some(file) = state
        .server_subtitles
        .next_file(|path| id_of(path).is_some())
        && let Some(path) = file.path().to_str()
        && let Err(error) = mpv.add_server_subtitle(path, &file.title(), file.language())
    {
        eprintln!("Failed to add a subtitle of the server: {error}");
    }
}

/// The layout of the subtitles in this engine, see [`okp_session::text_direction`].
fn text_direction<'a>(
    direction: &'a mut Option<TextDirection>,
    mpv: &Mpv,
) -> Option<&'a mut TextDirection> {
    if !mpv.offers_subtitle_text_direction() {
        return None;
    }
    // The next poll takes the answer.
    let direction = direction.get_or_insert_with(|| TextDirection::new(Arc::new(|| {})));
    direction.engine_has(mpv.subtitle_layout());
    Some(direction)
}

fn set_layout(mpv: &Mpv, layout: okp_mpv::SubtitleLayout) -> Result<(), String> {
    mpv.set_subtitle_layout(layout)
        .map_err(|error| error.to_string())
}

/// Before the engine gets a subtitle: its layout is there first, or an older libmpv loses the lines
/// that have begun. None leaves the first or the second one as it is.
pub(crate) fn before_subtitles(
    state: &mut PlayerState,
    first: Option<Option<i64>>,
    second: Option<Option<i64>>,
) {
    if (first, second) == (None, None) {
        return;
    }
    let Some(mpv) = state.mpv.as_ref() else {
        return;
    };
    let Some(direction) = text_direction(&mut state.text_direction, mpv) else {
        return;
    };
    let (tracks, second_now) = mpv.observed_tracks_and_secondary_subtitle();
    let subtitles = tracks
        .iter()
        .filter(|track| track.kind == okp_mpv::TrackKind::Subtitle);
    let first_now = subtitles
        .clone()
        .find(|track| track.selected && Some(track.id) != second_now)
        .map(|track| track.id);
    let shown = [first.unwrap_or(first_now), second.unwrap_or(second_now)];
    let choices = shown.map(|id| {
        let id = id?;
        let codec = subtitles.clone().find(|track| track.id == id);
        let codec = codec.and_then(|track| track.codec.clone());
        Some(Choice::Track { id, codec })
    });
    direction.before_both(state.source_generation, choices, |layout| {
        set_layout(mpv, layout)
    });
}

/// Hebrew and Arabic files are often typed for players that lay every line out from the left, with
/// the full stop before the sentence. Those get that layout, and all others follow their text. The
/// file is read on another thread. Runs with every engine poll.
pub(crate) fn follow_text_direction(state: &mut PlayerState) {
    // While a file opens, the engine still reports the tracks of the one before.
    if state.media_load_state != network_media::MediaLoadState::Playing {
        return;
    }
    let generation = state.source_generation;
    let Some(mpv) = state.mpv.as_ref() else {
        return;
    };
    let Some(direction) = text_direction(&mut state.text_direction, mpv) else {
        return;
    };
    let shown = okp_session::ShownSubtitle::among(&mpv.observed_tracks());
    direction.update(generation, shown, |layout| set_layout(mpv, layout));
}

/// The first subtitle: the one that the film was given, until the engine has told of it.
fn first_now(state: &mut PlayerState) -> Option<i64> {
    let (tracks, second) = state.mpv.as_ref()?.observed_tracks_and_secondary_subtitle();
    // The engine calls the second one selected too.
    let mut on = tracks.iter().filter(|track| track.selected);
    let first = on.find(|track| track.kind == TrackKind::Subtitle && Some(track.id) != second);
    let first = first.map(|track| track.id);
    match state.choices.file.given_first {
        Some((given, polls)) if given != first && polls > 0 => {
            state.choices.file.given_first = Some((given, polls - 1));
            given
        }
        _ => {
            state.choices.file.given_first = None;
            first
        }
    }
}

fn stored_pending(state: &PlayerState) -> bool {
    state
        .server_film
        .stored
        .as_ref()
        .is_some_and(|open| open.reading)
        || crate::playlist_ops::stored_subtitles_pending(state)
}

/// The film of a server that is on, as the rules for its subtitles see it.
fn playing(state: &mut PlayerState) -> Option<Playing> {
    if state.lanes.active() != MediaLane::Video
        || state.media_load_state != network_media::MediaLoadState::Playing
    {
        return None;
    }
    let location = state.current_url.clone()?;
    if !okp_core::jellyfin::is_direct_play(&location) {
        return None;
    }
    if !state.choices.file.loaded {
        return None; // what is known is still of the film before
    }
    state.choices.file.seen = true;
    state.server_film.ask(&location);
    follow_settings(state);
    let first = first_now(state);
    let state = &*state;
    let mpv = state.mpv.as_ref()?;
    let listing = state.server_film.listing.clone();
    let film = if in_private(state)
        || state.server_film.stored_suppressed == Some(state.source_generation)
    {
        SubtitleFilm::Nobody
    } else {
        let library = state.library.upgrade();
        match (library, &listing) {
            (Some(library), Some(listing)) => library.subtitle_film(listing),
            _ => SubtitleFilm::Unknown,
        }
    };
    let (mut tracks, second) = mpv.observed_tracks_and_secondary_subtitle();
    tracks.retain(|track| track.kind == TrackKind::Subtitle);
    let served = state.server_subtitles.given();
    let served = served.filter_map(|it| Some((it.index(), it.path().to_str()?.to_owned())));
    Some(Playing {
        location,
        opening: state.server_film.opening,
        again: state.server_film.again,
        selected: first,
        other: second,
        served: served.collect(),
        waiting: state.server_subtitles.waiting().collect(),
        stored_pending: stored_pending(state),
        listing,
        loads: loads(state),
        failed: state.server_subtitles.failed().to_vec(),
        carried: state.server_film.carried,
        carried_second: state.choices.file.carried_second,
        delay: mpv.observed_subtitle_delay(),
        asked_delay: subtitle_delay(state),
        film,
        preferred: state.choices.hand_picked.languages(),
        tracks: tracks
            .into_iter()
            .map(|track| {
                let mut track = open_track(track);
                if let Some(open) = &state.server_film.stored
                    && let Some(source) = track.file.as_deref()
                    && let Some(stored) = state
                        .server_film
                        .copies
                        .get(&(open.edition.key(), PathBuf::from(source)))
                        .and_then(|it| it.to_str())
                {
                    track.file = Some(stored.to_owned());
                }
                track
            })
            .collect(),
    })
}

fn carry_out(state: &mut PlayerState, actions: Vec<SubtitleAction>) {
    let private = in_private(state);
    for action in actions {
        if let SubtitleAction::Select(id) | SubtitleAction::Restore(id) = &action {
            state.choices.file.given_first = None;
            before_subtitles(state, Some(*id), None);
        }
        if let SubtitleAction::Second(id) = &action {
            before_subtitles(state, None, Some(*id));
        }
        let Some(mpv) = state.mpv.as_ref() else {
            return;
        };
        let done = match action {
            SubtitleAction::Select(id) => mpv.select_subtitle(id),
            SubtitleAction::Restore(id) => mpv.select_subtitle(id).inspect(|()| {
                state.choices.hand_picked.remembered(id, private);
            }),
            SubtitleAction::Second(id) => mpv.select_secondary_subtitle(id).inspect(|()| {
                state.choices.hand_picked.remembered_second(id, private);
            }),
            // The next step goes on from here, and so does a film that loads once more.
            SubtitleAction::Delay(seconds) => mpv.set_subtitle_delay(seconds).inspect(|()| {
                state.choices.file.chosen.subtitle_delay = Some(seconds);
            }),
        };
        if let Err(error) = done {
            eprintln!("Failed to give the film its subtitles: {error}");
        }
    }
    refresh_delay_labels(state);
}

/// [`playing`] right after a command: the next film can be there before the event pump has seen
/// what the command did.
fn playing_now(state: &mut PlayerState) -> Option<Playing> {
    let mut now = playing(state)?;
    // Without an answer in time the next poll tells.
    if let Some(([first, second], delay)) = state.mpv.as_ref()?.subtitles_and_delay_now() {
        (now.selected, now.other, now.delay) = (first, second, delay);
    }
    Some(now)
}

/// The viewer asked for a subtitle or a delay, and the engine was told.
fn asked_for(state: &mut PlayerState, request: SubtitleRequest) {
    if let Some(now) = playing_now(state) {
        let actions = state.server_film.memory.asked(request, &now);
        state.server_film.last = Some(now);
        carry_out(state, actions);
    } else if state.choices.file.seen
        && has_film_of_server(state)
        && let Some(mut last) = state.server_film.last.take()
    {
        // The same film is on its way back. A private session can have begun since.
        if in_private(state) {
            last.film = SubtitleFilm::Nobody;
        }
        state.server_film.memory.asked_away(&request, &last);
        state.server_film.last = Some(last);
    }
}

/// The open film goes, the player quits, or a private session begins. What was chosen for the film
/// is written down while the engine still has it.
pub(crate) fn settle_server_film(state: &mut PlayerState) {
    if state.server_film.memory.waits() {
        let now = playing_now(state);
        state.server_film.memory.settle(now.as_ref());
    }
}

/// Capture the last explicit choice before detaching the engine and closing its storage queue.
pub(crate) fn finish_server_film(state: &mut PlayerState) -> Option<std::thread::JoinHandle<()>> {
    if state.server_film.memory.waits() {
        let now = playing_now(state);
        state.server_film.memory.settle_for_shutdown(now.as_ref());
    }
    state.server_film.finish_storage()
}

/// The viewer moved the subtitles in time.
pub(crate) fn delay_asked(state: &mut PlayerState) {
    asked_for(state, SubtitleRequest::Delay);
}

/// The viewer chose this for the open file. History hears of it with its next save.
pub(crate) fn chose(state: &mut PlayerState, mut choice: Preferences) {
    let delay = choice.subtitle_delay;
    if let Some(delay) = delay
        && let Some(keep) = delay_moved(state, delay)
    {
        choice.subtitle_delay = keep.subtitle_delay;
        choice.subtitle_delay_of = keep.subtitle_delay_of;
        choice.subtitle_delays = keep.subtitle_delays;
    }
    if current_history_source(state).is_none() {
        return;
    }
    let own = Preferences {
        subtitle_delay: delay,
        ..per_file(&choice)
    };
    if !own.is_empty() {
        state.choices.file.private |= in_private(state);
        state.choices.file.chosen.merge(own);
    }
    state.history.choose(choice);
}

/// A link named these tracks for this open only: History does not hear of them.
pub(crate) fn named_by_link(state: &mut PlayerState, slot: TrackSlot, id: Option<i64>) {
    let named = PickedTracks::only(slot, id);
    state.choices.file.added.pick(slot, None);
    state.choices.file.chosen.merge(named.into());
}

/// Keep a choice that the engine has not confirmed yet with the file it was made for.
/// The next load discards the command, so its reply cannot select anything on the song.
pub(crate) fn park_choices(state: &mut PlayerState) {
    let mut choices = std::mem::take(&mut state.choices);
    if let Some((file, private)) = crate::playlist_ops::pending_subtitle_choice(state) {
        choices
            .file
            .remember_subtitle(file, private || in_private(state), true);
    }
    state.parked_choices = choices;
}

/// The viewer added a file of subtitles to the open file.
pub(crate) fn subtitle_added(
    state: &mut PlayerState,
    file: &Path,
    private_request: bool,
    select: bool,
) {
    let private = private_request || in_private(state);
    state.choices.file.remember_subtitle(file, private, select);
    if !select {
        return;
    }
    follow_settings(state);
    state.choices.hand_picked.subtitle_added(private);
    save_last_subtitle(state);
    subtitle_restored(state, file);
}

/// Tell Jellyfin's subtitle rules about the active file. Restoring it is not a new
/// language choice for the queue or the settings.
pub(crate) fn subtitle_restored(state: &mut PlayerState, file: &Path) {
    if has_film_of_server(state)
        && let Some(file) = file.to_str()
    {
        asked_for(state, SubtitleRequest::File(file.to_owned()));
    }
}

/// The viewer set, moved or cleared the A-B loop.
pub(crate) fn looped(state: &mut PlayerState, ab_loop: AbLoopState) {
    state.ab_loop = ab_loop;
    state.choices.file.private |= in_private(state);
    state.choices.file.ab_loop = ab_loop;
}

/// The subtitle delay that the next step goes on from: the engine reports a new one later.
pub(crate) fn subtitle_delay(state: &PlayerState) -> f64 {
    let observed = || state.mpv.as_ref().map(Mpv::observed_subtitle_delay);
    let chosen = state.choices.file.chosen.subtitle_delay;
    chosen.or_else(observed).unwrap_or(0.0)
}

pub(crate) async fn subtitle_storage_result<T>(
    reply: Receiver<std::io::Result<T>>,
) -> std::io::Result<T> {
    loop {
        match reply.try_recv() {
            Ok(result) => return result,
            Err(mpsc::TryRecvError::Disconnected) => {
                return Err(std::io::Error::other("subtitle storage worker stopped"));
            }
            Err(mpsc::TryRecvError::Empty) => glib::timeout_future(Duration::from_millis(16)).await,
        }
    }
}

pub(crate) fn remove_stored_subtitles(
    state: &mut PlayerState,
    account: String,
    item: Option<String>,
) -> Receiver<std::io::Result<()>> {
    let choices = &mut state.server_film.memory.choices;
    choices.invalidate_snapshot();
    let (answer, reply) = mpsc::channel();
    choices.on_storage_worker(move |store| {
        let _ = answer.send(store.remove_subtitle_editions_on_worker(&account, item.as_deref()));
    });
    reply
}
