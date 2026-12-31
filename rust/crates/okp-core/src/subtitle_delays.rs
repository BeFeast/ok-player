//! The delay of each subtitle of one film (#1880).
//!
//! A track is known by what it is. Its number in the player says nothing at the next opening, and
//! the server counts its files anew when one is added or goes. So a number is believed only while
//! the film has the same tracks of that language and kind as when the delay was given. For that the
//! others are written down too, with 0. Where there was one and is one, it is the same one, whatever
//! its number. In any other case the delay goes to nobody: one on the wrong text is worse than none.
//!
//! Players from before this have one delay for the film, and still read and write that one. It is
//! kept beside the others, with the name of the subtitle it is of. When the two do not agree, such
//! a player has written it since.

use std::collections::{BTreeMap, BTreeSet};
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

impl Stored {
    /// An older player has written `delay` since. It does not touch the others.
    #[must_use]
    pub fn is_of_older_player(&self) -> bool {
        let delay = clean(self.delay);
        let Some(of) = &self.delay_of else {
            return self.delays.is_none() && delay != 0.0;
        };
        let own = self.delays.as_ref().and_then(|it| it.get(of));
        // JSON gives a number back but for its last bit.
        (own.copied().unwrap_or_default() - delay).abs() >= 1e-6
    }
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

/// One delay before and after what the viewer did. None: it is not written down.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Moved {
    pub before: Option<f64>,
    pub now: Option<f64>,
    /// The viewer moved this one. Otherwise it only stands beside that, as one of the same kind.
    pub is_own: bool,
}

/// Whether two names are of one language and kind.
pub(crate) fn is_alike(one: &str, other: &str) -> bool {
    one == other || likeness(one).is_some() && likeness(one) == likeness(other)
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
        let is_of_older = stored.is_of_older_player();
        let waits = stored.delay_of.is_none() && delay != 0.0;
        let delays = stored.delays.unwrap_or_default().into_iter();
        let mut all = Self {
            delays: delays.filter(|it| it.1.is_finite()).collect(),
            unplaced: (waits && !is_of_older).then_some(delay),
        };
        if is_of_older {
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

    /// What was changed since `before`, when the viewer moved `own`.
    #[must_use]
    pub fn since(
        &self,
        before: &BTreeMap<String, f64>,
        own: Option<&Subtitle>,
    ) -> BTreeMap<String, Moved> {
        let own = own.map(Subtitle::name);
        let names = before.keys().chain(self.delays.keys());
        let moved = names.map(|name| {
            let moved = Moved {
                before: before.get(name).copied(),
                now: self.delays.get(name).copied(),
                is_own: own.as_ref() == Some(name),
            };
            (name.clone(), moved)
        });
        moved.filter(|(_, it)| it.before != it.now).collect()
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
        let (name, delay) = (track.name(), clean(delay));
        let (known, now) = self.alike(&name, present);
        // The names of before say nothing any more, unless they are those of today.
        if known != now {
            self.delays.retain(|it, _| !known.contains(it));
        }
        // Half of a kind would say nothing, so one that is larger than the limit is not kept at all.
        if now.len() == 1 && delay == 0.0 || now.len() > LIMIT {
            self.delays.remove(&name);
            return;
        }
        self.make_room(&now, present);
        for name in now {
            self.delays.entry(name).or_insert(0.0);
        }
        self.delays.insert(name, delay);
    }

    /// Those of a kind go together: what is left of them would say nothing.
    fn make_room(&mut self, comes: &BTreeSet<String>, present: &[Subtitle]) {
        let new = comes.iter().filter(|it| !self.delays.contains_key(*it));
        let new = new.count();
        while self.delays.len() + new > LIMIT {
            let is_gone = |name: &&String| !present.iter().any(|it| it.name() == **name);
            let others = || self.delays.keys().filter(|it| !comes.contains(*it));
            let out = others().find(is_gone).or_else(|| others().next());
            let Some(out) = out.cloned() else { break };
            self.delays.retain(|it, _| !is_alike(it, &out));
        }
    }

    /// The names of the tracks like this one, itself among them: those that are written down, and
    /// those that the film has now. A file is like no other.
    fn alike(&self, name: &str, present: &[Subtitle]) -> (BTreeSet<String>, BTreeSet<String>) {
        let is_like = |other: &String| is_alike(name, other);
        let known = self.delays.keys().filter(|it| is_like(it)).cloned();
        let now = present.iter().map(Subtitle::name).filter(is_like);
        (known.collect(), now.chain([name.to_owned()]).collect())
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
        let (known, now) = self.alike(&name, present);
        if known == now {
            return Some(name);
        }
        (known.len() == 1 && now.len() == 1)
            .then(|| known.into_iter().next())
            .flatten()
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
            let language = format!("l{at}");
            let track = inside(at, &language);
            delays.set(&track, 1.0, &[film[0].clone(), track.clone()]);
        }
        assert_eq!(delays.delays.len(), LIMIT);
        assert_eq!(delays.get(&film[0], &film), 1.0);
    }

    #[test]
    fn a_delay_of_a_twin_that_is_gone_goes_to_nobody() {
        let film = [server(3, "eng", 0), server(4, "eng", 0)];
        for reset in [false, true] {
            let mut delays = SubtitleDelays::default();
            if reset {
                delays.set(&film[0], 1.0, &film);
            }
            delays.set(&film[1], 2.0, &film);
            if reset {
                delays.set(&film[0], 0.0, &film);
            }
            assert_eq!(delays.get(&film[0], &film), 0.0);
            assert_eq!(delays.get(&film[1], &film), 2.0);
            // Either of them can be the one that is left.
            let stored = delays.to_stored(Some(&film[0]), &film);
            let left = &film[..1];
            let mut delays = SubtitleDelays::from_stored(stored, &WasOn::Unknown, left);
            assert_eq!(delays.get(&film[0], left), 0.0, "{reset}");
            delays.set(&film[0], 0.5, left);
            assert_eq!(delays.get(&film[0], left), 0.5);
            assert_eq!(delays.by_name().len(), 1);
        }
        // One more, and the numbers of the others are not known to be the same.
        let mut delays = SubtitleDelays::default();
        delays.set(&film[1], 2.0, &film);
        let more = [film[0].clone(), film[1].clone(), server(5, "eng", 0)];
        assert_eq!(delays.get(&film[1], &more), 0.0);
        delays.set(&film[1], 0.0, &film);
        assert_eq!(delays.get(&film[1], &film), 0.0);
    }

    #[test]
    fn at_the_limit_a_known_one_is_moved_and_no_other_goes() {
        let film: Vec<_> = (0..LIMIT as i32 / 2)
            .flat_map(|it| [it, it + 100].map(|index| server(index, &format!("l{it}"), 0)))
            .collect();
        let mut delays = SubtitleDelays::default();
        for (track, delay) in film.iter().zip(1..) {
            delays.set(track, f64::from(delay), &film);
        }
        assert_eq!(delays.by_name().len(), LIMIT);
        for delay in [50.0, 0.0] {
            delays.set(&film[LIMIT - 1], delay, &film);
            for (track, delay) in film[..LIMIT - 1].iter().zip(1..) {
                assert_eq!(delays.get(track, &film), f64::from(delay));
            }
            assert_eq!(delays.get(&film[LIMIT - 1], &film), delay);
        }
        // A kind that does not fit is not kept, not even in part.
        let many: Vec<_> = (0..=LIMIT as i32).map(|it| server(it, "all", 0)).collect();
        let mut full = delays.clone();
        full.set(&many[0], 1.0, &many);
        assert_eq!(full, delays);
        // One more takes the place of a pair and not of half of one.
        let mut more = film.clone();
        more.push(server(500, "new", 0));
        delays.set(&more[LIMIT], 1.0, &more);
        assert_eq!(delays.by_name().len(), LIMIT - 1);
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
