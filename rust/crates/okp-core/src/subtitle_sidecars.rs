//! Same-directory subtitle and audio discovery for local playback.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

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
    /// offered, but does not come on unless its language is preferred.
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

    /// One name for `en`, `eng` and the older three-letter codes.
    pub(crate) fn name_of_code(code: &str) -> Option<&'static str> {
        let code = if code.eq_ignore_ascii_case("iw") {
            "he"
        } else {
            code
        };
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
    let mut folded_media_stems = HashSet::new();
    let mut index_stems = HashSet::new();
    let mut candidates = Vec::new();
    let mut audio_tracks = Vec::new();
    let generated = scribe_subtitles::generated_srt_sidecar_path(media_path);
    let generated_stem = generated
        .as_deref()
        .and_then(|path| path.file_stem()?.to_str());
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
            media_stems.insert(candidate_stem.to_owned());
            folded_media_stems.insert(candidate_stem.to_ascii_lowercase());
        } else if let Some(tags) = stem_suffix(stem, candidate_stem) {
            // Only the exact generated SRT name identifies Scribe. It is
            // neither a language nor a general-purpose suffix for other files.
            let (exact, number) = further_copy(candidate_stem);
            let is_generated = extension_is(&path, "srt")
                && generated_stem.is_some_and(|expected| {
                    expected.eq_ignore_ascii_case(candidate_stem)
                        || (number.is_some() && expected.eq_ignore_ascii_case(exact))
                });
            let (title, language) = if is_generated {
                let number = number
                    .map(|number| format!(" {number}"))
                    .unwrap_or_default();
                (format!("Scribe{number}"), None)
            } else if let Some((title, language)) = numbered_metadata(tags) {
                // Without a language the file's own name says more than any word for it.
                let own = path.file_name().filter(|_| language.is_none());
                let title = own.map_or(title, |name| name.to_string_lossy().into_owned());
                (title, language)
            } else {
                continue;
            };
            if extension_is(&path, "idx") {
                index_stems.insert(candidate_stem.to_owned());
            }
            candidates.push((
                (
                    if number.is_some() {
                        Found::Copy
                    } else {
                        Found::Beside
                    },
                    is_generated,
                    !tags.is_empty(),
                ),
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
        let alone = media_stems.iter().all(|other| other == stem);
        candidates.extend(in_subtitle_folders(
            directory,
            stem,
            alone,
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
/// number, so what was found by earlier versions stays in front of what was not.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Found {
    Beside,
    Copy,
    Folder,
}

/// Order in the menu, stem and file of one found subtitle.
type Candidate = ((Found, bool, bool), String, Sidecar);

/// Folders beside a film that hold its subtitles.
const FOLDERS: [&str; 4] = ["subs", "subtitles", "sub", "subtitle"];
/// Far more than any film has; a folder is not read further.
const MAX_ENTRIES: usize = 2000;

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
    for folder in directories(directory) {
        let name = folder.file_name().unwrap_or_default().to_string_lossy();
        if !FOLDERS.iter().any(|known| name.eq_ignore_ascii_case(known)) {
            continue;
        }
        let own = directories(&folder).into_iter().find(|path| {
            path.file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case(stem))
        });
        for (folder, all) in [(Some(folder), alone), (own, true)] {
            let Some(folder) = folder else { continue };
            let files = subtitle_files(&folder);
            let has_index = |stem: &str| {
                files.iter().any(|path| {
                    extension_is(path, "idx") && path.file_stem().is_some_and(|it| it == stem)
                })
            };
            for path in &files {
                let Some(file_stem) = path.file_stem().and_then(|value| value.to_str()) else {
                    continue;
                };
                if extension_is(path, "sub") && has_index(file_stem) {
                    continue;
                }
                let tagged = stem_suffix(stem, file_stem)
                    .filter(|_| belongs_to_movie(file_stem))
                    .and_then(numbered_metadata);
                let Some((title, language)) =
                    tagged.or_else(|| all.then(|| loose_metadata(file_stem)).flatten())
                else {
                    continue;
                };
                let title = match language {
                    Some(_) => title,
                    None => path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into(),
                };
                let sidecar = Sidecar {
                    path: path.clone(),
                    title,
                    language,
                    offered_only: true,
                };
                found.push((
                    (Found::Folder, false, language.is_some()),
                    file_stem.to_owned(),
                    sidecar,
                ));
            }
        }
    }
    found
}

/// A name without the film in it: `English`, `2_English`, `eng.forced`, `3_Hebrew SDH`.
fn loose_metadata(stem: &str) -> Option<(String, Option<Language>)> {
    let name = stem
        .split_once(['_', '-', '.', ' '])
        .filter(|(number, _)| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
        .map_or(stem, |(_, name)| name);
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

fn directories(directory: &Path) -> Vec<PathBuf> {
    let mut found: Vec<_> = entries(directory)
        .filter(|entry| {
            entry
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
                && entry.file_type().is_ok_and(|kind| {
                    kind.is_file() || (kind.is_symlink() && entry.path().is_file())
                })
        })
        .map(|entry| entry.path())
        .collect()
}

fn entries(directory: &Path) -> impl Iterator<Item = fs::DirEntry> {
    fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .take(MAX_ENTRIES)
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

/// The name without the number of a further copy, and that number.
fn further_copy(name: &str) -> (&str, Option<&str>) {
    let (rest, number) = name.rsplit_once('.').unwrap_or(("", name));
    let copy = !number.starts_with(['0', '+'])
        && number.parse::<u8>().is_ok_and(|n| (2..=100).contains(&n));
    if copy {
        (rest, Some(number))
    } else {
        (name, None)
    }
}

/// Like [`metadata`], for a file that may be a further copy: a second download
/// is saved as `Film.2.srt`, and a server can send `Film.en.2.srt`.
fn numbered_metadata(tags: &str) -> Option<(String, Option<Language>)> {
    if let Some(found) = metadata(tags) {
        return Some(found);
    }
    let (rest, number) = further_copy(tags);
    let number = number?;
    let (title, language) = metadata(rest)?;
    Some((format!("{title} {number}"), language))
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
                "Film.en.3.srt = English 3",
                "Film.scribe.2.srt = Scribe 2",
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
            "Film.2.srt",
            "Film.en.2.srt",
            "Film.scribe.2.srt",
            "Subs/2_Arabic.srt",
        ];
        let now = found(&library(&[before.as_slice(), &new].concat()), "Film.mkv");
        assert_eq!(now[..4], known);
        assert_eq!(now.len(), 8);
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
                "Subs/3_English SDH.srt = English (SDH)",
                "Subs/Film.ru.srt = Russian",
                "Subs/Portuguese.idx = Portuguese",
                "Subs/heb.srt = Hebrew",
            ]
        );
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
