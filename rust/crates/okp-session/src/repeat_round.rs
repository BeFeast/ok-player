//! A film of a server that repeats by itself goes back to its start in the open stream (#1760).
//!
//! The address of a library film opens once, so a repeat cannot open it again. The engine is
//! told to stand still at the end instead of unloading the file, and the shell seeks to 0. No
//! new address is needed, and the tracks, the delays and the subtitles stay as they are.
//!
//! Two things look like the end of a film and are not. A connection that breaks leaves the engine
//! where the data ran out. And a seek that the server refuses, as after a sign-out, leaves it at
//! the end again. The length of the film settles neither: a subtitle can be longer than the
//! picture, and the length of some files is a guess. So the stream says how its last read went
//! ([`okp_core::jellyfin::broke_off`]), and a round counts only when the film had really played
//! since the last one, or since the last seek of the viewer. Both shells ask here.

use std::time::{Duration, Instant};

use okp_core::playback_failure::PlaybackFailureDiagnostic;
use okp_core::playlist::PlaylistItem;
use okp_core::web_stream::WebEnd;

/// How long the start of the next round may take while the film is not paused.
pub const START_LIMIT: Duration = Duration::from_secs(20);
/// An end that was there before a seek is not the end after it. The engine says when it came to
/// the end, but not when it came there twice in a moment, so an end that stays counts too.
const SETTLED: Duration = Duration::from_secs(2);

/// The connection ended before the film did.
pub const BROKE_OFF: &str = "The connection was lost before the end of the film.";
/// The same for a song of the library.
pub use okp_core::jellyfin::SONG_BROKE_OFF;
/// The same for a web address, which can be anything.
pub const WEB_BROKE_OFF: &str = "The connection was lost before the end.";
/// A web address stopped at the target of a seek. The server may have refused it, or its file is not
/// whole: nothing says that a connection was lost.
pub const WEB_STOPPED: &str = "Playback stopped before the end.";
/// The film did not start again.
pub const NOT_STARTED: &str =
    "The film could not start again. Open it again from where you found it.";

/// What the card says of a break and of [`NOT_STARTED`]: the reason itself, and not that the film
/// could not be opened. None for any other text.
#[must_use]
pub fn failure(message: &str) -> Option<PlaybackFailureDiagnostic> {
    let known = message == NOT_STARTED || is_break(message);
    known.then(|| PlaybackFailureDiagnostic {
        message: message.to_owned(),
        ..PlaybackFailureDiagnostic::application(message)
    })
}

/// Whether `message` says that something ended before its end. Its place is kept, and Retry goes on
/// there.
#[must_use]
pub fn is_break(message: &str) -> bool {
    [BROKE_OFF, SONG_BROKE_OFF, WEB_BROKE_OFF, WEB_STOPPED].contains(&message)
}

/// What the card says of a web address that ended so, if it gets one.
#[must_use]
pub fn web_reason(end: WebEnd) -> Option<&'static str> {
    match end {
        WebEnd::Lost => Some(WEB_BROKE_OFF),
        WebEnd::Stopped => Some(WEB_STOPPED),
        WebEnd::Whole => None,
    }
}

/// Whether `source` repeats in its open stream: a film of a Jellyfin library. Everything else can
/// be opened again and is.
#[must_use]
pub fn repeats_in_place(source: &PlaylistItem) -> bool {
    matches!(source, PlaylistItem::Url(url)
        if okp_core::jellyfin::is_direct_play(url) && !url.contains("/Music."))
}

/// Whether the stream of `source` ended because the server or the account went away.
#[must_use]
pub fn broke_off(source: &PlaylistItem) -> bool {
    matches!(source, PlaylistItem::Url(url) if okp_core::jellyfin::broke_off(url))
}

/// Whether libmpv itself reads `source` from its web server: a page of YouTube and a film of a
/// library have streams that know how they ended.
#[must_use]
pub fn is_plain_address(source: &PlaylistItem) -> bool {
    matches!(source, PlaylistItem::Url(url) if okp_core::web_stream::is_web_address(url)
        && !okp_core::youtube_open::is_youtube_url(url))
}

/// [`BROKE_OFF`], [`SONG_BROKE_OFF`] or [`WEB_BROKE_OFF`].
#[must_use]
pub fn reason(source: &PlaylistItem) -> &'static str {
    match source {
        PlaylistItem::Url(url) if okp_core::jellyfin::is_song(url) => SONG_BROKE_OFF,
        source if is_plain_address(source) => WEB_BROKE_OFF,
        _ => BROKE_OFF,
    }
}

/// How a page of the web that repeats has ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageEnd {
    /// It begins again. Otherwise it stands still until Play.
    pub again: bool,
    /// It played by itself, so this was a viewing.
    pub watched: bool,
}

/// How far from its end a page of `length` seconds may stop and still count as played to it. A
/// connection that breaks can look like an end, and a short video that begins again after each
/// would ask its server all the time. The sound of a long one can end seconds before the picture.
fn end_margin(length: f64, speed: f64) -> f64 {
    // The last place that was seen is up to one look old.
    let least = 1.5 * speed.clamp(1.0, 3.0);
    (length * 0.1).clamp(least, 5.0)
}

/// One look at the engine.
#[derive(Debug, Clone, Copy, Default)]
pub struct Look {
    /// Where the engine itself is, not what is shown.
    pub position: Option<f64>,
    /// It looks for the target of a seek, and is not where it says.
    pub seeking: bool,
    /// Since when it stands still at the end.
    pub end: Option<Instant>,
    pub paused: bool,
    /// The last read of the stream failed.
    pub broke: bool,
    /// The same film follows itself.
    pub again: bool,
}

/// What to do now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Nothing,
    /// Seek to the start. `watched`: the film played to its end.
    Again {
        watched: bool,
    },
    /// Something else follows by now: let the file end as any other.
    LetGo,
    /// Let the file end, as a failure with this text.
    Failed(&'static str),
}

/// The round of the film that is open.
#[derive(Debug, Default)]
pub struct RepeatRound {
    /// What the engine was told last: to hold the end or not.
    on: bool,
    /// The film goes back to its start, and is given up then.
    starting: Option<Instant>,
    /// The last seek, of the viewer or to the start.
    sought: Option<Instant>,
    /// The film played by itself in this round, since the last seek.
    played: bool,
    last: Option<(Instant, f64)>,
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

    /// The viewer moved the playhead. What played before says nothing about where it lands.
    pub fn sought(&mut self, now: Instant) {
        self.starting = None;
        self.sought = Some(now);
        self.played = false;
        self.last = None;
    }

    /// The page that is open came to its end, having last been at `place`. One that ends as soon as
    /// it has loaded, although nobody moved it there, does not begin again.
    #[must_use]
    pub fn page_ends(
        &self,
        place: Option<f64>,
        length: Option<f64>,
        speed: f64,
        now: Instant,
    ) -> PageEnd {
        let moved = self.sought.is_some_and(|sought| now < sought + SETTLED);
        let near = place
            .zip(length.filter(|length| length.is_finite() && *length > 0.0))
            .is_some_and(|(at, length)| at + end_margin(length, speed) >= length);
        PageEnd {
            again: moved || near && (self.played || self.sought.is_some()),
            watched: self.played,
        }
    }

    pub fn look(&mut self, look: Look, now: Instant) -> Step {
        self.follow(look, now);
        if !self.on {
            return Step::Nothing;
        }
        if look.paused {
            // An end that a seek reached waits for Play, and so does a start.
            if let Some(give_up) = &mut self.starting {
                *give_up = now + START_LIMIT;
            }
            return Step::Nothing;
        }
        let ended = look.end.filter(|since| {
            self.sought
                .is_none_or(|sought| *since > sought || now >= sought + SETTLED)
        });
        let Some(since) = ended else {
            if self.starting.is_some_and(|give_up| now >= give_up) {
                self.starting = None;
                return Step::Failed(NOT_STARTED);
            }
            return Step::Nothing;
        };
        if self.starting.take().is_some() {
            return Step::Failed(NOT_STARTED);
        }
        if look.broke {
            return Step::Failed(BROKE_OFF);
        }
        if !look.again {
            return Step::LetGo;
        }
        let watched = self.played;
        // The engine can have come to the end after `now` was taken. The next look at that same end
        // must not take it for a second one.
        self.sought(now.max(since));
        self.starting = Some(now + START_LIMIT);
        Step::Again { watched }
    }

    /// Only small steps forward are the film playing: anything else is a seek or a wait.
    fn follow(&mut self, look: Look, now: Instant) {
        // A seek starts from where it arrives, and coming to the end is not playing either: after a
        // short or refused seek it is a jump as small as a step.
        if look.seeking {
            self.last = None;
            return;
        }
        let Some(at) = look
            .position
            .filter(|at| at.is_finite() && look.end.is_none())
        else {
            return;
        };
        let before = self.last.replace((now, at));
        if look.paused {
            return;
        }
        let Some((then, last)) = before else {
            return;
        };
        let most = now.saturating_duration_since(then).as_secs_f64().min(1.0) * 4.0 + 0.5;
        if at > last && at - last <= most {
            self.played = true;
            self.starting = None;
        }
    }

    /// When [`Self::look`] has to run again although the engine says nothing.
    #[must_use]
    pub fn next_wake(&self, now: Instant) -> Option<Instant> {
        let settled = self
            .sought
            .filter(|_| self.on)
            .map(|sought| sought + SETTLED)
            .filter(|at| *at > now);
        let starting = self.starting.filter(|_| self.on);
        [starting, settled].into_iter().flatten().min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LENGTH: f64 = 100.0;

    /// The engine, a tenth of a second between two looks.
    struct Film {
        round: RepeatRound,
        now: Instant,
        seeking: bool,
        end: Option<Instant>,
        paused: bool,
        broke: bool,
        again: bool,
    }

    impl Film {
        fn at(place: f64) -> Self {
            let mut film = Self {
                round: RepeatRound::default(),
                now: Instant::now(),
                seeking: false,
                end: None,
                paused: false,
                broke: false,
                again: true,
            };
            assert_eq!(film.round.hold(true), Some(true));
            assert_eq!(film.round.hold(true), None, "said once");
            film.plays(place);
            film
        }

        fn look(&mut self, position: f64) -> Step {
            self.now += Duration::from_millis(100);
            let look = Look {
                position: Some(position),
                seeking: self.seeking,
                end: self.end,
                paused: self.paused,
                broke: self.broke,
                again: self.again,
            };
            self.round.look(look, self.now)
        }

        fn plays(&mut self, from: f64) {
            self.end = None;
            for step in 0..3 {
                assert_eq!(self.look(from + f64::from(step) * 0.1), Step::Nothing);
            }
        }

        /// The engine comes to stand at `place`.
        fn stands(&mut self, place: f64) -> Step {
            self.end = Some(self.now + Duration::from_millis(50));
            self.look(place)
        }

        fn seeks(&mut self) {
            self.now += Duration::from_millis(100);
            self.round.sought(self.now);
        }
    }

    #[test]
    fn every_round_that_played_counts_once() {
        let mut film = Film::at(99.0);
        for _ in 0..3 {
            assert_eq!(film.stands(LENGTH), Step::Again { watched: true });
            assert_eq!(film.look(LENGTH), Step::Nothing, "the old end still shows");
            assert!(film.round.is_starting());
            film.plays(0.0);
            assert!(!film.round.is_starting());
            film.plays(99.0);
        }
    }

    #[test]
    fn the_length_of_the_film_does_not_matter_and_a_failed_read_does() {
        // A subtitle that is longer than the picture.
        assert_eq!(Film::at(3.0).stands(3.96), Step::Again { watched: true });
        let mut film = Film::at(3.0);
        film.broke = true;
        assert_eq!(film.stands(3.96), Step::Failed(BROKE_OFF));
    }

    #[test]
    fn a_refused_seek_of_the_viewer_is_no_viewing() {
        let mut film = Film::at(40.0);
        film.seeks();
        // The engine puts itself at the end when nothing comes.
        assert_eq!(film.look(40.4), Step::Nothing);
        assert_eq!(film.stands(LENGTH), Step::Again { watched: false });
        let mut film = Film::at(40.0);
        film.seeks();
        film.broke = true;
        assert_eq!(film.stands(LENGTH), Step::Failed(BROKE_OFF));
    }

    #[test]
    fn a_short_seek_to_the_very_end_is_no_viewing() {
        let mut film = Film::at(99.0);
        film.seeks();
        film.seeking = true;
        assert_eq!(film.look(99.6), Step::Nothing);
        film.seeking = false;
        assert_eq!(film.look(99.6), Step::Nothing);
        assert_eq!(film.stands(LENGTH), Step::Again { watched: false });
    }

    #[test]
    fn an_end_from_before_a_seek_is_not_the_end_after_it_unless_it_stays() {
        let mut film = Film::at(99.0);
        film.end = Some(film.now + Duration::from_millis(10));
        film.seeks();
        assert_eq!(film.look(LENGTH), Step::Nothing);
        assert!(film.round.next_wake(film.now).is_some());
        film.now += SETTLED;
        assert_eq!(film.look(LENGTH), Step::Again { watched: false });
    }

    #[test]
    fn an_end_right_after_the_end_is_no_round() {
        let mut film = Film::at(99.0);
        film.stands(LENGTH);
        // A refused seek reports the start for a moment and stands at the end again.
        film.end = None;
        assert_eq!(film.look(0.0), Step::Nothing);
        assert_eq!(film.stands(LENGTH), Step::Failed(NOT_STARTED));
    }

    #[test]
    fn an_end_that_came_during_the_look_is_one_end() {
        let mut film = Film::at(99.0);
        film.end = Some(film.now + Duration::from_millis(150));
        assert_eq!(film.look(LENGTH), Step::Again { watched: true });
        assert_eq!(film.look(LENGTH), Step::Nothing);
        assert!(film.round.is_starting());
    }

    #[test]
    fn what_shows_while_a_seek_is_under_way_is_no_viewing() {
        let mut film = Film::at(40.0);
        film.seeks();
        film.seeking = true;
        film.plays(99.0);
        film.seeking = false;
        assert_eq!(film.stands(LENGTH), Step::Again { watched: false });
    }

    #[test]
    fn a_round_that_is_let_go_on_its_way_wakes_nobody() {
        let mut film = Film::at(99.0);
        film.stands(LENGTH);
        film.end = None;
        film.paused = true;
        film.look(0.0);
        assert!(film.round.next_wake(film.now).is_some());
        film.round.hold(false);
        film.now += 2 * START_LIMIT;
        film.look(0.0);
        assert_eq!(film.round.next_wake(film.now), None, "a time that is over");
    }

    #[test]
    fn a_jump_that_nobody_told_of_is_no_viewing() {
        let mut film = Film::at(40.0);
        film.seeks();
        assert_eq!(film.look(40.0), Step::Nothing);
        assert_eq!(film.look(90.0), Step::Nothing);
        assert_eq!(film.stands(LENGTH), Step::Again { watched: false });
    }

    #[test]
    fn a_pause_at_the_start_stops_the_clock_and_proves_nothing() {
        let mut film = Film::at(99.0);
        film.stands(LENGTH);
        film.end = None;
        film.paused = true;
        for _ in 0..3 {
            film.now += START_LIMIT;
            assert_eq!(film.look(0.0), Step::Nothing);
        }
        assert!(film.round.is_starting(), "nothing has played");
        film.paused = false;
        assert_eq!(film.look(0.0), Step::Nothing);
        film.now += START_LIMIT;
        assert_eq!(film.look(0.0), Step::Failed(NOT_STARTED));
    }

    #[test]
    fn an_end_reached_while_paused_waits_for_play_and_is_forgotten_on_the_way_back() {
        let mut film = Film::at(40.0);
        film.paused = true;
        film.seeks();
        for _ in 0..30 {
            assert_eq!(film.stands(LENGTH), Step::Nothing);
        }
        let end = film.end;
        film.paused = false;
        film.end = end;
        assert_eq!(film.look(LENGTH), Step::Again { watched: false });

        let mut film = Film::at(40.0);
        film.paused = true;
        film.seeks();
        assert_eq!(film.stands(LENGTH), Step::Nothing);
        film.seeks();
        film.paused = false;
        film.plays(50.0);
        assert_eq!(film.stands(LENGTH), Step::Again { watched: true });
    }

    #[test]
    fn another_row_that_follows_by_now_lets_the_file_end() {
        let mut film = Film::at(99.0);
        film.again = false;
        assert_eq!(film.stands(LENGTH), Step::LetGo);
        film.round.hold(false);
        assert_eq!(film.stands(LENGTH), Step::Nothing);
    }

    #[test]
    fn a_page_begins_again_only_from_its_end() {
        let ends = |place: f64, length: f64, speed: f64| {
            let film = Film::at(place - 1.0);
            let end = film
                .round
                .page_ends(Some(place), Some(length), speed, film.now);
            assert!(end.watched);
            end.again
        };
        for (length, last, not) in [(7.0, 5.6, 5.4), (30.0, 27.1, 26.9), (600.0, 595.1, 594.9)] {
            assert!(ends(last, length, 1.0), "{length}");
            assert!(!ends(not, length, 1.0), "{length}");
        }
        assert!(ends(4.1, 7.0, 2.0), "a look sees less of a fast one");
        let film = Film::at(3.0);
        let end = film.round.page_ends(Some(3.0), None, 1.0, film.now);
        assert!(!end.again, "a broadcast has no length");
    }

    #[test]
    fn a_page_that_ends_as_it_loads_does_not_begin_again() {
        let mut film = Film::at(99.0);
        let ends = |film: &Film| {
            let end = film
                .round
                .page_ends(Some(LENGTH), Some(LENGTH), 1.0, film.now);
            (end.again, end.watched)
        };
        assert_eq!(ends(&film), (true, true));
        film.round.opened();
        assert_eq!(ends(&film), (false, false));
        // The viewer moves it to the end: it repeats, and nobody has watched it.
        film.seeks();
        assert_eq!(ends(&film), (true, false));
        film.now += 2 * SETTLED;
        assert_eq!(ends(&film), (true, false), "it stood there, paused");
    }

    #[test]
    fn only_films_of_a_library_repeat_in_place() {
        let url = |url: &str| repeats_in_place(&PlaylistItem::Url(url.to_owned()));
        assert!(url("okpjellyfin://session/Jellyfin.mkv"));
        assert!(!url("okpjellyfin://session/Music.flac"));
        assert!(!url("https://example.org/film.mp4"));
        assert!(!url("https://www.youtube.com/watch?v=0O91lY-CoeE"));
        assert!(!repeats_in_place(&PlaylistItem::Local(
            "/films/film.mkv".into()
        )));
    }
}
