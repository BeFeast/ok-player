//! The tracks the viewer picked by hand, along the queue they picked them in (#1648).
//!
//! A track number belongs to one file: libmpv starts each file with its own choice, and History
//! gives a file back what it had. A track that was picked by hand is a wish for the series: it
//! goes on to each later entry of the queue that has the same tracks and that History does not
//! know yet. An entry that is not like that plays with its own, and the wish stands for the ones
//! behind it. Subtitles that were turned off stay off whatever tracks the entry has.
//!
//! A queue that begins with a file History knows goes on where the viewer stopped, so what the
//! file has there is the wish too. An entry further on that History knows keeps its tracks to
//! itself.
//!
//! What was picked in a private session goes no further than the queue of that session.

use crate::player::{TrackInfo, TrackKind};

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
        })
        .collect();
    layout.sort_by_key(|track| (track.kind == TrackKind::Subtitle, track.id));
    layout
}

impl PickedTracks {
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

#[derive(Debug, Default)]
pub struct HandPickedTracks {
    /// A file of this queue has loaded.
    begun: bool,
    /// The tracks that the open file had when it loaded, before anything was added to it.
    open: Option<Vec<Track>>,
    /// Those of the file the picks were made in.
    picked_in: Vec<Track>,
    picks: PickedTracks,
    /// One of them was made in a private session, or in a queue of one.
    private: bool,
}

impl HandPickedTracks {
    /// Another file opens. `same_queue`: it is an entry of the queue that was open, or the file
    /// that was open once more. `private`: it opens in a private session, or in a queue of one.
    pub fn opening(&mut self, same_queue: bool, private: bool) {
        self.open = None;
        if !same_queue || self.private && !private {
            *self = Self::default();
        }
    }

    /// The media was closed.
    pub fn closed(&mut self) {
        *self = Self::default();
    }

    /// The file has loaded with `tracks`. `known` is what History has for it, when it has an entry:
    /// then the file has its own choices, or none. Returns what it gets of the picks.
    pub fn loaded(&mut self, tracks: &[TrackInfo], known: Option<PickedTracks>) -> PickedTracks {
        let open = layout(tracks);
        let begins = !std::mem::replace(&mut self.begun, true);
        let gets = match known {
            Some(own) => {
                if begins {
                    self.picks = own.there_in(&open);
                    self.picked_in.clone_from(&open);
                }
                PickedTracks::default()
            }
            None if open.is_empty() => PickedTracks::default(),
            None if open == self.picked_in => self.picks,
            None if open.iter().any(|track| track.kind == TrackKind::Subtitle) => self.picks.off(),
            None => PickedTracks::default(),
        };
        self.open = Some(open);
        gets
    }

    /// The viewer picked track `id`, or turned `slot` off. A track that was added to the file
    /// after it had loaded is of that file only.
    pub fn picked(&mut self, slot: TrackSlot, id: Option<i64>, private: bool) {
        let Some(open) = &self.open else {
            return;
        };
        if *open != self.picked_in {
            self.picked_in.clone_from(open);
            self.picks = self.picks.off();
            self.private &= self.picks != PickedTracks::default();
        }
        let kind = match slot {
            TrackSlot::Audio => TrackKind::Audio,
            TrackSlot::Subtitle | TrackSlot::SecondarySubtitle => TrackKind::Subtitle,
        };
        let is_there = |id: i64| {
            open.iter()
                .any(|track| track.kind == kind && track.id == id)
        };
        let pick = id.is_none_or(is_there).then_some(id);
        match slot {
            TrackSlot::Audio => self.picks.audio = pick,
            TrackSlot::Subtitle => {
                self.picks.subtitle = pick;
                // One track is not both.
                if id.is_some() && self.picks.secondary_subtitle == Some(id) {
                    self.picks.secondary_subtitle = None;
                }
            }
            TrackSlot::SecondarySubtitle => self.picks.secondary_subtitle = pick,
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
            title: Some(title.to_owned()),
            lang: Some(lang.to_owned()),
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
        picked.opening(false, private);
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

    #[test]
    fn what_was_picked_goes_on_along_the_queue_past_an_entry_with_its_own() {
        let (mut picked, all) = all_picked(false);
        picked.opening(true, false);
        assert_eq!(picked.loaded(&episode(2), None), all);
        picked.opening(true, false);
        assert_eq!(picked.loaded(&episode(3), KNOWN), PickedTracks::default());
        let mut other = episode(4);
        other.pop();
        picked.opening(true, false);
        assert_eq!(picked.loaded(&other, None), PickedTracks::default());
        picked.opening(true, false);
        assert_eq!(picked.loaded(&episode(5), None), all);
    }

    #[test]
    fn a_change_of_the_tracks_keeps_the_picks_to_themselves() {
        type Change = fn(&mut Vec<TrackInfo>);
        let changes: [Change; 5] = [
            |tracks| tracks[1].lang = Some("uk".to_owned()),
            |tracks| tracks[1].title = Some("Commentary".to_owned()),
            |tracks| tracks[3].external = false,
            |tracks| tracks.push(track(TrackKind::Audio, 3, "de", "Stereo")),
            |tracks| tracks.clear(),
        ];
        for change in changes {
            let (mut picked, _) = all_picked(false);
            let mut tracks = episode(2);
            change(&mut tracks);
            picked.opening(true, false);
            assert_eq!(picked.loaded(&tracks, None), PickedTracks::default());
        }
    }

    #[test]
    fn a_track_that_is_turned_off_stays_off_and_an_untouched_one_is_the_files_own() {
        let mut picked = HandPickedTracks::default();
        picked.opening(false, false);
        picked.loaded(&episode(1), None);
        picked.picked(TrackSlot::Subtitle, None, false);
        picked.opening(true, false);
        let next = picked.loaded(&episode(2), None);
        assert_eq!(next.subtitle, Some(None));
        assert_eq!((next.audio, next.secondary_subtitle), (None, None));
    }

    #[test]
    fn another_queue_or_a_closed_player_begins_without_picks() {
        let (mut picked, _) = all_picked(false);
        picked.opening(false, false);
        assert_eq!(picked.loaded(&episode(2), None), PickedTracks::default());
        let (mut picked, _) = all_picked(false);
        picked.closed();
        picked.opening(true, false);
        assert_eq!(picked.loaded(&episode(2), None), PickedTracks::default());
    }

    #[test]
    fn what_a_private_session_picked_stays_in_its_queue() {
        let (mut picked, all) = all_picked(true);
        picked.opening(true, true);
        assert_eq!(picked.loaded(&episode(2), None), all);
        picked.opening(true, false);
        assert_eq!(picked.loaded(&episode(3), None), PickedTracks::default());
        // An ordinary pick with a private one behind it does not go on either.
        let (mut picked, _) = all_picked(false);
        picked.picked(TrackSlot::Audio, None, true);
        picked.opening(true, false);
        assert_eq!(picked.loaded(&episode(2), None), PickedTracks::default());
    }

    #[test]
    fn a_track_added_to_one_file_is_of_that_file() {
        let (mut picked, mut all) = all_picked(false);
        picked.picked(TrackSlot::Subtitle, Some(3), false);
        picked.opening(true, false);
        all.subtitle = None;
        assert_eq!(picked.loaded(&episode(2), None), all);
    }

    #[test]
    fn a_second_subtitle_that_becomes_the_first_one_is_no_second_one_any_more() {
        let (mut picked, mut all) = all_picked(false);
        picked.picked(TrackSlot::Subtitle, Some(2), false);
        picked.opening(true, false);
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
        picked.opening(true, false);
        picked.loaded(&film, None);
        picked.picked(TrackSlot::Audio, Some(2), false);
        picked.opening(true, false);
        let next = picked.loaded(&film, None);
        assert_eq!((next.audio, next.subtitle), (Some(Some(2)), None));
    }

    #[test]
    fn subtitles_turned_off_stay_off_in_a_file_with_other_tracks() {
        let (mut picked, _) = all_picked(false);
        picked.picked(TrackSlot::Subtitle, None, false);
        let mut other = episode(2);
        other.remove(1);
        picked.opening(true, false);
        let off = PickedTracks {
            subtitle: Some(None),
            ..PickedTracks::default()
        };
        assert_eq!(picked.loaded(&other, None), off);
        // Also behind a pick that is of those tracks only.
        picked.picked(TrackSlot::Audio, Some(1), false);
        picked.opening(true, false);
        let next = picked.loaded(&other, None);
        assert_eq!((next.audio, next.subtitle), (Some(Some(1)), Some(None)));
        picked.opening(true, false);
        assert_eq!(picked.loaded(&episode(3), None), off);
        // A file without any has nothing to turn off, and one with its own keeps them.
        picked.opening(true, false);
        assert_eq!(
            picked.loaded(&episode(4)[..2], None),
            PickedTracks::default()
        );
        picked.opening(true, false);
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
        picked.opening(false, false);
        assert_eq!(
            picked.loaded(&episode(1), Some(own)),
            PickedTracks::default()
        );
        picked.opening(true, false);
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
        picked.opening(true, false);
        assert_eq!(
            picked.loaded(&episode(3), Some(other)),
            PickedTracks::default()
        );
        picked.opening(true, false);
        assert_eq!(picked.loaded(&episode(4), None), given);
    }
}
