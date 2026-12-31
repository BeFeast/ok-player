//! The delays of the subtitles of a file, a disc or a link, which History keeps (#1880).
//!
//! The film of a server has rules of its own for its subtitles, in
//! [`crate::jellyfin::SubtitleMemory`]. Here a shell tells with each look what is on, and gives the
//! engine what it gets back.

use crate::history::Preferences;
use crate::jellyfin::OpenTrack;
use crate::subtitle_delays::{Stored, Subtitle, SubtitleDelays, WasOn};
use std::path::Path;

/// Two delays that are closer are one.
const SAME: f64 = 0.0005;

/// What the engine has.
#[derive(Clone, Copy, Debug)]
pub struct Shown<'a> {
    /// The file that plays, when it is one of this computer.
    pub film: Option<&'a Path>,
    pub tracks: &'a [OpenTrack],
    pub first: Option<i64>,
    pub second: Option<i64>,
    /// The viewer has turned the first one off, whatever the engine shows. Without this, no track at all is one
    /// moment of a load.
    pub is_off: bool,
    /// The delay that the engine was asked for last.
    pub delay: f64,
    /// Nothing is told to History.
    pub private: bool,
}

impl Shown<'_> {
    /// The first subtitle decides, and without it the second.
    fn leading(&self) -> Option<i64> {
        self.first.or(self.second)
    }

    fn subtitle(&self, id: i64) -> Option<Subtitle> {
        let track = self.tracks.iter().find(|it| it.id == id)?;
        let known = self.of_film(track);
        known.or_else(|| Some(Subtitle::added(track.file.as_deref()?)))
    }

    /// None for an added file.
    fn of_film(&self, track: &OpenTrack) -> Option<Subtitle> {
        let Some(file) = track.file.as_deref() else {
            let mut inside = self.tracks.iter().filter(|it| it.file.is_none());
            return Some(Subtitle::Inside {
                at: inside.position(|it| it.id == track.id)?,
                language: track.language.clone(),
                rank: track.rank,
            });
        };
        let (film, file) = (self.film?, Path::new(file));
        let is_beside = film.parent() == file.parent();
        let (film, file) = (film.file_stem()?.to_str()?, file.file_name()?.to_str()?);
        let rest = file.strip_prefix(film)?;
        (is_beside && rest.starts_with('.')).then(|| Subtitle::Beside(rest[1..].to_owned()))
    }

    fn has_file(&self, id: i64, file: &str) -> bool {
        let mut tracks = self.tracks.iter();
        tracks.any(|it| it.id == id && it.file.as_deref() == Some(file))
    }

    fn subtitles(&self) -> Vec<Subtitle> {
        let tracks = self.tracks.iter();
        tracks.filter_map(|it| self.of_film(it)).collect()
    }
}

/// For one opening of a file. When it loads again it goes on with this.
#[derive(Clone, Debug, Default)]
pub struct FileSubtitleDelays {
    /// With those of a private session.
    now: SubtitleDelays,
    /// Without them.
    kept: SubtitleDelays,
    /// What was on at the last look, and None before the first one.
    on: Option<(Option<i64>, Option<Subtitle>)>,
    /// What the engine was last asked for.
    given: f64,
    /// All the subtitles of the film when it last showed any.
    present: Vec<Subtitle>,
    /// A file that was added and is still being read, where the viewer has moved it meanwhile, and whether that
    /// was in a private session.
    comes: Option<(String, f64, bool)>,
}

/// What a shell does after a look.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Answer {
    /// The engine is to get this delay.
    pub delay: Option<f64>,
    /// History is to keep this.
    pub keep: Option<Preferences>,
}

impl FileSubtitleDelays {
    /// The file has loaded, and `choices` is what History has for it.
    #[must_use]
    pub fn loaded(choices: &Preferences, shown: &Shown) -> Self {
        // Without a first one it was that of the second.
        let first = (choices.subtitle_enabled, choices.subtitle_track_id);
        let second = choices.secondary_subtitle_track_id;
        let second = second.filter(|_| choices.secondary_subtitle_enabled == Some(true));
        let was_on = match (first, second) {
            ((Some(true), Some(id)), _) | ((Some(false), _), Some(id)) => {
                shown.subtitle(id).map_or(WasOn::Gone, WasOn::Track)
            }
            _ => WasOn::Unknown,
        };
        let stored = Stored {
            delays: choices.subtitle_delays.clone(),
            delay: choices.subtitle_delay.unwrap_or_default(),
            delay_of: choices.subtitle_delay_of.clone(),
        };
        let kept = SubtitleDelays::from_stored(stored, &was_on, &shown.subtitles());
        Self {
            now: kept.clone(),
            kept,
            ..Self::default()
        }
    }

    /// The engine has the file anew, with a delay of its own.
    pub fn loads_again(&mut self) {
        (self.on, self.given) = (None, 0.0);
    }

    /// Another subtitle is on, or none: the engine gets the delay of that one. `chosen`: the viewer
    /// did it, and not the file.
    pub fn look(&mut self, shown: &Shown, chosen: bool) -> Answer {
        let on = shown.leading();
        let before = self.on.as_ref().map(|(id, _)| *id);
        if before == Some(on)
            || on.is_some_and(|id| shown.tracks.iter().all(|it| it.id != id))
            // The tracks go when the file ends or loads again, and nobody has turned them off.
            || shown.tracks.is_empty() && before.flatten().is_some() && !shown.is_off
        {
            return Answer::default();
        }
        let track = on.and_then(|id| shown.subtitle(id));
        let subtitles = self.subtitles(shown);
        let mut keep = None;
        if chosen {
            // A delay that nobody owns belongs to the one before, or else to this one.
            let owner = self.on.as_ref().and_then(|(_, track)| track.as_ref());
            if let Some(owner) = owner.or(track.as_ref()) {
                self.now.turned_on(owner, &subtitles);
                if !shown.private {
                    self.kept.turned_on(owner, &subtitles);
                }
            }
            keep = self.to_keep(track.as_ref(), shown, &subtitles);
        }
        self.on = Some((on, track.clone()));
        // The file is there, or the viewer has turned to something else.
        if let Some((file, delay, private)) = self.comes.take()
            && on.is_some_and(|id| shown.has_file(id, &file))
        {
            self.now.moved(track.as_ref(), delay, &subtitles);
            if !shown.private && !private {
                self.kept.moved(track.as_ref(), delay, &subtitles);
            }
            keep = self.to_keep(track.as_ref(), shown, &subtitles);
        }
        let wanted = self.now.wanted(track.as_ref(), &subtitles);
        let has = |delay: f64| (delay - wanted).abs() < SAME;
        let is_there = has(self.given) && has(shown.delay);
        self.given = wanted;
        Answer {
            delay: (!is_there).then_some(wanted),
            keep,
        }
    }

    /// What this one would have if it were on.
    #[must_use]
    pub fn delay_of(&self, id: i64, shown: &Shown) -> f64 {
        let track = shown.subtitle(id);
        self.now.wanted(track.as_ref(), &shown.subtitles())
    }

    /// Whether the engine has another delay than the one of what is on, as after a file that was moved and could
    /// not be read. 0 is a delay like any other.
    #[must_use]
    pub fn differs(&self, delay: f64, shown: &Shown) -> bool {
        let track = shown.leading().and_then(|id| shown.subtitle(id));
        (self.now.wanted(track.as_ref(), &shown.subtitles()) - delay).abs() >= SAME
    }

    /// The viewer has moved the subtitle that is on, and the engine was asked for `delay`.
    pub fn moved(&mut self, delay: f64, shown: &Shown) -> Option<Preferences> {
        let leading = shown.leading();
        let track = match &self.on {
            // While the engine changes to another copy of the file it shows none for a moment, and nobody has
            // turned it off: a look would have seen that.
            Some((id, track)) if *id == leading || leading.is_none() && !shown.is_off => {
                track.clone()
            }
            _ => leading.and_then(|id| shown.subtitle(id)),
        };
        if leading.is_none() && shown.is_off {
            // Off has not been looked at yet. What is moved from here on is not of the one before it.
            self.on = Some((None, None));
        }
        let subtitles = self.subtitles(shown);
        self.comes = None;
        self.given = delay;
        self.now.moved(track.as_ref(), delay, &subtitles);
        if !shown.private {
            self.kept.moved(track.as_ref(), delay, &subtitles);
        }
        self.to_keep(track.as_ref(), shown, &subtitles)
    }

    /// The same right after the viewer added `file`, which the engine still reads: it is the one that comes on
    /// next, and the one that is meant. Nobody reads the file for this, as its drive may not answer. When it does
    /// not come, the shell says so with `moved`.
    pub fn moved_for_added(
        &mut self,
        file: &str,
        delay: f64,
        shown: &Shown,
    ) -> Option<Preferences> {
        // Added once more, it is on already, and nothing comes.
        if shown.leading().is_some_and(|id| shown.has_file(id, file)) {
            return self.moved(delay, shown);
        }
        self.given = delay;
        self.comes = Some((file.to_owned(), delay, shown.private));
        None
    }

    /// The film has the same subtitles while the engine shows none for a moment. Without them those of one
    /// language and kind would lose their delays, as if some of them had gone.
    fn subtitles(&mut self, shown: &Shown) -> Vec<Subtitle> {
        if !shown.tracks.is_empty() {
            self.present = shown.subtitles();
        }
        self.present.clone()
    }

    fn to_keep(
        &self,
        on: Option<&Subtitle>,
        shown: &Shown,
        subtitles: &[Subtitle],
    ) -> Option<Preferences> {
        if shown.private {
            return None;
        }
        let stored = self.kept.to_stored(on, subtitles);
        // An added file is not there the next time, so older players keep what they have.
        let is_added = on.is_some_and(Subtitle::is_added);
        Some(Preferences {
            subtitle_delay: (!is_added).then_some(stored.delay),
            subtitle_delay_of: stored.delay_of.filter(|_| !is_added),
            subtitle_delays: stored.delays,
            ..Preferences::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Player {
        tracks: Vec<OpenTrack>,
        first: Option<i64>,
        second: Option<i64>,
        delay: f64,
        private: bool,
        delays: FileSubtitleDelays,
        history: Preferences,
    }

    fn track(id: i64, language: &str, file: Option<&str>) -> OpenTrack {
        OpenTrack {
            id,
            language: Some(language.to_owned()),
            rank: 0,
            file: file.map(str::to_owned),
        }
    }

    impl Player {
        /// Two tracks inside, and one file beside the film.
        fn open(history: Preferences) -> Self {
            Self::with(
                history,
                vec![
                    track(1, "eng", None),
                    track(2, "rus", None),
                    track(3, "heb", Some("/films/One.he.srt")),
                ],
            )
        }

        fn with(history: Preferences, tracks: Vec<OpenTrack>) -> Self {
            let mut player = Self {
                tracks,
                first: history.subtitle_track_id,
                second: None,
                delay: 0.0,
                private: false,
                delays: FileSubtitleDelays::default(),
                history,
            };
            player.delays =
                player.shown(|shown, it| FileSubtitleDelays::loaded(&it.history, shown));
            player.look(false);
            player
        }

        fn shown<T>(&self, then: impl FnOnce(&Shown, &Self) -> T) -> T {
            let shown = Shown {
                film: Some(Path::new("/films/One.mkv")),
                tracks: &self.tracks,
                first: self.first,
                second: self.second,
                is_off: false,
                delay: self.delay,
                private: self.private,
            };
            then(&shown, self)
        }

        fn look(&mut self, chosen: bool) {
            let mut delays = self.delays.clone();
            let answer = self.shown(|shown, _| delays.look(shown, chosen));
            self.delays = delays;
            self.delay = answer.delay.unwrap_or(self.delay);
            self.history.merge(answer.keep.unwrap_or_default());
        }

        fn choose(&mut self, id: Option<i64>) {
            self.first = id;
            if !self.private {
                self.history.merge(Preferences {
                    subtitle_enabled: Some(id.is_some()),
                    subtitle_track_id: id,
                    ..Preferences::default()
                });
            }
            self.look(true);
        }

        fn moves(&mut self, delay: f64) {
            self.delay = delay;
            let mut delays = self.delays.clone();
            let keep = self.shown(|shown, _| delays.moved(delay, shown));
            self.delays = delays;
            self.history.merge(keep.unwrap_or_default());
        }

        fn again(&self) -> Self {
            let text = serde_json::to_string(&self.history).unwrap();
            Self::open(serde_json::from_str(&text).unwrap())
        }
    }

    fn before(track: Option<i64>, delay: f64) -> Preferences {
        Preferences {
            subtitle_enabled: track.map(|_| true),
            subtitle_track_id: track,
            subtitle_delay: Some(delay),
            ..Preferences::default()
        }
    }

    #[test]
    fn each_subtitle_of_a_file_has_its_own_delay_also_after_a_restart() {
        let mut player = Player::open(Preferences::default());
        player.choose(Some(1));
        player.moves(-2.0);
        player.choose(Some(3));
        assert_eq!(player.delay, 0.0);
        player.moves(0.5);
        player.choose(Some(1));
        assert_eq!(player.delay, -2.0);
        let mut player = player.again();
        assert_eq!(player.delay, -2.0);
        player.choose(Some(2));
        assert_eq!(player.delay, 0.0);
        player.choose(Some(3));
        assert_eq!(player.delay, 0.5);
        player.moves(0.0);
        let mut player = player.again();
        assert_eq!(player.delay, 0.0);
        player.choose(Some(1));
        assert_eq!(player.delay, -2.0);
    }

    #[test]
    fn a_file_that_was_put_beside_the_film_moves_no_delay() {
        let mut player = Player::open(Preferences::default());
        player.choose(Some(3));
        player.moves(0.5);
        let tracks = vec![
            track(1, "eng", None),
            track(2, "rus", None),
            track(3, "ara", Some("/films/One.ar.srt")),
            track(4, "heb", Some("/films/One.he.srt")),
        ];
        let mut history = player.history.clone();
        history.subtitle_track_id = Some(1);
        let mut player = Player::with(history, tracks);
        player.choose(Some(3));
        assert_eq!(player.delay, 0.0);
        player.choose(Some(4));
        assert_eq!(player.delay, 0.5);
    }

    #[test]
    fn a_delay_of_before_goes_to_what_was_on_and_to_no_other() {
        let mut player = Player::open(before(Some(2), -2.0));
        assert_eq!(player.delay, -2.0);
        player.choose(Some(1));
        assert_eq!(player.delay, 0.0);
        let mut player = player.again();
        assert_eq!(player.delay, 0.0);
        player.choose(Some(2));
        assert_eq!(player.delay, -2.0);
        // It is not there any more.
        let mut player = Player::open(before(Some(9), -2.0));
        for id in 1..4 {
            player.choose(Some(id));
            assert_eq!(player.delay, 0.0, "{id}");
        }
    }

    #[test]
    fn a_delay_of_before_goes_to_the_second_when_the_first_was_off() {
        for (second, wanted) in [(3, [0.0, 0.0, -2.0]), (9, [0.0; 3])] {
            let history = Preferences {
                subtitle_enabled: Some(false),
                secondary_subtitle_enabled: Some(true),
                secondary_subtitle_track_id: Some(second),
                subtitle_delay: Some(-2.0),
                ..Preferences::default()
            };
            let mut player = Player::open(history);
            // The file has turned another one on before the second is back.
            player.first = Some(1);
            player.look(false);
            assert_eq!(player.delay, 0.0);
            for (id, wanted) in (1..).zip(wanted) {
                player.choose(Some(id));
                assert_eq!(player.delay, wanted, "{second}: {id}");
            }
        }
    }

    #[test]
    fn a_delay_of_before_that_names_nobody_stays_with_the_one_that_the_file_turned_on() {
        let mut player = Player::open(before(None, -2.0));
        assert_eq!(player.delay, -2.0);
        player.first = Some(1);
        player.look(false);
        assert_eq!(player.delay, -2.0);
        player.choose(Some(2));
        assert_eq!(player.delay, 0.0);
        player.choose(Some(1));
        assert_eq!(player.delay, -2.0);
    }

    #[test]
    fn an_older_player_that_moved_it_is_believed() {
        let mut player = Player::open(Preferences::default());
        player.choose(Some(1));
        player.moves(-2.0);
        player.choose(Some(2));
        player.moves(1.0);
        player.history.subtitle_delay = Some(3.0);
        let mut player = player.again();
        assert_eq!(player.delay, 3.0);
        player.choose(Some(1));
        assert_eq!(player.delay, -2.0);
    }

    /// A released version writes the whole of History again, and does not know the delays of each subtitle. Its
    /// one delay is what is left, and it goes to what was on.
    #[test]
    fn after_an_older_version_has_saved_history_its_one_delay_is_left() {
        let mut player = Player::open(Preferences::default());
        player.choose(Some(1));
        player.moves(-2.0);
        player.choose(Some(2));
        player.moves(1.0);
        let mut entry = serde_json::to_value(&player.history).unwrap();
        for unknown in ["subtitle_delays", "subtitle_delay_of"] {
            assert!(entry.as_object_mut().unwrap().remove(unknown).is_some());
        }
        player.history = serde_json::from_value(entry).unwrap();
        let mut player = player.again();
        assert_eq!((player.first, player.delay), (Some(2), 1.0));
        player.choose(Some(1));
        assert_eq!(player.delay, 0.0);
        // And from here each has its own again.
        player.moves(0.5);
        let mut player = player.again();
        assert_eq!(player.delay, 0.5);
        player.choose(Some(2));
        assert_eq!(player.delay, 1.0);
    }

    #[test]
    fn nothing_of_a_private_session_is_kept() {
        let mut player = Player::open(Preferences::default());
        player.choose(Some(1));
        player.moves(-2.0);
        let history = player.history.clone();
        player.private = true;
        player.moves(4.0);
        player.choose(Some(2));
        player.moves(5.0);
        assert_eq!(player.history, history);
        player.choose(Some(1));
        assert_eq!(player.delay, 4.0, "it holds while the film is open");
        player.private = false;
        player.choose(Some(2));
        assert_eq!(player.delay, 5.0);
        let mut player = player.again();
        assert_eq!(player.delay, 0.0);
        player.choose(Some(1));
        assert_eq!(player.delay, -2.0);
    }

    #[test]
    fn the_second_subtitle_decides_only_without_a_first() {
        let mut player = Player::open(Preferences::default());
        player.choose(Some(1));
        player.moves(-2.0);
        player.second = Some(3);
        player.look(true);
        assert_eq!(player.delay, -2.0);
        player.choose(None);
        assert_eq!(player.delay, 0.0);
        player.moves(1.0);
        player.choose(Some(1));
        assert_eq!(player.delay, -2.0);
        player.choose(Some(3));
        assert_eq!(player.delay, 1.0);
    }

    #[test]
    fn an_added_file_is_told_by_its_text_and_leaves_the_delay_of_older_players() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("mine.srt");
        std::fs::write(&file, "one").unwrap();
        let mut player = Player::open(Preferences::default());
        player.choose(Some(1));
        player.moves(-2.0);
        player.tracks.push(track(4, "eng", file.to_str()));
        player.first = Some(4);
        player.look(true);
        assert_eq!(player.delay, 0.0);
        player.moves(1.5);
        assert_eq!(player.history.subtitle_delay, Some(-2.0));
        let mut player = player.again();
        assert_eq!(player.delay, -2.0);
        let copy = folder.path().join("copy.srt");
        std::fs::write(&copy, "one").unwrap();
        player.tracks.push(track(4, "eng", copy.to_str()));
        player.first = Some(4);
        player.look(true);
        assert_eq!(player.delay, 1.5);
    }

    /// History of a player from before #1880, which passes over the fields that it does not know.
    #[test]
    fn an_older_player_reads_history_with_zeros_as_ever() {
        #[derive(serde::Deserialize)]
        struct Before {
            subtitle_enabled: Option<bool>,
            subtitle_track_id: Option<i64>,
            subtitle_delay: Option<f64>,
        }
        let twins = vec![track(1, "eng", None), track(2, "eng", None)];
        let mut player = Player::with(Preferences::default(), twins);
        player.choose(Some(1));
        player.moves(-2.0);
        let text = serde_json::to_string(&player.history).unwrap();
        assert!(text.contains(r#""e:1:eng:0":0.0"#), "{text}");
        let before: Before = serde_json::from_str(&text).unwrap();
        assert_eq!(before.subtitle_enabled, Some(true));
        assert_eq!(before.subtitle_track_id, Some(1));
        assert_eq!(before.subtitle_delay, Some(-2.0));
    }

    #[test]
    fn the_end_of_the_file_turns_nothing_off() {
        let mut player = Player::open(Preferences::default());
        player.choose(Some(1));
        player.moves(-2.0);
        let tracks = std::mem::take(&mut player.tracks);
        player.first = None;
        player.look(false);
        assert_eq!(player.delay, -2.0);
        (player.tracks, player.first) = (tracks, Some(1));
        player.look(false);
        assert_eq!(player.delay, -2.0);
    }

    /// A file is added and moved before the engine has read it. Another one can be on until then, or none.
    #[test]
    fn a_delay_right_after_a_file_was_added_is_of_that_file() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("extra.srt");
        std::fs::write(&file, "1\n00:00:01,000 --> 00:00:02,000\nHello\n").unwrap();
        let file = file.to_str().unwrap();
        for before in [None, Some(1)] {
            let tracks = vec![track(1, "eng", None)];
            let shown = |tracks, first, delay| Shown {
                film: None,
                tracks,
                first,
                second: None,
                is_off: false,
                delay,
                private: false,
            };
            let mut delays =
                FileSubtitleDelays::loaded(&Preferences::default(), &shown(&tracks, before, 0.0));
            delays.look(&shown(&tracks, before, 0.0), false);
            // Its drive may not answer yet, so nobody reads it now. What counts is the text that comes.
            std::fs::write(file, "still being copied").unwrap();
            assert_eq!(
                delays.moved_for_added(file, 0.25, &shown(&tracks, before, 0.0)),
                None
            );
            std::fs::write(file, "1\n00:00:01,000 --> 00:00:02,000\nHello\n").unwrap();
            // The engine has one delay for all, and nothing has to be asked of it when the file comes on.
            let with_file = vec![track(1, "eng", None), track(2, "und", Some(file))];
            let answer = delays.look(&shown(&with_file, Some(2), 0.25), true);
            assert_eq!(answer.delay, None, "{before:?}");
            let kept = answer.keep.unwrap().subtitle_delays.unwrap();
            assert_eq!(kept.into_values().collect::<Vec<_>>(), [0.25]);
            // The one that was on before has kept its own.
            let back = delays.look(&shown(&with_file, Some(1), 0.25), true);
            assert_eq!(back.delay, Some(0.0));
        }
    }

    /// #1880. The engine changes to a copy of the same video, and the viewer moves the subtitle meanwhile.
    #[test]
    fn a_delay_while_the_engine_shows_no_tracks_is_of_the_one_that_was_on() {
        let tracks = vec![track(1, "eng", None), track(2, "rus", None)];
        let shown = |tracks, first, delay| Shown {
            film: None,
            tracks,
            first,
            second: None,
            is_off: false,
            delay,
            private: false,
        };
        let mut delays =
            FileSubtitleDelays::loaded(&Preferences::default(), &shown(&tracks, Some(2), 0.0));
        delays.look(&shown(&tracks, Some(2), 0.0), false);
        delays.moved(1.0, &shown(&tracks, Some(2), 0.0));
        delays.moved(1.5, &shown(&[], None, 1.0));
        // The tracks are back, and none is on yet.
        delays.moved(1.75, &shown(&tracks, None, 1.5));
        let answer = delays.look(&shown(&tracks, Some(2), 1.75), false);
        assert_eq!(answer.delay, None);
        assert_eq!(delays.delay_of(2, &shown(&tracks, Some(2), 1.75)), 1.75);
        assert_eq!(delays.delay_of(1, &shown(&tracks, Some(2), 1.75)), 0.0);
        // Off is what the viewer sees after a look, and then it is nobody's.
        delays.look(&shown(&tracks, None, 1.75), true);
        delays.moved(3.0, &shown(&tracks, None, 0.0));
        assert_eq!(
            delays.delay_of(2, &shown(&tracks, None, 3.0)),
            3.0,
            "it waits for the next one"
        );
    }

    /// The viewer turns the subtitles off while the engine changes to another copy, and moves the delay before it
    /// shows any track. That is of nobody, and not of the one that was on.
    #[test]
    fn a_delay_after_off_is_not_of_the_one_that_was_on_even_without_tracks() {
        let tracks = vec![track(1, "eng", None), track(2, "rus", None)];
        let shown = |tracks, first, is_off, delay| Shown {
            film: None,
            tracks,
            first,
            second: None,
            is_off,
            delay,
            private: false,
        };
        let mut delays = FileSubtitleDelays::loaded(
            &Preferences::default(),
            &shown(&tracks, Some(1), false, 0.0),
        );
        delays.look(&shown(&tracks, Some(1), false, 0.0), false);
        delays.moved(1.0, &shown(&tracks, Some(1), false, 0.0));
        for looks in [false, true] {
            let mut delays = delays.clone();
            if looks {
                delays.look(&shown(&[], None, true, 1.0), true);
            }
            let kept = delays.moved(3.0, &shown(&[], None, true, 1.0)).unwrap();
            let kept = kept.subtitle_delays.unwrap();
            assert_eq!(
                kept.into_values().collect::<Vec<_>>(),
                [1.0],
                "looks: {looks}"
            );
            // The copy shows its tracks, and Off holds. Then the viewer turns the other one on.
            for on in [None, Some(2)] {
                delays.look(&shown(&tracks, on, false, 3.0), true);
            }
            let has = |id| delays.delay_of(id, &shown(&tracks, Some(id), false, 0.0));
            assert_eq!(
                (has(1), has(2)),
                (1.0, 3.0),
                "it is of the next one that comes on"
            );
        }
    }

    /// Two of one language and kind are told apart by their place, so the film has to have both.
    #[test]
    fn twins_keep_their_delays_while_the_engine_shows_no_tracks() {
        let tracks = vec![track(1, "eng", None), track(2, "eng", None)];
        let shown = |tracks, first, delay| Shown {
            film: None,
            tracks,
            first,
            second: None,
            is_off: false,
            delay,
            private: false,
        };
        let mut delays =
            FileSubtitleDelays::loaded(&Preferences::default(), &shown(&tracks, Some(1), 0.0));
        for (id, delay) in [(1, 1.0), (2, 2.0), (1, 1.0)] {
            delays.look(&shown(&tracks, Some(id), 0.0), true);
            delays.moved(delay, &shown(&tracks, Some(id), 0.0));
        }
        delays.moved(1.5, &shown(&[], None, 1.0));
        let has = |id| delays.delay_of(id, &shown(&tracks, Some(id), 0.0));
        assert_eq!((has(1), has(2)), (1.5, 2.0));
    }

    /// The viewer moves a file in a private session, and that is over before the file comes on.
    #[test]
    fn a_delay_of_a_private_session_is_not_kept_with_a_file_that_comes_after_it() {
        let file = "/subtitles/extra.srt";
        let tracks = vec![track(1, "eng", None), track(2, "und", Some(file))];
        let shown = |first, delay| Shown {
            film: None,
            tracks: &tracks,
            first: Some(first),
            second: None,
            is_off: false,
            delay,
            private: false,
        };
        for private in [false, true] {
            let mut delays = FileSubtitleDelays::loaded(&Preferences::default(), &shown(1, 0.0));
            delays.look(&shown(1, 0.0), false);
            let mut now = shown(1, 0.0);
            now.private = private;
            delays.moved_for_added(file, 0.25, &now);
            let answer = delays.look(&shown(2, 0.25), true);
            assert_eq!(answer.delay, None, "it is seen all the same");
            let kept = answer.keep.unwrap().subtitle_delays.unwrap();
            assert_eq!(kept.is_empty(), private);
        }
    }

    /// The viewer adds the file that is on already, and moves it before the engine has answered.
    #[test]
    fn a_delay_after_the_same_file_was_added_again_is_not_lost() {
        let file = "/subtitles/extra.srt";
        let tracks = vec![track(1, "eng", None), track(2, "und", Some(file))];
        let shown = |first, delay| Shown {
            film: None,
            tracks: &tracks,
            first: Some(first),
            second: None,
            is_off: false,
            delay,
            private: false,
        };
        let mut delays = FileSubtitleDelays::loaded(&Preferences::default(), &shown(2, 0.0));
        delays.look(&shown(2, 0.0), true);
        assert!(delays.moved_for_added(file, 0.25, &shown(2, 0.0)).is_some());
        delays.look(&shown(2, 0.25), true);
        delays.look(&shown(1, 0.25), true);
        assert_eq!(delays.look(&shown(2, 0.0), true).delay, Some(0.25));
    }
}
