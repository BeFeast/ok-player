//! The tracks the viewer picked by hand, along the queue they picked them in (#1648).
//!
//! A track number belongs to one file: libmpv starts each file with its own choice, and History
//! gives a file back what it had. A track that was picked by hand is a wish for the series: it
//! goes on to each later entry of the queue that has the same tracks and that History does not
//! know yet. An entry that is not like that plays with its own, and the wish stands for the ones
//! behind it. Subtitles that were turned off stay off whatever tracks the entry has.
//!
//! A sound also goes on to an entry with other tracks, by its language and its kind (#1779): a
//! commentary does not take the place of the film, nor the film that of a commentary. Of several
//! that fit the one with the same title goes first, then the default of the file, then the first.
//!
//! A queue that begins with a file History knows goes on where the viewer stopped, so what the
//! file has there is the wish too. An entry further on that History knows keeps its tracks to
//! itself. Both hold for the choice that a shell remembers for a file History does not know.
//!
//! What was picked in a private session goes no further than the queue of that session.
//!
//! Where neither the queue nor History says anything, a file gets the subtitles in the language
//! that the viewer chose last, in whatever file that was, or none if they were turned off (#1848).
//! Then the languages of the settings count. Of one language the full text goes first and the forced
//! one last. A file with none of them shows no subtitles from the inside, not even those it marks as
//! its default (#1770); a file of subtitles beside it comes on as before.

use crate::history::Preferences;
use crate::player::{TrackInfo, TrackKind};
use crate::sound_kind::{self, SoundKind};
use crate::subtitle_kind::{SubtitleKind, kind_of};
use crate::subtitle_sidecars::Language;

/// What belongs to one file, for `reset-on-next-file`. libmpv keeps these as options of the
/// engine, so without it a track turned off, or a delay set, would carry into the next file (which
/// may then have nothing to play).
pub const PER_FILE_OPTIONS: &str =
    "aid,sid,secondary-sid,sub-delay,audio-delay,ab-loop-a,ab-loop-b";

/// Which of the three selections of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackSlot {
    Audio,
    Subtitle,
    SecondarySubtitle,
}

/// What a file is given when it has loaded. `None` leaves the file its own choice, `Some(None)`
/// is a track turned off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PickedTracks {
    pub audio: Option<Option<i64>>,
    pub subtitle: Option<Option<i64>>,
    pub secondary_subtitle: Option<Option<i64>>,
}

/// What makes two tracks of two files the same one.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Track {
    kind: TrackKind,
    id: i64,
    lang: Option<String>,
    /// None for a track in a file of its own: its title is the name of that file, which is
    /// another one for each episode.
    title: Option<String>,
    external: bool,
    /// With no titles it is all that tells the full text from the forced one.
    forced: bool,
    hearing_impaired: bool,
}

fn same_text(text: Option<&str>) -> Option<String> {
    let text = text?.trim();
    (!text.is_empty()).then(|| text.to_lowercase())
}

fn layout(tracks: &[TrackInfo]) -> Vec<Track> {
    let mut layout: Vec<_> = tracks
        .iter()
        .map(|track| Track {
            kind: track.kind,
            id: track.id,
            lang: same_text(track.lang.as_deref()),
            title: same_text(track.title.as_deref()).filter(|_| !track.external),
            external: track.external,
            forced: track.forced,
            hearing_impaired: track.hearing_impaired,
        })
        .collect();
    layout.sort_by_key(|track| (track.kind == TrackKind::Subtitle, track.id));
    layout
}

/// Whether the sound of one is that of the other: the kinds of the subtitles do not matter to it.
fn same_sound(one: &[Track], other: &[Track]) -> bool {
    let plain = |track: &Track| Track {
        forced: false,
        hearing_impaired: false,
        ..track.clone()
    };
    one.iter().map(plain).eq(other.iter().map(plain))
}

/// One sound of a file, as another file may have it.
#[derive(Clone, Debug)]
struct Sound {
    id: i64,
    language: Option<String>,
    kind: SoundKind,
    /// As in [`Track`].
    title: Option<String>,
    default: bool,
}

/// In the order of the file.
fn sounds(tracks: &[TrackInfo]) -> Vec<Sound> {
    let audio = tracks.iter().filter(|track| track.kind == TrackKind::Audio);
    let mut sounds: Vec<_> = audio
        .map(|track| Sound {
            id: track.id,
            language: Language::name_of_tag(track.lang.as_deref()),
            kind: sound_kind::kind_of(track.visual_impaired, track.title.as_deref()),
            title: same_text(track.title.as_deref()).filter(|_| !track.external),
            default: track.default,
        })
        .collect();
    sounds.sort_by_key(|sound| sound.id);
    sounds
}

impl From<PickedTracks> for Preferences {
    /// As History keeps them. A slot that was not picked is left as it is.
    fn from(picks: PickedTracks) -> Self {
        Self {
            audio_enabled: picks.audio.map(|id| id.is_some()),
            audio_track_id: picks.audio.flatten(),
            subtitle_enabled: picks.subtitle.map(|id| id.is_some()),
            subtitle_track_id: picks.subtitle.flatten(),
            secondary_subtitle_enabled: picks.secondary_subtitle.map(|id| id.is_some()),
            secondary_subtitle_track_id: picks.secondary_subtitle.flatten(),
            ..Self::default()
        }
    }
}

impl PickedTracks {
    #[must_use]
    pub fn only(slot: TrackSlot, id: Option<i64>) -> Self {
        let mut picks = Self::default();
        match slot {
            TrackSlot::Audio => picks.audio = Some(id),
            TrackSlot::Subtitle => picks.subtitle = Some(id),
            TrackSlot::SecondarySubtitle => picks.secondary_subtitle = Some(id),
        }
        picks
    }

    /// One track is not both: the first subtitles may be the choice of the file, which has loaded
    /// with `tracks`.
    #[must_use]
    pub fn fitting(self, tracks: &[TrackInfo]) -> Self {
        let own = || {
            let mut subtitles = tracks.iter().filter(|t| t.kind == TrackKind::Subtitle);
            subtitles.find(|track| track.selected).map(|track| track.id)
        };
        let first = self.subtitle.unwrap_or_else(own);
        let secondary = self.secondary_subtitle;
        Self {
            secondary_subtitle: secondary.filter(|id| id.is_none() || *id != first),
            ..self
        }
    }

    /// What does not depend on the tracks of a file.
    fn off(self) -> Self {
        Self {
            subtitle: self.subtitle.filter(Option::is_none),
            ..Self::default()
        }
    }

    fn there_in(self, tracks: &[Track]) -> Self {
        let there = |pick: Option<Option<i64>>, kind| {
            pick.filter(|id| {
                id.is_none_or(|id| tracks.iter().any(|t| t.kind == kind && t.id == id))
            })
        };
        Self {
            audio: there(self.audio, TrackKind::Audio),
            subtitle: there(self.subtitle, TrackKind::Subtitle),
            secondary_subtitle: there(self.secondary_subtitle, TrackKind::Subtitle),
        }
    }
}

/// The subtitles that the viewer chose last.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LastSubtitle {
    Off,
    /// The code of its language.
    In(String),
}

impl LastSubtitle {
    const OFF: &str = "off";

    /// `track`: the one that was chosen, `None` for Off. A track that does not name its language
    /// says nothing about the next film.
    fn of(track: Option<&TrackInfo>) -> Option<Self> {
        let Some(track) = track else {
            return Some(Self::Off);
        };
        let language = Language::of_code(track.lang.as_deref()?.trim())?;
        Some(Self::In(language.tag().to_owned()))
    }

    /// As the settings keep it.
    fn key(&self) -> &str {
        match self {
            Self::Off => Self::OFF,
            Self::In(code) => code,
        }
    }
}

/// The subtitles for a file that nothing else is known of.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubtitleWish {
    last: Option<LastSubtitle>,
    /// Those of the settings, the first one that a file has goes first.
    languages: Vec<String>,
}

impl SubtitleWish {
    /// As the settings have them: `languages` with commas between them.
    #[must_use]
    pub fn new(last: Option<&str>, languages: Option<&str>) -> Self {
        let last = last.map(str::trim).filter(|last| !last.is_empty());
        let languages = languages.unwrap_or_default().split(',').map(str::trim);
        Self {
            last: last.map(|last| match last {
                LastSubtitle::OFF => LastSubtitle::Off,
                code => LastSubtitle::In(code.to_owned()),
            }),
            languages: languages
                .filter(|code| !code.is_empty())
                .map(str::to_owned)
                .collect(),
        }
    }

    /// The languages in their order, as the rules for the files of a server take them. None after Off.
    #[must_use]
    pub fn languages(&self) -> Option<String> {
        let last = match &self.last {
            Some(LastSubtitle::Off) => return None,
            Some(LastSubtitle::In(code)) => Some(code),
            None => None,
        };
        let codes: Vec<_> = last.into_iter().chain(&self.languages).cloned().collect();
        (!codes.is_empty()).then(|| codes.join(","))
    }

    /// What a file with `tracks` gets. Without a track in one of the languages none that is inside
    /// the file comes on, whatever the file marks (#1770); one in a file of its own stays. `None`:
    /// nothing is to be done.
    fn in_file(&self, tracks: &[TrackInfo]) -> Option<Option<i64>> {
        let subtitles = || tracks.iter().filter(|t| t.kind == TrackKind::Subtitle);
        let last = match &self.last {
            Some(LastSubtitle::Off) => return subtitles().next().map(|_| None),
            Some(LastSubtitle::In(code)) => Some(code),
            None => None,
        };
        let best = last.into_iter().chain(&self.languages).find_map(|code| {
            let wanted = Language::of_code(code)?;
            let fits = subtitles().filter(|track| {
                let own = track.lang.as_deref().map(str::trim);
                own.and_then(Language::of_code)
                    .is_some_and(|own| own.tag() == wanted.tag())
            });
            fits.min_by_key(|track| (rank(track), !track.selected, track.id))
        });
        if let Some(track) = best {
            // A forced one has no dialogue, so a file beside the film that has it stays on.
            let mut on = subtitles().filter(|track| track.selected && track.external);
            if rank(track) == FORCED && on.any(|on| rank(on) < FORCED) {
                return None;
            }
            return Some(Some(track.id));
        }
        // Before the engine has chosen, only a file with nothing beside it is sure to get none.
        let inside = match subtitles().find(|track| track.selected) {
            Some(own) => !own.external,
            None => subtitles().next().is_some() && subtitles().all(|track| !track.external),
        };
        inside.then_some(None)
    }
}

const FORCED: u8 = 2;

/// Of the tracks of one language the lowest goes first. A file beside the film has no flags, and its
/// title is made from the marks in its name: `Russian (Forced)`.
fn rank(track: &TrackInfo) -> u8 {
    let flags = SubtitleKind {
        forced: track.forced,
        hearing_impaired: track.hearing_impaired,
    };
    kind_of(flags, track.title.as_deref()).rank()
}

/// How a file comes to be opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opens {
    /// The viewer opens something else.
    NewQueue,
    /// An entry of the queue that is open.
    InQueue,
    /// The file that is open, by itself: its stream broke off, or its address ran out.
    Again,
}

#[derive(Clone, Debug, Default)]
pub struct HandPickedTracks {
    /// A file of this queue has loaded.
    begun: bool,
    /// The open file is the first of this queue, History does not know it, and the viewer has not
    /// picked a subtitle in it.
    first: bool,
    /// The same for the second subtitle.
    first_for_second: bool,
    /// The tracks that the open file had when it loaded, before anything was added to it.
    open: Option<Vec<Track>>,
    open_sounds: Vec<Sound>,
    /// Those of the file the subtitles were picked in.
    picked_in: Vec<Track>,
    /// Those of the file the sound was picked in, which can be another one, and that sound. None
    /// when it was turned off.
    heard_in: Vec<Track>,
    sound: Option<Sound>,
    picks: PickedTracks,
    /// One of them was made in a private session, or in a queue of one.
    private: bool,
    /// It outlives the queue. None in a shell that has not said what its settings have: there a
    /// file keeps its own choice.
    wish: Option<SubtitleWish>,
    /// The settings do not have it yet.
    unsaved: bool,
    /// The load of the open file says which subtitles it gets.
    named: bool,
    /// The open file has its subtitles from `wish`.
    gave_last: bool,
}

impl HandPickedTracks {
    /// A file opens. `private`: in a private session, or in a queue of one.
    pub fn opening(&mut self, opens: Opens, private: bool) {
        self.named = false;
        if opens == Opens::NewQueue || self.private && !private {
            let begun = self.begun && opens != Opens::NewQueue;
            *self = Self {
                begun,
                ..self.beginning()
            };
        } else if opens == Opens::InQueue {
            self.open = None;
            (self.first, self.first_for_second) = (false, false);
        }
    }

    /// The file that opens is loaded with its first subtitles, or with none, by the choice that was
    /// made for it already: on the page of a film, or when it was open before. Neither the last
    /// choice nor the settings count for it then. After [`Self::opening`].
    pub fn subtitles_are_named(&mut self) {
        self.named = true;
    }

    /// The languages for the subtitles that the server of a film sends after it has loaded, first
    /// the one that was chosen last. None after Off, and where nothing is known.
    #[must_use]
    pub fn languages(&self) -> Option<String> {
        self.wish.as_ref()?.languages()
    }

    /// The file that was open is gone, and its queue stays.
    pub fn file_gone(&mut self) {
        self.open = None;
    }

    /// The media was closed.
    pub fn closed(&mut self) {
        *self = self.beginning();
    }

    /// Without anything of the queue.
    fn beginning(&mut self) -> Self {
        Self {
            wish: self.wish.take(),
            unsaved: self.unsaved,
            ..Self::default()
        }
    }

    /// What the settings say.
    pub fn set_wish(&mut self, wish: SubtitleWish) {
        self.wish = Some(wish);
        self.unsaved = false;
    }

    /// The viewer chose `track`, or turned the subtitles off. Not for a choice of a private session.
    pub fn chose(&mut self, track: Option<&TrackInfo>) {
        let Some(wish) = &mut self.wish else {
            return;
        };
        let last = LastSubtitle::of(track);
        // Subtitles in a language that is not known are no language, and they are not Off.
        if last.is_none() && wish.last != Some(LastSubtitle::Off) {
            return;
        }
        if wish.last != last {
            wish.last = last;
            self.unsaved = true;
        }
    }

    /// The same for a text in `language` that is no track of the engine yet.
    pub fn chose_language(&mut self, language: &str) {
        self.chose(Some(&TrackInfo {
            id: 0,
            kind: TrackKind::Subtitle,
            selected: true,
            external: true,
            default: false,
            forced: false,
            hearing_impaired: false,
            visual_impaired: false,
            title: None,
            lang: Some(language.to_owned()),
        }));
    }

    /// The last choice for the settings, once after each change. Empty when there is none any more.
    pub fn take_unsaved(&mut self) -> Option<String> {
        let last = self.wish.as_ref().and_then(|wish| wish.last.as_ref());
        std::mem::take(&mut self.unsaved).then(|| last.map_or("", LastSubtitle::key).to_owned())
    }

    /// Whether the open file has its subtitles from the last choice or the settings, or none for want
    /// of both. They are not its own then, and
    /// the next choice counts for it as well.
    #[must_use]
    pub fn gave_last(&self) -> bool {
        self.gave_last
    }

    /// The file has loaded with `tracks`. `known` is what History has for it, when it has an entry:
    /// then the file has its own choices, or none. Returns what it gets of the picks: nothing when
    /// it has only loaded once more, for it had its turn, and the viewer may have chosen since.
    pub fn loaded(&mut self, tracks: &[TrackInfo], known: Option<PickedTracks>) -> PickedTracks {
        let loads_again = self.open.is_some();
        let own = known.and_then(|own| own.subtitle);
        let mut gets = self.loaded_in_queue(tracks, known);
        if !loads_again {
            let wish = self
                .wish
                .as_ref()
                .filter(|_| !self.named && own.or(gets.subtitle).is_none());
            let wish = wish.and_then(|wish| wish.in_file(tracks));
            self.gave_last = wish.is_some();
            gets.subtitle = gets.subtitle.or(wish);
        }
        gets
    }

    fn loaded_in_queue(
        &mut self,
        tracks: &[TrackInfo],
        known: Option<PickedTracks>,
    ) -> PickedTracks {
        let open = layout(tracks);
        self.open_sounds = sounds(tracks);
        if self.open.is_some() {
            self.open = Some(open);
            return PickedTracks::default();
        }
        let begins = !std::mem::replace(&mut self.begun, true);
        self.first = begins && known.is_none();
        self.first_for_second = self.first;
        let gets = match known {
            Some(own) => {
                if begins {
                    self.picks = own.there_in(&open);
                    self.picked_in.clone_from(&open);
                    self.heard(&open);
                }
                PickedTracks::default()
            }
            None if open.is_empty() => PickedTracks::default(),
            None => {
                let has_subtitles = open.iter().any(|track| track.kind == TrackKind::Subtitle);
                let subtitles = if open == self.picked_in {
                    self.picks
                } else if has_subtitles {
                    self.picks.off()
                } else {
                    PickedTracks::default()
                };
                PickedTracks {
                    audio: self.sound_in(&open),
                    ..subtitles
                }
            }
        };
        self.open = Some(open);
        gets
    }

    /// The sound of the picks was picked in the file with the tracks `open`.
    fn heard(&mut self, open: &[Track]) {
        self.heard_in = open.to_vec();
        let id = self.picks.audio.flatten();
        let mut sounds = self.open_sounds.iter();
        self.sound = sounds.find(|sound| Some(sound.id) == id).cloned();
    }

    /// What the file that opens gets of the sound. None when it has no such one: it is never left
    /// without any because nothing fitted.
    fn sound_in(&self, open: &[Track]) -> Option<Option<i64>> {
        let pick = self.picks.audio?;
        let same = same_sound(open, &self.heard_in);
        let Some(wish) = &self.sound else {
            return same.then_some(pick);
        };
        let of_its_kind = || {
            let sounds = self.open_sounds.iter();
            sounds.filter(|sound| sound.kind == wish.kind)
        };
        if same && of_its_kind().any(|sound| Some(sound.id) == pick) {
            return Some(pick);
        }
        let language = wish.language.as_ref()?;
        let fits = of_its_kind().filter(|sound| sound.language.as_ref() == Some(language));
        let best = fits.min_by_key(|sound| {
            let same_title = wish.title.is_some() && sound.title == wish.title;
            (!same_title, !sound.default)
        });
        best.map(|sound| Some(sound.id))
    }

    /// The viewer turned the subtitles off, and that holds for the open file: also when it had none
    /// to turn off as it loaded. Those of a server come later.
    #[must_use]
    pub fn subtitles_stay_off(&self) -> bool {
        self.picks.subtitle == Some(None)
    }

    /// A shell gave the file the subtitle that it remembers for it, or turned it off.
    pub fn remembered(&mut self, id: Option<i64>, private: bool) {
        if self.first {
            self.picked(TrackSlot::Subtitle, id, private);
        }
    }

    /// The same for the second subtitle. A file of the server can come late: a track inside the film
    /// stands in for it until then, and the last one counts.
    pub fn remembered_second(&mut self, id: Option<i64>, private: bool) {
        if self.first_for_second {
            self.picked(TrackSlot::SecondarySubtitle, id, private);
            self.first_for_second = true;
        }
    }

    /// The second subtitle waited for the track of the first one, and what the viewer chose there has
    /// ended that. No entry further on gets it.
    pub fn second_gave_way(&mut self) {
        self.picks.secondary_subtitle = None;
    }

    /// The viewer added a file of subtitles, which is selected with that. No other file has it.
    pub fn subtitle_added(&mut self, private: bool) {
        // Whoever adds a file wants subtitles again. Its language is often not known.
        if !private
            && let Some(wish) = &mut self.wish
            && wish.last == Some(LastSubtitle::Off)
        {
            wish.last = None;
            self.unsaved = true;
        }
        self.pick(TrackSlot::Subtitle, private, |_| None);
    }

    /// The viewer picked track `id`, or turned `slot` off. A track that was added to the file
    /// after it had loaded is of that file only.
    pub fn picked(&mut self, slot: TrackSlot, id: Option<i64>, private: bool) {
        let kind = match slot {
            TrackSlot::Audio => TrackKind::Audio,
            TrackSlot::Subtitle | TrackSlot::SecondarySubtitle => TrackKind::Subtitle,
        };
        self.pick(slot, private, |open| {
            let is_there = |id: i64| {
                open.iter()
                    .any(|track| track.kind == kind && track.id == id)
            };
            id.is_none_or(is_there).then_some(id)
        });
    }

    fn pick(
        &mut self,
        slot: TrackSlot,
        private: bool,
        pick: impl FnOnce(&[Track]) -> Option<Option<i64>>,
    ) {
        let Some(open) = &self.open else {
            return;
        };
        let open = open.clone();
        let pick = pick(&open);
        if open != self.picked_in {
            self.picks = PickedTracks {
                audio: self.picks.audio,
                ..self.picks.off()
            };
            self.private &= self.picks != PickedTracks::default();
            self.picked_in.clone_from(&open);
        }
        match slot {
            TrackSlot::Audio => {
                self.picks.audio = pick;
                self.heard(&open);
            }
            TrackSlot::Subtitle => {
                self.first = false;
                self.gave_last = false;
                self.picks.subtitle = pick;
                // One track is not both.
                if pick.is_some_and(|id| id.is_some()) && self.picks.secondary_subtitle == pick {
                    self.picks.secondary_subtitle = None;
                }
            }
            TrackSlot::SecondarySubtitle => {
                self.first_for_second = false;
                self.picks.secondary_subtitle = pick;
            }
        }
        self.private |= private;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// History has an entry, and no tracks in it.
    const KNOWN: Option<PickedTracks> = Some(PickedTracks {
        audio: None,
        subtitle: None,
        secondary_subtitle: None,
    });

    fn track(kind: TrackKind, id: i64, lang: &str, title: &str) -> TrackInfo {
        TrackInfo {
            id,
            kind,
            selected: id == 1,
            external: false,
            default: id == 1,
            forced: false,
            hearing_impaired: false,
            visual_impaired: false,
            title: Some(title.to_owned()),
            lang: Some(lang.to_owned()),
        }
    }

    fn subtitle(id: i64, lang: &str, forced: bool, selected: bool) -> TrackInfo {
        TrackInfo {
            forced,
            selected,
            default: selected,
            ..track(TrackKind::Subtitle, id, lang, "")
        }
    }

    fn in_its_own_file(track: TrackInfo) -> TrackInfo {
        TrackInfo {
            external: true,
            ..track
        }
    }

    #[test]
    fn a_new_film_has_the_subtitles_that_were_chosen_last() {
        // Files beside the film come on by their names: Hebrew before Russian.
        let beside = [
            in_its_own_file(subtitle(1, "heb", false, true)),
            in_its_own_file(subtitle(2, "ru-RU", false, false)),
        ];
        // The one that the file marks is forced.
        let inside = [
            subtitle(1, "rus", true, true),
            subtitle(2, "eng", false, false),
            subtitle(3, "rus", false, false),
        ];
        let only_forced = [subtitle(1, "rus", true, false)];
        let other = [subtitle(1, "fre", false, true)];
        let other_beside = [
            subtitle(1, "fre", false, false),
            in_its_own_file(subtitle(2, "ger", false, true)),
        ];
        let opens = |last: &HandPickedTracks, tracks: &[TrackInfo], known| {
            let mut film = last.clone();
            film.opening(Opens::NewQueue, false);
            let gets = film.loaded(tracks, known);
            assert_eq!(film.gave_last(), gets.subtitle.is_some());
            gets.subtitle
        };
        let mut tracks = HandPickedTracks::default();
        assert_eq!(opens(&tracks, &inside, None), None, "no settings here");
        tracks.set_wish(SubtitleWish::default());
        assert_eq!(
            opens(&tracks, &beside, None),
            None,
            "nothing was chosen yet"
        );

        tracks.chose(Some(&beside[1]));
        assert_eq!(tracks.take_unsaved().as_deref(), Some("ru"));
        assert!(tracks.take_unsaved().is_none(), "once");
        tracks.closed();
        assert_eq!(opens(&tracks, &beside, None), Some(Some(2)));
        assert_eq!(opens(&tracks, &inside, None), Some(Some(3)), "the full one");
        assert_eq!(opens(&tracks, &only_forced, None), Some(Some(1)));
        assert_eq!(opens(&tracks, &other, None), Some(None), "none of it");
        assert_eq!(opens(&tracks, &other_beside, None), None, "beside it");
        assert_eq!(opens(&tracks, &[], None), None);

        // What History has for the file goes first. An entry that says nothing is no choice.
        let known = |subtitle| {
            Some(PickedTracks {
                subtitle,
                ..PickedTracks::default()
            })
        };
        for own in [Some(1), None] {
            assert_eq!(opens(&tracks, &beside, known(Some(own))), None);
        }
        assert_eq!(opens(&tracks, &beside, known(None)), Some(Some(2)));

        // One without a language says nothing about the next film.
        tracks.chose(Some(&subtitle(4, "", false, false)));
        assert!(tracks.take_unsaved().is_none());
        tracks.chose(None);
        assert_eq!(tracks.take_unsaved().as_deref(), Some("off"));
        assert_eq!(opens(&tracks, &beside, None), Some(None));
        assert_eq!(opens(&tracks, &[], None), None, "nothing to turn off");
        // So does one whose language is not known.
        let mut unnamed = tracks.clone();
        unnamed.chose(Some(&subtitle(4, "und", false, false)));
        assert_eq!(unnamed.take_unsaved().as_deref(), Some(""));
        assert_eq!(opens(&unnamed, &beside, None), None);
        // A file that is added ends that, but not one of a private session.
        tracks.subtitle_added(true);
        assert_eq!(opens(&tracks, &beside, None), Some(None));
        tracks.subtitle_added(false);
        assert_eq!(tracks.take_unsaved().as_deref(), Some(""));
        assert_eq!(opens(&tracks, &beside, None), None);
    }

    #[test]
    fn a_film_that_loads_once_more_is_not_given_the_last_choice_again() {
        let film = [
            subtitle(1, "heb", false, true),
            subtitle(2, "rus", false, false),
        ];
        let mut tracks = HandPickedTracks::default();
        tracks.set_wish(SubtitleWish::new(Some("ru"), None));
        tracks.opening(Opens::NewQueue, false);
        assert_eq!(tracks.loaded(&film, None).subtitle, Some(Some(2)));
        assert_eq!(tracks.loaded(&film, None).subtitle, None);

        // What the viewer picks in it is a choice of its own.
        assert!(tracks.gave_last());
        tracks.picked(TrackSlot::SecondarySubtitle, Some(1), false);
        assert!(tracks.gave_last());
        tracks.picked(TrackSlot::Subtitle, Some(1), false);
        assert!(!tracks.gave_last());
    }

    #[test]
    fn the_languages_of_the_settings_count_after_the_last_choice() {
        let film = [
            subtitle(1, "eng", false, true),
            subtitle(2, "rus", false, false),
            subtitle(3, "heb", false, false),
        ];
        let gets = |last, languages| SubtitleWish::new(last, languages).in_file(&film);
        assert_eq!(gets(None, Some("uk,ru,rus")), Some(Some(2)));
        assert_eq!(gets(Some("he"), Some("ru")), Some(Some(3)));
        assert_eq!(gets(Some("fr"), Some("ru")), Some(Some(2)));
        assert_eq!(gets(Some("off"), Some("ru")), Some(None));
        assert_eq!(gets(Some("fr"), Some(" , ")), Some(None));
    }

    #[test]
    fn what_the_load_names_stays_whatever_was_chosen_last() {
        let film = [
            subtitle(1, "eng", false, true),
            subtitle(2, "rus", false, false),
        ];
        for last in [None, Some("ru"), Some("off")] {
            let mut tracks = HandPickedTracks::default();
            tracks.set_wish(SubtitleWish::new(last, None));
            tracks.opening(Opens::NewQueue, false);
            tracks.subtitles_are_named();
            assert_eq!(tracks.clone().loaded(&film, None).subtitle, None);
            assert!(!tracks.gave_last());
            // The next film is not that one.
            for opens in [Opens::NewQueue, Opens::InQueue] {
                let mut next = tracks.clone();
                next.opening(opens, false);
                assert!(next.loaded(&film, None).subtitle.is_some(), "{last:?}");
            }
        }
    }

    #[test]
    fn of_the_files_beside_a_film_the_full_text_goes_first() {
        let file = |id, title: &str, selected| TrackInfo {
            title: Some(title.to_owned()),
            ..in_its_own_file(subtitle(id, "rus", false, selected))
        };
        let wish = SubtitleWish::new(Some("ru"), None);
        // As the engine has them: by their names, and the first one on.
        for marked in ["Russian (Forced)", "Russian (SDH)"] {
            let film = [file(1, marked, true), file(2, "Russian", false)];
            assert_eq!(wish.in_file(&film), Some(Some(2)), "{marked}");
            assert_eq!(wish.in_file(&film[..1]), Some(Some(1)), "{marked} alone");
        }
        let inside = subtitle(1, "rus", false, false);
        let film = [inside, file(2, "Russian (Forced)", true)];
        assert_eq!(wish.in_file(&film), Some(Some(1)), "the full one inside");
    }

    #[test]
    fn a_forced_track_does_not_replace_the_text_beside_the_film() {
        let wish = SubtitleWish::new(None, Some("ru"));
        let beside = |lang, title: &str| TrackInfo {
            title: Some(title.to_owned()),
            ..in_its_own_file(subtitle(2, lang, false, true))
        };
        let film = |full: bool, beside| [subtitle(1, "rus", !full, false), beside];
        for on in [beside("und", "Film.srt"), beside("eng", "English")] {
            assert_eq!(wish.in_file(&film(false, on.clone())), None);
            assert_eq!(wish.in_file(&film(true, on)), Some(Some(1)));
        }
        let forced = beside("eng", "English (Forced)");
        assert_eq!(wish.in_file(&film(false, forced)), Some(Some(1)));
    }

    #[test]
    fn the_server_is_told_the_last_choice_before_the_settings() {
        let told = |last, languages| {
            let mut tracks = HandPickedTracks::default();
            tracks.set_wish(SubtitleWish::new(last, languages));
            tracks.languages()
        };
        assert_eq!(
            told(Some("he"), Some("ru,rus")).as_deref(),
            Some("he,ru,rus")
        );
        assert_eq!(told(None, Some("ru")).as_deref(), Some("ru"));
        assert_eq!(told(Some("he"), None).as_deref(), Some("he"));
        assert_eq!(told(Some("off"), Some("ru")), None);
        assert_eq!(told(None, None), None);
        assert_eq!(HandPickedTracks::default().languages(), None);
    }

    /// #1770: the first film ever opened came with its forced subtitles, which show a few lines only.
    #[test]
    fn without_a_choice_and_a_language_nothing_inside_the_file_comes_on() {
        let nothing = SubtitleWish::default();
        let film = |selected| {
            [
                subtitle(1, "rus", true, selected),
                subtitle(2, "rus", false, false),
            ]
        };
        assert_eq!(nothing.in_file(&film(true)), Some(None));
        assert_eq!(nothing.in_file(&film(false)), Some(None), "not chosen yet");
        assert_eq!(nothing.in_file(&[]), None);
        assert_eq!(
            nothing.in_file(&[track(TrackKind::Audio, 1, "rus", "")]),
            None
        );

        // The file beside it comes on, and what the engine will take of the two is not known before.
        for selected in [true, false] {
            let [inside, _] = film(false);
            let beside = in_its_own_file(subtitle(3, "", false, selected));
            assert_eq!(nothing.in_file(&[inside, beside]), None);
        }
    }

    /// An episode whose Russian subtitles are in a file named after it.
    fn episode(number: u32) -> Vec<TrackInfo> {
        let name = format!("Episode {number}.ru.srt");
        vec![
            track(TrackKind::Audio, 1, "en", "Stereo"),
            track(TrackKind::Audio, 2, "ru", "Stereo"),
            track(TrackKind::Subtitle, 1, "en", "Full"),
            TrackInfo {
                external: true,
                ..track(TrackKind::Subtitle, 2, "ru", &name)
            },
        ]
    }

    /// Episode 1 is open, with every slot picked by hand.
    fn all_picked(private: bool) -> (HandPickedTracks, PickedTracks) {
        let mut picked = HandPickedTracks::default();
        picked.opening(Opens::NewQueue, private);
        assert_eq!(picked.loaded(&episode(1), None), PickedTracks::default());
        picked.picked(TrackSlot::Audio, Some(2), private);
        picked.picked(TrackSlot::Subtitle, Some(1), private);
        picked.picked(TrackSlot::SecondarySubtitle, Some(2), private);
        let all = PickedTracks {
            audio: Some(Some(2)),
            subtitle: Some(Some(1)),
            secondary_subtitle: Some(Some(2)),
        };
        (picked, all)
    }

    /// The first film of a queue is given what a shell remembers for it: both go on, in any order.
    #[test]
    fn both_subtitles_that_were_remembered_for_the_first_entry_go_on() {
        for second_first in [false, true] {
            let mut picked = HandPickedTracks::default();
            picked.opening(Opens::NewQueue, false);
            picked.loaded(&episode(1), None);
            if second_first {
                picked.remembered_second(Some(2), false);
            }
            picked.remembered(Some(1), false);
            picked.remembered_second(Some(2), false);
            picked.opening(Opens::InQueue, false);
            let next = picked.loaded(&episode(2), None);
            let subtitles = (next.subtitle, next.secondary_subtitle);
            assert_eq!(subtitles, (Some(Some(1)), Some(Some(2))));
            // What is remembered for one further on is its own, and what gave way goes no further.
            picked.remembered_second(None, false);
            picked.second_gave_way();
            picked.opening(Opens::InQueue, false);
            let next = picked.loaded(&episode(3), None);
            assert_eq!(
                (next.subtitle, next.secondary_subtitle),
                (Some(Some(1)), None)
            );
        }
        // A track inside the film stood in for a file of the server, which was added late. No other
        // entry has that file: the next one gets one by its language, and not the track.
        let mut picked = HandPickedTracks::default();
        picked.opening(Opens::NewQueue, false);
        picked.loaded(&episode(1), None);
        picked.remembered(Some(1), false);
        picked.remembered_second(Some(2), false);
        picked.remembered_second(Some(9), false);
        picked.opening(Opens::InQueue, false);
        let next = picked.loaded(&episode(2), None);
        let subtitles = (next.subtitle, next.secondary_subtitle);
        assert_eq!(subtitles, (Some(Some(1)), None));
        // The choice of the viewer came before the player remembered.
        let mut picked = HandPickedTracks::default();
        picked.opening(Opens::NewQueue, false);
        picked.loaded(&episode(1), None);
        picked.picked(TrackSlot::SecondarySubtitle, Some(1), false);
        picked.remembered_second(Some(2), false);
        picked.opening(Opens::InQueue, false);
        let next = picked.loaded(&episode(2), None);
        assert_eq!(next.secondary_subtitle, Some(Some(1)));
    }

    #[test]
    fn what_was_picked_goes_on_along_the_queue_past_an_entry_with_its_own() {
        let (mut picked, all) = all_picked(false);
        picked.opening(Opens::InQueue, false);
        assert_eq!(picked.loaded(&episode(2), None), all);
        picked.opening(Opens::InQueue, false);
        assert_eq!(picked.loaded(&episode(3), KNOWN), PickedTracks::default());
        let mut other = episode(4);
        other.pop();
        picked.opening(Opens::InQueue, false);
        let sound = PickedTracks::only(TrackSlot::Audio, Some(2));
        assert_eq!(picked.loaded(&other, None), sound);
        picked.opening(Opens::InQueue, false);
        assert_eq!(picked.loaded(&episode(5), None), all);
    }

    #[test]
    fn a_change_of_the_tracks_keeps_the_picks_but_the_sound_to_themselves() {
        type Change = fn(&mut Vec<TrackInfo>);
        let changes: [(Change, Option<i64>); 6] = [
            (|tracks| tracks[1].lang = Some("uk".to_owned()), None),
            (
                |tracks| tracks[1].title = Some("Commentary".to_owned()),
                None,
            ),
            (|tracks| tracks[1].visual_impaired = true, None),
            (|tracks| tracks[3].external = false, Some(2)),
            (
                |tracks| tracks.push(track(TrackKind::Audio, 3, "de", "Stereo")),
                Some(2),
            ),
            (|tracks| tracks.clear(), None),
        ];
        for (change, sound) in changes {
            let (mut picked, _) = all_picked(false);
            let mut tracks = episode(2);
            change(&mut tracks);
            picked.opening(Opens::InQueue, false);
            let gets = picked.loaded(&tracks, None);
            assert_eq!(gets.audio, sound.map(Some));
            // The flag is of the sound only.
            if !tracks.iter().any(|it| it.visual_impaired) {
                assert_eq!((gets.subtitle, gets.secondary_subtitle), (None, None));
            }
        }
    }

    #[test]
    fn a_track_that_is_turned_off_stays_off_and_an_untouched_one_is_the_files_own() {
        let mut picked = HandPickedTracks::default();
        picked.opening(Opens::NewQueue, false);
        picked.loaded(&episode(1), None);
        picked.picked(TrackSlot::Subtitle, None, false);
        picked.opening(Opens::InQueue, false);
        let next = picked.loaded(&episode(2), None);
        assert_eq!(next.subtitle, Some(None));
        assert_eq!((next.audio, next.secondary_subtitle), (None, None));
    }

    #[test]
    fn another_queue_or_a_closed_player_begins_without_picks() {
        let (mut picked, _) = all_picked(false);
        picked.opening(Opens::NewQueue, false);
        assert_eq!(picked.loaded(&episode(2), None), PickedTracks::default());
        let (mut picked, _) = all_picked(false);
        picked.closed();
        picked.opening(Opens::InQueue, false);
        assert_eq!(picked.loaded(&episode(2), None), PickedTracks::default());
    }

    #[test]
    fn what_a_private_session_picked_stays_in_its_queue() {
        let (mut picked, all) = all_picked(true);
        picked.opening(Opens::InQueue, true);
        assert_eq!(picked.loaded(&episode(2), None), all);
        picked.opening(Opens::InQueue, false);
        assert_eq!(picked.loaded(&episode(3), None), PickedTracks::default());
        picked.picked(TrackSlot::Subtitle, None, true);
        picked.opening(Opens::InQueue, true);
        assert!(picked.subtitles_stay_off());
        picked.opening(Opens::InQueue, false);
        assert!(!picked.subtitles_stay_off());
        // An ordinary pick with a private one behind it does not go on either.
        let (mut picked, _) = all_picked(false);
        picked.picked(TrackSlot::Audio, None, true);
        picked.opening(Opens::InQueue, false);
        assert_eq!(picked.loaded(&episode(2), None), PickedTracks::default());
    }

    #[test]
    fn a_track_added_to_one_file_is_of_that_file() {
        let (mut picked, mut all) = all_picked(false);
        picked.picked(TrackSlot::Subtitle, Some(3), false);
        picked.opening(Opens::InQueue, false);
        all.subtitle = None;
        assert_eq!(picked.loaded(&episode(2), None), all);
    }

    #[test]
    fn a_second_subtitle_that_becomes_the_first_one_is_no_second_one_any_more() {
        let (mut picked, mut all) = all_picked(false);
        picked.picked(TrackSlot::Subtitle, Some(2), false);
        picked.opening(Opens::InQueue, false);
        all.subtitle = Some(Some(2));
        all.secondary_subtitle = None;
        assert_eq!(picked.loaded(&episode(2), None), all);
    }

    #[test]
    fn a_pick_in_a_file_with_other_tracks_begins_anew() {
        let (mut picked, _) = all_picked(false);
        let film = [
            track(TrackKind::Audio, 1, "en", "Stereo"),
            track(TrackKind::Audio, 2, "en", "Commentary"),
        ];
        picked.opening(Opens::InQueue, false);
        picked.loaded(&film, None);
        picked.picked(TrackSlot::Audio, Some(2), false);
        picked.opening(Opens::InQueue, false);
        let next = picked.loaded(&film, None);
        assert_eq!((next.audio, next.subtitle), (Some(Some(2)), None));
    }

    #[test]
    fn subtitles_turned_off_stay_off_in_a_file_with_other_tracks() {
        let (mut picked, _) = all_picked(false);
        assert!(!picked.subtitles_stay_off(), "a track is on");
        picked.picked(TrackSlot::Subtitle, None, false);
        let mut other = episode(2);
        other.remove(1);
        picked.opening(Opens::InQueue, false);
        let off = PickedTracks {
            subtitle: Some(None),
            ..PickedTracks::default()
        };
        assert_eq!(picked.loaded(&other, None), off, "it has no Russian sound");
        // Also behind a pick that is of those tracks only.
        picked.picked(TrackSlot::Audio, Some(1), false);
        picked.opening(Opens::InQueue, false);
        let next = picked.loaded(&other, None);
        assert_eq!((next.audio, next.subtitle), (Some(Some(1)), Some(None)));
        picked.opening(Opens::InQueue, false);
        let english = PickedTracks {
            audio: Some(Some(1)),
            ..off
        };
        assert_eq!(picked.loaded(&episode(3), None), english);
        // A file without any has nothing to turn off, and one with its own keeps them.
        picked.opening(Opens::InQueue, false);
        assert_eq!(
            picked.loaded(&episode(4)[..2], None),
            PickedTracks::only(TrackSlot::Audio, Some(1))
        );
        assert!(picked.subtitles_stay_off(), "some may still come");
        picked.opening(Opens::InQueue, false);
        assert_eq!(picked.loaded(&other, KNOWN), PickedTracks::default());
    }

    #[test]
    fn a_queue_goes_on_with_what_history_has_for_the_file_it_begins_with() {
        let own = PickedTracks {
            audio: Some(Some(2)),
            subtitle: Some(None),
            secondary_subtitle: Some(Some(9)),
        };
        let mut picked = HandPickedTracks::default();
        picked.opening(Opens::NewQueue, false);
        assert_eq!(
            picked.loaded(&episode(1), Some(own)),
            PickedTracks::default()
        );
        picked.opening(Opens::InQueue, false);
        let given = PickedTracks {
            secondary_subtitle: None, // there is no such track
            ..own
        };
        assert_eq!(picked.loaded(&episode(2), None), given);
        // One further on keeps its own to itself.
        let other = PickedTracks {
            audio: Some(Some(1)),
            ..PickedTracks::default()
        };
        picked.opening(Opens::InQueue, false);
        assert_eq!(
            picked.loaded(&episode(3), Some(other)),
            PickedTracks::default()
        );
        picked.opening(Opens::InQueue, false);
        assert_eq!(picked.loaded(&episode(4), None), given);
    }

    /// #1648: "Off" is no wish any more once the viewer adds subtitles.
    #[test]
    fn subtitles_that_were_added_take_the_place_of_off() {
        for other_tracks in [false, true] {
            let (mut picked, _) = all_picked(false);
            picked.picked(TrackSlot::Subtitle, None, false);
            if other_tracks {
                picked.opening(Opens::InQueue, false);
                picked.loaded(&episode(2)[..3], None);
            }
            picked.subtitle_added(false);
            assert!(!picked.subtitles_stay_off());
            picked.opening(Opens::InQueue, false);
            assert_eq!(picked.loaded(&episode(3), None).subtitle, None);
        }
    }

    #[test]
    fn a_file_that_goes_leaves_the_picks_to_its_queue() {
        let (mut picked, all) = all_picked(false);
        picked.file_gone();
        // It is no new queue, so what History has for the next entry stays with that.
        picked.opening(Opens::InQueue, false);
        let own = PickedTracks {
            audio: Some(Some(1)),
            ..PickedTracks::default()
        };
        assert_eq!(
            picked.loaded(&episode(2), Some(own)),
            PickedTracks::default()
        );
        picked.opening(Opens::InQueue, false);
        assert_eq!(picked.loaded(&episode(3), None), all);
    }

    #[test]
    fn a_file_that_loads_once_more_gets_nothing_unless_it_had_not_loaded() {
        let (mut picked, all) = all_picked(false);
        picked.opening(Opens::InQueue, false);
        picked.opening(Opens::Again, false); // its first address was refused
        assert_eq!(picked.loaded(&episode(2), None), all);
        picked.opening(Opens::InQueue, false);
        assert_eq!(picked.loaded(&episode(3), KNOWN), PickedTracks::default());
        // History does not tell any more in a private session, or once it was removed there.
        picked.opening(Opens::Again, true);
        assert_eq!(picked.loaded(&episode(3), None), PickedTracks::default());
        picked.opening(Opens::InQueue, false);
        assert_eq!(picked.loaded(&episode(4), None), all);
    }

    /// #1769: with no titles the numbers alone would turn the full text into the forced one.
    #[test]
    fn tracks_in_another_order_of_their_kinds_are_not_the_same_ones() {
        let subtitles = |forced: i64| {
            let track = |id| TrackInfo {
                title: None,
                forced: id == forced,
                ..track(TrackKind::Subtitle, id, "ru", "")
            };
            vec![track(1), track(2)]
        };
        let mut picked = HandPickedTracks::default();
        picked.opening(Opens::NewQueue, false);
        let _ = picked.loaded(&subtitles(1), None);
        picked.picked(TrackSlot::Subtitle, Some(2), false);
        picked.opening(Opens::InQueue, false);
        assert_eq!(
            picked.loaded(&subtitles(2), None),
            PickedTracks::default(),
            "the second one is the forced one here"
        );
        picked.opening(Opens::InQueue, false);
        let same = PickedTracks::only(TrackSlot::Subtitle, Some(2));
        assert_eq!(picked.loaded(&subtitles(1), None), same);
    }

    #[test]
    fn a_kind_of_subtitles_says_nothing_of_the_sound() {
        let film = |forced| {
            let mut tracks = episode(1);
            tracks[2].forced = forced;
            tracks
        };
        let mut picked = HandPickedTracks::default();
        picked.opening(Opens::NewQueue, false);
        let _ = picked.loaded(&film(false), None);
        picked.picked(TrackSlot::Audio, Some(2), false);
        picked.picked(TrackSlot::Subtitle, Some(1), false);
        picked.opening(Opens::InQueue, false);
        let sound = PickedTracks::only(TrackSlot::Audio, Some(2));
        assert_eq!(picked.loaded(&film(true), None), sound);
        // Nor does it when the viewer picks subtitles in there.
        picked.picked(TrackSlot::Subtitle, None, false);
        picked.opening(Opens::InQueue, false);
        let both = PickedTracks {
            subtitle: Some(None),
            ..sound
        };
        assert_eq!(picked.loaded(&film(true), None), both);
    }

    /// Sounds in their order, each with its language and its title. The first one is the default.
    fn film(sounds: &[(&str, &str)]) -> Vec<TrackInfo> {
        let sounds = (1..).zip(sounds);
        let sounds = sounds.map(|(id, (lang, title))| track(TrackKind::Audio, id, lang, title));
        sounds.collect()
    }

    /// `id` is picked in a film with the sounds `one`, and this is what the next one gets.
    fn then_in(one: &[TrackInfo], id: Option<i64>, next: &[TrackInfo]) -> Option<Option<i64>> {
        let mut picked = HandPickedTracks::default();
        picked.opening(Opens::NewQueue, false);
        let _ = picked.loaded(one, None);
        picked.picked(TrackSlot::Audio, id, false);
        picked.opening(Opens::InQueue, false);
        picked.loaded(next, None).audio
    }

    /// #1779
    #[test]
    fn a_sound_goes_on_by_its_language_and_its_kind() {
        let one = film(&[("rus", "Studio One"), ("eng", "Original")]);
        for (next, gets, why) in [
            (
                vec![("eng", "Surround"), ("rus", "Other")],
                Some(1),
                "another order",
            ),
            (
                vec![("ru", ""), ("de", ""), ("en-US", "")],
                Some(3),
                "one more, and another tag",
            ),
            (
                vec![("rus", "Dub"), ("eng", "5.1"), ("eng", "Stereo")],
                Some(2),
                "the first of two, and not the Russian default",
            ),
            (
                vec![("rus", "Dub"), ("eng", "5.1"), ("eng", "Original")],
                Some(3),
                "the one with the title",
            ),
            (
                vec![("rus", ""), ("eng", "Commentary"), ("eng", "Stereo")],
                Some(3),
                "not the commentary",
            ),
            (
                vec![("rus", ""), ("eng", "Commentary")],
                None,
                "only a commentary",
            ),
            (
                vec![("rus", ""), ("eng", "Audio Description")],
                None,
                "only a description",
            ),
            (vec![("rus", ""), ("deu", "")], None, "no such language"),
            (
                vec![("rus", ""), ("und", "Original")],
                None,
                "nobody says which language",
            ),
        ] {
            let gets = gets.map(Some);
            assert_eq!(then_in(&one, Some(2), &film(&next)), gets, "{why}");
        }
        let mut two = film(&[("rus", ""), ("eng", "5.1"), ("eng", "Stereo")]);
        two[0].default = false;
        two[2].default = true;
        assert_eq!(then_in(&one, Some(2), &two), Some(Some(3)), "the default");
        two[2].visual_impaired = true;
        assert_eq!(then_in(&one, Some(2), &two), Some(Some(2)), "by its flag");
        // The same studio is the second of the Russian ones here.
        let dubs = film(&[("eng", ""), ("rus", "Studio Two"), ("rus", "studio one ")]);
        assert_eq!(then_in(&one, Some(1), &dubs), Some(Some(3)));
    }

    #[test]
    fn a_commentary_a_sound_without_a_language_and_silence_have_their_own_rules() {
        let one = film(&[("eng", ""), ("eng", "Director's Commentary"), ("", "")]);
        let next = film(&[("eng", "Commentary by the cast"), ("eng", ""), ("", "")]);
        assert_eq!(then_in(&one, Some(2), &next), Some(Some(1)));
        assert_eq!(then_in(&one, Some(2), &film(&[("eng", "")])), None);
        // Neither takes the place of the other.
        let dubbed = film(&[("eng", "Original"), ("rus", "Дубляж")]);
        for title in ["Аудиокомментарий", "Аудиодескрипция"] {
            let told = film(&[("eng", "Original"), ("rus", title)]);
            assert_eq!(then_in(&dubbed, Some(2), &told), None, "{title}");
            assert_eq!(then_in(&told, Some(2), &dubbed), None, "{title}");
        }
        // Nothing tells which one it is, unless all the tracks are the same.
        assert_eq!(then_in(&one, Some(3), &next), None);
        assert_eq!(then_in(&one, Some(3), &one), Some(Some(3)));
        assert_eq!(then_in(&one, None, &next), None, "it is never left off");
        assert_eq!(then_in(&one, None, &one), Some(None));
    }

    #[test]
    fn a_sound_that_did_not_fit_stands_for_the_entries_behind() {
        let mut picked = HandPickedTracks::default();
        let mut open = |sounds: &[(&str, &str)], opens, subtitles| {
            let mut tracks = film(sounds);
            tracks.push(track(TrackKind::Subtitle, 1, "ru", "Full"));
            picked.opening(opens, false);
            let gets = picked.loaded(&tracks, None);
            if subtitles {
                picked.picked(TrackSlot::Subtitle, Some(1), false);
            } else if opens == Opens::NewQueue {
                picked.picked(TrackSlot::Audio, Some(2), false);
            }
            gets.audio
        };
        open(&[("rus", ""), ("eng", "Original")], Opens::NewQueue, false);
        // The viewer picks subtitles in the one without an English sound.
        assert_eq!(open(&[("rus", "")], Opens::InQueue, true), None);
        let gets = open(&[("rus", "Dub"), ("eng", "")], Opens::InQueue, false);
        assert_eq!(gets, Some(Some(2)));
        // A sound picked further on takes its place.
        let tracks = film(&[("rus", "Dub"), ("eng", "")]);
        picked.picked(TrackSlot::Audio, Some(1), false);
        picked.opening(Opens::InQueue, false);
        let next = picked.loaded(&film(&[("eng", ""), ("rus", "")]), None);
        assert_eq!(next.audio, Some(Some(2)));
        // Another queue, or what History has for the entry, knows nothing of it.
        picked.opening(Opens::InQueue, false);
        assert_eq!(picked.loaded(&tracks, KNOWN), PickedTracks::default());
        picked.opening(Opens::NewQueue, false);
        assert_eq!(picked.loaded(&tracks, None), PickedTracks::default());
    }
}
