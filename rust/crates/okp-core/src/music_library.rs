//! Local Music library: albums read from a music folder, one album per folder.
//!
//! The Linux shell's Music view browses this model. An album is a folder that
//! directly holds audio files. Embedded tags take priority. Untagged files use the
//! `Artist - Album (Year)` layout (artist and year optional), or an
//! `Artist/Album (Year)` two-level layout. Missing track numbers and titles come from
//! `NN - Title.ext`, `NN. Title.ext` or `NN Title.ext` file names. A
//! `cover`/`folder`/`front` image beside the tracks is the album artwork.
//! Durations are read from WAV and FLAC headers without decoding; other formats
//! report no duration until they play.
//!
//! Albums are ordered recently added first (folder modification time), the way
//! a media server lists a fresh library, with the title breaking ties.

mod tags;

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::media_formats;
use crate::natural_compare;

fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    natural_compare::compare(Some(a), Some(b))
}

const COVER_STEMS: &[&str] = &["cover", "folder", "front", "album", "artwork"];
const COVER_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp"];
/// Folders deeper than `root/artist/album` are not albums of this library.
const MAX_DEPTH: usize = 2;

#[derive(Debug, Clone, PartialEq)]
pub struct MusicTrack {
    pub number: Option<u32>,
    pub title: String,
    pub path: PathBuf,
    pub duration: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MusicAlbum {
    /// Stable identity: the album folder path.
    pub id: String,
    pub title: String,
    pub artist: Option<String>,
    pub year: Option<u32>,
    pub genres: Vec<String>,
    pub overview: Option<String>,
    pub cover: Option<PathBuf>,
    pub tracks: Vec<MusicTrack>,
    added: Option<SystemTime>,
}

impl MusicAlbum {
    /// The line under the album title in the grid: `Artist · Year`.
    pub fn byline(&self) -> String {
        match (&self.artist, self.year) {
            (Some(artist), Some(year)) => format!("{artist} · {year}"),
            (Some(artist), None) => artist.clone(),
            (None, Some(year)) => year.to_string(),
            (None, None) => String::new(),
        }
    }

    /// The detail line: `1989 · 9 songs · 38 min`, skipping what is unknown.
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if let Some(year) = self.year {
            parts.push(year.to_string());
        }
        let count = self.tracks.len();
        parts.push(format!("{count} song{}", if count == 1 { "" } else { "s" }));
        if let Some(total) = self.total_duration() {
            let minutes = (total / 60.0).round() as u64;
            parts.push(format!("{} min", minutes.max(1)));
        }
        parts.join(" · ")
    }

    /// Sum of the track durations, when every track's duration is known.
    pub fn total_duration(&self) -> Option<f64> {
        if self.tracks.is_empty() {
            return None;
        }
        self.tracks
            .iter()
            .map(|track| track.duration)
            .sum::<Option<f64>>()
    }

    /// Index of the track at `path`, if it belongs to this album.
    pub fn track_index(&self, path: &Path) -> Option<usize> {
        self.tracks.iter().position(|track| track.path == path)
    }

    pub fn matches(&self, query: &str) -> bool {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return true;
        }
        self.title.to_lowercase().contains(&query)
            || self
                .artist
                .as_deref()
                .is_some_and(|artist| artist.to_lowercase().contains(&query))
    }
}

/// Read every album under `root`. Missing or unreadable folders yield no albums.
pub fn scan_library(root: &Path) -> Vec<MusicAlbum> {
    let mut albums = Vec::new();
    collect_albums(root, None, 0, &mut albums);
    albums.sort_by(|a, b| {
        b.added
            .cmp(&a.added)
            .then_with(|| natural_cmp(&a.title, &b.title))
    });
    albums
}

/// Find the album and track index a loaded file belongs to.
pub fn locate_track<'a>(albums: &'a [MusicAlbum], path: &Path) -> Option<(&'a MusicAlbum, usize)> {
    albums
        .iter()
        .find_map(|album| album.track_index(path).map(|index| (album, index)))
}

fn collect_albums(
    dir: &Path,
    parent_artist: Option<&str>,
    depth: usize,
    out: &mut Vec<MusicAlbum>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut subdirs = Vec::new();
    let mut audio = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if media_formats::is_hidden_file(&path) {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            subdirs.push(path);
        } else if media_formats::is_audio(&path) {
            audio.push(path);
        }
    }
    if depth > 0 && !audio.is_empty() {
        out.push(read_album(dir, parent_artist, audio));
    }
    if depth >= MAX_DEPTH {
        return;
    }
    let artist = (depth == 1).then(|| folder_name(dir));
    for sub in subdirs {
        collect_albums(&sub, artist.as_deref().or(parent_artist), depth + 1, out);
    }
}

fn folder_name(dir: &Path) -> String {
    dir.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn read_album(dir: &Path, parent_artist: Option<&str>, audio: Vec<PathBuf>) -> MusicAlbum {
    let (artist, title, year) = parse_album_folder(&folder_name(dir));
    let mut entries: Vec<_> = audio
        .into_iter()
        .map(|path| {
            let stem = path.file_stem().unwrap_or_default().to_string_lossy();
            let (number, title) = parse_track_stem(&stem);
            let mut tags = tags::read(&path).unwrap_or_default();
            let track = MusicTrack {
                number: tags.number.or(number),
                title: tags.title.take().unwrap_or(title),
                duration: read_duration(&path),
                path,
            };
            (track, tags)
        })
        .collect();
    entries.sort_by(|(a, ta), (b, tb)| {
        ta.disc
            .unwrap_or(1)
            .cmp(&tb.disc.unwrap_or(1))
            .then_with(|| {
                a.number
                    .unwrap_or(u32::MAX)
                    .cmp(&b.number.unwrap_or(u32::MAX))
            })
            .then_with(|| natural_cmp(&a.title, &b.title))
            .then_with(|| a.path.cmp(&b.path))
    });
    let (tracks, tags): (Vec<_>, Vec<_>) = entries.into_iter().unzip();
    let mut genres = Vec::new();
    for genre in tags.iter().flat_map(|tag| &tag.genres) {
        if !genres
            .iter()
            .any(|g: &String| g.eq_ignore_ascii_case(genre))
        {
            genres.push(genre.clone());
            if genres.len() == 8 {
                break;
            }
        }
    }
    MusicAlbum {
        id: dir.to_string_lossy().into_owned(),
        title: tags::shared(tags.iter().filter_map(|t| t.album.as_ref()))
            .cloned()
            .unwrap_or(title),
        artist: tags::shared(tags.iter().filter_map(|t| t.album_artist.as_ref()))
            .or_else(|| tags::shared(tags.iter().filter_map(|t| t.artist.as_ref())))
            .cloned()
            .or(artist)
            .or_else(|| parent_artist.map(str::to_owned)),
        year: tags::shared(tags.iter().filter_map(|t| t.year)).or(year),
        overview: tags::shared(tags.into_iter().filter_map(|t| t.overview)),
        genres,
        cover: find_cover(dir),
        tracks,
        added: fs::metadata(dir).and_then(|meta| meta.modified()).ok(),
    }
}

/// `Artist - Album (Year)` → (artist, album, year). Each part is optional.
pub fn parse_album_folder(name: &str) -> (Option<String>, String, Option<u32>) {
    let mut rest = name.trim();
    let mut year = None;
    if let Some(open) = rest.rfind('(')
        && rest.ends_with(')')
    {
        let inner = &rest[open + 1..rest.len() - 1];
        if inner.len() == 4
            && let Ok(value) = inner.parse::<u32>()
        {
            year = Some(value);
            rest = rest[..open].trim_end();
        }
    }
    match rest.split_once(" - ") {
        Some((artist, album)) if !artist.trim().is_empty() && !album.trim().is_empty() => (
            Some(artist.trim().to_owned()),
            album.trim().to_owned(),
            year,
        ),
        _ => (None, rest.to_owned(), year),
    }
}

/// The title tag of one song, read without its artwork; `None` when it carries none.
pub fn track_title(path: &Path) -> Option<String> {
    tags::read(path)?.title
}

/// `02 - Alison Hell` → (2, "Alison Hell"). A name without a leading number keeps it all.
pub fn parse_track_stem(stem: &str) -> (Option<u32>, String) {
    let trimmed = stem.trim();
    let digits: String = trimmed.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() || digits.len() > 3 {
        return (None, trimmed.to_owned());
    }
    let rest = trimmed[digits.len()..]
        .trim_start_matches([' ', '.', '-', '_'])
        .trim();
    if rest.is_empty() {
        return (None, trimmed.to_owned());
    }
    (digits.parse().ok(), rest.to_owned())
}

fn find_cover(dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut candidates: Vec<(usize, PathBuf)> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter_map(|path| {
            let stem = path.file_stem()?.to_string_lossy().to_lowercase();
            let ext = path.extension()?.to_string_lossy().to_lowercase();
            let rank = COVER_STEMS
                .iter()
                .position(|candidate| *candidate == stem)?;
            COVER_EXTENSIONS
                .contains(&ext.as_str())
                .then_some((rank, path))
        })
        .collect();
    candidates.sort();
    candidates.into_iter().next().map(|(_, path)| path)
}

/// Duration from the container header, for formats whose header states it.
pub fn read_duration(path: &Path) -> Option<f64> {
    let ext = path.extension()?.to_string_lossy().to_lowercase();
    if !matches!(ext.as_str(), "flac" | "wav") {
        return None;
    }
    let mut head = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(64 * 1024)
        .read_to_end(&mut head)
        .ok()?;
    match ext.as_str() {
        "wav" => wav_duration(&head),
        "flac" => flac_duration(&head),
        _ => None,
    }
}

fn wav_duration(head: &[u8]) -> Option<f64> {
    if head.len() < 12 || &head[0..4] != b"RIFF" || &head[8..12] != b"WAVE" {
        return None;
    }
    let mut offset = 12;
    let mut byte_rate = None;
    while offset + 8 <= head.len() {
        let id = &head[offset..offset + 4];
        let size = u32::from_le_bytes(head[offset + 4..offset + 8].try_into().ok()?) as usize;
        let body = offset + 8;
        if id == b"fmt " && body + 12 <= head.len() {
            byte_rate = Some(u32::from_le_bytes(
                head[body + 8..body + 12].try_into().ok()?,
            ));
        } else if id == b"data" {
            let rate = byte_rate.filter(|rate| *rate > 0)?;
            return Some(size as f64 / f64::from(rate));
        }
        offset = body + size + (size & 1);
    }
    None
}

fn flac_duration(head: &[u8]) -> Option<f64> {
    if head.len() < 42 || &head[0..4] != b"fLaC" || head[4] & 0x7f != 0 {
        return None;
    }
    let info = &head[8..42];
    let sample_rate =
        (u32::from(info[10]) << 12) | (u32::from(info[11]) << 4) | (u32::from(info[12]) >> 4);
    let samples = (u64::from(info[13] & 0x0f) << 32)
        | (u64::from(info[14]) << 24)
        | (u64::from(info[15]) << 16)
        | (u64::from(info[16]) << 8)
        | u64::from(info[17]);
    (sample_rate > 0 && samples > 0).then(|| samples as f64 / f64::from(sample_rate))
}

/// `79` → `1:19`, `4320` → `1:12:00`.
pub fn format_clock(seconds: f64) -> String {
    let total = if seconds.is_finite() {
        seconds.max(0.0).floor() as u64
    } else {
        0
    };
    let (hours, minutes, secs) = (total / 3600, (total / 60) % 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes}:{secs:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(seconds: u32) -> Vec<u8> {
        let rate = 8000u32;
        let data = rate * seconds;
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&8u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data.to_le_bytes());
        out.resize(out.len() + data as usize, 128);
        out
    }

    #[test]
    fn album_folder_names_split_into_artist_title_and_year() {
        assert_eq!(
            parse_album_folder("Annihilator - Alice In Hell (1989)"),
            (
                Some("Annihilator".into()),
                "Alice In Hell".into(),
                Some(1989)
            )
        );
        assert_eq!(
            parse_album_folder("Octavarium"),
            (None, "Octavarium".into(), None)
        );
        assert_eq!(
            parse_album_folder("Live (Remastered)"),
            (None, "Live (Remastered)".into(), None)
        );
    }

    #[test]
    fn track_names_yield_number_and_title() {
        assert_eq!(
            parse_track_stem("02 - Alison Hell"),
            (Some(2), "Alison Hell".into())
        );
        assert_eq!(
            parse_track_stem("3. W.T.Y.D."),
            (Some(3), "W.T.Y.D.".into())
        );
        assert_eq!(parse_track_stem("Ligeia"), (None, "Ligeia".into()));
        assert_eq!(parse_track_stem("1984"), (None, "1984".into()));
    }

    #[test]
    fn clock_formats_short_and_long_positions() {
        assert_eq!(format_clock(79.4), "1:19");
        assert_eq!(format_clock(300.0), "5:00");
        assert_eq!(format_clock(4320.0), "1:12:00");
        assert_eq!(format_clock(f64::NAN), "0:00");
    }

    #[test]
    fn scan_reads_albums_tracks_covers_and_durations() {
        let root = tempfile::tempdir().unwrap();
        let alice = root.path().join("Annihilator - Alice In Hell (1989)");
        fs::create_dir(&alice).unwrap();
        fs::write(alice.join("01 - Crystal Ann.wav"), wav(2)).unwrap();
        fs::write(alice.join("02 - Alison Hell.wav"), wav(3)).unwrap();
        fs::write(alice.join("cover.png"), b"png").unwrap();
        fs::write(alice.join("notes.txt"), b"x").unwrap();
        let nested = root.path().join("Dream Theater").join("Octavarium (2005)");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("1 The Root of All Evil.wav"), wav(1)).unwrap();
        fs::create_dir(root.path().join("Empty")).unwrap();

        let albums = scan_library(root.path());
        assert_eq!(albums.len(), 2);
        let alice_album = albums.iter().find(|a| a.title == "Alice In Hell").unwrap();
        assert_eq!(alice_album.artist.as_deref(), Some("Annihilator"));
        assert_eq!(alice_album.byline(), "Annihilator · 1989");
        assert_eq!(
            alice_album.cover.as_deref(),
            Some(alice.join("cover.png").as_path())
        );
        let titles: Vec<_> = alice_album
            .tracks
            .iter()
            .map(|t| t.title.as_str())
            .collect();
        assert_eq!(titles, ["Crystal Ann", "Alison Hell"]);
        assert_eq!(alice_album.tracks[1].duration, Some(3.0));
        assert_eq!(alice_album.summary(), "1989 · 2 songs · 1 min");
        let octavarium = albums.iter().find(|a| a.title == "Octavarium").unwrap();
        assert_eq!(octavarium.artist.as_deref(), Some("Dream Theater"));
        assert_eq!(octavarium.year, Some(2005));

        let (album, index) = locate_track(&albums, &alice.join("02 - Alison Hell.wav")).unwrap();
        assert_eq!((album.title.as_str(), index), ("Alice In Hell", 1));
        assert!(alice_album.matches("annihil"));
        assert!(!alice_album.matches("theater"));
    }

    // A FLAC STREAMINFO block followed by standard, little-endian Vorbis comments.
    fn tagged_flac(fields: &[&str]) -> Vec<u8> {
        let mut data = b"fLaC\x00\x00\x00\x22".to_vec();
        data.resize(42, 0);
        data[18..26].copy_from_slice(&((44100_u64 << 44) | (15 << 36) | 88200).to_be_bytes());
        let mut tags = vec![0; 4];
        tags.extend((fields.len() as u32).to_le_bytes());
        for field in fields {
            tags.extend((field.len() as u32).to_le_bytes());
            tags.extend(field.as_bytes());
        }
        data.extend((0x84000000_u32 | tags.len() as u32).to_be_bytes());
        data.extend(tags);
        data
    }

    #[test]
    fn a_numbered_disc_uses_embedded_names_and_track_order() {
        let root = tempfile::tempdir().unwrap();
        let disc = root.path().join("Disc");
        fs::create_dir(&disc).unwrap();
        for (file, number, title) in [
            ("01.flac", "TRACKNUMBER=02", "TITLE=After the Last Train"),
            ("02.flac", "TRACKNUMBER=01", "TITLE=Between Signals"),
        ] {
            fs::write(
                disc.join(file),
                tagged_flac(&[
                    "album=Evening Transit",
                    "ALBUMARTIST=Night Harbour",
                    "ARTIST=Guest",
                    "DATE=2026-02-05",
                    "GENRE=Ambient",
                    "DESCRIPTION=Two field recordings.",
                    number,
                    title,
                ]),
            )
            .unwrap();
        }
        let albums = scan_library(root.path());
        let album = &albums[0];
        assert_eq!(album.title, "Evening Transit");
        assert_eq!(album.artist.as_deref(), Some("Night Harbour"));
        assert_eq!(album.year, Some(2026));
        assert_eq!(album.overview.as_deref(), Some("Two field recordings."));
        assert_eq!(album.genres, ["Ambient"]);
        assert_eq!(album.tracks[0].title, "Between Signals");
        assert_eq!(album.tracks[0].number, Some(1));
        assert_eq!(album.tracks[1].title, "After the Last Train");
        assert_eq!(album.total_duration(), Some(4.0));
    }

    #[test]
    fn conflicting_album_tags_do_not_mislabel_a_compilation() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("Highlights (2024)");
        fs::create_dir(&dir).unwrap();
        for (disc, artist) in [("2", "Zed"), ("1", "Ana")] {
            let data = tagged_flac(&[
                &format!("ARTIST={artist}"),
                &format!("ALBUM={artist} Live"),
                &format!("DESCRIPTION=Track by {artist}"),
                &format!("DISCNUMBER={disc}"),
                "TRACKNUMBER=1",
                "TITLE=   ",
            ]);
            let name = if disc == "1" { "Zulu" } else { "Alfa" };
            fs::write(dir.join(format!("{name}.flac")), data).unwrap();
        }
        let albums = scan_library(root.path());
        let album = &albums[0];
        assert_eq!(album.title, "Highlights");
        assert_eq!(album.year, Some(2024));
        assert_eq!(album.artist, None);
        assert_eq!(album.overview, None);
        assert_eq!(album.tracks[0].title, "Zulu");
        assert_eq!(album.tracks[1].title, "Alfa");
    }

    #[test]
    fn malformed_tags_keep_the_file_playable_by_its_original_path() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("Singer - Versions");
        fs::create_dir(&dir).unwrap();
        let path = dir.join("03 - Encore.flac");
        fs::write(&path, b"fLaC\x04\x00\x00\x10broken").unwrap();
        let albums = scan_library(root.path());
        let (album, index) = locate_track(&albums, &path).unwrap();
        assert_eq!(album.title, "Versions");
        assert_eq!(album.artist.as_deref(), Some("Singer"));
        assert_eq!(album.tracks[index].number, Some(3));
        assert_eq!(album.tracks[index].title, "Encore");
        assert!(album.genres.is_empty());
    }

    #[test]
    fn missing_library_is_empty() {
        assert!(scan_library(Path::new("/nonexistent/music/root")).is_empty());
    }
}
