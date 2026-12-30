//! The layout of the subtitle lines, set before libmpv chooses the tracks of a film.
//!
//! With libmpv 0.36 a change while a film plays builds the track on the screen anew, and the lines
//! that have begun are gone (#1809). In the hook the tracks are known and none is on yet.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use okp_core::subtitle_sidecars::same_language;

use crate::player::{MpvError, RawReader, SubtitleLayout, Track, TrackKind};

/// What a film gets of the first and of the second subtitle when it has loaded: None leaves the
/// choice of libmpv, `Some(None)` is Off.
pub type GivenSubtitles = [Option<Option<i64>>; 2];

/// One of the two places on the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubtitlePlace {
    First,
    Second,
}

/// Tells that for the tracks of the film. It runs in the hook, on the thread of the event pump, so
/// it must neither wait nor take a lock of its caller.
pub type AskGiven = Arc<dyn Fn(&[Track]) -> GivenSubtitles + Send + Sync>;

/// What was said about the load that comes next, and about the one that libmpv was asked for last.
#[derive(Default)]
struct Expected {
    next: Option<AskGiven>,
    loading: Option<(String, AskGiven)>,
}

/// The layout that the engine has. The session and the hook both change it, on two threads.
#[derive(Clone)]
pub(crate) struct LayoutRecord(Arc<Mutex<SubtitleLayout>>, Arc<Mutex<Expected>>);

impl Default for LayoutRecord {
    /// What every engine begins with.
    fn default() -> Self {
        Self(
            Arc::new(Mutex::new(SubtitleLayout::FollowText)),
            Arc::default(),
        )
    }
}

impl LayoutRecord {
    fn lock(&self) -> MutexGuard<'_, SubtitleLayout> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn expected(&self) -> MutexGuard<'_, Expected> {
        self.1.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// For the next load only. None takes back what was said.
    pub(crate) fn expect(&self, given: Option<AskGiven>) {
        self.expected().next = given;
    }

    /// libmpv is asked to load `target`. What was said goes with it, and nothing said for an earlier
    /// load is left.
    pub(crate) fn loads(&self, target: &str) {
        let mut expected = self.expected();
        expected.loading = expected.next.take().map(|given| (target.to_owned(), given));
    }

    /// The film `path` has its tracks. One that was asked for before it can still come here first: it
    /// takes nothing away from the later one, not even when both are the same film.
    fn given(&self, path: Option<&str>, tracks: &[Track]) -> GivenSubtitles {
        let expected = self.expected();
        let loading = expected.loading.as_ref();
        let asked = loading.filter(|(target, _)| Some(target.as_str()) == path);
        let asked = asked.map(|(_, given)| Arc::clone(given));
        drop(expected);
        asked.map_or([None, None], |given| given(tracks))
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

/// Where the languages of the system stand in the choice of libmpv. They are not known here.
#[derive(Clone, Copy, PartialEq, Eq)]
enum System {
    /// They have no say.
    Out,
    /// They count more than what a film marks as its default.
    BeforeDefault,
    /// They only choose among tracks that the film marks alike.
    AfterDefault,
}

struct Languages<'a> {
    /// In the order of the wish.
    named: Vec<&'a str>,
    system: System,
}

impl<'a> Languages<'a> {
    /// `slang` as the engine has it: empty, unless a language was chosen or an mpv.conf sets it.
    /// `matches_system`: the option `subs-match-os-language`, which libmpv 0.36 does not have. There
    /// the word `auto` stands for the languages of the system, or for none: that depends on the build.
    fn of(slang: &'a str, matches_system: bool) -> Self {
        let words = slang.split(',').map(str::trim).filter(|it| !it.is_empty());
        let mut named: Vec<_> = words.collect();
        let mut system = System::Out;
        if let Some(at) = named.iter().position(|it| *it == "auto") {
            named.truncate(at);
            system = System::BeforeDefault;
        } else if named.is_empty() && matches_system {
            system = System::AfterDefault;
        }
        Self { named, system }
    }
}

/// Runs in the hook, on the thread of the event pump. Whatever cannot be read leaves the layout as
/// it is, and the session changes it later, when it sees the tracks. `offered`: files that do not
/// come on by themselves.
pub(crate) fn prepare(reader: &RawReader, record: &LayoutRecord, offered: &[PathBuf]) {
    let Ok(tracks) = reader.tracks() else { return };
    let given = record.given(reader.path().as_deref(), &tracks);
    if !tracks.iter().any(|it| it.kind == TrackKind::Subtitle) {
        return;
    }
    let option = |name: &str| reader.get_string(name).ok().flatten().unwrap_or_default();
    let now = record.now();
    let [first, second] = given;
    let slot = |given: Option<Option<i64>>, name: &str| match given {
        Some(Some(id)) => id.to_string(),
        Some(None) => "no".to_owned(),
        None => option(name),
    };
    let wanted = fitting(
        &tracks,
        &slot(first, "options/sid"),
        &slot(second, "options/secondary-sid"),
        &Languages::of(
            &option("options/slang"),
            option("options/subs-match-os-language") == "yes",
        ),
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
    languages: &Languages,
    now: SubtitleLayout,
    offered: &[PathBuf],
) -> Option<SubtitleLayout> {
    let named = |id: &str| {
        let id = id.parse::<i64>().ok()?;
        let mut tracks = tracks.iter();
        tracks.find(|it| it.kind == TrackKind::Subtitle && it.id == id)
    };
    let own = |track: &Track| {
        let codec = track.codec.as_deref()?;
        let styled = |own: &&str| codec.eq_ignore_ascii_case(own);
        Some(if ["ass", "ssa"].iter().any(styled) {
            SubtitleLayout::KeepAuthored
        } else if track.external && now == SubtitleLayout::FromTheLeft {
            // This file may be typed for the left like the one before. The session reads it.
            now
        } else {
            SubtitleLayout::FollowText
        })
    };
    let second = named(second).map(own);
    if second == Some(Some(SubtitleLayout::KeepAuthored)) {
        return second?;
    }
    let first = match first {
        "auto" => can_come_on(tracks, languages, offered),
        id => named(id).into_iter().collect(),
    };
    let mut first = first.into_iter().map(own);
    let Some(layout) = first.next() else {
        return second?;
    };
    if first.any(|it| it != layout) {
        return None;
    }
    match second {
        Some(second) if layout != Some(SubtitleLayout::KeepAuthored) => layout.and(second),
        _ => layout,
    }
}

/// The subtitles of which libmpv turns one on when nobody has named one, or none. This follows
/// `select_default_track` as far as its versions agree and as the tracks tell. Where they do not,
/// there are more: the layout is set before only if it fits them all, and later otherwise.
fn can_come_on<'a>(
    tracks: &'a [Track],
    languages: &Languages,
    offered: &[PathBuf],
) -> Vec<&'a Track> {
    let of_kind = tracks.iter().filter(|it| it.kind == TrackKind::Subtitle);
    // Which forced one comes on depends on the sound, and that is chosen at the same time.
    let (forced, usual): (Vec<_>, Vec<_>) = of_kind.partition(|track| track.forced);
    let with_forced = |mut usual: Vec<&'a Track>| {
        usual.extend(&forced);
        usual
    };
    let is_file = |track: &Track| {
        let file = track.external_filename.as_deref().map(Path::new);
        track.external && !offered.iter().any(|it| Some(it.as_path()) == file)
    };
    let files: Vec<_> = usual.iter().copied().filter(|it| is_file(it)).collect();
    let by_file = !files.is_empty();
    let mut usual = if by_file { files } else { usual };

    let wish = |track: &Track| {
        let own = track.lang.as_deref()?;
        let mut named = languages.named.iter();
        named.position(|it| same_language(it, own))
    };
    if let Some(best) = usual.iter().filter_map(|it| wish(it)).min() {
        usual.retain(|it| wish(it) == Some(best));
        // `en` and `eng` are one. What `pt-BR` and `pt-PT` count differs between the engines.
        let has_region = |code: &str| code.contains(['-', '_']);
        let regions = |it: &&Track| it.lang.as_deref().is_some_and(has_region);
        if has_region(languages.named[best]) && usual.iter().any(regions) {
            return with_forced(usual);
        }
    } else if languages.system == System::BeforeDefault {
        return with_forced(usual);
    } else if !by_file {
        // Nobody asks for them, so only a default one comes on.
        usual.retain(|it| it.default);
    }
    if usual.iter().any(|it| it.default) {
        usual.retain(|it| it.default);
    }
    if languages.system != System::AfterDefault {
        usual = usual
            .into_iter()
            .min_by_key(|it| it.id)
            .into_iter()
            .collect();
    }
    with_forced(usual)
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
    fn what_was_said_belongs_to_one_load_of_one_film() {
        let record = LayoutRecord::default();
        let say = |id| record.expect(Some(Arc::new(move |_| [None, Some(Some(id))])));
        let nothing = [None, None];
        let of = |path| record.given(Some(path), &[]);

        say(2);
        assert_eq!(of("/a.mkv"), nothing, "it is not loading yet");
        record.loads("/a.mkv");
        assert_eq!(of("/a.mkv"), [None, Some(Some(2))]);
        let again = "the engine loads it once more by itself";
        assert_eq!(of("/a.mkv"), [None, Some(Some(2))], "{again}");

        // The viewer opens it twice, and the first load comes to the hook only after that.
        say(2);
        record.loads("/a.mkv");
        say(4);
        record.loads("/a.mkv");
        for load in ["the first", "the second"] {
            assert_eq!(of("/a.mkv"), [None, Some(Some(4))], "{load}");
        }

        // The film before comes to the hook after the next one was asked for.
        say(2);
        record.loads("/a.mkv");
        say(3);
        record.loads("/b.mkv");
        assert_eq!(of("/a.mkv"), nothing);
        assert_eq!(of("/b.mkv"), [None, Some(Some(3))]);

        // A load of which nothing was said, and one whose word was taken back.
        say(2);
        record.loads("/a.mkv");
        record.loads("/a.mkv");
        assert_eq!(of("/a.mkv"), nothing);
        say(2);
        record.expect(None);
        record.loads("/a.mkv");
        assert_eq!(of("/a.mkv"), nothing);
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
                "a forced one, which the sound can turn on",
                vec![forced(default(ass(1))), default(srt(2))],
                ["auto", "no", ""],
                KeepAuthored,
                None,
            ),
            (
                "a forced one of the same kind",
                vec![forced(ass(1)), default(ass(2)), srt(3)],
                ["auto", "no", ""],
                FollowText,
                Some(KeepAuthored),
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
                "two of one language, and the region was asked for",
                vec![of(1, "ass", "pt-PT"), of(2, "subrip", "pt-BR")],
                ["auto", "no", "pt-BR"],
                KeepAuthored,
                None,
            ),
            (
                "the region tells nothing where all are alike",
                vec![of(1, "ass", "pt-PT"), of(2, "ass", "pt-BR")],
                ["auto", "no", "pt-BR"],
                FollowText,
                Some(KeepAuthored),
            ),
            (
                "en and eng are one language",
                vec![default(ass(1)), of(2, "subrip", "en")],
                ["auto", "no", "en,eng"],
                FollowText,
                Some(KeepAuthored),
            ),
            (
                "an offered file in the language that was asked for",
                vec![
                    default(ass(1)),
                    Track {
                        lang: Some("en".to_owned()),
                        ..beside(srt(2))
                    },
                ],
                ["auto", "no", "en,eng"],
                FollowText,
                Some(KeepAuthored),
            ),
            (
                "auto: the languages of the system can come before the default",
                vec![default(srt(1)), ass(2)],
                ["auto", "no", "auto"],
                KeepAuthored,
                None,
            ),
            (
                "auto, and whichever comes on is an ASS",
                vec![default(of(1, "ass", "jpn")), ass(2)],
                ["auto", "no", "auto"],
                FollowText,
                Some(KeepAuthored),
            ),
            (
                "a language before auto",
                vec![default(ass(1)), srt(2)],
                ["auto", "no", "ru,auto"],
                KeepAuthored,
                Some(FollowText),
            ),
            (
                "the default before the system",
                vec![default(srt(1)), ass(2)],
                ["auto", "no", ""],
                KeepAuthored,
                Some(FollowText),
            ),
            (
                "the system chooses between two defaults",
                vec![default(srt(1)), default(ass(2))],
                ["auto", "no", ""],
                KeepAuthored,
                None,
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
            let languages = Languages::of(languages, true);
            let found = fitting(&tracks, first, second, &languages, now, &offered);
            assert_eq!(found, expected, "{case}");
        }
    }

    #[test]
    fn the_first_of_two_defaults_comes_on_where_the_system_has_no_say() {
        let two = [
            default(track(1, "subrip", "rus")),
            default(track(2, "ass", "eng")),
        ];
        let languages = Languages::of("", false);
        let found = fitting(&two, "auto", "no", &languages, KeepAuthored, &[]);
        assert_eq!(found, Some(FollowText));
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
