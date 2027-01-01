//! Which subtitles a film of a server begins with, and what is remembered of the viewer's choice.
//!
//! The address of such a film is new on every open and never enters History, so the choices are
//! kept by [`SubtitleChoices`] under a digest of the account and the film. The files of the server
//! arrive one by one after the film has begun; what the viewer does meanwhile wins.
//!
//! In this order: what the viewer does in this playback, the choice on the page of the film, the
//! remembered one, a track carried along the queue, the language or Off of the episode before,
//! the language of Settings, the track that the film turned on itself.
//!
//! Kept is what the viewer asked for, once the engine has it. Tracks and delays also change when a
//! file ends or loads once more, which is nobody's choice. A delay is written once it rests: a key
//! that is held moves it many times a second.
//!
//! Each subtitle has a delay of its own (#1880), and the engine gets it when the subtitle is on:
//! see [`crate::subtitle_delays`]. The engine has one delay for both, and that is the one of the
//! first. Without a first one it is that of the second.
//!
//! The second subtitle has the same rules and an entry of its own beside the first, but nothing of
//! the page and of Settings: only the viewer turns it on. A track is never both. The first goes
//! before, unless the film itself put it there because what the viewer reads first is not in it.
//!
//! There is no engine and no network here. A shell tells what plays with each poll and carries out
//! what it gets back.

use super::subtitle_choices::{Choice, LockToClear, On, Pick, Place, SubtitleChoices, now as time};
use crate::subtitle_delays::{Moved as Delta, Stored, Subtitle, SubtitleDelays, WasOn};
use crate::subtitle_kind::SubtitleKind;
use crate::subtitle_sidecars::Language;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Whose choices these are.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Film {
    /// Not known yet, so nothing is decided.
    Unknown,
    /// A private session, or a server that does not name its accounts: nothing is read or kept.
    Nobody,
    /// The digest of the account, the film and its edition.
    Known(String),
}

impl Film {
    /// The same digest as in the Mac app.
    #[must_use]
    pub fn of(account: &str, item: &str, edition: &str) -> Self {
        Self::Known(
            super::SubtitleEdition {
                account: account.into(),
                item: item.into(),
                edition: edition.into(),
            }
            .key(),
        )
    }

    fn key(&self) -> Option<&str> {
        match self {
            Self::Known(key) => Some(key),
            Self::Unknown | Self::Nobody => None,
        }
    }
}

/// What the viewer chose on the page of the film.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Chosen {
    Off,
    Track(i64),
    File {
        path: String,
        index: i32,
        language: String,
    },
    /// It could not be read before the film opened, and may still come with the others.
    Missing {
        index: i32,
        language: String,
    },
}

/// The rank of a forced track.
const FORCED: u8 = 2;
/// Two delays that are closer are one: the engine gives a number back but for its last bits.
const SAME: f64 = 0.0005;

/// Of the tracks of one language the lowest goes first: the kind that the viewer had, and then the
/// full text, the one for the hard of hearing and the forced one.
fn order(rank: u8, like: u8) -> u8 {
    if rank == like { 0 } else { rank + 1 }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub index: i32,
    pub language: String,
    /// Among those of one language: the full text, the one for the hard of hearing, and last the
    /// forced one, which has only what is foreign in the film.
    pub rank: u8,
}

/// What the open film says of its subtitles: the reply of [`super::subtitles`] without an index.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    /// None: the film never told, which is not the same as no tracks.
    pub tracks: Option<Vec<Listed>>,
    pub chosen: Option<Chosen>,
    pub item: Option<String>,
    pub edition: Option<String>,
}

impl Listing {
    #[must_use]
    pub fn from_reply(reply: &Value) -> Self {
        let text = |value: &Value| value.as_str().map(str::to_owned);
        let index = |value: &Value| i32::try_from(value["index"].as_i64()?).ok();
        let tracks = reply["tracks"].as_array().map(|tracks| {
            let listed = |track: &Value| {
                Some(Listed {
                    index: index(track)?,
                    language: text(&track["language"])?,
                    rank: SubtitleKind {
                        forced: track["forced"] == true,
                        hearing_impaired: track["hearingImpaired"] == true,
                    }
                    .rank(),
                })
            };
            tracks.iter().filter_map(listed).collect()
        });
        let chosen = reply["chosen"].as_object().and_then(|chosen| {
            let (kind, it) = chosen.iter().next()?;
            match kind.as_str() {
                "off" => Some(Chosen::Off),
                "track" => Some(Chosen::Track(it["id"].as_i64()?)),
                "file" => Some(Chosen::File {
                    path: text(&it["path"])?,
                    index: index(it)?,
                    language: text(&it["language"])?,
                }),
                "missing" => Some(Chosen::Missing {
                    index: index(it)?,
                    language: text(&it["language"])?,
                }),
                _ => None,
            }
        });
        Self {
            tracks,
            chosen,
            item: text(&reply["item"]),
            edition: text(&reply["edition"]),
        }
    }
}

/// What the viewer asked the player for.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    /// A track, or Off.
    Track(Option<i64>),
    /// The same for the second subtitle.
    Second(Option<i64>),
    File(String),
    Delay,
}

/// What the engine is to do now.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Select(Option<i64>),
    /// The track, or Off, that is remembered for the film. It is sent whatever seems to be on: a
    /// poll can still show what was there before a track came along the queue. The first film of a
    /// queue hands it on.
    Restore(Option<i64>),
    /// The second subtitle.
    Second(Option<i64>),
    Delay(f64),
}

/// A subtitle track that the engine has.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct OpenTrack {
    pub id: i64,
    pub language: Option<String>,
    /// As in [`Listed`].
    pub rank: u8,
    /// Of a track that is not inside the film.
    pub file: Option<String>,
}

/// Whether the files of the server are being handed to the engine.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Loads {
    Yes,
    /// Not in a private session. The others come when it is over.
    NotNow,
    /// Settings turn it off.
    No,
}

/// One consistent engine observation, before the shell attaches the server's file list and account.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct SubtitlePlayback {
    pub location: String,
    pub opening: u64,
    pub again: bool,
    pub active: bool,
    pub run: u64,
    pub private_session: bool,
    pub tracks: Vec<OpenTrack>,
    pub selected: Option<i64>,
    pub other: Option<i64>,
    pub carried: bool,
    pub carried_second: bool,
    pub carried_second_id: Option<i64>,
    pub delay: f64,
    pub asked_delay: f64,
    pub preferred: Option<String>,
}

/// What plays now. The film has loaded.
#[derive(Clone, Debug)]
pub struct Playing {
    pub location: String,
    /// The number of this opening: a row of a playlist opens again at the same address.
    pub opening: u64,
    /// The player has loaded the open film once more by itself, or after a failure. It goes on
    /// with what the viewer chose, also when that is written nowhere.
    pub again: bool,
    pub tracks: Vec<OpenTrack>,
    /// The first subtitle on the screen, not the second one.
    pub selected: Option<i64>,
    /// The one in the other place: the second one.
    pub other: Option<i64>,
    /// The files of the server that were handed to the engine, by the server's numbers.
    pub served: Vec<(i32, String)>,
    /// The numbers of those that are here and are handed over next.
    pub waiting: Vec<i32>,
    /// The shell is still reading or adding the stored files for this opening.
    pub stored_pending: bool,
    /// None until the film has told.
    pub listing: Option<Listing>,
    pub loads: Loads,
    /// Those that could not be loaded.
    pub failed: Vec<i32>,
    /// The track that is on, or Off, was carried on from the row of the queue before.
    pub carried: bool,
    /// What came along the queue for the second one: a track that this film has as well, or Off. It is
    /// the very same track, also where its language is not known or another one has it too.
    pub carried_second: Option<Option<i64>>,
    /// The delay that the engine has, and the one it was asked for.
    pub delay: f64,
    pub asked_delay: f64,
    pub film: Film,
    /// The languages for a film that nothing is known of, the first one first, such as `he,ru,rus`:
    /// see [`crate::hand_picked_tracks::HandPickedTracks::languages`].
    pub preferred: Option<String>,
}

fn transient_file(choices: &SubtitleChoices, film: &str, subtitle: Option<&Subtitle>) -> bool {
    matches!(subtitle, Some(Subtitle::Kept(id)) if !choices.has_stored_subtitle(film, id))
}

impl Playing {
    /// The same as the rules for the second subtitle see it. Neither Settings nor the queue of the
    /// engine tell of one.
    fn of_second(&self) -> Self {
        Self {
            selected: self.other,
            other: self.selected,
            carried: false,
            preferred: None,
            ..self.clone()
        }
    }

    fn track(&self, id: Option<i64>) -> Option<&OpenTrack> {
        self.tracks.iter().find(|track| Some(track.id) == id)
    }

    fn selected_file(&self) -> Option<&str> {
        self.track(self.selected)?.file.as_deref()
    }

    /// The file that the server has under this number.
    fn file_of(&self, index: i32) -> Option<&str> {
        let mut served = self.served.iter();
        let (_, file) = served.find(|(served, _)| *served == index)?;
        Some(file)
    }

    fn language_of(&self, index: i32) -> Option<&str> {
        let file = self.file_of(index)?;
        let mut tracks = self.tracks.iter();
        let track = tracks.find(|track| track.file.as_deref() == Some(file))?;
        track.language.as_deref()
    }

    /// Whether a file of the server can still arrive.
    fn comes(&self, index: i32, language: &str) -> bool {
        let listed = self.listing.as_ref().and_then(|it| it.tracks.as_ref());
        let mut listed = listed.into_iter().flatten();
        !self.failed.contains(&index)
            && (self.listing.as_ref().is_none_or(|it| it.tracks.is_none())
                || listed.any(|it| it.index == index && it.language == language))
    }

    /// The same, as it is now: nothing comes in a private session, or when nothing loads it. A file
    /// that is here already does.
    fn is_coming(&self, index: i32, language: &str) -> bool {
        self.waiting.contains(&index) || self.loads == Loads::Yes && self.comes(index, language)
    }

    /// The first file in this language that could not be read.
    fn failed_in(&self, language: &str, like: u8) -> Option<i32> {
        let listed = self.listing.as_ref()?.tracks.as_ref()?;
        let lost = listed.iter().filter(|track| {
            self.failed.contains(&track.index)
                && self.suits(track.rank, like)
                && Language::name_of_tag(Some(&track.language)).as_deref() == Some(language)
        });
        let first = lost.min_by_key(|track| (order(track.rank, like), track.index))?;
        Some(first.index)
    }

    /// The best of the server's files in one of these languages. They arrive one by one, so it is
    /// known before it is there. Without a list, or when nothing loads them, it is the best of those
    /// that are there.
    fn best(&self, languages: &[String], like: u8) -> Option<Listed> {
        let listed = self.listing.as_ref().and_then(|it| it.tracks.clone());
        let tracks = listed.unwrap_or_else(|| {
            let served = self.served.iter().map(|(index, _)| Listed {
                index: *index,
                language: self.language_of(*index).unwrap_or_default().to_owned(),
                rank: 0,
            });
            served.collect()
        });
        let fits = |track: &&Listed| {
            Language::name_of_tag(Some(&track.language)).is_some_and(|it| languages.contains(&it))
                && !self.failed.contains(&track.index)
                && (self.loads == Loads::Yes
                    || self.waiting.contains(&track.index)
                    || self.file_of(track.index).is_some())
                && self.suits(track.rank, like)
        };
        let fitting = tracks.iter().filter(fits);
        fitting
            .min_by_key(|track| (order(track.rank, like), track.index))
            .cloned()
    }

    /// The best of the film's own tracks in this language, the first of its kind.
    fn best_inside(&self, language: &str, like: u8) -> Option<&OpenTrack> {
        let fitting = self.tracks.iter().filter(|track| {
            track.file.is_none()
                && self.suits(track.rank, like)
                && Language::name_of_tag(track.language.as_deref()).as_deref() == Some(language)
        });
        fitting.min_by_key(|track| order(track.rank, like))
    }

    /// A forced one has no dialogue, so it does not replace a track that is on. Who chose a forced
    /// one gets no other.
    fn suits(&self, rank: u8, like: u8) -> bool {
        if like == FORCED {
            rank == FORCED
        } else {
            rank < FORCED || self.selected.is_none()
        }
    }

    /// The kind of the track that is on.
    fn rank(&self) -> u8 {
        self.rank_of(self.selected)
    }

    /// The server knows it of its own files.
    fn rank_of(&self, track: Option<i64>) -> u8 {
        let Some(track) = self.track(track) else {
            return 0;
        };
        let chosen = self.listing.as_ref().and_then(|it| it.chosen.as_ref());
        let index = match (track.file.as_deref(), chosen) {
            (None, _) => None,
            (Some(file), Some(Chosen::File { path, index, .. })) if path == file => Some(*index),
            (Some(file), _) => {
                let mut served = self.served.iter();
                served.find(|(_, it)| it == file).map(|(index, _)| *index)
            }
        };
        let listed = self.listing.as_ref().and_then(|it| it.tracks.as_ref());
        let mut listed = listed.into_iter().flatten();
        let listed = listed.find(|it| Some(it.index) == index);
        listed.map_or(track.rank, |it| it.rank)
    }

    /// The name of a track for its delay. An added file is known by its text.
    fn subtitle(&self, id: i64) -> Option<Subtitle> {
        let track = self.track(Some(id))?;
        let known = self.subtitle_of_film(track);
        known.or_else(|| {
            let file = track.file.as_deref()?;
            // The name of a stored file is the digest of what was read once. Nothing is read again.
            Some(match super::stored_subtitles::id_from_stored_path(file) {
                Some(id) => Subtitle::Kept(id.to_owned()),
                None => Subtitle::added(file),
            })
        })
    }

    /// None for an added file.
    fn subtitle_of_film(&self, track: &OpenTrack) -> Option<Subtitle> {
        let rank = self.rank_of(Some(track.id));
        let Some(file) = track.file.as_deref() else {
            let mut inside = self.tracks.iter().filter(|it| it.file.is_none());
            return Some(Subtitle::Inside {
                at: inside.position(|it| it.id == track.id)?,
                language: track.language.clone(),
                rank,
            });
        };
        if let Some(Pick::Sidecar { index, language }) = self.pick_of(Some(track.id)) {
            return Some(Subtitle::Server {
                index,
                language,
                rank,
            });
        }
        let (index, _) = self.served.iter().find(|(_, served)| served == file)?;
        Some(Subtitle::Server {
            index: *index,
            language: String::new(),
            rank,
        })
    }

    /// The subtitles of the film, also those of the server that are not here yet.
    fn subtitles(&self) -> Vec<Subtitle> {
        let tracks = self.tracks.iter();
        let mut all: Vec<_> = tracks.filter_map(|it| self.subtitle_of_film(it)).collect();
        let listed = self.listing.as_ref().and_then(|it| it.tracks.as_ref());
        for it in listed.into_iter().flatten() {
            let of_server = Subtitle::Server {
                index: it.index,
                language: it.language.clone(),
                rank: it.rank,
            };
            if !all.contains(&of_server) {
                all.push(of_server);
            }
        }
        all
    }

    /// What was on when an older player wrote the entry of this film.
    fn was_on(&self, choice: &Choice) -> WasOn {
        let (pick, rank) = match (&choice.pick, &choice.second) {
            (Some(Pick::Off), Some(second)) => (second, choice.second_rank),
            (Some(pick), _) => (pick, choice.rank),
            (None, _) => return WasOn::Unknown,
        };
        match pick {
            Pick::Off => WasOn::Unknown,
            Pick::Kept { id } => WasOn::Track(Subtitle::Kept(id.clone())),
            Pick::Sidecar { index, language } => {
                let listed = self.listing.as_ref().and_then(|it| it.tracks.as_ref());
                let mut listed = listed.into_iter().flatten();
                let now = listed.find(|it| it.index == *index && it.language == *language);
                WasOn::Track(Subtitle::Server {
                    index: *index,
                    language: language.clone(),
                    rank: now.map_or(rank, |it| it.rank),
                })
            }
            Pick::Embedded { id, language } => {
                let track = self.track(Some(*id));
                let track = track.filter(|it| it.file.is_none() && it.language == *language);
                let track = track.and_then(|it| self.subtitle_of_film(it));
                track.map_or(WasOn::Gone, WasOn::Track)
            }
        }
    }

    fn persisted_pick(&self, track: Option<i64>, choices: &SubtitleChoices) -> Option<Pick> {
        self.pick_of(track).or_else(|| {
            let film = self.film.key()?;
            let Subtitle::Kept(id) = self.subtitle(track?)? else {
                return None;
            };
            choices
                .has_stored_subtitle(film, &id)
                .then_some(Pick::Kept { id })
        })
    }

    fn pick_of(&self, track: Option<i64>) -> Option<Pick> {
        let Some(selected) = track else {
            return Some(Pick::Off);
        };
        let track = self.track(Some(selected))?;
        let Some(file) = track.file.as_deref() else {
            return Some(Pick::Embedded {
                id: selected,
                language: track.language.clone(),
            });
        };
        if let Some(Chosen::File {
            path,
            index,
            language,
        }) = self.listing.as_ref().and_then(|it| it.chosen.as_ref())
            && path == file
        {
            return Some(Pick::Sidecar {
                index: *index,
                language: language.clone(),
            });
        }
        let (index, _) = self.served.iter().find(|(_, served)| served == file)?;
        let listed = self.listing.as_ref().and_then(|it| it.tracks.as_ref());
        let listed = listed.and_then(|it| it.iter().find(|track| track.index == *index));
        let language = listed.map(|it| it.language.clone());
        Some(Pick::Sidecar {
            index: *index,
            language: language.or_else(|| track.language.clone())?,
        })
    }
}

/// What the next episode takes over from this one. Never the delay.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Habit {
    Off,
    Language {
        name: String,
        embedded: bool,
        rank: u8,
    },
}

impl Habit {
    fn language(tag: Option<&str>, embedded: bool, rank: u8) -> Option<Self> {
        Language::name_of_tag(tag).map(|name| Self::Language {
            name,
            embedded,
            rank,
        })
    }
}

/// What this playback begins with, as long as it is looked for.
#[derive(Clone, Debug, Default)]
struct Wish {
    /// The file chosen on the page, which the engine does not have yet.
    missing: Option<(i32, String)>,
    pick: Option<Pick>,
    /// The language of the episode before, which goes before those of Settings.
    inherited: Option<(String, bool)>,
    /// The rank of the track that is looked for, or that the viewer had in the episode before.
    like: u8,
    languages: Vec<String>,
    /// What the viewer reads is not in this film, and Settings name nothing that is on: what is on,
    /// the film has turned on itself.
    unfound: bool,
    /// The track that is looked for is on in the other place. The engine would not turn it on.
    taken: Option<i64>,
}

#[derive(Debug, Default)]
struct Playback {
    location: String,
    opening: u64,
    /// The history was cleared while this film was open.
    cleared: bool,
    /// What to begin with is known.
    ready: bool,
    /// The viewer has asked for a subtitle, or for a delay, in this playback.
    decided: bool,
    /// See [`Rules::gives_way`]. It stays so when the film loads again.
    gave_way: bool,
    wish: Wish,
    /// The wish from before a private session, in which only what is there can be turned on.
    /// Afterwards the rest still comes.
    held: Option<Wish>,
    /// The wishes for files that could not be read, with their numbers, the strongest first. They
    /// are asked for again after a private session. The film goes back to one of them, once.
    failed: Vec<(i32, Wish)>,
    went_back: bool,
    /// What the film began with by itself: the remembered subtitle, or what it took over from the
    /// episode before. It is nothing that the viewer chose in this playback, so it is not written
    /// down. In a private session there is no other way to know it when the film loads again.
    begun: Option<Wish>,
    delays: Delays,
    asked: Option<Request>,
    /// A private session was on before the engine had it, so it is not written down.
    asked_in_private: bool,
    asked_delay: Option<AskedDelay>,
    habit: Option<Habit>,
    /// What the viewer chose for the film that is open, also in a private session.
    own: Option<Pick>,
    own_rank: u8,
    /// The film loaded again before the engine had it, so it is still to be kept.
    owed: bool,
}

/// A delay that the viewer asked for, and the engine does not have yet.
#[derive(Clone, Debug)]
struct AskedDelay {
    delay: f64,
    /// When the viewer asked for it.
    at: f64,
    /// The subtitle that was on, or nothing. None: the engine has not told of its track yet.
    of: Option<Option<Subtitle>>,
}

/// The delays of the subtitles of the film that is open. A film that loads again goes on with them.
#[derive(Debug, Default)]
struct Delays {
    /// With those of a private session.
    now: SubtitleDelays,
    /// Without them. None until the account is known.
    kept: Option<SubtitleDelays>,
    /// What is kept has been taken over into `now`.
    is_ready: bool,
    /// What the viewer moved before that.
    early: Vec<(Option<Subtitle>, f64)>,
    /// What was on at the last look, and None before the first one.
    on: Option<(Option<i64>, Option<Subtitle>)>,
    /// What the engine was last asked for.
    given: f64,
}

/// A delay that the engine has, on its way to the disk.
#[derive(Debug)]
struct Moved {
    film: String,
    delays: BTreeMap<String, Delta>,
    on: Option<On>,
    /// When the viewer moved it, which is not when it is written.
    at: f64,
    /// So often the engine was looked at since the viewer moved it.
    looks: u32,
}

#[cfg(test)]
thread_local! {
    /// What another player does between the reading of the delays and their writing.
    static AFTER_READ: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

/// The rules for one of the two subtitles.
#[derive(Debug, Default)]
struct Rules {
    place: Place,
    /// The second subtitle that the engine was asked for and has not told of, and for how many looks
    /// that holds. Only the first place needs it, for the delay.
    second_asked: Option<(Option<i64>, u32)>,
    moved: Option<Moved>,
    playback: Option<Playback>,
    following: Option<(String, Option<Habit>)>,
}

#[derive(Debug)]
pub struct SubtitleMemory {
    pub choices: SubtitleChoices,
    first: Rules,
    second: Rules,
    run: Option<u64>,
}

impl Default for SubtitleMemory {
    fn default() -> Self {
        Self::new(SubtitleChoices::default())
    }
}

impl SubtitleMemory {
    #[must_use]
    pub fn new(choices: SubtitleChoices) -> Self {
        let second = Rules {
            place: Place::Second,
            ..Rules::default()
        };
        Self {
            choices,
            first: Rules::default(),
            second,
            run: None,
        }
    }

    /// What is kept for `film`, also before any engine has it. See [`Choice::inside`].
    #[must_use]
    pub fn remembered(&self, film: &Film) -> Option<Choice> {
        self.choices.choice(film.key()?)
    }

    /// The next episode opens at `location`: it takes over the languages, or Off, of this one.
    pub fn follow(&mut self, location: &str) {
        self.first.follow(location);
        self.second.follow(location);
    }

    /// The viewer opens something else than the next row, so nothing goes on from here. This is not
    /// known from the films that play: that one may never load.
    pub fn breaks_off(&mut self) {
        self.first.breaks_off();
        self.second.breaks_off();
    }

    /// On event-driven shells, carry choices along the same queue or to an explicitly
    /// requested next episode. Other new queues start with a clean slate.
    pub fn enters_run(&mut self, run: u64, now: &Playing) {
        let previous = self.run.replace(run);
        let follows = self
            .first
            .following
            .as_ref()
            .is_some_and(|(next, _)| next == &now.location);
        let again = self
            .first
            .playback
            .as_ref()
            .is_some_and(|before| before.is_retried_by(now));
        if follows || again {
            return;
        }
        if previous == Some(run) {
            if self
                .first
                .playback
                .as_ref()
                .is_some_and(|before| !before.is_of(now))
            {
                self.follow(&now.location);
            }
        } else if previous.is_some() {
            self.breaks_off();
        }
    }

    /// Whether an event-driven shell should take another sample while playback is paused.
    pub fn delay_pending(&self) -> bool {
        self.first.moved.is_some()
            || self
                .first
                .playback
                .as_ref()
                .is_some_and(|it| it.asked_delay.is_some())
    }

    /// Whether something that the viewer chose is not on the disk yet.
    #[must_use]
    pub fn waits(&self) -> bool {
        self.first.waits() || self.second.waits() || self.choices.has_unsaved()
    }

    /// The film goes, the player quits, or a private session begins: what was chosen is written
    /// now. `now` is what the engine itself says, not a poll from before the choice; None when it
    /// does not play the film.
    pub fn settle(&mut self, now: Option<&Playing>) {
        self.first.settle(&mut self.choices, now);
        match now {
            Some(now) => self.with_second(now, None, |second, choices, now| {
                second.settle(choices, Some(now));
            }),
            None => self.second.settle(&mut self.choices, None),
        }
        self.choices.save();
    }

    /// Settle a final explicit choice even if the engine has yet to confirm it.
    pub fn settle_for_shutdown(&mut self, now: Option<&Playing>) {
        self.settle(now);
        if let Some(now) = now {
            self.first.keep_pending_pick(&mut self.choices, now);
            self.with_second(now, None, |second, choices, now| {
                second.keep_pending_pick(choices, now);
            });
        }
        self.choices.save();
    }

    /// Record an accepted clear independently of the background worker.
    pub fn defer_clear(&mut self) -> std::io::Result<()> {
        self.reset_choices();
        self.choices.defer_clear()
    }

    /// To be taken before the history is cleared. Without it nothing is to be cleared.
    pub fn lock_to_clear(&self) -> std::io::Result<LockToClear> {
        self.choices.lock_to_clear()
    }

    /// The film that is open goes on as it is, and is kept again once it is opened anew.
    pub fn clear(&mut self, lock: LockToClear) -> std::io::Result<()> {
        self.reset_choices();
        self.choices.clear(lock)
    }

    /// Forget live choices after a history clear was accepted.
    pub fn reset_choices(&mut self) {
        self.first.clear();
        self.second.clear();
        self.choices.reset_choices();
    }

    /// For hosts that clear subtitle choices in one call.
    pub fn clear_now(&mut self) -> std::io::Result<()> {
        match self.lock_to_clear() {
            Ok(lock) => self.clear(lock),
            // The history itself is gone already. The choices stay, which the viewer is told, but the files
            // go as soon as the store is free.
            Err(error) => {
                self.choices.remove_all_files_soon()?;
                Err(error)
            }
        }
    }

    /// The viewer asked for something, and the engine was told. Subtitles end the wait for the
    /// files of the server, each in its own place.
    pub fn asked(&mut self, request: Request, now: &Playing) -> Vec<Action> {
        self.asked_at(request, now, true)
    }

    pub fn asked_event(&mut self, request: Request, now: &Playing) -> Vec<Action> {
        self.asked_at(request, now, false)
    }

    fn asked_at(&mut self, request: Request, now: &Playing, sample_delay: bool) -> Vec<Action> {
        if let Some(film) = now.film.key() {
            self.choices.choice_ready(film);
        }
        if let Request::Second(id) = request {
            // A delay that nobody owns belongs to the one that was on alone.
            if now.selected.is_none() {
                self.first
                    .leaves(&mut self.choices, now, &Request::Track(id));
            }
            self.first.begin(&mut self.choices, now);
            self.first.second_asked = Some((id, Rules::ANSWERS));
            let first = self.first.observe(&mut self.choices, now, sample_delay);
            let request = Request::Track(id);
            let second = self.with_second(now, Some(id), |second, choices, now| {
                second.asked(choices, request, now, sample_delay)
            });
            return self.both(now, first, second);
        }
        if request != Request::Delay {
            self.second.gives_way();
        }
        let first = self
            .first
            .asked(&mut self.choices, request, now, sample_delay);
        let second = self.with_second(now, None, |second, choices, now| {
            second.observe(choices, now, sample_delay)
        });
        self.both(now, first, second)
    }

    /// The viewer asked for a subtitle while the film does not play: its stream broke off, or loads
    /// again. `last` is what the film was like before that. It has this one once it is back.
    pub fn asked_away(&mut self, request: &Request, last: &Playing) {
        match request {
            Request::Second(id) => {
                self.with_second(last, Some(*id), |second, choices, last| {
                    second.asked_away(choices, *id, last);
                });
            }
            Request::Track(id) => {
                self.second.gives_way();
                self.first.asked_away(&mut self.choices, *id, last);
            }
            Request::File(_) | Request::Delay => {}
        }
    }

    /// What the second place does now, `asked` for something or not. Without a first subtitle the
    /// delay is that of the second, so the other one is told before it is written down whose place
    /// that is, and after.
    fn with_second<T>(
        &mut self,
        now: &Playing,
        asked: Option<Option<i64>>,
        does: impl FnOnce(&mut Rules, &mut SubtitleChoices, &Playing) -> T,
    ) -> T {
        let of_second = now.of_second();
        let is_alone = now.selected.is_none();
        let writes = is_alone && (asked.is_some() || self.second.confirms(&of_second));
        if writes {
            self.first.take_over_delays(&mut self.choices, now);
        }
        // Read only when something is written: this runs with every poll.
        let kept = |choices: &SubtitleChoices| choices.has_second(now.film.key());
        let before = writes.then(|| kept(&self.choices));
        let done = does(&mut self.second, &mut self.choices, &of_second);
        if before.is_some_and(|before| before != kept(&self.choices)) {
            self.first.chosen(&mut self.choices, now, None);
        }
        done
    }

    /// Whether what the viewer chose for the first place has ended the wait of the second one.
    #[must_use]
    pub fn second_gave_way(&self) -> bool {
        let playback = self.second.playback.as_ref();
        playback.is_some_and(|it| it.gave_way)
    }

    /// With every poll of the engine.
    pub fn observe(&mut self, now: &Playing) -> Vec<Action> {
        self.observe_at(now, true)
    }

    /// An event can confirm a delay but is not a timed sample. Bursts of reports must not make
    /// a held key look idle.
    pub fn observe_event(&mut self, now: &Playing) -> Vec<Action> {
        self.observe_at(now, false)
    }

    fn observe_at(&mut self, now: &Playing, sample_delay: bool) -> Vec<Action> {
        if now
            .film
            .key()
            .is_some_and(|film| !self.choices.choice_ready(film))
        {
            return Vec::new();
        }
        if let Some((id, looks)) = self.first.second_asked {
            let waits = id != now.other && looks > 0;
            self.first.second_asked = waits.then(|| (id, looks - 1));
        }
        let first = self.first.observe(&mut self.choices, now, sample_delay);
        let second = self.with_second(now, None, |second, choices, now| {
            second.observe(choices, now, sample_delay)
        });
        self.both(now, first, second)
    }

    fn both(&self, now: &Playing, mut first: Vec<Action>, second: Vec<Action>) -> Vec<Action> {
        // The second one stays the second also when this film has nothing for the first place.
        let taken = self.second.wish().and_then(|wish| wish.taken);
        if first.is_empty() && taken.is_some() && taken == now.selected && self.first.is_unfound() {
            first.push(Action::Select(None));
        }
        first.extend(second.into_iter().map(|action| match action {
            Action::Select(id) | Action::Restore(id) => Action::Second(id),
            other => other,
        }));
        first
    }
}

impl Rules {
    /// A step of the delay looks once itself. With two polls after it no key is held any more.
    const RESTS: u32 = 3;

    /// By then the engine has the second subtitle, or has refused it.
    const ANSWERS: u32 = 20;

    fn other(&self, now: &Playing) -> Option<i64> {
        self.second_asked.map_or(now.other, |(id, _)| id)
    }

    /// Whose delay the engine has: that of the first one, and without it that of the second.
    fn leading(&self, now: &Playing) -> Option<i64> {
        now.selected.or(self.other(now))
    }

    fn wish(&self) -> Option<&Wish> {
        self.playback.as_ref().map(|it| &it.wish)
    }

    /// What is on is nobody's choice, but there was one that this film does not have.
    fn is_unfound(&self) -> bool {
        let playback = self.playback.as_ref();
        playback.is_some_and(|it| it.wish.unfound && !it.decided)
    }

    /// It waits for a track that is on in the first place, and the viewer has just chosen what is
    /// there. Off means no text, and not the same one in the other place.
    fn gives_way(&mut self) {
        if let Some(playback) = &mut self.playback
            && playback.wish.taken.is_some()
        {
            playback.wish = Wish::default();
            (playback.held, playback.begun, playback.habit) = (None, None, None);
            playback.failed.clear();
            playback.gave_way = true;
        }
    }

    fn asked_away(&mut self, choices: &mut SubtitleChoices, id: Option<i64>, last: &Playing) {
        let Some(playback) = self.playback.as_mut().filter(|it| it.is_of(last)) else {
            return;
        };
        playback.wish = Wish::default();
        (playback.held, playback.begun, playback.asked) = (None, None, None);
        playback.failed.clear();
        playback.gave_way = false;
        playback.owed = false;
        playback.own = last.persisted_pick(id, choices);
        playback.own_rank = last.rank_of(id);
        playback.habit = match last.track(id) {
            _ if last.film == Film::Nobody => None,
            None => Some(Habit::Off),
            Some(track) => Habit::language(
                track.language.as_deref(),
                track.file.is_none(),
                playback.own_rank,
            ),
        };
        self.take_over_delays(choices, last);
        let Some(playback) = &self.playback else {
            return;
        };
        // No engine will tell that it has it.
        if let Some(film) = last.film.key().filter(|_| !playback.cleared)
            && let Some(own) = playback.own.clone()
        {
            choices.keep_pick(self.place, film, own, playback.own_rank);
            self.chosen(choices, last, id);
        }
    }

    fn follow(&mut self, location: &str) {
        let habit = self.playback.as_ref().and_then(|it| it.habit.clone());
        self.following = Some((location.to_owned(), habit));
    }

    fn breaks_off(&mut self) {
        if let Some(playback) = &mut self.playback {
            playback.habit = None;
        }
        self.following = None;
    }

    fn waits(&self) -> bool {
        let of_film = |it: &Playback| it.asked.is_some() || it.asked_delay.is_some() || it.owed;
        self.moved.is_some() || self.playback.as_ref().is_some_and(of_film)
    }

    fn settle(&mut self, choices: &mut SubtitleChoices, now: Option<&Playing>) {
        if let Some(now) = now
            && let Some(playback) = &self.playback
            && playback.is_of(now)
            && (now.selected.is_none() || now.track(now.selected).is_some())
        {
            self.read_delays(choices, now);
            self.confirm(choices, now);
        }
        self.write_delay(choices);
    }

    fn keep_pending_pick(&self, choices: &mut SubtitleChoices, now: &Playing) {
        if let Some(playback) = self.playback.as_ref().filter(|it| it.is_of(now))
            && !playback.cleared
            && !playback.asked_in_private
            && matches!(playback.asked, Some(Request::Track(_) | Request::File(_)))
            && let Some(pick) = playback.own.clone()
            && let Some(film) = now.film.key()
        {
            choices.keep_pick(self.place, film, pick, playback.own_rank);
        }
    }

    fn write_delay(&mut self, choices: &mut SubtitleChoices) {
        if let Some(moved) = self.moved.take() {
            choices.keep_delays(&moved.film, moved.delays, moved.on, moved.at);
        }
    }

    /// Read the delays of the film as soon as it is known whose they are.
    fn read_delays(&mut self, choices: &mut SubtitleChoices, now: &Playing) {
        let is_read = |it: &Playback| it.delays.kept.is_some();
        if !self.playback.as_ref().is_some_and(is_read) {
            self.take_over_delays(choices, now);
        }
    }

    /// What is in the file. An older player can also have moved the one delay that it knows while the
    /// film is open here. What is written next says whose that one is, so it goes to its subtitle
    /// before.
    fn take_over_delays(&mut self, choices: &mut SubtitleChoices, now: &Playing) {
        let leading = self.leading(now);
        let Some(playback) = self
            .playback
            .as_mut()
            .filter(|_| self.place == Place::First)
        else {
            return;
        };
        let Some(film) = now.film.key().filter(|_| !playback.cleared) else {
            return;
        };
        if !choices.has_snapshot(film) {
            return;
        }
        let choice = choices.choice(film).unwrap_or_default();
        #[cfg(test)]
        if let Some(meanwhile) = AFTER_READ.take() {
            meanwhile();
        }
        let was_on = now.was_on(&choice);
        let stored = Stored {
            delays: choice.delays.clone(),
            delay: choice.delay,
            delay_of: choice.delay_of,
        };
        if playback.delays.kept.is_some() && !stored.is_of_older_player() {
            return;
        }
        let subtitles = now.subtitles();
        let delay = stored.delay;
        let kept = SubtitleDelays::from_stored(stored, &was_on, &subtitles);
        let owner = match &was_on {
            WasOn::Track(track) => Some(track),
            WasOn::Unknown | WasOn::Gone => None,
        };
        // An older player has written the one delay. It is told whose that is, also for the
        // case that something else is written first.
        let placed = kept.since(&choice.delays.unwrap_or_default(), owner);
        // That is as old as the entry, so a history that was cleared since stays so.
        if !placed.is_empty()
            && let Some(used) = choice.used
        {
            let on = on_of(&kept, owner, &subtitles);
            choices.keep_delays(film, placed, Some(on), used);
        }
        let Some(known) = &mut playback.delays.kept else {
            playback.delays.kept = Some(kept);
            return;
        };
        if was_on != WasOn::Gone {
            known.moved(owner, delay, &subtitles);
            // What is on here keeps the delay that the viewer sees.
            let on = leading.and_then(|id| now.subtitle(id));
            if owner.is_some() && owner != on.as_ref() {
                playback.delays.now.moved(owner, delay, &subtitles);
            }
        }
    }

    /// Another subtitle is on, or none: the engine gets the delay of that one.
    fn follow_delay(
        &mut self,
        choices: &mut SubtitleChoices,
        now: &Playing,
        actions: &mut Vec<Action>,
    ) {
        let on = self.leading(now);
        let Some(playback) = self
            .playback
            .as_mut()
            .filter(|_| self.place == Place::First)
        else {
            return;
        };
        if on.is_some() && now.track(on).is_none() {
            return;
        }
        let before = playback.delays.on.as_ref().map(|(id, _)| *id);
        if before == Some(on) {
            return;
        }
        // The tracks go when the film ends or loads again, and nobody has turned them off.
        if now.tracks.is_empty() && before.flatten().is_some() {
            return;
        }
        let track = on.and_then(|id| now.subtitle(id));
        let subtitles = now.subtitles();
        let delays = &mut playback.delays;
        delays.on = Some((on, track.clone()));
        if !delays.is_ready && delays.early.is_empty() {
            return;
        }
        let wanted = delays.now.wanted(track.as_ref(), &subtitles);
        let has = |delay: f64| (delay - wanted).abs() < SAME;
        if has(delays.given) && has(now.asked_delay) {
            return;
        }
        delays.given = wanted;
        actions.push(Action::Delay(wanted));
        // The engine does one after the other, so it had the delay of the subtitle before.
        let overtaken = |it: &AskedDelay| it.of.as_ref().is_some_and(|of| *of != track);
        if playback.asked_delay.as_ref().is_some_and(overtaken)
            && now.film != Film::Unknown
            && let Some(asked) = playback.asked_delay.take()
        {
            self.keep_delay(choices, now, asked);
        }
    }

    /// The viewer moved the delay, and the engine has it. It goes to the disk once it rests.
    fn keep_delay(&mut self, choices: &mut SubtitleChoices, now: &Playing, asked: AskedDelay) {
        let film = now.film.key();
        if self
            .moved
            .as_ref()
            .is_some_and(|it| Some(&*it.film) != film)
        {
            self.write_delay(choices);
        }
        let Some(playback) = &mut self.playback else {
            return;
        };
        let film = film.filter(|_| !playback.cleared);
        let (Some(film), Some(kept), Some(of)) = (film, &mut playback.delays.kept, asked.of) else {
            return;
        };
        let subtitles = now.subtitles();
        let before = kept.by_name().clone();
        kept.moved(of.as_ref(), asked.delay, &subtitles);
        let waiting = self.moved.take();
        let mut delays = waiting.map(|it| it.delays).unwrap_or_default();
        for (name, mut moved) in kept.since(&before, of.as_ref()) {
            if let Some(waiting) = delays.get(&name) {
                moved.before = waiting.before;
                moved.is_own |= waiting.is_own;
            }
            delays.insert(name, moved);
        }
        // An added file that is not stored is not there the next time, so older players keep what they have.
        let is_added = transient_file(choices, film, of.as_ref());
        self.moved = Some(Moved {
            film: film.to_owned(),
            delays,
            on: (!is_added).then(|| on_of(kept, of.as_ref(), &subtitles)),
            at: asked.at,
            looks: 0,
        });
    }

    /// The viewer asks for another subtitle. A delay that nobody owns belongs to the one before.
    fn leaves(&mut self, choices: &mut SubtitleChoices, now: &Playing, request: &Request) {
        let Some(playback) = self
            .playback
            .as_ref()
            .filter(|_| self.place == Place::First)
        else {
            return;
        };
        let delays = &playback.delays;
        let Some((id, Some(on))) = delays.on.clone() else {
            return;
        };
        let nobody_owns = |it: &SubtitleDelays| it.is_unplaced();
        if *request != Request::Delay
            && *request != Request::Track(id)
            && (nobody_owns(&delays.now) || delays.kept.as_ref().is_some_and(nobody_owns))
        {
            self.turned_on(choices, now, Some(&on), Some(&on));
        }
    }

    /// The viewer has turned this one on, or none, and that is written down.
    fn chosen(&mut self, choices: &mut SubtitleChoices, now: &Playing, id: Option<i64>) {
        if self.place != Place::First {
            return;
        }
        // What waits is older, and so is what it says of the subtitle that is on.
        self.write_delay(choices);
        let on = id.or(self.other(now));
        let track = on.and_then(|id| now.subtitle(id));
        self.turned_on(choices, now, track.as_ref(), track.as_ref());
    }

    /// A delay that nobody owns goes to `owner`, and older players hear of what is `on`.
    fn turned_on(
        &mut self,
        choices: &mut SubtitleChoices,
        now: &Playing,
        owner: Option<&Subtitle>,
        on: Option<&Subtitle>,
    ) {
        let Some(playback) = &mut self.playback else {
            return;
        };
        let subtitles = now.subtitles();
        if let Some(owner) = owner {
            playback.delays.now.turned_on(owner, &subtitles);
        }
        let film = now.film.key().filter(|_| !playback.cleared);
        let (Some(film), Some(kept)) = (film, &mut playback.delays.kept) else {
            return;
        };
        let before = kept.by_name().clone();
        if let Some(owner) = owner {
            kept.turned_on(owner, &subtitles);
        }
        let changes = kept.since(&before, owner);
        let is_added = transient_file(choices, film, on);
        let on = (!is_added).then(|| on_of(kept, on, &subtitles));
        choices.keep_delays(film, changes, on, time());
    }

    fn clear(&mut self) {
        if let Some(playback) = &mut self.playback {
            playback.cleared = true;
            playback.habit = None;
        }
        self.following = None;
        self.moved = None;
    }

    fn asked(
        &mut self,
        choices: &mut SubtitleChoices,
        request: Request,
        now: &Playing,
        sample_delay: bool,
    ) -> Vec<Action> {
        self.begin(choices, now);
        self.read_delays(choices, now);
        self.leaves(choices, now, &request);
        let other = self.other(now);
        let playback = self.begin(choices, now);
        if request == Request::Delay {
            let of = playback.delays_go_to(now, other);
            playback.delays.given = now.asked_delay;
            if let Some(of) = &of {
                let delays = &mut playback.delays;
                delays.moves(of.as_ref(), now.asked_delay, &now.subtitles());
            }
            playback.asked_delay = Some(AskedDelay {
                delay: now.asked_delay,
                at: time(),
                of,
            });
            if let Some(moved) = &mut self.moved {
                moved.looks = 0;
            }
        } else {
            playback.decided = true;
            playback.gave_way = false;
            playback.wish = Wish::default();
            (playback.held, playback.begun) = (None, None);
            playback.failed.clear();
            // It holds for this film at once: that can load again before the engine has answered.
            let track = match &request {
                Request::Track(id) => Some(*id),
                Request::File(file) => {
                    let mut tracks = now.tracks.iter();
                    let track = tracks.find(|track| track.file.as_deref() == Some(file));
                    track.map(|track| Some(track.id))
                }
                Request::Second(_) | Request::Delay => None,
            };
            playback.own = track.and_then(|track| now.persisted_pick(track, choices));
            playback.own_rank = track.map_or(0, |track| now.rank_of(track));
            playback.asked = Some(request);
            playback.asked_in_private = false;
        }
        self.observe(choices, now, sample_delay)
    }

    fn observe(
        &mut self,
        choices: &mut SubtitleChoices,
        now: &Playing,
        sample_delay: bool,
    ) -> Vec<Action> {
        self.begin(choices, now);
        self.read_delays(choices, now);
        let mut actions = Vec::new();
        // The tracks can be a moment older than the selection.
        if now.selected.is_some() && now.track(now.selected).is_none() {
            return actions;
        }
        self.prepare(choices, now);
        self.restore(choices, now, &mut actions);
        self.confirm(choices, now);
        self.follow_delay(choices, now, &mut actions);
        if sample_delay && let Some(moved) = &mut self.moved {
            moved.looks += 1;
            if moved.looks >= Self::RESTS {
                self.write_delay(choices);
            }
        }
        actions
    }

    fn begin(&mut self, choices: &mut SubtitleChoices, now: &Playing) -> &mut Playback {
        let before = self.playback.take();
        if let Some(playback) = before {
            if playback.is_of(now) {
                return self.playback.insert(playback);
            }
            self.write_delay(choices);
            self.second_asked = None;
            let again = playback.is_retried_by(now);
            let delay = playback.asked_delay.filter(|_| again);
            let delays = Delays {
                on: None,
                given: 0.0,
                ..playback.delays
            };
            let waits = playback.owed || playback.asked.is_some() && !playback.asked_in_private;
            let own = playback.own.filter(|_| again);
            let own_rank = playback.own_rank;
            let habit = playback.habit.filter(|_| again);
            let begun = playback.begun.filter(|_| again);
            let gave_way = playback.gave_way && again;
            self.playback = Some(Playback {
                cleared: playback.cleared && again,
                asked_delay: delay,
                delays: if again { delays } else { Delays::default() },
                owed: waits && own.is_some(),
                own,
                own_rank,
                habit,
                begun,
                gave_way,
                ..Playback::default()
            });
        }
        let playback = self.playback.get_or_insert_default();
        if let Some((location, habit)) = self.following.take()
            && location == now.location
        {
            playback.habit = habit;
        }
        playback.location.clone_from(&now.location);
        playback.opening = now.opening;
        playback
    }

    fn prepare(&mut self, choices: &SubtitleChoices, now: &Playing) {
        let Some(playback) = &mut self.playback else {
            return;
        };
        let Some(listing) = now.listing.as_ref() else {
            return;
        };
        if playback.ready
            || now.film == Film::Unknown
            || now.film.key().is_some_and(|film| {
                !choices.has_snapshot(film) && !choices.may_choose_without_snapshot(film)
            })
        {
            return;
        }
        playback.ready = true;
        if now.film == Film::Nobody {
            playback.habit = None;
        }
        let is_first = self.place == Place::First;
        playback.delays.get_ready(&now.subtitles());
        if playback.decided || playback.gave_way {
            return;
        }
        // The film was opened with it, but for the last one. It is the viewer's own choice, so it
        // is kept like one. A film that loads once more has a newer one.
        let chosen = listing.chosen.as_ref();
        match chosen.filter(|_| is_first && playback.own.is_none()) {
            Some(Chosen::Off) => playback.asked = Some(Request::Track(None)),
            Some(Chosen::Track(id)) => playback.asked = Some(Request::Track(Some(*id))),
            Some(Chosen::File { path, .. }) => playback.asked = Some(Request::File(path.clone())),
            Some(Chosen::Missing { index, language }) => {
                playback.wish.missing = Some((*index, language.clone()));
            }
            None => self.remember(choices, now),
        }
    }

    /// What to begin with when nothing was chosen on the page.
    fn remember(&mut self, choices: &SubtitleChoices, now: &Playing) {
        if let Some(playback) = &mut self.playback
            && now.film == Film::Nobody
            && playback.own.is_none()
            && let Some(begun) = &playback.begun
        {
            playback.wish = begun.clone(); // the film loads again
            return;
        }
        self.look_up(choices, now);
        if let Some(playback) = &mut self.playback
            && now.film != Film::Nobody
        {
            playback.begun = Some(playback.wish.clone());
        }
    }

    fn look_up(&mut self, choices: &SubtitleChoices, now: &Playing) {
        let Some(playback) = &mut self.playback else {
            return;
        };
        let saved = || {
            let choice = choices.choice(now.film.key()?)?;
            choice.of(self.place)
        };
        let own = playback.own.clone().map(|pick| (pick, playback.own_rank));
        let is_second = self.place == Place::Second;
        let carried = || {
            let track = now.carried_second.filter(|_| is_second)?;
            Some((now.pick_of(track)?, now.rank_of(track)))
        };
        let known = own.or_else(saved).or_else(carried);
        let preferred = now.preferred.as_deref().unwrap_or_default().split(',');
        let mut languages: Vec<_> = preferred
            .filter_map(|it| Language::name_of_tag(Some(it)))
            .collect();
        languages.dedup();
        playback.wish = Wish {
            languages,
            ..Wish::default()
        };
        if let Some((pick, rank)) = known {
            playback.habit = match &pick {
                Pick::Off => Some(Habit::Off),
                Pick::Kept { .. } => None,
                Pick::Sidecar { language, .. } => Habit::language(Some(language), false, rank),
                Pick::Embedded { language, .. } => Habit::language(language.as_deref(), true, rank),
            };
            if now.film == Film::Nobody {
                playback.habit = None;
            }
            playback.wish.pick = Some(pick);
            playback.wish.like = rank;
            return;
        }
        if now.carried {
            playback.wish = Wish::default();
            return;
        }
        match playback.habit.clone() {
            Some(Habit::Off) => playback.wish.pick = Some(Pick::Off),
            Some(Habit::Language {
                name,
                embedded,
                rank,
            }) => {
                playback.wish.inherited = Some((name, embedded));
                playback.wish.like = rank;
            }
            None => {}
        }
    }

    fn restore(&mut self, choices: &SubtitleChoices, now: &Playing, actions: &mut Vec<Action>) {
        let Some(playback) = &mut self.playback else {
            return;
        };
        if now.loads == Loads::NotNow {
            if playback.ready && playback.held.is_none() {
                playback.held = Some(playback.wish.clone());
            }
        } else if let Some(wish) = playback.held.take() {
            playback.wish = wish;
        }
        playback.go_back(now);
        if let Some((index, language)) = playback.wish.missing.clone() {
            if let Some(file) = now.file_of(index) {
                playback.asked = Some(Request::File(file.to_owned()));
                playback.wish.select_file(file, now, actions);
                return;
            }
            if now.is_coming(index, &language) {
                return;
            }
            playback.lost_file(index, now);
            self.remember(choices, now);
        }
        let Some(playback) = &mut self.playback else {
            return;
        };
        let ready = playback.ready;
        if let Some(Pick::Sidecar { index, .. }) = playback.wish.pick {
            playback.lost_file(index, now);
        }
        let wish = &mut playback.wish;
        match wish.pick.clone() {
            Some(Pick::Off) => {
                *wish = Wish::default();
                actions.push(Action::Restore(None));
                return;
            }
            Some(Pick::Kept { id }) => {
                if let Some(film) = now.film.key()
                    && let Some(track) = now.tracks.iter().find(|track| {
                        track.file.as_deref().is_some_and(|path| {
                            super::stored_subtitles::matches_stored_path(path, film, &id)
                        })
                    })
                {
                    wish.select(track.id, now, actions);
                    return;
                }
                // While a content policy is applied nobody can say whose film this is. The file comes after it.
                if now.stored_pending || now.film == Film::Unknown {
                    return;
                }
                wish.pick = None;
            }
            Some(Pick::Embedded { id, language }) => {
                let mut tracks = now.tracks.iter();
                if tracks.any(|it| it.id == id && it.file.is_none() && it.language == language) {
                    if now.other == Some(id) {
                        wish.taken = Some(id);
                        return;
                    }
                    *wish = Wish::default();
                    actions.push(Action::Restore(Some(id)));
                    return;
                }
                wish.lost(language.as_deref(), true);
            }
            Some(Pick::Sidecar { index, language }) => {
                if let Some(file) = now.file_of(index)
                    && now
                        .listing
                        .as_ref()
                        .and_then(|it| it.tracks.as_ref())
                        .is_none_or(|it| {
                            it.iter()
                                .any(|it| it.index == index && it.language == language)
                        })
                {
                    wish.select_file(file, now, actions);
                    return;
                }
                if now.is_coming(index, &language) {
                    return;
                }
                wish.lost(Some(&language), false);
            }
            None => {}
        }
        if let Some((name, _)) = &wish.inherited
            && ready
            && now.best(std::slice::from_ref(name), wish.like).is_none()
            && let Some(index) = now.failed_in(name, wish.like)
        {
            playback.lost_file(index, now);
        }
        if ready {
            playback.wish.by_language(now, actions);
        }
    }

    /// Whether the engine has what was asked for, so that it is written down now.
    fn confirms(&self, now: &Playing) -> bool {
        let playback = self.playback.as_ref().filter(|it| it.is_of(now));
        playback.is_some_and(|it| {
            it.owed || matches!(&it.asked, Some(Request::Track(id)) if now.selected == *id)
        })
    }

    /// Keep what was asked for when the engine has it, once.
    fn confirm(&mut self, choices: &mut SubtitleChoices, now: &Playing) {
        let Some(playback) = &mut self.playback else {
            return;
        };
        if now.film == Film::Unknown {
            return;
        }
        let film = now.film.key().filter(|_| !playback.cleared);
        playback.asked_in_private |= film.is_none();
        let taken = match &playback.asked {
            Some(Request::Track(id)) => now.selected == *id,
            Some(Request::File(path)) => now.selected_file() == Some(path),
            Some(Request::Second(_) | Request::Delay) | None => false,
        };
        let has_delay = |it: &AskedDelay| (now.delay - it.delay).abs() < SAME;
        if taken || playback.owed || playback.asked_delay.as_ref().is_some_and(has_delay) {
            self.take_over_delays(choices, now);
        }
        let leading = self.leading(now);
        let Some(playback) = &mut self.playback else {
            return;
        };
        if taken {
            playback.asked = None;
            playback.owed = false;
            let pick = now.persisted_pick(now.selected, choices);
            playback.own.clone_from(&pick);
            playback.own_rank = now.rank();
            playback.habit = match now.track(now.selected) {
                None => Some(Habit::Off),
                Some(track) => {
                    Habit::language(track.language.as_deref(), track.file.is_none(), now.rank())
                }
            };
            if playback.asked_in_private && !playback.cleared {
                playback.habit = None;
            }
            let is_kept = film.filter(|_| !playback.asked_in_private).is_some();
            if let (Some(film), Some(pick), true) = (film, pick, is_kept) {
                choices.keep_pick(self.place, film, pick, playback.own_rank);
            }
            if is_kept {
                self.chosen(choices, now, now.selected);
            } else if self.place == Place::First
                && let Some(track) = leading.and_then(|id| now.subtitle(id))
            {
                playback.delays.now.turned_on(&track, &now.subtitles());
            }
        }
        let Some(playback) = &mut self.playback else {
            return;
        };
        if playback.owed
            && playback.ready
            && let Some(film) = film
            && let Some(own) = playback.own.clone()
            && now.persisted_pick(now.selected, choices).as_ref() == Some(&own)
        {
            playback.owed = false;
            choices.keep_pick(self.place, film, own, playback.own_rank);
            self.chosen(choices, now, now.selected);
        }
        let Some(playback) = &mut self.playback else {
            return;
        };
        if playback.asked.is_none()
            && let Some(asked) = playback.asked_delay.as_mut().filter(|it| it.of.is_none())
        {
            let track = leading.and_then(|id| now.subtitle(id));
            let delays = &mut playback.delays;
            delays.moves(track.as_ref(), asked.delay, &now.subtitles());
            asked.of = Some(track);
        }
        let has = |it: &AskedDelay| it.of.is_some() && (now.delay - it.delay).abs() < SAME;
        if playback.asked_delay.as_ref().is_some_and(has)
            && let Some(asked) = playback.asked_delay.take()
        {
            self.keep_delay(choices, now, asked);
        }
        let Some(playback) = &mut self.playback else {
            return;
        };
        if now.film == Film::Nobody {
            // It stays with this film, and goes neither to the next one nor into the file.
            (playback.asked_delay, playback.habit) = (None, None);
            playback.owed = false;
        }
    }
}

impl Delays {
    fn moves(&mut self, of: Option<&Subtitle>, delay: f64, subtitles: &[Subtitle]) {
        self.now.moved(of, delay, subtitles);
        if !self.is_ready {
            self.early.push((of.cloned(), delay));
        }
    }

    /// The film has told of its subtitles, and what is kept of it is known.
    fn get_ready(&mut self, subtitles: &[Subtitle]) {
        if self.is_ready {
            return;
        }
        self.is_ready = true;
        self.on = None;
        self.now = self.kept.clone().unwrap_or_default();
        for (of, delay) in std::mem::take(&mut self.early) {
            self.now.moved(of.as_ref(), delay, subtitles);
        }
    }
}

/// What older players are told.
fn on_of(delays: &SubtitleDelays, on: Option<&Subtitle>, subtitles: &[Subtitle]) -> On {
    let stored = delays.to_stored(on, subtitles);
    match stored.delay_of {
        Some(name) => On::Track(name),
        None => On::Nothing(stored.delay),
    }
}

impl Playback {
    /// The subtitle that the viewer moves now. It can be one that was just asked for and is not on
    /// yet. None: the engine has not told of it.
    fn delays_go_to(&self, now: &Playing, other: Option<i64>) -> Option<Option<Subtitle>> {
        let leading = now.selected.or(other);
        let of = |id: Option<i64>| match id {
            Some(id) => now.subtitle(id).map(Some),
            None => Some(None),
        };
        match &self.asked {
            Some(Request::Track(id)) => of(id.or(other)),
            Some(Request::File(file)) => {
                let mut tracks = now.tracks.iter();
                let track = tracks.find(|it| it.file.as_deref() == Some(file))?;
                now.subtitle(track.id).map(Some)
            }
            _ => match &self.delays.on {
                Some((id, track)) if *id == leading => Some(track.clone()),
                _ => of(leading),
            },
        }
    }

    fn is_of(&self, now: &Playing) -> bool {
        self.location == now.location && self.opening == now.opening
    }

    fn is_retried_by(&self, now: &Playing) -> bool {
        // The engine can retry a film that never reached a subtitle observation.
        now.again && self.location == now.location
    }

    /// The wish is for this file. When that could not be read, another takes its place, and the
    /// wish is kept in case the file comes after all.
    fn lost_file(&mut self, index: i32, now: &Playing) {
        let known = self.failed.iter().any(|(lost, _)| *lost == index);
        if now.failed.contains(&index) && !known && !self.went_back {
            self.failed.push((index, self.wish.clone()));
        }
    }

    /// A file that could not be read is there after all. A weaker wish waits as long as a stronger
    /// one can still come, so that the subtitles change once and not twice.
    fn go_back(&mut self, now: &Playing) {
        for (index, wish) in &self.failed {
            if now.file_of(*index).is_some() {
                self.wish = wish.clone();
                self.went_back = true;
                self.failed.clear();
                return;
            }
            let listed = now.listing.as_ref().and_then(|it| it.tracks.as_ref());
            let listed = listed.is_none_or(|it| it.iter().any(|track| track.index == *index));
            if listed && now.loads == Loads::Yes && !now.failed.contains(index) {
                return;
            }
        }
    }
}

impl Wish {
    fn select(&mut self, id: i64, now: &Playing, actions: &mut Vec<Action>) {
        if now.other == Some(id) {
            self.taken = Some(id); // until it is free
            return;
        }
        *self = Self::default();
        if now.selected != Some(id) {
            actions.push(Action::Select(Some(id)));
        }
    }

    /// The file is handed over before the engine has loaded it. Until then there is no track.
    fn select_file(&mut self, file: &str, now: &Playing, actions: &mut Vec<Action>) {
        let mut tracks = now.tracks.iter();
        if let Some(track) = tracks.find(|track| track.file.as_deref() == Some(file)) {
            self.select(track.id, now, actions);
        }
    }

    /// What was remembered is not there any more: its language, and then those of Settings.
    fn lost(&mut self, language: Option<&str>, embedded: bool) {
        self.pick = None;
        self.inherited = Language::name_of_tag(language).map(|name| (name, embedded));
    }

    fn by_language(&mut self, now: &Playing, actions: &mut Vec<Action>) {
        // None when nothing is on, and Some(None) when its language is not known.
        let own = now
            .track(now.selected)
            .map(|track| Language::name_of_tag(track.language.as_deref()));
        if let Some((name, first)) = self.inherited.clone() {
            let like = self.like;
            let served = now.best(std::slice::from_ref(&name), like);
            let embedded = now.best_inside(&name, like);
            if own.as_ref().is_some_and(|own| own.as_ref() == Some(&name)) {
                // The engine can have begun with one of another kind.
                let on = order(now.rank(), like);
                let ranks = [
                    served.as_ref().map(|it| it.rank),
                    embedded.map(|it| it.rank),
                ];
                if ranks.into_iter().flatten().all(|it| order(it, like) >= on) {
                    if like == FORCED && now.rank() != FORCED {
                        actions.push(Action::Select(None));
                    }
                    *self = Self::default();
                    return;
                }
            }
            if let Some(track) = embedded
                && served.as_ref().is_none_or(|served| {
                    let (inside, served) = (order(track.rank, like), order(served.rank, like));
                    inside < served || first && inside == served
                })
            {
                self.select(track.id, now, actions);
                return;
            }
            if let Some(served) = served {
                if let Some(file) = now.file_of(served.index) {
                    self.select_file(file, now, actions);
                }
                return;
            }
            self.inherited = None; // this episode does not have it
            self.unfound = true;
            if like == FORCED {
                // The full text of Settings is not what the viewer reads.
                *self = Self::default();
                self.unfound = true;
                return;
            }
        }
        if self.languages.is_empty() {
            return;
        }
        // The film's own track gives way only when it is known to be in another language.
        if matches!(own, Some(None)) {
            self.languages.clear();
            self.unfound = false;
            return;
        }
        let is_listed = now.listing.as_ref().is_some_and(|it| it.tracks.is_some());
        for at in 0..self.languages.len() {
            let language = &self.languages[at];
            if own
                .as_ref()
                .is_some_and(|own| own.as_ref() == Some(language))
            {
                // A forced one that nobody chose stands in for the full text of the server, and stays
                // when there is none.
                if now.rank() == FORCED {
                    if let Some(full) = now.best(std::slice::from_ref(language), 0) {
                        if let Some(file) = now.file_of(full.index) {
                            self.select_file(file, now, actions);
                        }
                        return;
                    }
                    if !is_listed && now.loads != Loads::No {
                        return; // the server has not told of its files
                    }
                }
                // The server can still tell of one that goes before it.
                if at == 0 || is_listed || now.loads == Loads::No {
                    self.languages.clear();
                    self.unfound = false;
                }
                return;
            }
            if let Some(best) = now.best(std::slice::from_ref(language), 0) {
                if let Some(file) = now.file_of(best.index) {
                    self.select_file(file, now, actions);
                }
                return;
            }
        }
    }
}

#[cfg(test)]
#[path = "subtitle_memory_tests.rs"]
mod tests;
