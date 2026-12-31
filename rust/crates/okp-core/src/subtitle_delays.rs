//! The delay of each subtitle of one film (#1880).
//!
//! A track is known by what it is. Its number in the player says nothing at the next opening, and
//! the server counts its files anew when one is added. So a delay goes to the track of the same
//! name. When there is none, it goes to the only one of the same language and kind, and when that
//! is not clear either, to nobody: a delay on the wrong text is worse than none.
//!
//! Players from before this have one delay for the film, and still read and write that one. It is
//! kept beside the others, with the name of the subtitle it is of. When the two do not agree, such
//! a player has written it since.

use std::collections::BTreeMap;
use std::io::Read;

/// So many of one film are kept.
pub(crate) const LIMIT: usize = 32;

/// A subtitle of a film, as it is found again at the next opening.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Subtitle {
    /// A file of the server, by the server's own number.
    Server {
        index: i32,
        language: String,
        rank: u8,
    },
    /// A track inside the film: the first one is 0, whatever was added before it.
    Inside {
        at: usize,
        language: Option<String>,
        rank: u8,
    },
    /// A file next to the film, by what its name has beside that of the film: `en.sdh.srt`.
    Beside(String),
    /// A file that was found or added, by the digest of its text.
    Kept(String),
}

/// An added file that is larger is known by its address.
const LARGEST_ADDED: u64 = 5 << 20;

impl Subtitle {
    /// A file that was added is known by its text, wherever it is.
    #[must_use]
    pub fn added(file: &str) -> Self {
        let mut text = Vec::new();
        let regular = std::fs::metadata(file)
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() <= LARGEST_ADDED);
        if !regular
            || std::fs::File::open(file)
                .and_then(|it| it.take(LARGEST_ADDED + 1).read_to_end(&mut text))
                .is_err()
            || text.len() as u64 > LARGEST_ADDED
        {
            text = file.as_bytes().to_vec();
        }
        Self::Kept(crate::sha256sums::sha256_hex(&text))
    }

    #[must_use]
    pub fn is_added(&self) -> bool {
        matches!(self, Self::Kept(_))
    }

    #[must_use]
    pub fn name(&self) -> String {
        match self {
            Self::Server {
                index,
                language,
                rank,
            } => format!("s:{index}:{language}:{rank}"),
            Self::Inside { at, language, rank } => {
                format!("e:{at}:{}:{rank}", language.as_deref().unwrap_or_default())
            }
            Self::Beside(name) => format!("n:{name}"),
            Self::Kept(id) => format!("f:{id}"),
        }
    }
}

/// A name without its number. None for a file, which has no other name.
fn likeness(name: &str) -> Option<(&str, &str)> {
    let (place, rest) = name.split_once(':')?;
    let (_, like) = rest
        .split_once(':')
        .filter(|_| matches!(place, "s" | "e"))?;
    Some((place, like))
}

/// What the store has for one film.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stored {
    /// None in an entry from before this.
    pub delays: Option<BTreeMap<String, f64>>,
    /// The one delay that older players know.
    pub delay: f64,
    /// The name of the subtitle that `delay` is of.
    pub delay_of: Option<String>,
}

/// What the viewer had on when an older player wrote the entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WasOn {
    /// Off, or it was not written down.
    Unknown,
    /// A track that this film does not have any more.
    Gone,
    Track(Subtitle),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SubtitleDelays {
    delays: BTreeMap<String, f64>,
    /// The delay of an older player, for the first subtitle that is on.
    unplaced: Option<f64>,
}

impl SubtitleDelays {
    #[must_use]
    pub fn from_stored(stored: Stored, was_on: &WasOn, present: &[Subtitle]) -> Self {
        let delay = clean(stored.delay);
        let is_new = stored.delays.is_some();
        let delays = stored.delays.unwrap_or_default();
        let known = stored.delay_of.as_ref();
        let known = known.map(|name| delays.get(name).copied().unwrap_or_default());
        let mut all = Self {
            delays: delays.into_iter().filter(|it| clean(it.1) != 0.0).collect(),
            unplaced: None,
        };
        // JSON gives a number back but for its last bit.
        let agrees = match known {
            Some(known) => (known - delay).abs() < 1e-6,
            None => is_new && delay == 0.0,
        };
        if !agrees {
            match was_on {
                WasOn::Track(track) => all.set(track, delay, present),
                WasOn::Unknown => all.unplaced = Some(delay).filter(|it| *it != 0.0),
                WasOn::Gone => {}
            }
        }
        all
    }

    /// `on`: the first subtitle that is on.
    #[must_use]
    pub fn to_stored(&self, on: Option<&Subtitle>, present: &[Subtitle]) -> Stored {
        let of = on.filter(|_| self.unplaced.is_none());
        Stored {
            delay: self
                .unplaced
                .unwrap_or_else(|| of.map_or(0.0, |on| self.get(on, present))),
            delay_of: of.map(|on| self.key(on, present).unwrap_or_else(|| on.name())),
            delays: Some(self.delays.clone()),
        }
    }

    /// What was changed since `before`, None for a delay that is gone.
    #[must_use]
    pub fn since(&self, before: &BTreeMap<String, f64>) -> BTreeMap<String, Option<f64>> {
        let gone = before
            .keys()
            .filter(|name| !self.delays.contains_key(*name));
        let gone = gone.map(|name| (name.clone(), None));
        let new = self.delays.iter();
        let new = new.filter(|(name, delay)| before.get(*name) != Some(delay));
        gone.chain(new.map(|(name, delay)| (name.clone(), Some(*delay))))
            .collect()
    }

    #[must_use]
    pub fn by_name(&self) -> &BTreeMap<String, f64> {
        &self.delays
    }

    /// A delay waits for the first subtitle that is on.
    #[must_use]
    pub fn is_unplaced(&self) -> bool {
        self.unplaced.is_some()
    }

    /// What the engine is to have while this one is on, or nothing.
    #[must_use]
    pub fn wanted(&self, on: Option<&Subtitle>, present: &[Subtitle]) -> f64 {
        match on {
            Some(track) if track.is_added() || self.unplaced.is_none() => self.get(track, present),
            _ => self.unplaced.unwrap_or_default(),
        }
    }

    /// The viewer moved it while this one was on, or nothing.
    pub fn moved(&mut self, on: Option<&Subtitle>, delay: f64, present: &[Subtitle]) {
        let Some(track) = on else {
            self.unplaced = Some(clean(delay)).filter(|it| *it != 0.0);
            return;
        };
        if !track.is_added() {
            self.unplaced = None;
        }
        self.set(track, delay, present);
    }

    /// `present`: all the subtitles that the film has now.
    #[must_use]
    pub fn get(&self, track: &Subtitle, present: &[Subtitle]) -> f64 {
        let key = self.key(track, present);
        key.and_then(|key| self.delays.get(&key).copied())
            .unwrap_or_default()
    }

    pub fn set(&mut self, track: &Subtitle, delay: f64, present: &[Subtitle]) {
        // It has one name from now on: that of today.
        if let Some(before) = self.key(track, present) {
            self.delays.remove(&before);
        }
        let delay = clean(delay);
        if delay == 0.0 {
            return;
        }
        while self.delays.len() >= LIMIT {
            let is_gone = |name: &&String| !present.iter().any(|it| it.name() == **name);
            let mut names = self.delays.keys();
            let out = names.find(is_gone).or_else(|| self.delays.keys().next());
            let Some(out) = out.cloned() else { break };
            self.delays.remove(&out);
        }
        self.delays.insert(track.name(), delay);
    }

    /// A subtitle is on. True when it got the delay that an older player has left for it, which is
    /// then to be written down. A file that was added now is not the one that it was left for.
    pub fn turned_on(&mut self, track: &Subtitle, present: &[Subtitle]) -> bool {
        if track.is_added() {
            return false;
        }
        let Some(delay) = self.unplaced.take() else {
            return false;
        };
        self.set(track, delay, present);
        true
    }

    /// Under which name the delay of this track is kept.
    fn key(&self, track: &Subtitle, present: &[Subtitle]) -> Option<String> {
        let name = track.name();
        if self.delays.contains_key(&name) {
            return Some(name);
        }
        let like = likeness(&name)?;
        let is_like = |other: &str| likeness(other) == Some(like);
        let twins = present.iter().filter(|it| is_like(&it.name())).count();
        let mut kept = self.delays.keys().filter(|it| is_like(it));
        let only = kept.next().filter(|_| kept.next().is_none())?;
        (twins <= 1).then(|| only.clone())
    }
}

fn clean(delay: f64) -> f64 {
    if delay.is_finite() { delay } else { 0.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(index: i32, language: &str, rank: u8) -> Subtitle {
        Subtitle::Server {
            index,
            language: language.to_owned(),
            rank,
        }
    }

    fn inside(at: usize, language: &str) -> Subtitle {
        Subtitle::Inside {
            at,
            language: Some(language.to_owned()),
            rank: 0,
        }
    }

    fn of_before(delay: f64) -> Stored {
        Stored {
            delay,
            ..Stored::default()
        }
    }

    #[test]
    fn each_subtitle_has_its_own_delay_and_gets_it_back() {
        let film = [server(3, "eng", 0), server(4, "eng", 1), inside(0, "eng")];
        let mut delays = SubtitleDelays::default();
        delays.set(&film[0], -2.0, &film);
        assert_eq!(delays.get(&film[1], &film), 0.0);
        assert_eq!(delays.get(&film[2], &film), 0.0);
        delays.set(&film[1], 0.5, &film);
        let stored = delays.to_stored(Some(&film[1]), &film);
        assert_eq!(stored.delay, 0.5, "what an older player reads");
        let again = SubtitleDelays::from_stored(stored, &WasOn::Unknown, &film);
        assert_eq!(again, delays);
        assert_eq!(again.get(&film[0], &film), -2.0);
        assert_eq!(again.get(&film[1], &film), 0.5);
        delays.set(&film[1], 0.0, &film);
        assert_eq!(delays.get(&film[1], &film), 0.0);
        assert_eq!(
            delays.get(&film[0], &film),
            -2.0,
            "Reset is for the one that is on"
        );
    }

    #[test]
    fn a_file_that_the_server_counts_anew_keeps_its_delay() {
        let before = [server(3, "eng", 0), server(4, "eng", 1)];
        let mut delays = SubtitleDelays::default();
        delays.set(&before[0], 1.5, &before);
        // One was added before them: the number of the full text is now that of another language.
        let now = [
            server(3, "heb", 0),
            server(4, "eng", 0),
            server(5, "eng", 1),
        ];
        assert_eq!(delays.get(&now[0], &now), 0.0);
        assert_eq!(delays.get(&now[1], &now), 1.5);
        assert_eq!(delays.get(&now[2], &now), 0.0, "not the full text");
        delays.set(&now[1], 2.0, &now);
        assert_eq!(delays.get(&now[1], &now), 2.0);
        assert_eq!(delays.to_stored(None, &now).delays.unwrap().len(), 1);
    }

    #[test]
    fn a_delay_goes_to_nobody_when_it_is_not_clear_whose_it_is() {
        let before = [server(3, "eng", 0)];
        let mut delays = SubtitleDelays::default();
        delays.set(&before[0], 1.5, &before);
        let twins = [server(5, "eng", 0), server(6, "eng", 0)];
        assert_eq!(delays.get(&twins[0], &twins), 0.0);
        assert_eq!(delays.get(&twins[1], &twins), 0.0);
        let own = [inside(3, "eng")];
        assert_eq!(
            delays.get(&own[0], &own),
            0.0,
            "a track of the film is no file"
        );
        let files = [Subtitle::Kept("a".into()), Subtitle::Kept("b".into())];
        delays.set(&files[0], 3.0, &files);
        assert_eq!(delays.get(&files[1], &files[1..]), 0.0);
    }

    #[test]
    fn a_delay_of_before_goes_to_the_subtitle_that_was_on_and_to_no_other() {
        let film = [server(3, "eng", 0), server(4, "rus", 0)];
        let on = WasOn::Track(film[1].clone());
        let mut delays = SubtitleDelays::from_stored(of_before(-1.0), &on, &film);
        assert!(!delays.turned_on(&film[0], &film));
        assert_eq!(delays.get(&film[0], &film), 0.0);
        assert_eq!(delays.get(&film[1], &film), -1.0);

        let gone = SubtitleDelays::from_stored(of_before(-1.0), &WasOn::Gone, &film);
        assert_eq!(gone, SubtitleDelays::default());
    }

    #[test]
    fn a_delay_of_before_with_nothing_on_waits_for_the_first_subtitle() {
        let film = [server(3, "eng", 0), server(4, "rus", 0)];
        let delays = SubtitleDelays::from_stored(of_before(-1.0), &WasOn::Unknown, &film);
        assert_eq!(delays.to_stored(None, &film).delay, -1.0, "it still waits");
        let stored = delays.to_stored(None, &film);
        let mut delays = SubtitleDelays::from_stored(stored, &WasOn::Unknown, &film);
        assert!(delays.turned_on(&film[0], &film));
        assert!(!delays.turned_on(&film[1], &film));
        assert_eq!(delays.get(&film[0], &film), -1.0);
        assert_eq!(delays.get(&film[1], &film), 0.0);
        let empty = SubtitleDelays::from_stored(of_before(0.0), &WasOn::Unknown, &film);
        assert_eq!(empty, SubtitleDelays::default());
    }

    #[test]
    fn what_an_older_player_has_written_since_is_believed() {
        let film = [server(3, "eng", 0), server(4, "rus", 0)];
        let mut delays = SubtitleDelays::default();
        delays.set(&film[0], 1.0, &film);
        delays.set(&film[1], 2.0, &film);
        let mut stored = delays.to_stored(Some(&film[0]), &film);
        stored.delay = 0.0; // Reset there, and what it does not know stays
        let on = WasOn::Track(film[0].clone());
        let after = SubtitleDelays::from_stored(stored.clone(), &on, &film);
        assert_eq!(after.get(&film[0], &film), 0.0);
        assert_eq!(after.get(&film[1], &film), 2.0);
        // It chose another one and left the delay: that is still the one of the first.
        stored.delay = 1.0;
        let on = WasOn::Track(film[1].clone());
        let after = SubtitleDelays::from_stored(stored, &on, &film);
        assert_eq!(after, delays);
    }

    #[test]
    fn the_delays_of_what_is_gone_make_room_first() {
        let film = [Subtitle::Beside("a.srt".into())];
        let mut delays = SubtitleDelays::default();
        delays.set(&film[0], 1.0, &film);
        for at in 0..40 {
            delays.set(
                &inside(at, "eng"),
                1.0,
                &[film[0].clone(), inside(at, "eng"), inside(99, "eng")],
            );
        }
        assert_eq!(delays.delays.len(), LIMIT);
        assert_eq!(delays.get(&film[0], &film), 1.0);
    }

    #[test]
    fn a_language_with_a_colon_and_a_number_that_is_none_do_no_harm() {
        let film = [server(3, "x:y", 0), server(4, "y", 0)];
        let mut delays = SubtitleDelays::default();
        delays.set(&film[0], 1.0, &film);
        assert_eq!(delays.get(&film[1], &film), 0.0);
        delays.set(&film[0], f64::NAN, &film);
        assert_eq!(delays, SubtitleDelays::default());
    }
}
