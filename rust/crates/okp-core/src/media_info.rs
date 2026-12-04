//! Media information presentation shared by native session clients.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::player::TrackKind;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaInfo {
    pub title: String,
    pub path: Option<String>,
    pub sections: Vec<InfoSection>,
    pub tracks: Vec<InfoTrack>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InfoSection {
    pub title: String,
    pub rows: Vec<InfoRow>,
}

impl InfoSection {
    pub fn new(title: &str) -> Self {
        Self {
            title: title.to_owned(),
            rows: Vec::new(),
        }
    }

    pub fn add(&mut self, label: &str, value: impl Into<String>) {
        let value = value.into();
        if !value.trim().is_empty() {
            self.rows.push(InfoRow {
                label: label.to_owned(),
                value,
            });
        }
    }

    pub fn add_option(&mut self, label: &str, value: Option<String>) {
        if let Some(value) = value {
            self.add(label, value);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InfoRow {
    pub label: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InfoTrack {
    pub id: i64,
    pub kind: TrackKind,
    pub selected: bool,
    pub external: bool,
    pub default: bool,
    pub title: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaInformation {
    pub title: String,
    pub summary: Vec<InfoSection>,
    pub streams: Vec<InfoSection>,
    pub tracks: Vec<InfoTrack>,
    pub statistics: Vec<InfoSection>,
    pub clipboard_text: String,
}

impl MediaInformation {
    /// The logical source may differ from the input libmpv actually opened
    /// (cached media, a resolved stream, or an input with embedded credentials).
    /// Only use its basename for display. Never put a locator on the clipboard.
    pub fn project(info: &MediaInfo, local_source: Option<&Path>) -> Self {
        let title = local_source
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned())
            .or_else(|| {
                info.sections
                    .iter()
                    .find(|section| section.title == "Tags")?
                    .rows
                    .iter()
                    .find(|row| row.label == "Title")
                    .map(|row| row.value.clone())
            })
            .unwrap_or_else(|| "Media".to_owned());
        let mut summary = Vec::new();
        let mut streams = Vec::new();
        let mut statistics = Vec::new();
        for section in &info.sections {
            if section.title == "Playback" {
                split_statistics(section, &mut statistics);
                continue;
            }
            let mut visible = InfoSection::new(&section.title);
            visible.rows.extend(
                section
                    .rows
                    .iter()
                    .filter(|row| row.label != "Path" && reported_value(&row.value))
                    .cloned(),
            );
            if visible.rows.is_empty() {
                continue;
            }
            match visible.title.as_str() {
                "File" | "Chapters" | "Tags" => summary.push(visible),
                _ => streams.push(visible),
            }
        }
        let tracks = info.tracks.clone();
        let clipboard_text = clipboard_text(&summary, &streams, &tracks, &statistics);
        Self {
            title,
            summary,
            streams,
            tracks,
            statistics,
            clipboard_text,
        }
    }
}

fn reported_value(value: &str) -> bool {
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "" | "unknown" | "n/a"
    )
}

fn split_statistics(section: &InfoSection, output: &mut Vec<InfoSection>) {
    let mut decode = InfoSection::new("Decode & Render");
    let mut performance = InfoSection::new("Performance");
    let mut display = InfoSection::new("Display & Output");
    for row in section.rows.iter().filter(|row| reported_value(&row.value)) {
        let target = match row.label.as_str() {
            "Presented FPS"
            | "Presented Frames"
            | "A/V Sync"
            | "Dropped Frames"
            | "Decoder Dropped Frames"
            | "Delayed Frames"
            | "Cache"
            | "Position" => &mut performance,
            "Display FPS" | "Sync Mode" => &mut display,
            _ => &mut decode,
        };
        target.rows.push(row.clone());
    }
    output.extend(
        [decode, performance, display]
            .into_iter()
            .filter(|section| !section.rows.is_empty()),
    );
}

fn clipboard_text(
    summary: &[InfoSection],
    streams: &[InfoSection],
    tracks: &[InfoTrack],
    statistics: &[InfoSection],
) -> String {
    let mut lines = vec!["OK Player Media Information".to_owned()];
    for section in summary.iter().chain(streams).chain(statistics) {
        // Tags and titles are arbitrary media text. Even otherwise harmless
        // display fields can contain a path, a locator, or injected new lines.
        let fields = section.rows.iter().filter(|row| {
            section.title != "Tags"
                && !matches!(
                    row.label.as_str(),
                    "Path" | "Title" | "First" | "Track" | "Language"
                )
                && !row
                    .value
                    .replace(" / ", "")
                    .contains(['/', '\\', '@', '%', '?', '#'])
                && !row.value.chars().any(char::is_control)
        });
        let rows: Vec<_> = fields
            .map(|row| format!("{}: {}", row.label, row.value))
            .collect();
        if !rows.is_empty() {
            lines.extend([String::new(), section.title.clone()]);
            lines.extend(rows);
        }
    }
    if !tracks.is_empty() {
        lines.extend([String::new(), "Tracks".to_owned()]);
        for track in tracks {
            let selected = if track.selected { " · Selected" } else { "" };
            let external = if track.external { " · External" } else { "" };
            let default = if track.default { " · Default" } else { "" };
            let kind = match track.kind {
                TrackKind::Audio => "Audio",
                TrackKind::Subtitle => "Subtitle",
            };
            lines.push(format!("{kind} #{}{selected}{external}{default}", track.id));
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_omits_locators_and_untrusted_metadata_but_preserves_diagnostics() {
        let mut file = InfoSection::new("File");
        file.add("Container", "Matroska / WebM");
        file.add("Path", "/private/example.mkv");
        let mut video = InfoSection::new("Video");
        video.add("Resolution", "640 x 360");
        video.add("Dynamic Range", "Unknown");
        let mut tags = InfoSection::new("Tags");
        tags.add(
            "Comment",
            "https://user:secret@example.invalid/watch?token=secret",
        );
        let mut stats = InfoSection::new("Playback");
        stats.add("Dropped Frames", "0");
        stats.add("Video Output", "file:///private/video-output");
        let info = MediaInfo {
            title: "https://example.invalid/file".to_owned(),
            path: Some("/private/example.mkv".to_owned()),
            sections: vec![file, video, tags, stats],
            tracks: vec![InfoTrack {
                id: 1,
                kind: TrackKind::Subtitle,
                selected: true,
                external: true,
                default: false,
                title: "C:\\private\\captions.srt".to_owned(),
                detail: "External".to_owned(),
            }],
        };

        let view = MediaInformation::project(&info, Some(Path::new("/private/example.mkv")));
        assert_eq!(view.title, "example.mkv");
        assert_eq!(view.summary[0].rows.len(), 1);
        assert_eq!(view.summary[1].rows[0].label, "Comment");
        assert_eq!(view.streams[0].rows.len(), 1);
        assert_eq!(view.statistics[1].title, "Performance");
        assert_eq!(
            view.clipboard_text,
            "OK Player Media Information\n\nFile\nContainer: Matroska / WebM\n\nVideo\nResolution: 640 x 360\n\nPerformance\nDropped Frames: 0\n\nTracks\nSubtitle #1 · Selected · External"
        );
        assert_eq!(MediaInformation::project(&info, None).title, "Media");
    }
}
