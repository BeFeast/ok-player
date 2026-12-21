//! Read text only during the background scan. Artwork is loaded separately.
use lofty::config::ParseOptions;
use lofty::prelude::{Accessor, ItemKey, TaggedFileExt};
use lofty::probe::Probe;
use std::path::Path;

#[derive(Default)]
pub(super) struct Tags {
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub artist: Option<String>,
    pub year: Option<u32>,
    pub genres: Vec<String>,
    pub overview: Option<String>,
    pub disc: Option<u32>,
    pub number: Option<u32>,
    pub title: Option<String>,
}

fn clean(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() || value.contains('\0') || value.len() > 16 * 1024 {
        return None;
    }
    Some(value.split_whitespace().collect::<Vec<_>>().join(" "))
}

pub(super) fn read(path: &Path) -> Option<Tags> {
    let options = ParseOptions::new()
        .read_properties(false)
        .read_cover_art(false);
    let file = Probe::open(path).ok()?.options(options).read().ok()?;
    let tag = file.primary_tag().or_else(|| file.first_tag())?;
    let text = |key| tag.get_strings(key).find_map(clean);
    Some(Tags {
        album: text(ItemKey::AlbumTitle),
        album_artist: text(ItemKey::AlbumArtist),
        artist: text(ItemKey::TrackArtist),
        year: tag
            .date()
            .map(|d| u32::from(d.year))
            .filter(|year| *year > 0),
        genres: tag
            .get_strings(ItemKey::Genre)
            .filter_map(clean)
            .take(8)
            .collect(),
        overview: text(ItemKey::Description),
        disc: tag.disk().filter(|n| *n > 0),
        number: tag.track().filter(|n| *n > 0),
        title: text(ItemKey::TrackTitle),
    })
}

/// Missing values are fine. Never present the first song's artist as the
/// album artist of a compilation, or its notes as the notes for every song.
pub(super) fn shared<T: Eq>(mut values: impl Iterator<Item = T>) -> Option<T> {
    let first = values.next()?;
    values.all(|value| value == first).then_some(first)
}
