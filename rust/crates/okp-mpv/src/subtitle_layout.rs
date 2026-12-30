//! The layout of the subtitle lines, set before libmpv chooses the tracks of a film.
//!
//! With libmpv 0.36 a change while a film plays builds the track on the screen anew, and the lines
//! that have begun are gone (#1809). In the hook the tracks are known and none is on yet.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use okp_core::subtitle_sidecars::same_language;

use crate::player::{MpvError, RawReader, SubtitleLayout, Track, TrackKind};

/// The layout that the engine has. The session and the hook both change it, on two threads.
#[derive(Clone)]
pub(crate) struct LayoutRecord(Arc<Mutex<SubtitleLayout>>);

impl Default for LayoutRecord {
    /// What every engine begins with.
    fn default() -> Self {
        Self(Arc::new(Mutex::new(SubtitleLayout::FollowText)))
    }
}

impl LayoutRecord {
    fn lock(&self) -> MutexGuard<'_, SubtitleLayout> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn now(&self) -> SubtitleLayout {
        *self.lock()
    }

    /// A layout that the engine refused is not recorded, so that the next look tries again.
    pub(crate) fn set(
        &self,
        layout: SubtitleLayout,
        send: impl FnOnce(SubtitleLayout) -> Result<(), MpvError>,
    ) -> Result<(), MpvError> {
        let mut now = self.lock();
        send(layout)?;
        *now = layout;
        Ok(())
    }
}

/// Runs in the hook, on the thread of the event pump. Whatever cannot be read leaves the layout as
/// it is, and the session changes it later, when it sees the tracks. `offered`: files that do not
/// come on by themselves.
pub(crate) fn prepare(reader: &RawReader, record: &LayoutRecord, offered: &[PathBuf]) {
    let Ok(tracks) = reader.tracks() else { return };
    if !tracks.iter().any(|it| it.kind == TrackKind::Subtitle) {
        return;
    }
    let option = |name: &str| reader.get_string(name).ok().flatten().unwrap_or_default();
    let now = record.now();
    let wanted = fitting(
        &tracks,
        &option("options/sid"),
        &option("options/secondary-sid"),
        &option("options/slang"),
        now,
        offered,
    );
    if let Some(layout) = wanted.filter(|layout| *layout != now)
        && let Err(error) = record.set(layout, |layout| reader.set_subtitle_layout(layout))
    {
        eprintln!("[okp-mpv] could not prepare the subtitle layout: {error}");
    }
}

/// The layout for the tracks that libmpv is about to choose. None: leave it.
fn fitting(
    tracks: &[Track],
    first: &str,
    second: &str,
    languages: &str,
    now: SubtitleLayout,
    offered: &[PathBuf],
) -> Option<SubtitleLayout> {
    let named = |id: &str| {
        let id = id.parse::<i64>().ok()?;
        let mut tracks = tracks.iter();
        tracks.find(|it| it.kind == TrackKind::Subtitle && it.id == id)
    };
    let first = match first {
        "auto" => by_itself(tracks, languages, offered),
        id => named(id),
    };
    let mut layout = None;
    for track in first.into_iter().chain(named(second)) {
        let codec = track.codec.as_deref()?;
        if ["ass", "ssa"]
            .iter()
            .any(|own| codec.eq_ignore_ascii_case(own))
        {
            return Some(SubtitleLayout::KeepAuthored);
        }
        layout = Some(SubtitleLayout::FollowText);
        // This file may be typed for the left like the one before. The session reads it.
        if track.external && now == SubtitleLayout::FromTheLeft {
            layout = Some(now);
        }
    }
    layout
}

/// The subtitle that libmpv turns on when nobody has named one, in the order of its
/// `select_default_track`. A wrong guess costs what no guess costs: the layout changes later.
fn by_itself<'a>(tracks: &'a [Track], languages: &str, offered: &[PathBuf]) -> Option<&'a Track> {
    let languages: Vec<_> = languages
        .split(',')
        .map(str::trim)
        .filter(|it| !it.is_empty())
        .collect();
    let place = |track: &Track| {
        let own = track.lang.as_deref()?;
        let at = languages.iter().position(|it| same_language(it, own))?;
        // `pt-BR` goes before `pt-PT` for a viewer who asks for it.
        Some((at, !languages[at].eq_ignore_ascii_case(own)))
    };
    let comes_on = |track: &Track| {
        let file = track.external_filename.as_deref().map(Path::new);
        track.external && !offered.iter().any(|it| Some(it.as_path()) == file)
    };
    tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Subtitle)
        .min_by_key(|track| {
            (
                !comes_on(track),
                place(track).unwrap_or((usize::MAX, true)),
                track.forced,
                !track.default,
                track.id,
            )
        })
        .filter(|track| comes_on(track) || track.default || place(track).is_some())
}

#[cfg(test)]
mod tests {
    use super::SubtitleLayout::{FollowText, FromTheLeft, KeepAuthored};
    use super::*;

    fn track(id: i64, codec: &str, lang: &str) -> Track {
        Track {
            id,
            kind: TrackKind::Subtitle,
            codec: Some(codec.to_owned()).filter(|it| !it.is_empty()),
            lang: Some(lang.to_owned()).filter(|it| !it.is_empty()),
            selected: false,
            external: false,
            external_filename: None,
            default: false,
            forced: false,
            hearing_impaired: false,
            visual_impaired: false,
            title: None,
            audio_channels: None,
        }
    }

    fn default(track: Track) -> Track {
        Track {
            default: true,
            ..track
        }
    }

    #[test]
    fn the_layout_fits_the_track_that_libmpv_is_about_to_turn_on() {
        let ass = |id| track(id, "ass", "eng");
        let srt = |id| track(id, "subrip", "rus");
        let file = |track: Track| Track {
            external: true,
            ..track
        };
        let forced = |track: Track| Track {
            forced: true,
            ..track
        };
        let offered = [PathBuf::from("/films/Subs/English.srt")];
        let beside = |track: Track| Track {
            external_filename: Some("/films/Subs/English.srt".to_owned()),
            ..file(track)
        };
        let of = |id, codec, lang| track(id, codec, lang);
        let sound = Track {
            kind: TrackKind::Audio,
            ..default(track(1, "ass", "eng"))
        };
        for (case, tracks, options, now, expected) in [
            (
                "an ASS inside",
                vec![default(ass(1))],
                ["auto", "no", ""],
                FollowText,
                Some(KeepAuthored),
            ),
            (
                "a text inside",
                vec![default(srt(1))],
                ["auto", "no", ""],
                KeepAuthored,
                Some(FollowText),
            ),
            (
                "SSA",
                vec![default(track(1, "SSA", ""))],
                ["auto", "no", ""],
                FollowText,
                Some(KeepAuthored),
            ),
            (
                "none is marked",
                vec![ass(1)],
                ["auto", "no", ""],
                FollowText,
                None,
            ),
            (
                "no subtitles",
                vec![sound.clone()],
                ["auto", "no", ""],
                KeepAuthored,
                None,
            ),
            ("no tracks", vec![], ["auto", "no", ""], KeepAuthored, None),
            (
                "the codec is not known",
                vec![default(track(1, "", ""))],
                ["auto", "no", ""],
                KeepAuthored,
                None,
            ),
            (
                "off",
                vec![default(ass(1))],
                ["no", "no", ""],
                FollowText,
                None,
            ),
            (
                "a number",
                vec![default(ass(1)), srt(2)],
                ["2", "no", ""],
                KeepAuthored,
                Some(FollowText),
            ),
            (
                "a number nobody has",
                vec![default(ass(1))],
                ["7", "no", ""],
                FollowText,
                None,
            ),
            (
                "the default one of two",
                vec![srt(1), default(ass(2))],
                ["auto", "no", ""],
                FollowText,
                Some(KeepAuthored),
            ),
            (
                "the language first",
                vec![default(ass(1)), srt(2)],
                ["auto", "no", "ru,en"],
                KeepAuthored,
                Some(FollowText),
            ),
            (
                "not the forced one",
                vec![forced(default(ass(1))), default(srt(2))],
                ["auto", "no", ""],
                KeepAuthored,
                Some(FollowText),
            ),
            (
                "a file beside the film",
                vec![default(ass(1)), file(srt(2))],
                ["auto", "no", ""],
                KeepAuthored,
                Some(FollowText),
            ),
            (
                "a file that is only offered",
                vec![default(ass(1)), beside(srt(2))],
                ["auto", "no", ""],
                FollowText,
                Some(KeepAuthored),
            ),
            (
                "only a file that is offered",
                vec![beside(srt(1))],
                ["auto", "no", ""],
                KeepAuthored,
                None,
            ),
            (
                "the Portuguese that was asked for",
                vec![of(1, "ass", "pt-PT"), of(2, "subrip", "pt-BR")],
                ["auto", "no", "pt-BR"],
                KeepAuthored,
                Some(FollowText),
            ),
            (
                "an ASS as the second one",
                vec![default(srt(1)), ass(2)],
                ["auto", "2", ""],
                FollowText,
                Some(KeepAuthored),
            ),
            (
                "a file after one for the left",
                vec![file(srt(1))],
                ["auto", "no", ""],
                FromTheLeft,
                Some(FromTheLeft),
            ),
            (
                "a text inside after one for the left",
                vec![default(srt(1))],
                ["auto", "no", ""],
                FromTheLeft,
                Some(FollowText),
            ),
        ] {
            let [first, second, languages] = options;
            let found = fitting(&tracks, first, second, languages, now, &offered);
            assert_eq!(found, expected, "{case}");
        }
    }

    #[test]
    fn a_layout_that_the_engine_refused_is_not_recorded() {
        let record = LayoutRecord::default();
        let refused = record.set(KeepAuthored, |_| Err(MpvError::NullHandle));
        assert!(refused.is_err());
        assert_eq!(record.now(), FollowText);
        record.set(KeepAuthored, |_| Ok(())).unwrap();
        assert_eq!(record.clone().now(), KeepAuthored);
    }
}
