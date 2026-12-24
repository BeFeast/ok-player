//! Media Information sheet for every shell (#993).
//!
//! A shell that inspects its own engine (Linux GTK) reads libmpv's inspection
//! ([`MediaInfo`]) and hands it here with the title it shows for the item; a
//! session shell (macOS) gets the same sheet from `Query::MediaInformation`.
//! The sheet is what the window renders: the Streams tab (stream sections and
//! track groups), the Stats tab (playback diagnostics grouped for reading), the
//! footer path and the Copy all text. Reading the engine, the clipboard and the
//! window itself stay in the shell.
//!
//! The sheet follows the Linux window, the reference presentation.

use okp_core::description_text::{self, DescriptionPart};
use okp_core::hdr::DynamicRangeState;
use okp_core::media_info::{InfoRow, InfoSection, InfoTrack, MediaInfo};
use okp_core::player::TrackKind;
use okp_core::web_page::WebPage;
use okp_core::youtube_access::{YoutubeVideo, YoutubeVideoDetails};
use serde::{Deserialize, Serialize};

/// Shown in the Streams tab when the engine reported no stream and no track.
pub const NO_STREAMS_MESSAGE: &str = "No stream information available";
/// Shown in the Stats tab when the engine reported no playback diagnostics.
pub const NO_STATS_MESSAGE: &str = "No playback diagnostics available";

#[must_use]
pub fn is_address(text: &str) -> bool {
    let text = text.trim();
    text.contains("://")
        || text.starts_with('/')
        || text
            .split_once('?')
            .is_some_and(|(_, query)| query.contains('='))
}

pub fn remove_network_addresses(info: &mut MediaInfo) {
    for section in &mut info.sections {
        section
            .rows
            .retain(|row| !row.label.eq_ignore_ascii_case("Path") && !is_address(&row.value));
    }
    for track in &mut info.tracks {
        if is_address(&track.title) {
            track.title = format!("Track {}", track.id);
        }
        if is_address(&track.detail) {
            track.detail.clear();
        }
    }
}

/// What the engine reports of a copy that is still downloading and is not true of the
/// video: the size of the file so far, the bitrate worked out from it, and the cache's
/// own file name as the title of the audio.
pub fn remove_partial_copy_details(info: &mut MediaInfo, audio_file_name: &str) {
    for section in &mut info.sections {
        section.rows.retain(|row| {
            !row.label.eq_ignore_ascii_case("Size")
                && !row.label.eq_ignore_ascii_case("Average Bitrate")
        });
    }
    for track in &mut info.tracks {
        if !audio_file_name.is_empty() && track.title == audio_file_name {
            track.title = format!("Track {}", track.id);
        }
    }
}

/// What the shell knows when it opens Media Information.
#[derive(Debug, Clone, Copy)]
pub struct MediaInfoInput<'a> {
    /// The engine's inspection of the loaded item.
    pub info: &'a MediaInfo,
    /// The title the shell shows for the item; `None` or empty keeps the engine's.
    pub display_title: Option<&'a str>,
    /// How this platform handles HDR, shown right after a `Dynamic Range` row
    /// that reports HDR. `None` adds nothing.
    pub hdr_handling: Option<&'a str>,
    /// The app build for the Copy all header, e.g. `1.4.0 (abc1234)`.
    pub app_build: &'a str,
    /// The platform for the Copy all header, e.g. `Linux GTK4 / libmpv`.
    pub platform: &'a str,
}

/// One label/value row of a sheet section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SheetRow {
    pub label: String,
    pub value: String,
    /// A headline diagnostic (currently active HDR) the shell accents.
    pub highlight: bool,
}

/// A titled group of rows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SheetSection {
    pub title: String,
    pub rows: Vec<SheetRow>,
}

/// One audio or subtitle track of the Streams tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackRow {
    /// `#0:<id>` for an embedded track, `ext` for an external file.
    pub id_label: String,
    pub title: String,
    /// Empty when the engine reported none.
    pub detail: String,
    pub selected: bool,
    /// What the selected track is (`ON`, `DEFAULT`, `EXT`); `None` when not selected.
    pub badge: Option<String>,
}

/// The audio or the subtitle tracks, with a counted title (`Audio · 2 tracks`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackGroup {
    pub kind: TrackKind,
    pub title: String,
    pub tracks: Vec<TrackRow>,
}

/// Everything the Media Information window shows, in display order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaInfoSheet {
    /// The item's title under the window heading.
    pub title: String,
    /// The footer path, when the engine reported one.
    pub path: Option<String>,
    /// Only present for a verified YouTube video page on the active load.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub youtube: Option<YoutubeVideo>,
    /// The same for a Facebook or Instagram video page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_page: Option<WebPage>,
    /// The page's description cut into plain text, time codes and links, ready
    /// to draw ([`Self::describe`]). Empty without a description.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub description_parts: Vec<DescriptionPart>,
    /// Stream sections of the Streams tab (every engine section but playback
    /// diagnostics, without the path row).
    pub streams: Vec<SheetSection>,
    /// Audio, then subtitle tracks; a kind without tracks has no group.
    pub track_groups: Vec<TrackGroup>,
    /// Set when the Streams tab has nothing else to show.
    pub streams_empty: Option<String>,
    /// Playback diagnostics of the Stats tab, grouped for reading.
    pub stats: Vec<SheetSection>,
    /// Set when the Stats tab has nothing else to show.
    pub stats_empty: Option<String>,
    /// The Copy all text.
    pub clipboard_text: String,
}

impl MediaInfoSheet {
    #[must_use]
    pub fn from_input(input: &MediaInfoInput<'_>) -> Self {
        let info = input.info;
        let title = input
            .display_title
            .filter(|title| !title.is_empty())
            .unwrap_or(&info.title)
            .to_owned();
        let streams: Vec<SheetSection> = info
            .sections
            .iter()
            .filter(|section| !is_playback(section))
            .filter_map(|section| display_section(section, true, input.hdr_handling))
            .map(sheet_section)
            .collect();
        let track_groups: Vec<TrackGroup> = [TrackKind::Audio, TrackKind::Subtitle]
            .into_iter()
            .filter_map(|kind| track_group(&info.tracks, kind))
            .collect();
        let stats: Vec<SheetSection> = stats_sections(info)
            .into_iter()
            .map(sheet_section)
            .collect();
        let streams_empty =
            (streams.is_empty() && track_groups.is_empty()).then(|| NO_STREAMS_MESSAGE.to_owned());
        let stats_empty = stats.is_empty().then(|| NO_STATS_MESSAGE.to_owned());
        let clipboard_text = clipboard_text(input, &title);
        Self {
            title,
            path: info.path.clone(),
            youtube: None,
            web_page: None,
            description_parts: Vec::new(),
            streams,
            track_groups,
            streams_empty,
            stats,
            stats_empty,
            clipboard_text,
        }
    }

    /// Cut the page's description into [`Self::description_parts`]. Call it
    /// after the page changes. `length` is that of the video now loaded, `None`
    /// when it is live or not known.
    pub fn describe(&mut self, length: Option<f64>) {
        let text = self
            .youtube
            .as_ref()
            .and_then(|video| video.description.as_deref())
            .or_else(|| self.web_page.as_ref()?.description.as_deref());
        self.description_parts = text
            .map(|text| description_text::parts(text, length))
            .unwrap_or_default();
    }

    /// The verified public page of this sheet's video, if any: the address in
    /// `path`, in exactly the form the core gives it.
    #[must_use]
    pub fn public_page(&self) -> Option<PublicPage<'_>> {
        let page = if let Some(video) = self.youtube.as_ref() {
            (YoutubeVideo::from_page(&video.page_url, None, None)?.page_url == video.page_url)
                .then_some(PublicPage {
                    site: "YouTube",
                    page_url: &video.page_url,
                    description: video.description.as_deref(),
                    details: &video.details,
                })
        } else {
            let page = self.web_page.as_ref()?;
            let known = WebPage::from_page(&page.page_url)?;
            (known.page_url == page.page_url && known.site == page.site).then_some(PublicPage {
                site: &page.site,
                page_url: &page.page_url,
                description: page.description.as_deref(),
                details: &page.details,
            })
        }?;
        (self.path.as_deref() == Some(page.page_url)).then_some(page)
    }
}

/// What the About tab shows, whatever site the video is from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PublicPage<'a> {
    pub site: &'a str,
    pub page_url: &'a str,
    pub description: Option<&'a str>,
    pub details: &'a YoutubeVideoDetails,
}

/// Whether a row carries a headline diagnostic: a `Dynamic Range` that is HDR.
#[must_use]
pub fn is_highlight(label: &str, value: &str) -> bool {
    label.eq_ignore_ascii_case("Dynamic Range")
        && DynamicRangeState::from_media_info_value(Some(value)) == DynamicRangeState::Hdr
}

fn is_playback(section: &InfoSection) -> bool {
    section.title.eq_ignore_ascii_case("Playback")
}

fn sheet_section(section: InfoSection) -> SheetSection {
    SheetSection {
        rows: section
            .rows
            .into_iter()
            .map(|row| SheetRow {
                highlight: is_highlight(&row.label, &row.value),
                label: row.label,
                value: row.value,
            })
            .collect(),
        title: section.title,
    }
}

/// A section as the window shows it: without the path row when asked, with the
/// platform's HDR handling after an HDR `Dynamic Range`, and with the engine's
/// tone mapping named as such. `None` when nothing is left.
fn display_section(
    section: &InfoSection,
    exclude_path: bool,
    hdr_handling: Option<&str>,
) -> Option<InfoSection> {
    let mut rows: Vec<InfoRow> = section
        .rows
        .iter()
        .filter(|row| !exclude_path || !row.label.eq_ignore_ascii_case("Path"))
        .cloned()
        .collect();

    if section.title.eq_ignore_ascii_case("Video")
        && let Some(handling) = hdr_handling
    {
        let hdr_row = rows.iter().position(|row| {
            row.label.eq_ignore_ascii_case("Dynamic Range")
                && DynamicRangeState::from_media_info_value(Some(row.value.as_str()))
                    == DynamicRangeState::Hdr
        });
        if let Some(index) = hdr_row
            && !rows
                .iter()
                .any(|row| row.label.eq_ignore_ascii_case("HDR Handling"))
        {
            rows.insert(
                index + 1,
                InfoRow {
                    label: "HDR Handling".to_owned(),
                    value: handling.to_owned(),
                },
            );
        }
    }

    if is_playback(section) {
        for row in &mut rows {
            if row.label.eq_ignore_ascii_case("Tone Mapping") {
                row.label = "Engine Tone Mapping".to_owned();
            }
        }
    }

    (!rows.is_empty()).then(|| InfoSection {
        title: section.title.clone(),
        rows,
    })
}

fn stats_sections(info: &MediaInfo) -> Vec<InfoSection> {
    let Some(playback) = info
        .sections
        .iter()
        .find(|section| is_playback(section))
        .and_then(|section| display_section(section, false, None))
    else {
        return Vec::new();
    };
    let mut decode = InfoSection::new("Decode · Render");
    let mut live = InfoSection::new("Live · Performance");
    let mut display = InfoSection::new("Display · Output");
    for row in playback.rows {
        let target = match row.label.as_str() {
            "Hardware Decode" | "Video Output" | "Scaler" | "Engine Tone Mapping" => &mut decode,
            "A/V Sync" | "Dropped Frames" | "Delayed Frames" | "Cache" => &mut live,
            _ => &mut display,
        };
        target.rows.push(row);
    }
    [decode, live, display]
        .into_iter()
        .filter(|section| !section.rows.is_empty())
        .collect()
}

fn kind_label(kind: TrackKind) -> &'static str {
    match kind {
        TrackKind::Audio => "Audio",
        TrackKind::Subtitle => "Subtitle",
    }
}

fn track_group(tracks: &[InfoTrack], kind: TrackKind) -> Option<TrackGroup> {
    let tracks: Vec<TrackRow> = tracks
        .iter()
        .filter(|track| track.kind == kind)
        .map(|track| TrackRow {
            id_label: if track.external {
                "ext".to_owned()
            } else {
                format!("#0:{}", track.id)
            },
            title: track.title.clone(),
            detail: track.detail.clone(),
            selected: track.selected,
            badge: track.selected.then(|| {
                if track.external {
                    "EXT"
                } else if track.default {
                    "DEFAULT"
                } else {
                    "ON"
                }
                .to_owned()
            }),
        })
        .collect();
    if tracks.is_empty() {
        return None;
    }
    let count = tracks.len();
    Some(TrackGroup {
        kind,
        title: format!(
            "{} · {count} track{}",
            kind_label(kind),
            if count == 1 { "" } else { "s" }
        ),
        tracks,
    })
}

fn clipboard_text(input: &MediaInfoInput<'_>, title: &str) -> String {
    let info = input.info;
    let mut lines = vec![
        "OK Player Media Information".to_owned(),
        format!("App: OK Player {}", input.app_build),
        format!("Platform: {}", input.platform),
        String::new(),
        title.to_owned(),
    ];
    if let Some(path) = info.path.as_deref() {
        lines.push(format!("Path: {path}"));
    }
    for section in info
        .sections
        .iter()
        .filter_map(|section| display_section(section, false, input.hdr_handling))
    {
        lines.push(String::new());
        lines.push(section.title);
        for row in section.rows {
            lines.push(format!("{}: {}", row.label, row.value));
        }
    }
    if !info.tracks.is_empty() {
        lines.push(String::new());
        lines.push("Tracks".to_owned());
        for track in &info.tracks {
            let detail = if track.detail.is_empty() {
                String::new()
            } else {
                format!(" - {}", track.detail)
            };
            lines.push(format!(
                "{} #{}: {}{}",
                kind_label(track.kind),
                track.id,
                track.title,
                detail
            ));
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const HANDLING: &str = "Automatic · engine-managed";

    fn row(label: &str, value: &str) -> InfoRow {
        InfoRow {
            label: label.to_owned(),
            value: value.to_owned(),
        }
    }

    fn section(title: &str, rows: &[(&str, &str)]) -> InfoSection {
        InfoSection {
            title: title.to_owned(),
            rows: rows
                .iter()
                .map(|(label, value)| row(label, value))
                .collect(),
        }
    }

    fn track(id: i64, kind: TrackKind, selected: bool, external: bool, default: bool) -> InfoTrack {
        InfoTrack {
            id,
            kind,
            selected,
            external,
            default,
            title: format!("Track {id}"),
            detail: if id == 1 {
                String::new()
            } else {
                format!("Detail {id}")
            },
        }
    }

    fn sample() -> MediaInfo {
        MediaInfo {
            title: "engine-title.mkv".to_owned(),
            path: Some("/media/films/engine-title.mkv".to_owned()),
            sections: vec![
                section(
                    "File",
                    &[
                        ("Container", "Matroska"),
                        ("Path", "/media/films/engine-title.mkv"),
                    ],
                ),
                section(
                    "Video",
                    &[
                        ("Codec", "HEVC (H.265)"),
                        ("Dynamic Range", "HDR (PQ / ST 2084, BT.2020)"),
                        ("Resolution", "3840 x 2160"),
                    ],
                ),
                section(
                    "Playback",
                    &[
                        ("Hardware Decode", "vaapi"),
                        ("Tone Mapping", "bt.2390"),
                        ("Dropped Frames", "0"),
                        ("Display FPS", "60"),
                    ],
                ),
            ],
            tracks: vec![
                track(1, TrackKind::Audio, true, false, true),
                track(2, TrackKind::Audio, false, false, false),
                track(3, TrackKind::Subtitle, true, true, false),
            ],
        }
    }

    fn input<'a>(info: &'a MediaInfo, display_title: Option<&'a str>) -> MediaInfoInput<'a> {
        MediaInfoInput {
            info,
            display_title,
            hdr_handling: Some(HANDLING),
            app_build: "1.4.0 (abc1234)",
            platform: "Linux GTK4 / libmpv",
        }
    }

    fn rows(section: &SheetSection) -> Vec<(&str, &str)> {
        section
            .rows
            .iter()
            .map(|row| (row.label.as_str(), row.value.as_str()))
            .collect()
    }

    #[test]
    fn a_page_is_public_only_in_its_canonical_form_and_at_the_sheets_path() {
        let page = "https://www.instagram.com/reel/Cx1";
        let info = MediaInfo {
            title: "Reel".into(),
            path: Some(page.into()),
            sections: vec![],
            tracks: vec![],
        };
        let mut sheet = MediaInfoSheet::from_input(&MediaInfoInput {
            info: &info,
            display_title: None,
            hdr_handling: None,
            app_build: "test",
            platform: "test",
        });
        assert_eq!(sheet.public_page(), None);
        let known = WebPage::from_page(page)
            .unwrap()
            .with_details(Some("0:10 0:30"), YoutubeVideoDetails::default());
        sheet.web_page = Some(known.clone());
        sheet.describe(Some(20.0));
        assert_eq!(sheet.public_page().unwrap().site, "Instagram");
        assert_eq!(sheet.description_parts[0].seconds, Some(10));
        assert_eq!(sheet.description_parts.len(), 2, "0:30 is past the end");
        sheet.web_page.as_mut().unwrap().page_url = "https://evil.test/reel/Cx1".into();
        assert_eq!(sheet.public_page(), None);
        sheet.web_page = Some(known);
        sheet.path = Some("https://www.instagram.com/reel/other".into());
        assert_eq!(sheet.public_page(), None);
        sheet.web_page = None;
        sheet.describe(Some(20.0));
        assert!(sheet.description_parts.is_empty());
    }

    #[test]
    fn streams_drop_the_path_and_add_hdr_handling_after_an_hdr_range() {
        let info = sample();
        let sheet = MediaInfoSheet::from_input(&input(&info, Some("Shown Title")));
        assert_eq!(sheet.title, "Shown Title");
        assert_eq!(sheet.path.as_deref(), Some("/media/films/engine-title.mkv"));
        let titles: Vec<_> = sheet.streams.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["File", "Video"]);
        assert_eq!(rows(&sheet.streams[0]), [("Container", "Matroska")]);
        assert_eq!(
            rows(&sheet.streams[1]),
            [
                ("Codec", "HEVC (H.265)"),
                ("Dynamic Range", "HDR (PQ / ST 2084, BT.2020)"),
                ("HDR Handling", HANDLING),
                ("Resolution", "3840 x 2160"),
            ]
        );
        let highlighted: Vec<_> = sheet.streams[1]
            .rows
            .iter()
            .filter(|row| row.highlight)
            .map(|row| row.label.as_str())
            .collect();
        assert_eq!(highlighted, ["Dynamic Range"]);
        assert_eq!(sheet.streams_empty, None);
    }

    #[test]
    fn an_sdr_source_gets_no_hdr_handling_and_no_highlight() {
        let mut info = sample();
        info.sections[1].rows[1].value = "SDR".to_owned();
        let sheet = MediaInfoSheet::from_input(&input(&info, None));
        assert_eq!(
            sheet.title, "engine-title.mkv",
            "no shell title keeps the engine's"
        );
        assert!(sheet.streams[1].rows.iter().all(|row| !row.highlight));
        assert!(
            !sheet.streams[1]
                .rows
                .iter()
                .any(|row| row.label == "HDR Handling")
        );
    }

    #[test]
    fn stats_group_the_playback_rows_and_name_the_engine_tone_mapping() {
        let info = sample();
        let sheet = MediaInfoSheet::from_input(&input(&info, None));
        let titles: Vec<_> = sheet.stats.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(
            titles,
            ["Decode · Render", "Live · Performance", "Display · Output"]
        );
        assert_eq!(
            rows(&sheet.stats[0]),
            [
                ("Hardware Decode", "vaapi"),
                ("Engine Tone Mapping", "bt.2390")
            ]
        );
        assert_eq!(rows(&sheet.stats[1]), [("Dropped Frames", "0")]);
        assert_eq!(rows(&sheet.stats[2]), [("Display FPS", "60")]);
        assert_eq!(sheet.stats_empty, None);
    }

    #[test]
    fn track_groups_count_and_badge_the_selected_track() {
        let info = sample();
        let sheet = MediaInfoSheet::from_input(&input(&info, None));
        let groups: Vec<_> = sheet
            .track_groups
            .iter()
            .map(|group| (group.kind, group.title.as_str(), group.tracks.len()))
            .collect();
        assert_eq!(
            groups,
            [
                (TrackKind::Audio, "Audio · 2 tracks", 2),
                (TrackKind::Subtitle, "Subtitle · 1 track", 1)
            ]
        );
        let audio = &sheet.track_groups[0].tracks;
        assert_eq!(audio[0].id_label, "#0:1");
        assert_eq!(audio[0].badge.as_deref(), Some("DEFAULT"));
        assert_eq!(audio[1].badge, None);
        assert!(!audio[1].selected);
        let subtitle = &sheet.track_groups[1].tracks[0];
        assert_eq!(subtitle.id_label, "ext");
        assert_eq!(subtitle.badge.as_deref(), Some("EXT"));

        let mut info = sample();
        info.tracks[0].default = false;
        let sheet = MediaInfoSheet::from_input(&input(&info, None));
        assert_eq!(sheet.track_groups[0].tracks[0].badge.as_deref(), Some("ON"));
    }

    #[test]
    fn a_partial_copy_shows_no_size_of_its_own_and_no_cache_file_name() {
        let mut info = MediaInfo {
            title: "A video".to_owned(),
            path: None,
            sections: vec![
                section(
                    "File",
                    &[
                        ("Container", "MP4"),
                        ("Size", "210 MiB"),
                        ("Average Bitrate", "931 kbps"),
                    ],
                ),
                section("Video", &[("Codec", "AV1")]),
            ],
            tracks: vec![
                track(1, TrackKind::Audio, false, false, true),
                track(2, TrackKind::Audio, true, true, false),
            ],
        };
        info.tracks[0].title = "Main".to_owned();
        info.tracks[1].title = "media.f251.webm".to_owned();
        remove_partial_copy_details(&mut info, "media.f251.webm");
        let rows: Vec<&str> = info.sections[0]
            .rows
            .iter()
            .map(|row| row.label.as_str())
            .collect();
        assert_eq!(rows, ["Container"]);
        assert_eq!(info.sections[1].rows.len(), 1);
        assert_eq!(info.tracks[0].title, "Main");
        assert_eq!(info.tracks[1].title, "Track 2");
    }

    #[test]
    fn an_empty_inspection_says_so_on_both_tabs() {
        let info = MediaInfo {
            title: "stream".to_owned(),
            path: None,
            sections: vec![section("File", &[("Path", "https://example.test/a")])],
            tracks: Vec::new(),
        };
        let sheet = MediaInfoSheet::from_input(&input(&info, Some("")));
        assert_eq!(sheet.title, "stream");
        assert!(sheet.streams.is_empty() && sheet.track_groups.is_empty());
        assert_eq!(sheet.streams_empty.as_deref(), Some(NO_STREAMS_MESSAGE));
        assert!(sheet.stats.is_empty());
        assert_eq!(sheet.stats_empty.as_deref(), Some(NO_STATS_MESSAGE));
    }

    #[test]
    fn copy_all_lists_every_section_and_track() {
        let info = sample();
        let sheet = MediaInfoSheet::from_input(&input(&info, Some("Shown Title")));
        assert_eq!(
            sheet.clipboard_text,
            "OK Player Media Information\n\
             App: OK Player 1.4.0 (abc1234)\n\
             Platform: Linux GTK4 / libmpv\n\
             \n\
             Shown Title\n\
             Path: /media/films/engine-title.mkv\n\
             \n\
             File\n\
             Container: Matroska\n\
             Path: /media/films/engine-title.mkv\n\
             \n\
             Video\n\
             Codec: HEVC (H.265)\n\
             Dynamic Range: HDR (PQ / ST 2084, BT.2020)\n\
             HDR Handling: Automatic · engine-managed\n\
             Resolution: 3840 x 2160\n\
             \n\
             Playback\n\
             Hardware Decode: vaapi\n\
             Engine Tone Mapping: bt.2390\n\
             Dropped Frames: 0\n\
             Display FPS: 60\n\
             \n\
             Tracks\n\
             Audio #1: Track 1\n\
             Audio #2: Track 2 - Detail 2\n\
             Subtitle #3: Track 3 - Detail 3"
        );
    }

    #[test]
    fn highlight_marks_active_hdr_only() {
        assert!(is_highlight("Dynamic Range", "HDR (PQ / ST 2084, BT.2020)"));
        assert!(is_highlight("dynamic range", "Dolby Vision"));
        assert!(!is_highlight("Dynamic Range", "No"));
        assert!(!is_highlight("Dynamic Range", "SDR"));
        assert!(!is_highlight("Dynamic Range", "Unknown"));
        assert!(!is_highlight("Codec", "HEVC (H.265)"));
    }
}
