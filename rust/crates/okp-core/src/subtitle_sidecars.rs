//! Same-directory subtitle and audio discovery for local playback.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::subtitle_kind::{SubtitleKind, kind_of};
use crate::{media_formats, scribe_subtitles};

#[derive(Debug, Default)]
pub struct Sidecars {
    pub subtitles: Vec<Sidecar>,
    pub audio: Vec<Sidecar>,
}

#[derive(Debug)]
pub struct Sidecar {
    pub path: PathBuf,
    pub title: String,
    pub language: Option<Language>,
    /// From a folder of subtitles, which often holds a dozen languages: it is
    /// offered, but does not come on unless its language is preferred. See also
    /// [`prefer_language`].
    pub offered_only: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Language {
    alpha3: &'static str,
    bibliographic: &'static str,
    alpha2: &'static str,
    name: &'static str,
}

impl Language {
    fn from_tag(tag: &str) -> Option<Self> {
        // ISO 639-2 Registration Authority (Library of Congress), with French
        // names and the reserved qaa–qtz range omitted.
        // https://www.loc.gov/standards/iso639-2/ISO-639-2_utf-8.txt
        include_str!("subtitle_languages.txt")
            .lines()
            .find_map(|row| {
                let mut fields = row.split('|');
                let [alpha3, bibliographic, alpha2, names] = std::array::from_fn(|_| {
                    fields.next().expect("four fields in each language row")
                });
                let language = Self {
                    alpha3,
                    bibliographic,
                    alpha2,
                    name: names.split("; ").next().expect("registered English name"),
                };
                (language.matches_code(tag)
                    || names.split("; ").any(|name| {
                        name.eq_ignore_ascii_case(tag)
                            || (!tag.is_ascii() && name.to_lowercase() == tag)
                    }))
                .then_some(language)
            })
    }

    fn matches_code(self, code: &str) -> bool {
        !code.is_empty()
            && [self.alpha2, self.alpha3, self.bibliographic]
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(code))
    }

    /// The language of a code as a film or a server writes it, `pt-BR` included.
    pub(crate) fn of_code(code: &str) -> Option<Self> {
        let code = code.split(['-', '_']).next().unwrap_or_default();
        Self::name_of_code(code)
            .and_then(Self::from_tag)
            .filter(|language| !matches!(language.alpha3, "und" | "mis" | "mul" | "zxx"))
    }

    pub(crate) fn name(self) -> &'static str {
        self.name
    }

    /// The shortest code, as BCP 47 wants it.
    pub(crate) fn tag(self) -> &'static str {
        if self.alpha2.is_empty() {
            self.alpha3
        } else {
            self.alpha2
        }
    }

    pub(crate) fn codes(self) -> Vec<&'static str> {
        [
            self.alpha2,
            self.alpha3,
            self.bibliographic,
            self.legacy_code(),
        ]
        .into_iter()
        .filter(|code| !code.is_empty())
        .collect()
    }

    // Deprecated ISO 639-1 spellings still present in media metadata.
    const LEGACY_CODES: [(&'static str, &'static str); 5] = [
        ("he", "iw"),
        ("id", "in"),
        ("yi", "ji"),
        ("jv", "jw"),
        ("ro", "mo"),
    ];

    fn legacy_code(self) -> &'static str {
        Self::LEGACY_CODES
            .iter()
            .find_map(|&(current, legacy)| (self.alpha2 == current).then_some(legacy))
            .unwrap_or_default()
    }

    /// One name for `en-US`, `en` and `eng`; None when no language is named.
    pub(crate) fn name_of_tag(tag: Option<&str>) -> Option<String> {
        let tag = tag?.trim().to_ascii_lowercase();
        let code = tag.split(['-', '_']).find(|part| !part.is_empty())?;
        if ["und", "zxx", "mis", "mul", "qaa"].contains(&code) {
            return None;
        }
        Some(Self::name_of_code(code).unwrap_or(code).to_owned())
    }

    /// One name for `en`, `eng` and the older three-letter codes.
    pub(crate) fn name_of_code(code: &str) -> Option<&'static str> {
        let code = Self::LEGACY_CODES
            .iter()
            .find_map(|&(current, legacy)| legacy.eq_ignore_ascii_case(code).then_some(current))
            .unwrap_or(code);
        let mut rows = include_str!("subtitle_languages.txt").lines();
        rows.find_map(|row| {
            let mut fields = row.split('|');
            let codes: [&str; 3] = std::array::from_fn(|_| fields.next().unwrap_or_default());
            let found = !code.is_empty() && codes.iter().any(|it| it.eq_ignore_ascii_case(code));
            found.then_some(codes[0])
        })
    }

    /// Match the spelling in mpv's preferred language list if possible. Older
    /// libmpv builds compare the literal codes (e.g. `en` and `eng` differ).
    pub fn code(self, preferred: &str) -> &str {
        preferred
            .split(',')
            .map(str::trim)
            .find(|code| self.matches_code(code))
            .unwrap_or(if self.alpha2.is_empty() {
                self.alpha3
            } else {
                self.alpha2
            })
    }
}

/// Whether two codes name one language: `en`, `eng` and `en-GB` do.
#[must_use]
pub fn same_language(one: &str, other: &str) -> bool {
    let name = |code| Language::name_of_tag(Some(code));
    name(one).is_some_and(|one| name(other) == Some(one))
}

/// Discover subtitles only.
pub fn discover(media_path: &Path) -> Vec<Sidecar> {
    discover_tracks(media_path, true, false).subtitles
}

/// Scan the media's own directory once. Only a complete stem followed by known tags
/// is eligible. If a more specific stem exists as a media file, it owns the
/// sidecar (e.g. `Film.en.mp4` owns `Film.en.srt` beside `Film.mp4`).
pub fn discover_tracks(media_path: &Path, subtitles: bool, audio: bool) -> Sidecars {
    if media_path.to_string_lossy().contains("://") {
        return Sidecars::default();
    }
    let video = media_formats::is_media(media_path) && !media_formats::is_audio(media_path);
    if !(subtitles || (audio && video)) {
        return Sidecars::default();
    }
    let Some(stem) = media_path.file_stem().and_then(|value| value.to_str()) else {
        return Sidecars::default();
    };
    let Some(parent) = media_path.parent() else {
        return Sidecars::default();
    };
    let directory = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let Ok(entries) = fs::read_dir(directory) else {
        return Sidecars::default();
    };
    let mut media_stems = HashSet::new();
    let mut other_films = false;
    let mut folded_media_stems = HashSet::new();
    let mut index_stems = HashSet::new();
    let mut candidates = Vec::new();
    let mut audio_tracks = Vec::new();
    let generated = scribe_subtitles::generated_srt_sidecar_path(media_path);
    let generated_name = generated.as_deref().and_then(Path::file_name);
    for entry in entries.flatten() {
        let path = entry.path();
        let is_media = media_formats::is_media(&path);
        if !(is_media || (subtitles && is_subtitle(&path)))
            || !entry
                .file_type()
                .is_ok_and(|kind| kind.is_file() || (kind.is_symlink() && path.is_file()))
        {
            continue;
        }
        let Some(candidate_stem) = path.file_stem().and_then(|value| value.to_str()) else {
            continue;
        };
        // A language-tagged audio file can accompany a subtitle with the
        // same stem. Only another movie should claim both for itself.
        if video
            && media_formats::is_audio(&path)
            && let Some(tags) = stem_suffix(stem, candidate_stem)
            && let Some((title, language)) = audio_metadata(tags)
        {
            if audio {
                audio_tracks.push((
                    !tags.is_empty(),
                    candidate_stem.to_owned(),
                    Sidecar {
                        path,
                        title,
                        language,
                        offered_only: false,
                    },
                ));
            }
        } else if is_media {
            other_films |= candidate_stem != stem && may_be_a_film(&path, candidate_stem);
            media_stems.insert(candidate_stem.to_owned());
            folded_media_stems.insert(candidate_stem.to_ascii_lowercase());
        } else if let Some(tags) = stem_suffix(stem, candidate_stem) {
            // Only the exact generated SRT name identifies Scribe. It is
            // neither a language nor a general-purpose suffix for other files.
            let is_generated = generated_name
                .zip(path.file_name())
                .is_some_and(|(expected, name)| expected.eq_ignore_ascii_case(name));
            // Without a language the file's own name says more than any word for it.
            let named = |(title, language): (String, Option<Language>)| {
                let own = path.file_name().filter(|_| language.is_none());
                let title = own.map_or(title, |name| name.to_string_lossy().into_owned());
                (title, language)
            };
            let mut place = Place::Beside {
                is_generated,
                is_tagged: !tags.is_empty(),
            };
            let (title, language) = if is_generated {
                ("Scribe".to_owned(), None)
            } else if let Some(found) = metadata(tags) {
                named(found)
            } else if let Some((rest, number)) = further_copy(tags) {
                place = Place::Copy(number);
                if extension_is(&path, "srt") && rest.eq_ignore_ascii_case(GENERATED_TAG) {
                    (format!("Scribe {number}"), None)
                } else if let Some((title, language)) = metadata(rest) {
                    named((format!("{title} {number}"), language))
                } else {
                    continue;
                }
            } else {
                continue;
            };
            if extension_is(&path, "idx") {
                index_stems.insert(candidate_stem.to_owned());
            }
            candidates.push((
                place,
                candidate_stem.to_owned(),
                Sidecar {
                    path,
                    title,
                    language,
                    offered_only: false,
                },
            ));
        }
    }
    let belongs_to_movie = |candidate: &str| {
        let folded = candidate.to_ascii_lowercase();
        let more_specific = folded
            .match_indices('.')
            .map(|(index, _)| &folded[..index])
            .chain([folded.as_str()])
            .any(|prefix| prefix.len() > stem.len() && folded_media_stems.contains(prefix));
        let case_matches_another_stem = !candidate.starts_with(stem)
            && candidate
                .get(..stem.len())
                .is_some_and(|prefix| media_stems.contains(prefix));
        !(more_specific || case_matches_another_stem)
    };
    candidates.retain(|(_, candidate, sidecar)| {
        let has_vobsub_index =
            extension_is(&sidecar.path, "sub") && index_stems.contains(candidate);
        !has_vobsub_index && belongs_to_movie(candidate)
    });
    audio_tracks.retain(|(_, candidate, _)| belongs_to_movie(candidate));
    if subtitles && !media_formats::is_audio(media_path) {
        candidates.extend(in_subtitle_folders(
            directory,
            stem,
            !other_films,
            belongs_to_movie,
        ));
    }
    // Keep the untagged track first for libmpv's default tie-break. Append
    // generated subtitles, then further copies and those of a folder, so
    // existing sidecars keep their track IDs.
    candidates.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.path.cmp(&b.2.path)));
    audio_tracks.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.path.cmp(&b.2.path)));
    Sidecars {
        subtitles: candidates
            .into_iter()
            .map(|(_, _, sidecar)| sidecar)
            .collect(),
        audio: audio_tracks
            .into_iter()
            .map(|(_, _, sidecar)| sidecar)
            .collect(),
    }
}

/// Where a subtitle was found. This is also the order of the tracks: History keeps a track by its
/// number, so what earlier versions found stays in front of what they did not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Place {
    Beside {
        is_generated: bool,
        is_tagged: bool,
    },
    /// A further download, by its number.
    Copy(u8),
    /// In a folder of subtitles, by [`order_in_folder`].
    Folder(u8),
}

/// Place in the menu, stem and file of one found subtitle.
type Candidate = (Place, String, Sidecar);

/// What [`scribe_subtitles::generated_srt_sidecar_path`] puts after the name of the film.
const GENERATED_TAG: &str = "scribe";
/// Folders beside a film that hold its subtitles.
const FOLDERS: [&str; 4] = ["subs", "subtitles", "sub", "subtitle"];
/// Far more than any film has.
const MAX_IN_FOLDER: usize = 2000;

/// Whether another file in the folder can be a film with subtitles of its own. What a Mac leaves on
/// other disks, music and samples cannot.
fn may_be_a_film(path: &Path, stem: &str) -> bool {
    let name = stem.to_ascii_lowercase();
    let is_sample = name
        .strip_prefix("sample")
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['-', '.', '_']))
        || ["-sample", ".sample", "_sample"]
            .iter()
            .any(|end| name.ends_with(end));
    !(media_formats::is_hidden_file(path) || media_formats::is_audio(path) || is_sample)
}

/// Subtitles in `Subs` and the like beside the film. A file there belongs to the
/// film when it bears its name, or lies in a folder of that name (`Subs/Film/2_English.srt`).
/// A name that only says a language counts when the film is the only one here (`alone`).
fn in_subtitle_folders(
    directory: &Path,
    stem: &str,
    alone: bool,
    belongs_to_movie: impl Fn(&str) -> bool,
) -> Vec<Candidate> {
    let mut found = Vec::new();
    let is_known = |name: &str| FOLDERS.iter().any(|known| name.eq_ignore_ascii_case(known));
    for folder in directories(directory, is_known) {
        let own = directories(&folder, |name| name.eq_ignore_ascii_case(stem));
        let folders =
            std::iter::once((folder, alone)).chain(own.into_iter().map(|own| (own, true)));
        for (folder, all) in folders {
            let files = subtitle_files(&folder);
            let indexes: HashSet<_> = files
                .iter()
                .filter(|path| extension_is(path, "idx"))
                .filter_map(|path| path.file_stem())
                .collect();
            for path in &files {
                let Some(file_stem) = path.file_stem().and_then(|value| value.to_str()) else {
                    continue;
                };
                if extension_is(path, "sub")
                    && path.file_stem().is_some_and(|it| indexes.contains(it))
                {
                    continue;
                }
                let tagged = stem_suffix(stem, file_stem)
                    .filter(|_| belongs_to_movie(file_stem))
                    .and_then(numbered_metadata);
                let known = tagged.or_else(|| all.then(|| loose_metadata(file_stem)).flatten());
                // `Brazilian.por.srt`: the menu shows its whole name.
                let is_variant = known.is_none();
                let Some((title, language)) = known.or_else(|| {
                    let language = all.then(|| variant_language(file_stem)).flatten()?;
                    Some((String::new(), Some(language)))
                }) else {
                    continue;
                };
                let title = if is_variant || language.is_none() {
                    path.file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into()
                } else {
                    title
                };
                found.push((
                    Place::Folder(order_in_folder(&title, is_variant)),
                    file_stem.to_owned(),
                    Sidecar {
                        path: path.clone(),
                        title,
                        language,
                        offered_only: true,
                    },
                ));
                if found.len() >= MAX_IN_FOLDER {
                    return found;
                }
            }
        }
    }
    found
}

/// Of one language the full text goes first, then the one for the hard of hearing, then a variant
/// such as `Brazilian.por`, and the forced one last. The variants have the same order.
fn order_in_folder(title: &str, is_variant: bool) -> u8 {
    match kind_of(SubtitleKind::default(), Some(title)).rank() {
        2 => 4,
        rank if is_variant => rank + 2,
        rank => rank,
    }
}

/// Subtitles from a folder do not come on by themselves, but one in a language of `preferred` goes
/// before files beside the film that are all in known languages. A file that does not tell its
/// language, or a transcript, stays the first choice.
pub fn prefer_language(sidecars: &mut [Sidecar], preferred: &str) {
    let mut beside = sidecars
        .iter()
        .filter(|sidecar| !sidecar.offered_only)
        .peekable();
    if beside.peek().is_none() || beside.any(|sidecar| sidecar.language.is_none()) {
        return;
    }
    for sidecar in sidecars {
        let wanted = |language: Language| {
            let mut codes = preferred.split(',').map(str::trim);
            codes.any(|code| language.matches_code(code))
        };
        if sidecar.language.is_some_and(wanted) {
            sidecar.offered_only = false;
        }
    }
}

/// What `Brazilian.por.srt` says besides its language.
const VARIANTS: [&str; 20] = [
    "american",
    "argentinian",
    "australian",
    "austrian",
    "belgian",
    "brazilian",
    "british",
    "canadian",
    "cantonese",
    "castilian",
    "european",
    "iberian",
    "latin",
    "mandarin",
    "mexican",
    "parisian",
    "simplified",
    "swiss",
    "taiwanese",
    "traditional",
];
/// The same as a place. It can be the name of a film too, so it counts only beside the name of a
/// language: `Portuguese (Brazil).por`, `Chinese (Taiwan)`.
const PLACES: [&str; 17] = [
    "america",
    "argentina",
    "australia",
    "austria",
    "belgium",
    "brazil",
    "canada",
    "china",
    "france",
    "germany",
    "hong",
    "kong",
    "mexico",
    "portugal",
    "spain",
    "switzerland",
    "taiwan",
];

/// The language of `Brazilian.por`, `Latin American (SDH).spa` and `3_Simplified.chi.forced`. Every
/// other word is refused: `Show.S01E01.eng` beside another episode is in English too, but not of
/// this film.
fn variant_language(stem: &str) -> Option<Language> {
    let words = stem.to_lowercase();
    let (variants, rest): (Vec<_>, Vec<_>) = without_number(&words)
        .split(['.', ' ', '_', '-', '(', ')', '[', ']'])
        .filter(|word| !word.is_empty() && !["forced", "sdh", "cc", "hi"].contains(word))
        .partition(|word| VARIANTS.contains(word) || PLACES.contains(word));
    let language = Language::from_tag(rest.first().filter(|word| word.len() > 2)?)?;
    let same =
        |word: &&str| Language::from_tag(word).is_some_and(|other| other.alpha3 == language.alpha3);
    let is_named = rest
        .iter()
        .any(|word| language.name.eq_ignore_ascii_case(word));
    let is_variant = variants
        .iter()
        .any(|word| is_named || VARIANTS.contains(word));
    (is_variant && rest.iter().all(same)).then_some(language)
}

/// The number in front of `2_English` says nothing about the text.
fn without_number(stem: &str) -> &str {
    stem.split_once(['_', '-', '.', ' '])
        .filter(|(number, _)| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
        .map_or(stem, |(_, name)| name)
}

/// A name without the film in it: `English`, `2_English`, `eng.forced`, `3_Hebrew SDH`.
fn loose_metadata(stem: &str) -> Option<(String, Option<Language>)> {
    let name = without_number(stem);
    // `Brazilian Portuguese` is one name; `English SDH` is a language and a flag.
    [
        name.to_owned(),
        name.replace([' ', '_', '-', '(', ')', '[', ']'], "."),
    ]
    .iter()
    .map(|name| {
        name.split('.')
            .filter(|tag| !tag.is_empty())
            .collect::<Vec<_>>()
            .join(".")
    })
    .find_map(|tags| numbered_metadata(&tags).filter(|(_, language)| language.is_some()))
}

fn directories(directory: &Path, wanted: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    let mut found: Vec<_> = entries(directory)
        .filter(|entry| {
            wanted(&entry.file_name().to_string_lossy())
                && entry
                    .file_type()
                    .is_ok_and(|kind| kind.is_dir() || (kind.is_symlink() && entry.path().is_dir()))
        })
        .map(|entry| entry.path())
        .collect();
    found.sort_unstable();
    found
}

fn subtitle_files(directory: &Path) -> Vec<PathBuf> {
    entries(directory)
        .filter(|entry| {
            is_subtitle(&entry.path())
                && !media_formats::is_hidden_file(entry.path())
                && entry.file_type().is_ok_and(|kind| {
                    kind.is_file() || (kind.is_symlink() && entry.path().is_file())
                })
        })
        .map(|entry| entry.path())
        .collect()
}

fn entries(directory: &Path) -> impl Iterator<Item = fs::DirEntry> {
    fs::read_dir(directory).into_iter().flatten().flatten()
}

fn audio_metadata(tags: &str) -> Option<(String, Option<Language>)> {
    if tags.is_empty() {
        return Some(("External audio".to_owned(), None));
    }
    // Only a single recognized language. Reject editions, episode numbers,
    // karaoke stems and subtitle-only flags.
    let language = Language::from_tag(&tags.to_lowercase())?;
    Some((language.name.to_owned(), Some(language)))
}

fn is_subtitle(path: &Path) -> bool {
    media_formats::is_subtitle(path)
        || [
            "utf", "utf8", "utf-8", "rt", "mks", "scc", "smi", "lrc", "pgs",
        ]
        .iter()
        .any(|extension| extension_is(path, extension))
}

fn extension_is(path: &Path, expected: &str) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case(expected))
}

fn stem_suffix<'a>(stem: &str, candidate: &'a str) -> Option<&'a str> {
    let prefix = candidate.get(..stem.len())?;
    if !prefix.eq_ignore_ascii_case(stem) {
        return None;
    }
    let suffix = &candidate[stem.len()..];
    if suffix.is_empty() {
        Some(suffix)
    } else if let Some(tags) = suffix.strip_prefix('.') {
        (!tags.is_empty()).then_some(tags)
    } else {
        // Retain the existing single bracketed language suffix.
        suffix
            .strip_prefix('[')
            .and_then(|suffix| suffix.strip_suffix(']'))
            .or_else(|| suffix.strip_prefix('(')?.strip_suffix(')'))
            .filter(|tag| !tag.is_empty() && !tag.contains('.'))
    }
}

const UNNAMED: &str = "Subtitles";

/// The name in the menus of a file the viewer added to `media`, when the file's own name tells its
/// language: the tags after the film's name, the whole name (`rus.srt`), or its last tag. There a
/// short word can belong to a title, so only common languages by three letters or by name count.
#[must_use]
pub fn named(media: Option<&Path>, path: &Path) -> Option<(String, Language)> {
    let stem = path.file_stem()?.to_str()?;
    let film = media.and_then(|media| media.file_stem()?.to_str());
    let after_film = film
        .and_then(|film| stem_suffix(film, stem))
        .filter(|tags| !tags.is_empty());
    // A film can be called `It`.
    let whole = film
        .is_none_or(|film| !film.eq_ignore_ascii_case(stem))
        .then_some(stem);
    let last = || {
        let (_, tag) = stem.rsplit_once(['.', '_', ' ', '-'])?;
        let language = Language::from_tag(&tag.to_lowercase())?;
        let common = crate::subtitle_style::LANGUAGE_OPTIONS
            .iter()
            .filter_map(|option| option.value)
            .any(|codes| codes.split(',').any(|code| language.matches_code(code)));
        (common && tag.len() > 2).then_some(tag)
    };
    [after_film, whole, last()]
        .into_iter()
        .flatten()
        .find_map(|tags| match metadata(tags)? {
            (title, Some(language)) => Some((title, language)),
            _ => None,
        })
}

/// The tags without the number of a further copy, and that number: a second download is saved as
/// `Film.2.srt`, and `Film.en.2.srt` is a second one in English.
fn further_copy(tags: &str) -> Option<(&str, u8)> {
    let (rest, number) = tags.rsplit_once('.').unwrap_or(("", tags));
    let copy = number.parse().ok().filter(|n| (2..=100).contains(n))?;
    (!number.starts_with(['0', '+'])).then_some((rest, copy))
}

fn numbered_metadata(tags: &str) -> Option<(String, Option<Language>)> {
    metadata(tags).or_else(|| {
        let (rest, number) = further_copy(tags)?;
        let (title, language) = metadata(rest)?;
        Some((format!("{title} {number}"), language))
    })
}

fn metadata(tags: &str) -> Option<(String, Option<Language>)> {
    let mut language = None;
    let mut flags = [false; 4];
    let mut hi_count = 0;
    if !tags.is_empty() {
        for tag in tags.split('.') {
            match tag.to_lowercase().as_str() {
                "hi" => hi_count += 1,
                "sdh" | "cc" => flags[0] = true,
                "forced" => flags[1] = true,
                "default" => flags[2] = true,
                "full" => flags[3] = true,
                tag if language.is_none() => language = Some(Language::from_tag(tag)?),
                _ => return None,
            }
        }
    }
    // "hi" is both the ISO code for Hindi and a hearing-impaired flag.
    // With no other language tag, the first "hi" supplies the language.
    if hi_count > 0 && language.is_none() {
        language = Language::from_tag("hi");
        hi_count -= 1;
    }
    flags[0] |= hi_count > 0;
    let mut title = language
        .map_or(UNNAMED, |language| language.name)
        .to_owned();
    let labels: Vec<_> = flags
        .into_iter()
        .zip(["SDH", "Forced", "Default", "Full"])
        .filter_map(|(enabled, label)| enabled.then_some(label))
        .collect();
    if !labels.is_empty() {
        title = format!("{title} ({})", labels.join(", "));
    }
    Some((title, language))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOVIE: &str = "A Serious Man (2009) {tmdb-12573}";

    #[test]
    fn video_audio_sidecars_share_language_tags_with_subtitles_and_respect_other_movies() {
        let root = tempfile::tempdir().unwrap();
        let media = root.path().join("Film.mp4");
        for name in [
            "Film.mp4",
            "Film.mka",
            "Film.ru.m4a",
            "Film.ru.srt",
            "Film[ENG].AC3",
            "Film.he.mkv",
            "Film.he.mp3",
            "Film.he.srt",
            "Film.2.ru.m4a",
            "Film.ru.forced.aac",
            "Film.instrumental.wav",
            "Film.vocals.wav",
            "Film.scribe.srt",
            "Film2.fr.dts",
        ] {
            fs::write(root.path().join(name), "").unwrap();
        }
        fs::create_dir(root.path().join("Film.de.ogg")).unwrap();

        let tracks = discover_tracks(&media, true, true);
        let names = |tracks: &[Sidecar]| tracks.iter().map(|s| s.title.clone()).collect::<Vec<_>>();
        assert_eq!(
            names(&tracks.audio),
            ["External audio", "Russian", "English"]
        );
        assert_eq!(tracks.audio[1].path, media.with_extension("ru.m4a"));
        assert_eq!(tracks.audio[1].language.unwrap().code(""), "ru");
        assert_eq!(tracks.audio[1].language.unwrap().code("rus,en"), "rus");
        assert_eq!(names(&tracks.subtitles), ["Russian", "Scribe"]);
        assert_eq!(names(&discover(&media)), ["Russian", "Scribe"]);

        let dubbed = discover_tracks(&media.with_extension("he.mkv"), false, true);
        assert_eq!(dubbed.audio.len(), 1);
        assert_eq!(dubbed.audio[0].path, media.with_extension("he.mp3"));
        assert!(dubbed.subtitles.is_empty());
    }

    fn library(names: &[&str]) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        for name in names {
            let path = root.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        }
        root
    }

    fn found(root: &tempfile::TempDir, media: &str) -> Vec<String> {
        discover(&root.path().join(media))
            .iter()
            .map(|sidecar| {
                let path = sidecar.path.strip_prefix(root.path()).unwrap();
                format!(
                    "{} = {}",
                    path.to_string_lossy().replace('\\', "/"),
                    sidecar.title
                )
            })
            .collect()
    }

    #[test]
    fn a_second_download_is_found_like_the_first() {
        let root = library(&[
            "Film.mkv",
            "Film.srt",
            "Film.2.srt",
            "Film.en.srt",
            "Film.en.3.srt",
            "Film.0.srt",
            "Film.02.srt",
            "Film.1999.srt",
            "Film.scribe.srt",
            "Film.scribe.2.srt",
        ]);
        assert_eq!(
            found(&root, "Film.mkv"),
            [
                "Film.srt = Film.srt",
                "Film.en.srt = English",
                "Film.scribe.srt = Scribe",
                "Film.2.srt = Film.2.srt",
                "Film.scribe.2.srt = Scribe 2",
                "Film.en.3.srt = English 3",
            ]
        );
        // `Film.2.mkv` is a film of its own, with its own subtitles.
        let root = library(&["Film.mkv", "Film.2.mkv", "Film.2.srt"]);
        assert!(found(&root, "Film.mkv").is_empty());
        assert_eq!(found(&root, "Film.2.mkv"), ["Film.2.srt = Film.2.srt"]);
    }

    /// History keeps the subtitle of a film by the number of its track.
    #[test]
    fn newly_found_files_do_not_renumber_the_tracks_of_a_film_seen_before() {
        let before = [
            "Film.mkv",
            "Film.srt",
            "Film.en.srt",
            "Film.ru.srt",
            "Film.scribe.srt",
        ];
        let known = found(&library(&before), "Film.mkv");
        assert_eq!(known.len(), 4);
        let new = [
            "Film.10.srt",
            "Film.2.srt",
            "Film.en.2.srt",
            "Film.scribe.2.srt",
            "Subs/2_Arabic.srt",
        ];
        let now = found(&library(&[before.as_slice(), &new].concat()), "Film.mkv");
        assert_eq!(now[..4], known);
        assert_eq!(
            now[4..],
            [
                "Film.2.srt = Film.2.srt",
                "Film.en.2.srt = English 2",
                "Film.scribe.2.srt = Scribe 2",
                "Film.10.srt = Film.10.srt",
                "Subs/2_Arabic.srt = Arabic",
            ]
        );
        // A film whose own name ends like a further copy.
        let root = library(&[
            "Movie.2.mkv",
            "Movie.2.en.srt",
            "Movie.2.srt",
            "Movie.2.2.srt",
        ]);
        assert_eq!(
            found(&root, "Movie.2.mkv"),
            [
                "Movie.2.srt = Movie.2.srt",
                "Movie.2.en.srt = English",
                "Movie.2.2.srt = Movie.2.2.srt",
            ]
        );
    }

    #[test]
    fn the_only_film_of_a_folder_owns_the_languages_in_subs() {
        let root = library(&[
            "Film.mkv",
            "Film.en.srt",
            "Subs/2_English.srt",
            "Subs/3_English SDH.srt",
            "Subs/heb.srt",
            "Subs/Film.ru.srt",
            "Subs/Portuguese.idx",
            "Subs/Portuguese.sub",
            "Subs/commentary.srt",
            "Subs/readme.txt",
            "Extras/French.srt",
        ]);
        assert_eq!(
            found(&root, "Film.mkv"),
            [
                "Film.en.srt = English",
                "Subs/2_English.srt = English",
                "Subs/Film.ru.srt = Russian",
                "Subs/Portuguese.idx = Portuguese",
                "Subs/heb.srt = Hebrew",
                "Subs/3_English SDH.srt = English (SDH)",
            ]
        );
    }

    #[test]
    fn in_a_folder_the_full_text_goes_before_the_one_for_the_deaf_and_the_forced_one() {
        let root = library(&[
            "Film.mkv",
            "Film.en.forced.srt",
            "Film.en.srt",
            "Subs/English.forced.srt",
            "Subs/English (SDH).srt",
            "Subs/English.srt",
            "Subs/Brazilian (Forced).por.srt",
            "Subs/Brazilian (SDH).por.srt",
            "Subs/Brazilian.por.srt",
            "Subs/Simplified.chi.forced.srt",
        ]);
        assert_eq!(
            found(&root, "Film.mkv"),
            [
                "Film.en.forced.srt = English (Forced)",
                "Film.en.srt = English",
                "Subs/English.srt = English",
                "Subs/English (SDH).srt = English (SDH)",
                "Subs/Brazilian.por.srt = Brazilian.por.srt",
                "Subs/Brazilian (SDH).por.srt = Brazilian (SDH).por.srt",
                "Subs/Brazilian (Forced).por.srt = Brazilian (Forced).por.srt",
                "Subs/English.forced.srt = English (Forced)",
                "Subs/Simplified.chi.forced.srt = Simplified.chi.forced.srt",
            ]
        );
    }

    #[test]
    fn only_another_film_makes_the_languages_in_subs_ambiguous() {
        let one = [
            "Film.mkv",
            "Subs/2_English.srt",
            "Subs/._3_Hebrew.srt",
            "Subs/._Hebrew.srt",
        ];
        let english = ["Subs/2_English.srt = English"];
        for other in [
            "._Film.mkv",
            ".Other.mkv",
            "sample.mkv",
            "Sample-Film.mkv",
            "film-sample.mkv",
            "theme.mp3",
            "Film.ru.m4a",
            "Film.mp4",
        ] {
            assert_eq!(
                found(&library(&[one.as_slice(), &[other]].concat()), "Film.mkv"),
                english,
                "{other}"
            );
        }
        for other in ["Other.mkv", "Sampler.mkv", "Free Sample.mkv"] {
            assert!(
                found(&library(&[one.as_slice(), &[other]].concat()), "Film.mkv").is_empty(),
                "{other}"
            );
        }
        assert!(
            found(
                &library(&[one.as_slice(), &["sample.mkv"]].concat()),
                "sample.mkv"
            )
            .is_empty()
        );
    }

    #[test]
    fn the_only_episode_in_a_folder_does_not_take_the_text_of_the_others() {
        let subs = [
            "Subs/Show.S01E01.eng.srt",
            "Subs/Show.S01E02.eng.srt",
            "Subs/Show.S01E03.eng.srt",
            "Subs/Show.S01E03.eng.forced.srt",
            "Subs/Show S01E01 English.srt",
            "Subs/S01E01.eng.srt",
            "Subs/Other Film.eng.srt",
            "Subs/The Brazilian.por.srt",
            "Subs/Brazil.eng.srt",
            "Subs/Brazil (SDH).por.srt",
            "Subs/Brazilian German.por.srt",
            "Subs/Taiwan.srt",
        ];
        // The name in `Subs` is shorter than that of the film: nothing tells which one it is for.
        let long = library(&[&["Show.S01E02.1080p.mkv"], subs.as_slice()].concat());
        assert!(found(&long, "Show.S01E02.1080p.mkv").is_empty());
        let exact = library(&[&["Show.S01E02.mkv"], subs.as_slice()].concat());
        assert_eq!(
            found(&exact, "Show.S01E02.mkv"),
            ["Subs/Show.S01E02.eng.srt = English"]
        );
        // The neighbour in another language stays on, whatever Settings prefer.
        let beside = ["Show.S01E02.1080p.mkv", "Show.S01E02.1080p.ru.srt"];
        let beside = library(&[beside.as_slice(), &subs].concat());
        let mut sidecars = discover(&beside.path().join("Show.S01E02.1080p.mkv"));
        prefer_language(&mut sidecars, "en,eng");
        assert_eq!(sidecars.len(), 1);
        assert!(!sidecars[0].offered_only);
    }

    #[test]
    fn a_variant_of_a_language_is_offered_under_the_name_of_its_file() {
        for name in [
            "Brazilian.por",
            "Latin American.spa",
            "3_Traditional.chi",
            "Castilian.spa.sdh",
            "Portuguese (Brazilian).por",
            "Brazilian (SDH).por",
            "Latin American (SDH).spa",
            "[Forced] Traditional.chi",
            "Portuguese (Brazil).por",
            "Spanish (Latin America) (SDH).spa",
            "Chinese (Taiwan)",
            "Chinese (Hong Kong).chi",
        ] {
            let root = library(&["Film.mkv", &format!("Subs/{name}.srt")]);
            assert_eq!(
                found(&root, "Film.mkv"),
                [format!("Subs/{name}.srt = {name}.srt")]
            );
        }
    }

    #[test]
    fn a_large_folder_of_a_series_loses_no_episode() {
        let mut names = vec!["Show.E300.mkv".to_owned(), "Show.E1.mkv".to_owned()];
        names.extend((1..=300).flat_map(|n| {
            ["en", "he", "ru", "fr", "de", "es", "ja", "it"]
                .map(|it| format!("Subs/Show.E{n}.{it}.srt"))
        }));
        let root = library(&names.iter().map(String::as_str).collect::<Vec<_>>());
        for film in ["Show.E1.mkv", "Show.E300.mkv"] {
            assert_eq!(found(&root, film).len(), 8, "{film}");
        }
    }

    #[test]
    fn a_preferred_language_from_the_folder_wins_only_over_files_of_other_known_languages() {
        for (beside, preferred, wins) in [
            (&["Film.en.srt"][..], "he,heb", true),
            (&["Film.en.srt", "Film.ru.srt"], "heb", true),
            (&["Film.en.srt"], "", false),
            (&["Film.en.srt"], "fr", false),
            (&["Film.en.srt", "Film.srt"], "he", false),
            (&["Film.en.srt", "Film.scribe.srt"], "he", false),
            (&["Film.en.srt", "Film.2.srt"], "he", false),
            (&[], "he", false),
        ] {
            let names = [&["Film.mkv", "Subs/Hebrew.srt", "Subs/Arabic.srt"], beside].concat();
            let root = library(&names);
            let mut sidecars = discover(&root.path().join("Film.mkv"));
            prefer_language(&mut sidecars, preferred);
            for sidecar in &sidecars[beside.len()..] {
                let on = wins && sidecar.title == "Hebrew";
                assert_eq!(
                    sidecar.offered_only, !on,
                    "{beside:?} {preferred} {}",
                    sidecar.title
                );
            }
            assert!(
                sidecars[..beside.len()]
                    .iter()
                    .all(|sidecar| !sidecar.offered_only)
            );
        }
    }

    #[test]
    fn episodes_of_one_folder_do_not_take_each_others_subtitles() {
        let root = library(&[
            "Show.S01E01.mkv",
            "Show.S01E02.mkv",
            "Subs/Show.S01E01/2_English.srt",
            "Subs/Show.S01E02/2_English.srt",
            "subtitles/Show.S01E02.he.srt",
            "Subs/Russian.srt",
        ]);
        assert_eq!(
            found(&root, "Show.S01E01.mkv"),
            ["Subs/Show.S01E01/2_English.srt = English"]
        );
        assert_eq!(
            found(&root, "Show.S01E02.mkv"),
            [
                "Subs/Show.S01E02/2_English.srt = English",
                "subtitles/Show.S01E02.he.srt = Hebrew",
            ]
        );
    }

    #[test]
    fn audio_sidecars_are_only_for_local_videos() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("Song.ru.m4a"), "").unwrap();
        for name in ["Song.mp3", "Song.m3u", "Song.jpg"] {
            let media = root.path().join(name);
            fs::write(&media, "").unwrap();
            assert!(discover_tracks(&media, true, true).audio.is_empty());
        }
        let url = format!("https://{}/Song.mp4", root.path().display());
        assert!(
            discover_tracks(Path::new(&url), true, true)
                .audio
                .is_empty()
        );
    }

    #[test]
    fn rediscovers_the_generated_srt_once_alongside_the_untouched_original() {
        let root = tempfile::tempdir().unwrap();
        let media = root.path().join("Movie.mkv");
        let original = media.with_extension("srt");
        let tagged = media.with_extension("zh.srt");
        let generated = scribe_subtitles::generated_srt_sidecar_path(&media).unwrap();
        assert_eq!(generated, root.path().join("Movie.scribe.srt"));
        let original_bytes = b"1\r\n00:00:01,000 --> 00:00:02,000\r\nOriginal\r\n";
        fs::write(&media, "").unwrap();
        fs::write(&original, original_bytes).unwrap();
        fs::write(&tagged, "").unwrap();
        fs::write(&generated, "1\n00:00:01,000 --> 00:00:02,000\nGenerated\n").unwrap();
        for suffix in [
            "unknown.srt",
            "scribe.vtt",
            "scribe.extra.srt",
            "scribes.srt",
        ] {
            fs::write(media.with_extension(suffix), "").unwrap();
        }

        for _ in 0..2 {
            let found = discover(&media);
            assert_eq!(found.len(), 3, "{found:?}");
            assert_eq!(found[0].path, original);
            assert_eq!(found[1].path, tagged);
            assert_eq!(found[2].path, generated);
            assert_eq!(found[2].title, "Scribe");
            assert!(found[2].language.is_none());
            assert_eq!(fs::read(&original).unwrap(), original_bytes);
        }

        // A real sibling with the more specific stem still owns its sidecar.
        fs::write(media.with_extension("scribe.mkv"), "").unwrap();
        let found = discover(&media);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].path, original);
        assert_eq!(found[1].path, tagged);
    }

    #[test]
    fn discovers_all_three_subtitles_beside_a_serious_man() {
        let root = tempfile::tempdir().unwrap();
        let media = root.path().join(format!("{MOVIE}.mp4"));
        fs::write(&media, "").unwrap();
        fs::write(root.path().join("movie.nfo"), "").unwrap();
        for suffix in ["en.hi.srt", "he.srt", "ru.hi.srt", "extended.en.srt"] {
            fs::write(root.path().join(format!("{MOVIE}.{suffix}")), "").unwrap();
        }
        let found = discover(&media);
        let titles: Vec<_> = found.iter().map(|sidecar| sidecar.title.as_str()).collect();
        assert_eq!(titles, ["English (SDH)", "Hebrew", "Russian (SDH)"]);
    }

    #[test]
    fn recognizes_stems_tags_and_formats_without_borrowing_siblings() {
        let root = tempfile::tempdir().unwrap();
        let stem = "Film.v2 (2026) [edition] {id-42}";
        let media = root.path().join(format!("{stem}.mp4"));
        let own_name = format!("{stem}.srt");
        let forced = format!("{stem}.forced.srt");
        let cases = [
            (".srt", own_name.as_str(), None),
            (".forced.srt", forced.as_str(), None),
            (
                ".FORCED.ENG.sdh.DEFAULT.full.Ass",
                "English (SDH, Forced, Default, Full)",
                Some("en"),
            ),
            (".english.cc.cc.hi.vtt", "English (SDH)", Some("en")),
            (".hi.rus.srt", "Russian (SDH)", Some("ru")),
            (".hi.sdh.ssa", "Hindi (SDH)", Some("hi")),
            (".fre.vtt", "French", Some("fr")),
            (".ast.sub", "Asturian", Some("ast")),
            (".he.idx", "Hebrew", Some("he")),
            ("[jpn].srt", "Japanese", Some("ja")),
        ];
        for (suffix, _, _) in cases {
            fs::write(root.path().join(format!("{stem}{suffix}")), "").unwrap();
        }
        for ignored in [
            ".he.sub", // VobSub payload is opened through .idx.
            ".de.mp4",
            ".de.srt", // Same stem as the other movie.
            ".de.forced.srt",
            ".eng.rus.srt",
            ".en..srt",
            ".unrecognized.srt",
            "-outtakes.en.srt",
            ".en.srt.bak",
        ] {
            fs::write(root.path().join(format!("{stem}{ignored}")), "").unwrap();
        }
        fs::write(root.path().join("Other film.en.srt"), "").unwrap();
        fs::create_dir(root.path().join(format!("{stem}.it.srt"))).unwrap();
        let found = discover(&media);
        assert_eq!(found.len(), cases.len(), "{found:?}");
        for (suffix, title, code) in cases {
            let path = root.path().join(format!("{stem}{suffix}"));
            let sidecar = found.iter().find(|sidecar| sidecar.path == path).unwrap();
            assert_eq!(sidecar.title, title, "{suffix}");
            assert_eq!(
                sidecar.language.map(|language| language.code("")),
                code,
                "{suffix}"
            );
        }
        assert!(discover(Path::new("https://example.invalid/Film.mp4")).is_empty());
    }

    #[test]
    fn a_file_added_by_hand_is_named_by_its_language_only_when_its_name_is_clear() {
        let name = |media: &str, path: &str| {
            named(Some(Path::new(media)), Path::new(path))
                .map(|(title, language)| (title, language.code("").to_owned()))
        };
        for (media, path, title, code) in [
            ("/m/Film.mkv", "/s/Film.ru.srt", "Russian", "ru"),
            (
                "/m/Film.mkv",
                "/s/film.he.forced.srt",
                "Hebrew (Forced)",
                "he",
            ),
            ("/m/Film.mkv", "/s/ru.srt", "Russian", "ru"),
            (
                "/m/Film.mkv",
                "/s/Another.Release.2024.RUS.srt",
                "Russian",
                "ru",
            ),
            (
                "/m/Film.mkv",
                "/s/another_release_hebrew.srt",
                "Hebrew",
                "he",
            ),
            (
                "https://host/film",
                "/s/Jellyfin-7.rus.srt",
                "Russian",
                "ru",
            ),
        ] {
            let expected = Some((title.to_owned(), code.to_owned()));
            assert_eq!(name(media, path), expected, "{path}");
        }
        for path in [
            "/s/What.Is.It.srt",
            "/s/The.Last.Man.srt",
            "/s/Au.Revoir.De.srt",
            "/s/Film.srt",
            "/s/Commentary.srt",
            "/s/Another.Film.2024.srt",
        ] {
            assert_eq!(name("/m/Film.mkv", path), None, "{path}");
        }
        assert_eq!(name("/m/It.mkv", "/s/It.srt"), None);
        assert!(named(None, Path::new("/s/eng.srt")).is_some());
    }

    #[test]
    fn language_code_respects_the_preferred_alias_order() {
        let (_, french) = metadata("french").unwrap();
        assert_eq!(french.unwrap().code("eng, fre, fra"), "fre");
        assert_eq!(french.unwrap().code("fra, fr"), "fra");
    }
}
