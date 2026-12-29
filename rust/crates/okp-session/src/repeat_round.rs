//! A film of a server that repeats by itself goes back to its start in the open stream (#1760).
//!
//! The address of a library film opens once, so a repeat cannot open it again. The engine is
//! told to stand still at the end instead of unloading the file, and the shell seeks to 0. No
//! new address is needed, and the tracks, the delays and the subtitles stay as they are.
//!
//! Two things look like the end of a film and are not. A stream that breaks off stands still
//! where it broke. And a seek that the server refuses, as after a sign-out, leaves the engine
//! at the end again. So a round counts only at the end of the film, and only when the film had
//! really played since the last one. Both shells ask here.

use std::time::{Duration, Instant};

use okp_core::playlist::PlaylistItem;

/// How far from its end a film may stand still and still count as played to the end.
const END_TOLERANCE: f64 = 1.0;
/// The playhead has to move this far before the film counts as playing again.
const MOVED: f64 = 0.05;
/// How long the start of the next round may take while the film is not paused.
pub const START_LIMIT: Duration = Duration::from_secs(20);

/// The connection ended before the film did.
pub const BROKE_OFF: &str = "The connection was lost before the end of the film.";
/// The film did not start again.
pub const NOT_STARTED: &str =
    "The film could not start again. Open it again from where you found it.";

/// Whether `source` repeats in its open stream: a film of a Jellyfin library, or a plain web
/// address. Local files, songs and YouTube pages repeat as they always did.
#[must_use]
pub fn repeats_in_place(source: &PlaylistItem) -> bool {
    let PlaylistItem::Url(url) = source else {
        return false;
    };
    if okp_core::jellyfin::is_direct_play(url) {
        return !url.contains("/Music.");
    }
    (url.starts_with("http://") || url.starts_with("https://"))
        && !okp_core::youtube_open::is_youtube_url(url)
}

/// What to do about an engine that stands still at the end of its file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtEnd {
    /// It is not held here.
    Nothing,
    /// Seek to the start. `watched`: the film played to its end in this round.
    Again { watched: bool },
    /// Something else follows by now: let the file end as any other.
    LetGo,
    /// Let the file end, as a failure with this text.
    Failed(&'static str),
}

/// The round of the film that is open. `on` is what the engine was told last.
#[derive(Debug, Default)]
pub struct RepeatRound {
    on: bool,
    /// The film goes back to its start since then.
    starting: Option<Starting>,
    /// The playhead moved in this round.
    played: bool,
    last: Option<f64>,
}

#[derive(Debug)]
struct Starting {
    give_up: Instant,
    /// The first place the engine reported after the end.
    landed: Option<f64>,
}

impl RepeatRound {
    /// Another file was opened. The engine keeps what it was told.
    pub fn opened(&mut self) {
        *self = Self {
            on: self.on,
            ..Self::default()
        };
    }

    /// What the engine has to be told now, if anything.
    pub fn hold(&mut self, wanted: bool) -> Option<bool> {
        (std::mem::replace(&mut self.on, wanted) != wanted).then_some(wanted)
    }

    /// The film is on its way back to the start: the end is not where it is any more.
    #[must_use]
    pub fn is_starting(&self) -> bool {
        self.starting.is_some()
    }

    /// The viewer moved the playhead: where it lands says nothing about the next round.
    pub fn sought(&mut self) {
        self.starting = None;
    }

    /// The engine stands still at `position`. `again`: the same film follows itself.
    pub fn at_end(
        &mut self,
        position: Option<f64>,
        duration: Option<f64>,
        again: bool,
        now: Instant,
    ) -> AtEnd {
        if !self.on {
            return AtEnd::Nothing;
        }
        if self.starting.take().is_some() {
            return AtEnd::Failed(NOT_STARTED);
        }
        if !near_end(position, duration) {
            return AtEnd::Failed(BROKE_OFF);
        }
        if !again {
            return AtEnd::LetGo;
        }
        self.starting = Some(Starting {
            give_up: now + START_LIMIT,
            landed: None,
        });
        self.last = None;
        AtEnd::Again {
            watched: std::mem::take(&mut self.played),
        }
    }

    /// One look at the engine. `position` is its own, not the one that is shown. Returns true
    /// when the film did not start again in time.
    pub fn observe(
        &mut self,
        position: Option<f64>,
        duration: Option<f64>,
        paused: bool,
        now: Instant,
    ) -> bool {
        let position = position.filter(|at| at.is_finite());
        let Some(starting) = &mut self.starting else {
            if let Some(at) = position
                && self.last.replace(at).is_some_and(|last| last != at)
            {
                self.played = true;
            }
            return false;
        };
        if let Some(at) = position.filter(|at| !near_end(Some(*at), duration)) {
            let landed = *starting.landed.get_or_insert(at);
            if at > landed + MOVED {
                self.played = true;
            }
            if paused || self.played {
                self.starting = None;
                return false;
            }
        }
        if paused {
            starting.give_up = now + START_LIMIT;
        }
        if now < starting.give_up {
            return false;
        }
        self.starting = None;
        true
    }

    /// When [`Self::observe`] has to run again although the engine says nothing.
    #[must_use]
    pub fn next_wake(&self) -> Option<Instant> {
        self.starting.as_ref().map(|starting| starting.give_up)
    }
}

fn near_end(position: Option<f64>, duration: Option<f64>) -> bool {
    position
        .zip(duration)
        .is_some_and(|(at, duration)| at >= duration - END_TOLERANCE.min(duration / 4.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LENGTH: Option<f64> = Some(100.0);

    fn playing(now: Instant) -> RepeatRound {
        let mut round = RepeatRound::default();
        assert_eq!(round.hold(true), Some(true));
        assert_eq!(round.hold(true), None, "said once");
        for at in [10.0, 11.0] {
            assert!(!round.observe(Some(at), LENGTH, false, now));
        }
        round
    }

    #[test]
    fn every_round_that_played_counts_once() {
        let now = Instant::now();
        let mut round = playing(now);
        for _ in 0..3 {
            let end = round.at_end(LENGTH, LENGTH, true, now);
            assert_eq!(end, AtEnd::Again { watched: true });
            // The old place can still be reported.
            assert!(!round.observe(LENGTH, LENGTH, false, now));
            assert!(round.is_starting());
            for at in [0.0, 0.2] {
                assert!(!round.observe(Some(at), LENGTH, false, now));
            }
            assert!(!round.is_starting());
        }
    }

    #[test]
    fn a_stream_that_stands_still_before_its_end_broke_off() {
        let now = Instant::now();
        let mut round = playing(now);
        let end = round.at_end(Some(40.0), LENGTH, true, now);
        assert_eq!(end, AtEnd::Failed(BROKE_OFF));
        let end = playing(now).at_end(Some(40.0), None, true, now);
        assert_eq!(end, AtEnd::Failed(BROKE_OFF), "nobody knows the end");
    }

    #[test]
    fn an_end_right_after_the_end_is_no_round() {
        let now = Instant::now();
        let mut round = playing(now);
        round.at_end(LENGTH, LENGTH, true, now);
        // A refused seek reports the start for a moment and stands at the end again.
        assert!(!round.observe(Some(0.0), LENGTH, false, now));
        assert!(!round.observe(LENGTH, LENGTH, false, now));
        let end = round.at_end(LENGTH, LENGTH, true, now);
        assert_eq!(end, AtEnd::Failed(NOT_STARTED));
    }

    #[test]
    fn a_start_that_takes_too_long_is_given_up_but_not_while_paused() {
        let now = Instant::now();
        let mut round = playing(now);
        round.at_end(LENGTH, LENGTH, true, now);
        assert_eq!(round.next_wake(), Some(now + START_LIMIT));
        let later = now + START_LIMIT * 2;
        assert!(!round.observe(LENGTH, LENGTH, true, later), "paused");
        assert!(!round.observe(LENGTH, LENGTH, false, later));
        assert!(round.observe(LENGTH, LENGTH, false, later + START_LIMIT));
        assert_eq!(round.next_wake(), None);
    }

    #[test]
    fn a_film_that_is_paused_on_its_way_back_is_there_and_has_not_played() {
        let now = Instant::now();
        let mut round = playing(now);
        round.at_end(LENGTH, LENGTH, true, now);
        assert!(!round.observe(Some(0.0), LENGTH, true, now));
        assert!(!round.is_starting());
        let end = round.at_end(LENGTH, LENGTH, true, now);
        assert_eq!(end, AtEnd::Again { watched: false });
    }

    #[test]
    fn another_row_that_follows_by_now_lets_the_file_end() {
        let now = Instant::now();
        assert_eq!(
            playing(now).at_end(LENGTH, LENGTH, false, now),
            AtEnd::LetGo
        );
        let mut round = RepeatRound::default();
        assert_eq!(round.at_end(LENGTH, LENGTH, true, now), AtEnd::Nothing);
    }

    #[test]
    fn only_films_of_a_server_and_plain_addresses_repeat_in_place() {
        let url = |url: &str| repeats_in_place(&PlaylistItem::Url(url.to_owned()));
        assert!(url("okpjellyfin://session/Jellyfin.mkv"));
        assert!(url("https://example.org/film.mp4"));
        assert!(!url("okpjellyfin://session/Music.flac"));
        assert!(!url("https://www.youtube.com/watch?v=0O91lY-CoeE"));
        assert!(!repeats_in_place(&PlaylistItem::Local(
            "/films/film.mkv".into()
        )));
    }
}
