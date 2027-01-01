//! The sounds and the subtitles of what plays, for a list outside the player: on a phone, or in
//! the menu of an Apple TV.
//!
//! A track is named by what it is and by the film it belongs to. So a command that comes late
//! finds nothing in the next film, and no number of a server and no address leaves the player.
use crate::sha256sums::sha256_hex;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// 16 hex digits outside. The same track of the same film has the same one each time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TrackId(u64);

impl TrackId {
    /// `film` tells one film, and one file of it, from every other. `track` tells its tracks apart;
    /// "Off" is one of them.
    #[must_use]
    pub fn of(film: &str, track: &str) -> Self {
        let digest = sha256_hex(format!("{}:{film}{track}", film.len()).as_bytes());
        Self(u64::from_str_radix(&digest[..16], 16).unwrap_or_default())
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let is_plain = text.len() == 16 && text.bytes().all(|b| b.is_ascii_hexdigit());
        let id = u64::from_str_radix(text, 16).ok()?;
        is_plain.then_some(Self(id))
    }
}

impl std::fmt::Display for TrackId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:016x}", self.0)
    }
}

impl Serialize for TrackId {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        to.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for TrackId {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        let text = String::deserialize(from)?;
        Self::parse(&text).ok_or_else(|| serde::de::Error::custom("not a track"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayingTrack {
    pub id: TrackId,
    /// What the viewer reads: the language and the title.
    pub name: String,
}

/// Every list is complete and says what is on, not what was asked for.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlayingTracks {
    pub audio: Vec<PlayingTrack>,
    /// "Off" is the first one. Empty when there is nothing to choose.
    pub subtitles: Vec<PlayingTrack>,
    pub audio_on: Option<TrackId>,
    pub subtitles_on: Option<TrackId>,
    /// Chosen, and not on yet.
    pub pending: Option<TrackId>,
    /// One sentence about subtitles that are not in the list.
    pub note: Option<String>,
    /// One sentence for a while after a choice that did not work.
    pub problem: Option<String>,
}

impl PlayingTracks {
    #[must_use]
    pub fn has(&self, id: TrackId) -> bool {
        let mut all = self.audio.iter().chain(&self.subtitles);
        all.any(|track| track.id == id)
    }

    /// Whether the player has taken the choice, done it or given it up.
    #[must_use]
    pub fn answers(&self, id: TrackId) -> bool {
        [self.audio_on, self.subtitles_on, self.pending].contains(&Some(id))
            || self.problem.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_track_of_one_film_is_no_track_of_another() {
        let id = TrackId::of("film", "audio 1");
        assert_eq!(id, TrackId::of("film", "audio 1"));
        for (film, track) in [
            ("film", "audio 2"),
            ("other", "audio 1"),
            ("filma", "udio 1"),
        ] {
            assert_ne!(id, TrackId::of(film, track));
        }
        let text = serde_json::to_string(&id).unwrap();
        assert_eq!(text.len(), 18);
        assert_eq!(serde_json::from_str::<TrackId>(&text).unwrap(), id);
        for wrong in [
            "",
            "1",
            "+123456789abcdef",
            "0123456789abcdef0",
            "okpjellyfin",
        ] {
            assert_eq!(TrackId::parse(wrong), None, "{wrong}");
        }
    }
}
