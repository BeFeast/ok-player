//! Compose the one-line descriptor shown for a track row in the audio/subtitle
//! quick-switchers. Pure and UI-free so the label logic is unit-tested here in
//! the core and the shells only wire the finished string into a widget
//! (freeze-boundary). There is no Windows counterpart yet — the WinUI shell
//! builds its flyout rows in XAML — so this is Linux-lane logic that a future
//! port can share verbatim.

use crate::subtitle_format::{self, SubtitlePresetFormat};
use crate::subtitle_kind::SubtitleKind;
use crate::subtitle_sidecars::Language;
use crate::youtube_captions;

/// The primary name shown for a track: its title, else its language code, else
/// a `Track {id}` placeholder. Blank or whitespace-only values count as absent.
/// A transcript that came from Scribe is named by that: its file has a code for a name (#1814).
pub fn primary_track_name(id: i64, title: Option<&str>, lang: Option<&str>) -> String {
    if title.is_some_and(crate::scribe_jobs::is_text_file) {
        return "Scribe".to_owned();
    }
    clean(title)
        .or_else(|| clean(lang))
        .unwrap_or_else(|| format!("Track {id}"))
}

/// The audio quick-switcher descriptor: the primary name followed by the
/// language, channel-layout, and codec tags that add information, joined with
/// " · ". The language tag is appended only when a real title is present and
/// does not already spell the language out, so a titled commentary reads
/// `Commentary · ENG · 5.1 · AC3` while a bare `English` track (whose name
/// already is the language) stays `English · 5.1 · EAC3` and a code-only track
/// stays `jpn · 2.0 · AAC` without repeating itself.
pub fn audio_track_label(
    id: i64,
    title: Option<&str>,
    lang: Option<&str>,
    channels: Option<&str>,
    codec: Option<&str>,
) -> String {
    let (name, detail) = audio_track_parts(id, title, lang, channels, codec);
    if detail.is_empty() {
        name
    } else {
        format!("{name} · {detail}")
    }
}

/// The compact audio-switcher hierarchy: a stable primary name followed by an
/// optional language/channel/codec detail line. Shells can render the two parts
/// natively without duplicating normalization or language deduplication.
pub fn audio_track_parts(
    id: i64,
    title: Option<&str>,
    lang: Option<&str>,
    channels: Option<&str>,
    codec: Option<&str>,
) -> (String, String) {
    let primary = primary_track_name(id, title, lang);
    let mut detail = Vec::new();

    if let Some(tag) = language_tag(title, lang) {
        detail.push(tag);
    }
    if let Some(channels) = clean(channels) {
        detail.push(channels);
    }
    if let Some(codec) = clean(codec) {
        detail.push(codec.to_ascii_uppercase());
    }

    (primary, detail.join(" · "))
}

pub(crate) fn language_name(code: &str) -> Option<&'static str> {
    Some(match code {
        "eng" | "en" => "English",
        "rus" | "ru" => "Русский",
        "heb" | "he" => "עברית",
        "de" | "ger" | "deu" => "Deutsch",
        "fr" | "fre" | "fra" => "Français",
        "es" | "spa" => "Español",
        "it" | "ita" => "Italiano",
        "ja" | "jpn" => "日本語",
        _ => return None,
    })
}

/// The subtitle quick-switcher descriptor: the primary name followed by a
/// normalized format tag and the source marker. WebVTT and SubRip are named
/// explicitly so an external `.vtt` never reads like an SRT or an untyped
/// embedded track, and image (bitmap) formats — PGS, VobSub, DVB, XSUB — are
/// both named and tagged `Image` so they never read as ordinary text tracks the
/// appearance presets could restyle. mpv remains responsible for
/// parsing/rendering subtitle cue payloads; the core only classifies the track
/// metadata it reports (see [`crate::subtitle_format`]).
pub fn subtitle_track_label(
    id: i64,
    title: Option<&str>,
    lang: Option<&str>,
    codec: Option<&str>,
    external_filename: Option<&str>,
    external: bool,
    default: bool,
) -> String {
    let format = subtitle_format::preset_format(codec, external_filename);
    let styled = matches!(
        format,
        SubtitlePresetFormat::Ass | SubtitlePresetFormat::Ssa
    );
    if external
        && (styled || format == SubtitlePresetFormat::SubRip)
        && let Some(name) = title.and_then(crate::jellyfin::server_subtitle_name)
    {
        let name = match name {
            "" => subtitle_language(lang).unwrap_or_else(|| format!("Track {id}")),
            name => name.to_owned(),
        };
        // It has a look of its own: the style and the font of Settings do not reach it.
        let kind = format.label().filter(|_| styled);
        return kind.map_or_else(|| name.clone(), |kind| format!("{name} · {kind}"));
    }
    if external
        && let Some(title @ (youtube_captions::TITLE | youtube_captions::AUTOMATIC_TITLE)) = title
        && let Some(lang) = lang
    {
        return youtube_captions::label(lang, title);
    }
    let mut parts = vec![primary_track_name(id, title, lang)];
    // Releases often title their tracks by variant only (`Full`, `Forced`,
    // `SDH`) and repeat those titles per language, so the language tag is what
    // tells `Full · RUS · SRT` from `Full · ENG · SRT`.
    if let Some(tag) = language_tag(title, lang) {
        parts.push(tag);
    }

    if let Some(label) = format.label() {
        parts.push(label.to_owned());
    } else if let Some(codec) = clean(codec) {
        parts.push(subtitle_codec_label(&codec));
        // The format name (PGS/VobSub/…) already implies a bitmap to an informed
        // eye, but the explicit tag makes the "not a text track" status
        // unmistakable in the picker and keeps it screen-reader legible.
        if crate::subtitle_format::is_image_subtitle(Some(&codec)) {
            parts.push("Image".to_owned());
        }
    }
    if styled {
        parts.push("Native style".to_owned());
    }
    if external {
        parts.push("External".to_owned());
    } else if default {
        parts.push("Default".to_owned());
    }

    parts.join(" · ")
}

/// The language tag a titled track adds after its name: the language code in
/// capitals, unless there is no real title (the code is then the name itself)
/// or a word of the title already starts with the code (`English` for `eng`,
/// `Russian (SDH)` for `ru`). Matching word starts, not substrings, keeps a
/// `Commentary` track from swallowing `en`.
fn language_tag(title: Option<&str>, lang: Option<&str>) -> Option<String> {
    let title = clean(title)?;
    let lang = clean(lang)?.to_lowercase();
    // ISO 639-2 `und` (undetermined) and `zxx` (no linguistic content) name
    // no language: mpv reports `und` for an untagged sidecar.
    if matches!(lang.as_str(), "und" | "zxx") {
        return None;
    }
    let spelled_out = title
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| word.to_lowercase().starts_with(&lang));
    (!spelled_out).then(|| lang.to_uppercase())
}

/// For rows of one switcher list, given as `(track id, label)`, the suffix
/// each row needs so no two rows read the same: `Some("#<id>")` for every row
/// whose label another row also has, `None` otherwise. mpv track ids are
/// unique per kind, so the suffixed labels are always distinct.
pub fn duplicate_label_suffixes(rows: &[(i64, &str)]) -> Vec<Option<String>> {
    rows.iter()
        .map(|(id, label)| {
            let shared = rows.iter().filter(|(_, other)| other == label).count() > 1;
            shared.then(|| format!("#{id}"))
        })
        .collect()
}

/// The name of a language as the menus of subtitles write it. None when it is not known.
pub(crate) fn subtitle_language(code: Option<&str>) -> Option<String> {
    let code = clean(code)?.to_ascii_lowercase();
    if matches!(code.as_str(), "und" | "zxx") {
        return None;
    }
    // `Modern Greek (1453-)` is `Modern Greek` for the viewer.
    let short = |name: &'static str| name.split([',', '(', ';']).next().map(str::trim_end);
    let known = || Language::of_code(&code).map(Language::name).and_then(short);
    let name = language_name(&code).or_else(known);
    Some(name.map_or_else(|| code.to_ascii_uppercase(), str::to_owned))
}

/// A subtitle that a server lists for a film.
pub(crate) struct ServerSubtitleRow<'a> {
    pub(crate) index: i32,
    pub(crate) language: Option<&'a str>,
    pub(crate) kind: SubtitleKind,
    /// `ASS` or `PGS`, where the viewer has to know it.
    pub(crate) format: Option<&'static str>,
    /// What the server calls it. Never an address or the name of a file.
    pub(crate) title: Option<&'a str>,
    /// A file beside the film, not a track inside it.
    pub(crate) external: bool,
}

/// What the viewer reads for the subtitles of one film, the same in every list: `English`,
/// `English · SDH`, `English · Forced` (#1881). Two rows that would read the same get the title from
/// the server as well, then the source, and in the end a number. The format is not in the name, but
/// rows that differ by it are not the same.
pub(crate) fn server_subtitle_names(rows: &[ServerSubtitleRow<'_>]) -> Vec<String> {
    let mut names: Vec<String> = rows
        .iter()
        .map(|row| {
            let language = subtitle_language(row.language);
            let name = language.unwrap_or_else(|| format!("Track {}", row.index));
            match row.kind {
                SubtitleKind { forced: true, .. } => format!("{name} · Forced"),
                SubtitleKind {
                    hearing_impaired: true,
                    ..
                } => format!("{name} · SDH"),
                SubtitleKind { .. } => name,
            }
        })
        .collect();
    type Step<'a> = &'a dyn Fn(&ServerSubtitleRow<'_>, &str) -> Option<String>;
    let steps: [Step<'_>; 3] = [
        &|row, name| {
            let title = clean(row.title)?;
            (!name.to_lowercase().contains(&title.to_lowercase())).then_some(title)
        },
        &|row, _| row.external.then(|| "Jellyfin".to_owned()),
        &|row, _| Some(format!("#{}", row.index)),
    ];
    for (step, more) in steps.iter().enumerate() {
        let before = names.clone();
        let same = |one: usize, other: usize| {
            before[one] == before[other] && rows[one].format == rows[other].format
        };
        for at in 0..rows.len() {
            let group: Vec<_> = (0..rows.len()).filter(|other| same(at, *other)).collect();
            // A source that all of them have tells nothing.
            let tells = step != 1 || group.iter().any(|other| !rows[*other].external);
            if group.len() > 1
                && tells
                && let Some(more) = more(&rows[at], &before[at])
            {
                names[at] = format!("{} · {more}", before[at]);
            }
        }
    }
    names
}

fn subtitle_codec_label(codec: &str) -> String {
    if let Some(name) = crate::subtitle_format::image_format_name(Some(codec)) {
        return name.to_owned();
    }
    match codec.to_ascii_lowercase().as_str() {
        "subrip" | "srt" => "SRT".to_owned(),
        "webvtt" | "vtt" => "WebVTT".to_owned(),
        _ => codec.to_ascii_uppercase(),
    }
}

fn clean(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jellyfin_sidecars_show_the_language_before_the_source() {
        for (code, name) in [("eng", "English"), ("heb", "עברית"), ("rus", "Русский")] {
            assert_eq!(
                subtitle_track_label(
                    1,
                    Some("Jellyfin"),
                    Some(code),
                    Some("subrip"),
                    None,
                    true,
                    false
                ),
                name
            );
        }
        let titled = |name: &str| crate::jellyfin::server_subtitle_title(Some(name));
        let label = |title: &str, codec| {
            subtitle_track_label(1, Some(title), Some("eng"), Some(codec), None, true, false)
        };
        assert_eq!(label(&titled("English · SDH"), "subrip"), "English · SDH");
        assert_eq!(label(&titled("English"), "ass"), "English · ASS");
        // A file of the viewer that only begins with the same word.
        assert_eq!(
            label("Jellyfin notes.srt", "subrip"),
            "Jellyfin notes.srt · ENG · SRT · External"
        );
    }

    #[test]
    fn subtitles_of_one_language_are_told_apart_in_words() {
        const FULL: SubtitleKind = SubtitleKind {
            forced: false,
            hearing_impaired: false,
        };
        const SDH: SubtitleKind = SubtitleKind {
            forced: false,
            hearing_impaired: true,
        };
        const FORCED: SubtitleKind = SubtitleKind {
            forced: true,
            hearing_impaired: true,
        };
        type Row = (Option<&'static str>, SubtitleKind, Option<&'static str>);
        let named = |rows: &[(Row, Option<&'static str>, bool)]| {
            let rows: Vec<_> = rows
                .iter()
                .zip(2..)
                .map(
                    |(((language, kind, title), format, external), index)| ServerSubtitleRow {
                        index,
                        language: *language,
                        kind: *kind,
                        format: *format,
                        title: *title,
                        external: *external,
                    },
                )
                .collect();
            server_subtitle_names(&rows)
        };
        let file = |row: Row| (row, None, true);
        let eng = Some("eng");
        assert_eq!(
            named(&[
                file((eng, FULL, Some("English"))),
                file((eng, SDH, None)),
                file((eng, FORCED, Some("anything"))),
                file((Some("pol"), FULL, None)),
                file((Some("gre"), FULL, None)),
                file((Some("qqq"), FULL, None)),
                file((Some("und"), FULL, None)),
            ]),
            [
                "English",
                "English · SDH",
                "English · Forced",
                "Polish",
                "Modern Greek",
                "QQQ",
                "Track 8"
            ],
        );
        // The title only where it is needed, and a number only where nothing else helps.
        assert_eq!(
            named(&[
                file((eng, FULL, Some("English"))),
                file((eng, FULL, Some("Commentary"))),
                file((eng, SDH, None)),
                file((eng, SDH, None)),
            ]),
            [
                "English",
                "English · Commentary",
                "English · SDH · #4",
                "English · SDH · #5"
            ],
        );
        // One inside the film and one beside it.
        assert_eq!(
            named(&[((eng, FULL, None), None, false), file((eng, FULL, None))]),
            ["English", "English · Jellyfin"],
        );
        // The format is read beside the name, so that is enough.
        assert_eq!(
            named(&[
                file((eng, FULL, None)),
                ((eng, FULL, None), Some("ASS"), true)
            ]),
            ["English", "English"],
        );
    }

    #[test]
    fn primary_name_prefers_title_then_lang_then_placeholder() {
        assert_eq!(
            primary_track_name(2, Some("Director's Cut"), Some("eng")),
            "Director's Cut"
        );
        assert_eq!(primary_track_name(2, None, Some("jpn")), "jpn");
        assert_eq!(primary_track_name(5, None, None), "Track 5");
        // Blank strings are treated as absent so a stray empty tag never wins.
        assert_eq!(primary_track_name(5, Some("  "), Some("")), "Track 5");
    }

    #[test]
    fn audio_label_keeps_a_plain_english_track_without_a_redundant_lang_tag() {
        assert_eq!(
            audio_track_label(1, Some("English"), Some("eng"), Some("5.1"), Some("eac3")),
            "English · 5.1 · EAC3"
        );
    }

    #[test]
    fn audio_label_surfaces_language_for_a_named_commentary_track() {
        assert_eq!(
            audio_track_label(
                3,
                Some("Director's Commentary"),
                Some("eng"),
                Some("2.0"),
                Some("ac3"),
            ),
            "Director's Commentary · ENG · 2.0 · AC3"
        );
    }

    #[test]
    fn audio_parts_preserve_the_compact_two_line_hierarchy() {
        assert_eq!(
            audio_track_parts(
                3,
                Some("Director's Commentary"),
                Some("eng"),
                Some("2.0"),
                Some("ac3"),
            ),
            (
                "Director's Commentary".to_owned(),
                "ENG · 2.0 · AC3".to_owned()
            )
        );
        assert_eq!(
            audio_track_parts(7, None, None, None, None),
            ("Track 7".to_owned(), String::new())
        );
    }

    #[test]
    fn audio_parts_do_not_repeat_a_language_used_as_the_primary_name() {
        assert_eq!(
            audio_track_parts(4, None, Some("jpn"), Some("2.0"), Some("aac")),
            ("jpn".to_owned(), "2.0 · AAC".to_owned())
        );
        assert_eq!(
            audio_track_parts(1, Some("English"), Some("eng"), Some("5.1"), Some("eac3")),
            ("English".to_owned(), "5.1 · EAC3".to_owned())
        );
    }

    #[test]
    fn audio_label_falls_back_to_the_language_code_when_untitled() {
        // No title: the code becomes the primary name and is not repeated as a tag.
        assert_eq!(
            audio_track_label(4, None, Some("jpn"), Some("2.0"), Some("aac")),
            "jpn · 2.0 · AAC"
        );
    }

    #[test]
    fn audio_label_uses_a_placeholder_when_nothing_identifies_the_track() {
        assert_eq!(
            audio_track_label(7, None, None, None, None),
            "Track 7".to_owned()
        );
    }

    #[test]
    fn audio_label_omits_blank_or_whitespace_tags() {
        assert_eq!(
            audio_track_label(1, Some("English"), Some("  "), Some(""), Some("aac")),
            "English · AAC"
        );
    }

    #[test]
    fn subtitle_label_distinguishes_webvtt_from_external_srt() {
        assert_eq!(
            subtitle_track_label(
                2,
                Some("English"),
                None,
                Some("webvtt"),
                Some("Feature.vtt"),
                true,
                false,
            ),
            "English · WebVTT · External"
        );
        assert_eq!(
            subtitle_track_label(
                3,
                Some("English"),
                None,
                Some("subrip"),
                Some("Feature.srt"),
                true,
                false,
            ),
            "English · SRT · External"
        );
    }

    #[test]
    fn subtitle_label_names_and_tags_image_tracks() {
        // A PGS Blu-ray track: named cleanly (not "HDMV_PGS_SUBTITLE") and tagged
        // Image so it never reads as an ordinary text track.
        assert_eq!(
            subtitle_track_label(
                3,
                Some("English SDH"),
                Some("eng"),
                Some("hdmv_pgs_subtitle"),
                None,
                false,
                true
            ),
            "English SDH · PGS · Image · Default"
        );
        // A VobSub DVD track loaded externally.
        assert_eq!(
            subtitle_track_label(
                4,
                None,
                Some("fre"),
                Some("dvd_subtitle"),
                Some("Feature.fre.sub"),
                true,
                false,
            ),
            "fre · VobSub · Image · External"
        );
    }

    #[test]
    fn subtitle_label_does_not_tag_text_tracks_as_image() {
        for codec in ["subrip", "webvtt", "ass"] {
            let label =
                subtitle_track_label(2, Some("English"), None, Some(codec), None, false, false);
            assert!(
                !label.contains("Image"),
                "{codec} should not be tagged Image: {label}"
            );
        }
    }

    #[test]
    fn subtitle_labels_name_the_language_of_variant_titled_tracks() {
        // #1001: a release with Forced/Full/SDH per language.
        let label = |id, title, lang| {
            subtitle_track_label(
                id,
                Some(title),
                Some(lang),
                Some("subrip"),
                None,
                false,
                false,
            )
        };
        assert_eq!(label(3, "Forced", "rus"), "Forced · RUS · SRT");
        assert_eq!(label(4, "Full", "rus"), "Full · RUS · SRT");
        assert_eq!(label(7, "Full", "eng"), "Full · ENG · SRT");
        assert_eq!(label(9, "Full", "ukr"), "Full · UKR · SRT");
        // A title that already spells the language out is not tagged again.
        assert_eq!(label(2, "English", "eng"), "English · SRT");
        assert_eq!(label(5, "Russian (SDH)", "ru"), "Russian (SDH) · SRT");
        assert_eq!(label(6, "Hebrew", "he"), "Hebrew · SRT");
        // An undetermined language is no language.
        assert_eq!(label(10, "Subtitles", "und"), "Subtitles · SRT");
        // An untitled track is named by its code and not tagged twice.
        assert_eq!(
            subtitle_track_label(8, None, Some("rus"), Some("subrip"), None, false, false),
            "rus · SRT"
        );
    }

    #[test]
    fn a_language_code_inside_a_word_of_the_title_still_gets_a_tag() {
        assert_eq!(
            audio_track_label(2, Some("Commentary"), Some("en"), None, None),
            "Commentary · EN"
        );
    }

    #[test]
    fn a_transcript_of_scribe_is_named_by_it() {
        let file = format!("{}.srt", "4e36a49a996de7b7".repeat(4));
        let label = |title: &str, lang| {
            subtitle_track_label(2, Some(title), lang, Some("subrip"), None, true, false)
        };
        assert_eq!(label(&file, None), "Scribe · SRT · External");
        assert_eq!(label(&file, Some("rus")), "Scribe · RUS · SRT · External");
        assert_eq!(primary_track_name(2, Some(&file), None), "Scribe");
        // A file of the viewer keeps its name.
        assert_eq!(label("4e36a49a.srt", None), "4e36a49a.srt · SRT · External");
    }

    #[test]
    fn duplicate_labels_get_the_track_id_and_unique_ones_stay_bare() {
        let rows = [
            (3, "Full · SRT"),
            (4, "Forced · RUS · SRT"),
            (5, "Full · SRT"),
            (6, "SDH · SRT"),
        ];
        assert_eq!(
            duplicate_label_suffixes(&rows),
            [Some("#3".to_owned()), None, Some("#5".to_owned()), None]
        );
        assert_eq!(duplicate_label_suffixes(&[]), Vec::<Option<String>>::new());
    }

    #[test]
    fn a_styled_file_of_the_server_is_named_like_the_others_and_says_so() {
        let label = |lang, file, codec| {
            let title = Some(crate::jellyfin::SUBTITLE_TITLE);
            subtitle_track_label(7, title, lang, Some(codec), Some(file), true, false)
        };
        let eng = Some("eng");
        assert_eq!(label(eng, "/t/a.srt", "subrip"), "English");
        assert_eq!(label(eng, "/t/a.ass", "ass"), "English · ASS");
        assert_eq!(label(None, "/t/a.ass", "ass"), "Track 7 · ASS");
        assert_eq!(label(Some("pol"), "/t/a.ass", "ass"), "Polish · ASS");
    }

    #[test]
    fn subtitle_label_marks_native_styling_and_distinguishes_ssa_sidecars() {
        assert_eq!(
            subtitle_track_label(4, None, Some("eng"), Some("ass"), None, false, true),
            "eng · ASS · Native style · Default"
        );
        assert_eq!(
            subtitle_track_label(
                5,
                Some("Signs"),
                None,
                Some("ass"),
                Some("Feature.signs.ssa"),
                true,
                false,
            ),
            "Signs · SSA · Native style · External"
        );
        assert_eq!(
            subtitle_track_label(6, None, None, None, None, false, false),
            "Track 6"
        );
    }
}
