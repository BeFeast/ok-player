use std::fmt;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::playlist::PlaylistItem;

pub fn write<'a>(paths: impl IntoIterator<Item = &'a str>) -> String {
    let mut text = String::from("#EXTM3U\n");
    for path in paths {
        text.push_str(path);
        text.push('\n');
    }
    text
}

pub fn parse(text: &str, base_dir: Option<&Path>) -> Vec<String> {
    text.split('\n')
        .filter_map(|raw| parse_line(raw, base_dir))
        .collect()
}

/// Ensure a chosen M3U save destination carries an extension (defaulting to `.m3u`).
pub fn normalize_save_path(mut path: PathBuf) -> PathBuf {
    if path
        .extension()
        .is_none_or(|extension| extension.is_empty())
    {
        path.set_extension("m3u");
    }
    path
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedM3u {
    pub path: PathBuf,
    pub count: usize,
}

#[derive(Debug)]
pub enum SaveM3uError {
    Empty,
    InvalidPath,
    Io(io::Error),
}

impl fmt::Display for SaveM3uError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("No playlist to save"),
            Self::InvalidPath => f.write_str("Invalid playlist destination path"),
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for SaveM3uError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Empty | Self::InvalidPath => None,
        }
    }
}

/// An M3U has no way to represent a profile-bound Jellyfin edition. Even an
/// expired decoder grant must never end up in an exported document.
pub fn can_save(items: &[PlaylistItem]) -> bool {
    !items.is_empty()
        && !items.iter().any(|item| {
            matches!(item, PlaylistItem::Url(location) if crate::jellyfin::is_direct_play(location))
        })
}

/// Atomically save ordered playlist items as an `#EXTM3U` document.
pub fn save_items(path: PathBuf, items: &[PlaylistItem]) -> Result<SavedM3u, SaveM3uError> {
    if items.is_empty() {
        return Err(SaveM3uError::Empty);
    }
    if !can_save(items) {
        return Err(SaveM3uError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Jellyfin streams cannot be saved in an M3U file.",
        )));
    }
    if path.as_os_str().is_empty() || path.file_name().is_none() {
        return Err(SaveM3uError::InvalidPath);
    }
    let target = normalize_save_path(path);
    let entries: Vec<String> = items.iter().map(PlaylistItem::m3u_entry).collect();
    let text = write(entries.iter().map(String::as_str));
    let parent = target
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut staging = tempfile::NamedTempFile::new_in(parent).map_err(SaveM3uError::Io)?;
    staging
        .write_all(text.as_bytes())
        .map_err(SaveM3uError::Io)?;
    staging
        .persist(&target)
        .map_err(|error| SaveM3uError::Io(error.error))?;
    Ok(SavedM3u {
        path: target,
        count: entries.len(),
    })
}

fn parse_line(raw: &str, base_dir: Option<&Path>) -> Option<String> {
    let line = raw.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }

    let absolute = Path::new(line).is_absolute() || line.contains("://");
    if absolute || base_dir.is_none() {
        return Some(line.to_owned());
    }

    let combined = base_dir.expect("checked above").join(line);
    Some(full_path(combined).to_string_lossy().into_owned())
}

fn full_path(path: PathBuf) -> PathBuf {
    std::path::absolute(&path).unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_emits_header_then_one_path_per_line() {
        let text = write([r"C:\v\a.mkv", r"C:\v\b.mkv"]);

        assert_eq!(text, "#EXTM3U\nC:\\v\\a.mkv\nC:\\v\\b.mkv\n");
    }

    #[test]
    fn parse_keeps_order_skips_directives_and_blanks() {
        let text = "#EXTM3U\n#EXTINF:123,Title\n\n  C:\\v\\b.mkv  \nC:\\v\\a.mkv\n";
        let entries = parse(text, None);

        assert_eq!(entries, [r"C:\v\b.mkv", r"C:\v\a.mkv"]);
    }

    #[test]
    fn parse_resolves_relative_passes_through_absolute_and_urls() {
        let base_dir = std::env::temp_dir();
        let absolute = if cfg!(windows) {
            r"C:\other\ep2.mkv"
        } else {
            "/other/ep2.mkv"
        };
        let text = format!("ep1.mkv\n{absolute}\nhttps://host/ep3.mp4\n");

        let entries = parse(&text, Some(&base_dir));

        assert_eq!(
            entries[0],
            full_path(base_dir.join("ep1.mkv")).to_string_lossy()
        );
        assert_eq!(entries[1], absolute);
        assert_eq!(entries[2], "https://host/ep3.mp4");
    }

    #[test]
    fn round_trips() {
        let paths = [r"C:\v\1.mkv", r"C:\v\2.mkv", r"C:\v\3.mkv"];
        let back = parse(&write(paths), None);

        assert_eq!(back, paths);
    }

    #[test]
    fn normalize_save_path_appends_m3u_only_when_extension_is_absent() {
        assert_eq!(
            normalize_save_path(PathBuf::from("/tmp/queue")),
            PathBuf::from("/tmp/queue.m3u")
        );
        assert_eq!(
            normalize_save_path(PathBuf::from("/tmp/queue.m3u8")),
            PathBuf::from("/tmp/queue.m3u8")
        );
    }

    #[test]
    fn save_items_writes_ordered_local_and_url_sources_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let items = vec![
            PlaylistItem::Local(dir.path().join("first.mp4")),
            PlaylistItem::Url("http://127.0.0.1:8080/stream.mp4".to_owned()),
            PlaylistItem::Local(dir.path().join("second.mkv")),
        ];

        let saved = save_items(dir.path().join("my-queue"), &items).unwrap();
        assert_eq!(saved.count, 3);
        assert_eq!(saved.path, dir.path().join("my-queue.m3u"));

        let content = std::fs::read_to_string(&saved.path).unwrap();
        let reparsed: Vec<PlaylistItem> = parse(&content, saved.path.parent())
            .iter()
            .filter_map(|entry| PlaylistItem::from_m3u_entry(entry))
            .collect();
        assert_eq!(reparsed, items);
    }

    #[test]
    fn exporting_a_mixed_queue_never_writes_jellyfin_grants_or_replaces_a_saved_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("saved.m3u");
        let original = "#EXTM3U\nintro.flac\n";
        std::fs::write(&path, original).unwrap();
        let items = [
            PlaylistItem::Local(dir.path().join("intro.flac")),
            PlaylistItem::Url("okpjellyfin://temporary/Jellyfin.mkv".to_owned()),
        ];
        let error = save_items(path.clone(), &items).unwrap_err();
        assert!(error.to_string().contains("Jellyfin"));
        assert_eq!(std::fs::read_to_string(path).unwrap(), original);
    }

    #[test]
    fn save_items_rejects_empty_playlist_and_missing_parent() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            save_items(dir.path().join("empty.m3u"), &[]),
            Err(SaveM3uError::Empty)
        ));
        let item = vec![PlaylistItem::Local(dir.path().join("clip.mp4"))];
        assert!(matches!(
            save_items(dir.path().join("no-such-dir/queue.m3u"), &item),
            Err(SaveM3uError::Io(_))
        ));
    }
}
