//! The sounds of a film for a player that gets one of them in its stream. Another one is another
//! stream, which begins at the same place.
use super::{subtitles::shown_title, tv_subtitles::plain};
use crate::{
    playing_tracks::{PlayingTrack, TrackId},
    subtitle_sidecars::Language,
};
use serde_json::Value;
use std::collections::HashSet;

pub(super) struct Sounds {
    pub(super) tracks: Vec<PlayingTrack>,
    indices: Vec<i64>,
    /// The place of the one that plays.
    on: Option<usize>,
    wanted: bool,
}

impl Sounds {
    /// `wanted` counts only if it is a sound of this very file.
    pub(super) fn of(film: &str, source: &Value, wanted: Option<TrackId>) -> Self {
        let streams = source["MediaStreams"].as_array().into_iter().flatten();
        let mut rows: Vec<(i64, &Value)> = streams
            .filter(|row| row["Type"] == "Audio")
            .filter_map(|row| Some((row["Index"].as_i64().filter(|index| *index >= 0)?, row)))
            .collect();
        rows.sort_by_key(|(index, _)| *index);
        // Which of two with one number the server would send is not known.
        let count = |index| rows.iter().filter(|(other, _)| *other == index).count();
        let rows: Vec<_> = rows.iter().filter(|(at, _)| count(*at) == 1).collect();
        let tracks: Vec<_> = names(&rows.iter().map(|(_, row)| *row).collect::<Vec<_>>())
            .into_iter()
            .zip(&rows)
            .map(|(name, (index, row))| {
                let codec = row["Codec"].as_str().unwrap_or("");
                let language = row["Language"].as_str().unwrap_or("");
                let track = format!("audio {index} {codec} {language}");
                let id = TrackId::of(film, &track);
                PlayingTrack { id, name }
            })
            .collect();
        let chosen = wanted.and_then(|id| tracks.iter().position(|track| track.id == id));
        // Unasked the server takes the first one that has channels.
        let has_channels = |(_, row): &&(i64, &Value)| row["Channels"].as_u64() > Some(0);
        let first = rows.iter().position(has_channels);
        let on = chosen.or(first).or((!rows.is_empty()).then_some(0));
        Self {
            tracks,
            indices: rows.iter().map(|(index, _)| *index).collect(),
            on,
            wanted: chosen.is_some(),
        }
    }

    pub(super) fn on(&self) -> Option<TrackId> {
        self.on.map(|at| self.tracks[at].id)
    }

    /// The number of the sound that the viewer chose. None leaves it to the server.
    pub(super) fn chosen(&self) -> Option<i64> {
        self.on.filter(|_| self.wanted).map(|at| self.indices[at])
    }
}

/// The film as if it had only this sound.
pub(super) fn only(source: &Value, index: i64) -> Value {
    let mut source = source.clone();
    if let Some(streams) = source["MediaStreams"].as_array_mut() {
        streams.retain(|row| row["Type"] != "Audio" || row["Index"].as_i64() == Some(index));
    }
    source
}

/// MP4 files carry a name for the part of a player that reads the track, such as `SoundHandler` or
/// `GPAC ISO Audio Handler`. It tells the viewer nothing.
fn is_handler(title: &str) -> bool {
    title.to_lowercase().trim_end().ends_with("handler")
}

/// The language and the title. Where two would read the same, the channels and the codec too, and in
/// the end a number.
fn names(rows: &[&Value]) -> Vec<String> {
    let mut names: Vec<String> = rows
        .iter()
        .map(|row| {
            let language = Language::of_code(row["Language"].as_str().unwrap_or(""));
            let title = shown_title(row).filter(|title| !is_handler(title));
            let title = title.map(plain);
            match (language, title) {
                (Some(language), Some(title)) if title.contains(language.name()) => title,
                (Some(language), Some(title)) => format!("{} · {title}", language.name()),
                (Some(language), None) => language.name().to_owned(),
                (None, Some(title)) => title,
                (None, None) => "Audio".to_owned(),
            }
        })
        .collect();
    let channels = |row: &Value| match row["Channels"].as_u64()? {
        0 => None,
        1 => Some("Mono".to_owned()),
        2 => Some("Stereo".to_owned()),
        6 => Some("5.1".to_owned()),
        8 => Some("7.1".to_owned()),
        count => Some(format!("{count} channels")),
    };
    let codec = |row: &Value| {
        let codec = plain(row["Codec"].as_str()?).to_ascii_uppercase();
        (!codec.is_empty()).then_some(codec)
    };
    for more in [&channels as &dyn Fn(&Value) -> Option<String>, &codec] {
        let before = names.clone();
        for (at, row) in rows.iter().enumerate() {
            let is_double = before.iter().filter(|name| **name == before[at]).count() > 1;
            if is_double && let Some(more) = more(row) {
                names[at] = format!("{} · {more}", before[at]);
            }
        }
    }
    let mut seen = HashSet::new();
    for name in &mut names {
        let (base, mut count) = (name.clone(), 1);
        while !seen.insert(name.clone()) {
            count += 1;
            *name = format!("{base} {count}");
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn film(rows: &[(i64, &str, &str, &str, u32)]) -> Value {
        let rows = rows
            .iter()
            .map(|(index, language, title, codec, channels)| {
                json!({"Type":"Audio","Index":index,"Language":language,"Title":title,
                "Codec":codec,"Channels":channels})
            });
        json!({"MediaStreams":rows.collect::<Vec<_>>()})
    }

    #[test]
    fn every_sound_has_a_name_of_its_own() {
        let film = film(&[
            (1, "rus", "Dubbed", "ac3", 6),
            (2, "eng", "", "truehd", 8),
            (3, "eng", "", "ac3", 6),
            (4, "eng", "", "aac", 6),
            (5, "eng", "English commentary", "aac", 2),
            (6, "heb", "עברית", "aac", 2),
            (7, "und", "https://example.com/x", "aac", 2),
            (8, "", "", "aac", 2),
            (9, "fra", "GPAC ISO Audio Handler", "aac", 2),
            (10, "deu", "SoundHandler", "aac", 2),
        ]);
        let sounds = Sounds::of("film", &film, None);
        let names: Vec<_> = sounds.tracks.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "Russian · Dubbed",
                "English · 7.1",
                "English · 5.1 · AC3",
                "English · 5.1 · AAC",
                "English commentary",
                "Hebrew · עברית",
                "Audio · Stereo · AAC",
                "Audio · Stereo · AAC 2",
                "French",
                "German",
            ]
        );
    }

    #[test]
    fn a_sound_of_another_film_changes_nothing() {
        let film = film(&[
            (3, "eng", "", "ac3", 6),
            (1, "rus", "", "dts", 0),
            (2, "heb", "", "aac", 2),
        ]);
        let plain = Sounds::of("film", &film, None);
        // The first one that has channels, by its number.
        assert_eq!(
            (plain.on(), plain.chosen()),
            (Some(plain.tracks[1].id), None)
        );
        let english = plain.tracks[2].id;
        let chosen = Sounds::of("film", &film, Some(english));
        assert_eq!((chosen.on(), chosen.chosen()), (Some(english), Some(3)));
        let late = Sounds::of("next film", &film, Some(english));
        assert_eq!(late.chosen(), None);
        assert_ne!(late.on(), Some(english));
        assert_eq!(Sounds::of("film", &json!({}), None).on(), None);
    }
}
