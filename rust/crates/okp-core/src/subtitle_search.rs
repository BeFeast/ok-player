//! Search and cue-navigation primitives for timed subtitle text.
//!
//! Shells supply subtitle file text and dispatch seeks. Parsing, normalized
//! matching, delay-aware seek targets, and adjacent-cue selection stay in the
//! shared core so they are deterministic and portable.

use std::path::{Path, PathBuf};

use crate::{ass, lrc, srt, subtitle_tracks};

/// A larger file is not read for its text.
pub const MAX_SEARCHABLE_SUBTITLE_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub struct SubtitleCue {
    /// The text as it stands on the screen. Empty when it has one line only.
    pub lines: String,
    pub start_seconds: f64,
    pub end_seconds: Option<f64>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SubtitleCueIndex {
    cues: Vec<SubtitleCue>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SubtitleSearchMatch {
    pub cue_index: usize,
    pub start_seconds: f64,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubtitleCueDirection {
    Previous,
    Next,
}

/// Times in the media clock, after the subtitle offset. A paused replay ends
/// where the user paused, even when that cuts a line short.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DialogueReplay {
    pub seek_to: f64,
    pub until: f64,
    pub matched_cue: bool,
}

/// A pair of independently observed subtitle and movie times.
#[derive(Debug, Clone, Copy)]
pub struct DialogueAnchor {
    pub cue: f64,
    pub movie: f64,
}

/// A separate plain-text SubRip copy. The linear model is deliberately
/// conservative: two points cannot disambiguate a missing scene from drift.
pub fn retime_srt(
    index: &SubtitleCueIndex,
    first: DialogueAnchor,
    second: DialogueAnchor,
) -> Result<String, &'static str> {
    use std::fmt::Write;

    for anchor in [first, second] {
        if delay_for_cue_at_position(anchor.cue, anchor.movie).is_none() {
            return Err("Choose a line closer to the current position.");
        }
    }
    let span = second.cue - first.cue;
    if span < 10.0 {
        return Err("Choose a second line at least ten seconds after the first.");
    }
    let rate = (second.movie - first.movie) / span;
    if !(0.93..=1.07).contains(&rate) {
        return Err("The timing change exceeds 7%. Check both points and the movie edition.");
    }
    let to_ms = |cue: f64| ((cue - first.cue).mul_add(rate, first.movie) * 1000.).round() as i64;
    let timestamp = |ms: i64| {
        format!(
            "{:02}:{:02}:{:02},{:03}",
            ms / 3_600_000,
            ms / 60_000 % 60,
            ms / 1_000 % 60,
            ms % 1_000,
        )
    };
    let mut output = String::new();
    let mut number = 0;
    for cue in &index.cues {
        let Some(end) = cue.end_seconds else {
            return Err("Drift correction needs a SubRip (.srt) file.");
        };
        let start = to_ms(cue.start_seconds).max(0);
        let end = to_ms(end);
        if end <= start {
            continue;
        }
        if end >= 360_000_000 {
            return Err("Corrected timestamps exceed 99 hours.");
        }
        number += 1;
        let shown = if cue.lines.is_empty() {
            &cue.text
        } else {
            &cue.lines
        };
        writeln!(
            &mut output,
            "{number}\n{} --> {}\n{}\n",
            timestamp(start),
            timestamp(end),
            // Nothing in a line may be read as the time of another cue.
            shown.replace("-->", "--›")
        )
        .expect("writing into a String is infallible");
    }
    if output.is_empty() {
        return Err("No subtitle lines remain within the corrected timeline.");
    }
    Ok(output)
}

/// Prefer the newest spoken line, including a short lead-in. Ignore future
/// text and unusually long title cards. A stale/missing index still permits
/// an instant replay of the last six seconds with the engine's own captions.
#[must_use]
pub fn dialogue_replay(
    index: Option<&SubtitleCueIndex>,
    position: f64,
    delay: f64,
    paused: bool,
) -> Option<DialogueReplay> {
    if !position.is_finite() || position < 0.2 || !delay.is_finite() {
        return None;
    }
    let fallback = DialogueReplay {
        seek_to: (position - 6.0).max(0.0),
        until: position,
        matched_cue: false,
    };
    let Some(index) = index else {
        return Some(fallback);
    };
    let before = index
        .cues
        .partition_point(|cue| cue.start_seconds + delay <= position);
    for (i, cue) in index.cues[..before].iter().enumerate().rev() {
        let start = cue.start_seconds + delay;
        if position - start > 15.0 {
            break;
        }
        let end = cue.end_seconds.map_or_else(
            || {
                index.cues.get(i + 1).map_or(start + 3.0, |next| {
                    (next.start_seconds + delay).min(start + 5.0)
                })
            },
            |end| end + delay,
        );
        if !end.is_finite()
            || end <= start
            || end <= 0.0
            || end - start > 15.0
            || position - end > 4.0
            || cue.text.trim().is_empty()
        {
            continue;
        }
        return Some(DialogueReplay {
            seek_to: (start - 0.35).max(0.0),
            until: if paused { position } else { position.max(end) },
            matched_cue: true,
        });
    }
    Some(fallback)
}

impl SubtitleCueIndex {
    pub(crate) fn cues(&self) -> &[SubtitleCue] {
        &self.cues
    }

    pub fn from_srt_text(text: Option<&str>) -> Self {
        Self::new(
            srt::parse(text)
                .into_iter()
                .map(|cue| SubtitleCue {
                    lines: cue.lines,
                    start_seconds: cue.start_seconds,
                    end_seconds: Some(cue.end_seconds),
                    text: cue.text,
                })
                .collect(),
        )
    }

    /// ASS and SSA: what is said, without the styling.
    pub fn from_ass_text(text: Option<&str>) -> Self {
        Self::new(ass::parse(text.unwrap_or_default()))
    }

    pub fn from_lrc_text(text: Option<&str>) -> Self {
        let document = lrc::parse(text);
        if !document.has_timings {
            return Self::default();
        }

        Self::new(
            document
                .lines
                .into_iter()
                .filter(|line| !line.text.trim().is_empty())
                .map(|line| SubtitleCue {
                    lines: String::new(),
                    start_seconds: line.time_seconds,
                    end_seconds: None,
                    text: line.text,
                })
                .collect(),
        )
    }

    pub fn from_path_text(path: &Path, text: Option<&str>) -> Option<Self> {
        match path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("srt") => Some(Self::from_srt_text(text)),
            Some("ass" | "ssa") => Some(Self::from_ass_text(text)),
            Some("lrc") => Some(Self::from_lrc_text(text)),
            _ => None,
        }
    }

    pub fn new(mut cues: Vec<SubtitleCue>) -> Self {
        cues.retain(|cue| cue.start_seconds.is_finite() && cue.start_seconds >= 0.0);
        cues.sort_by(|left, right| left.start_seconds.total_cmp(&right.start_seconds));
        Self { cues }
    }

    pub fn is_reordered_for_left_to_right(&self) -> bool {
        crate::subtitle_text::is_reordered_for_left_to_right(
            self.cues.iter().map(|cue| cue.text.as_str()),
        )
    }

    pub fn is_empty(&self) -> bool {
        self.cues.is_empty()
    }

    pub fn len(&self) -> usize {
        self.cues.len()
    }

    pub fn search(&self, query: &str, limit: usize) -> Vec<SubtitleSearchMatch> {
        let query = normalize_query(query);
        if query.is_empty() || limit == 0 {
            return Vec::new();
        }

        self.cues
            .iter()
            .enumerate()
            .filter_map(|(cue_index, cue)| {
                let current = normalize_query(&cue.text);
                let text = if current.contains(&query) {
                    cue.text.clone()
                } else {
                    // A sentence often spans two consecutive SRT events.
                    // Only join when the match itself crosses the boundary,
                    // never across a long silence or an unknown end time.
                    let end = cue.end_seconds?;
                    let next = self.cues.get(cue_index + 1)?;
                    if !query.contains(' ') || !(0.0..=1.5).contains(&(next.start_seconds - end)) {
                        return None;
                    }
                    let combined = format!("{current} {}", normalize_query(&next.text));
                    if combined.find(&query)? >= current.len() {
                        return None;
                    }
                    format!("{} {}", cue.text, next.text)
                };
                Some(SubtitleSearchMatch {
                    cue_index,
                    start_seconds: cue.start_seconds,
                    text,
                })
            })
            .take(limit)
            .collect()
    }

    /// The lines around `position_seconds` of the subtitle's own clock, in their order. A line
    /// that is heard now is among them while the subtitles are early or late by a few lines.
    pub fn around(&self, position_seconds: f64, limit: usize) -> Vec<SubtitleSearchMatch> {
        let next = self
            .cues
            .partition_point(|cue| cue.start_seconds <= position_seconds);
        let first = next
            .saturating_sub(limit / 2)
            .min(self.cues.len().saturating_sub(limit));
        self.cues
            .iter()
            .enumerate()
            .skip(first)
            .take(limit)
            .map(|(cue_index, cue)| SubtitleSearchMatch {
                cue_index,
                start_seconds: cue.start_seconds,
                text: cue.text.clone(),
            })
            .collect()
    }

    pub fn adjacent_start(
        &self,
        position_seconds: f64,
        direction: SubtitleCueDirection,
    ) -> Option<f64> {
        if self.cues.is_empty() || !position_seconds.is_finite() {
            return None;
        }

        match direction {
            SubtitleCueDirection::Previous => {
                let before = position_seconds - 0.05;
                self.cues
                    .iter()
                    .rev()
                    .find(|cue| cue.start_seconds < before)
                    .map(|cue| cue.start_seconds)
            }
            SubtitleCueDirection::Next => self
                .cues
                .iter()
                .find(|cue| cue.start_seconds > position_seconds + 0.05)
                .map(|cue| cue.start_seconds),
        }
    }
}

pub fn is_supported_subtitle_path(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("srt" | "ass" | "ssa" | "lrc")
    )
}

/// Borrowed subtitle track fields needed to decide whether text search is supported.
#[derive(Debug, Clone, Copy)]
pub struct SubtitleSearchTrack<'a> {
    pub id: i64,
    pub selected: bool,
    pub external: bool,
    pub external_filename: Option<&'a str>,
}

/// Outcome of resolving whether the current primary subtitle track can be searched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubtitleSearchSource {
    Available(PathBuf),
    NoActiveTrack,
    NotExternal,
    UnsupportedFormat,
    MissingPath,
}

impl SubtitleSearchSource {
    #[must_use]
    pub const fn message(&self) -> &'static str {
        match self {
            Self::Available(_) => "Search the selected external SRT, ASS or LRC subtitle track",
            Self::NoActiveTrack => "Select a subtitle track to search",
            Self::NotExternal => "Search supports external SRT, ASS and LRC subtitle files",
            Self::UnsupportedFormat => "Search supports SRT, ASS and LRC subtitle files",
            Self::MissingPath => "Subtitle file path is unavailable",
        }
    }

    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Available(_) => "available",
            Self::NoActiveTrack => "no_active_track",
            Self::NotExternal => "not_external",
            Self::UnsupportedFormat => "unsupported_format",
            Self::MissingPath => "missing_path",
        }
    }
}

/// Resolve whether the currently selected primary subtitle track exposes a searchable local
/// SRT, ASS, SSA or LRC file. Secondary tracks are excluded via `subtitle_tracks::is_primary_subtitle`.
#[must_use]
pub fn select_subtitle_search_source<'a>(
    tracks: impl IntoIterator<Item = SubtitleSearchTrack<'a>>,
    secondary_subtitle_id: Option<i64>,
    current_file: Option<&Path>,
) -> SubtitleSearchSource {
    let Some(track) = tracks.into_iter().find(|track| {
        subtitle_tracks::is_primary_subtitle(track.id, track.selected, secondary_subtitle_id)
    }) else {
        return SubtitleSearchSource::NoActiveTrack;
    };

    if !track.external {
        return SubtitleSearchSource::NotExternal;
    }

    let Some(path) = track
        .external_filename
        .filter(|path| !path.trim().is_empty())
        .and_then(|path| resolve_external_subtitle_path(path, current_file))
    else {
        return SubtitleSearchSource::MissingPath;
    };

    if is_supported_subtitle_path(&path) {
        SubtitleSearchSource::Available(path)
    } else {
        SubtitleSearchSource::UnsupportedFormat
    }
}

fn resolve_external_subtitle_path(path: &str, current_file: Option<&Path>) -> Option<PathBuf> {
    let path = PathBuf::from(path);
    if path.is_absolute() {
        return Some(path);
    }

    let media_dir = current_file?.parent()?;
    if !media_dir.is_absolute() {
        return None;
    }
    Some(media_dir.join(path))
}

/// The media position where a cue is rendered after mpv applies subtitle
/// delay. Invalid values are rejected; negative delayed positions clamp to the
/// start of the media.
pub fn delayed_cue_seek_target(cue_start_seconds: f64, subtitle_delay_seconds: f64) -> Option<f64> {
    if !cue_start_seconds.is_finite() || !subtitle_delay_seconds.is_finite() {
        return None;
    }
    Some((cue_start_seconds + subtitle_delay_seconds).max(0.0))
}

/// Absolute mpv delay that places a search hit at the playhead. Search returns
/// the original cue time, so the existing delay is already accounted for by
/// replacing it. Reject offsets mpv would clamp rather than misalign the line.
#[must_use]
pub fn delay_for_cue_at_position(cue_start_seconds: f64, position_seconds: f64) -> Option<f64> {
    let delay = position_seconds - cue_start_seconds;
    (cue_start_seconds >= 0.0
        && position_seconds >= 0.0
        && delay.abs() <= crate::subtitle_delay::MAX_ENTRY_SECONDS)
        .then_some(delay)
}

fn normalize_query(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_seconds(actual: Option<f64>, expected: Option<f64>) {
        match (actual, expected) {
            (Some(actual), Some(expected)) => {
                okp_test_fixtures::assert_close(actual, expected, 1e-9)
            }
            _ => assert_eq!(actual, expected),
        }
    }

    #[test]
    fn srt_search_indexes_text_case_insensitively() {
        let index = SubtitleCueIndex::from_srt_text(Some(
            "1\n00:00:01,000 --> 00:00:02,000\nHello <i>world</i>\n\n\
             2\n00:00:04,500 --> 00:00:05,000\nAnother line",
        ));

        assert_eq!(index.len(), 2);
        assert_eq!(
            index.search("  hello   WORLD ", 8),
            vec![SubtitleSearchMatch {
                cue_index: 0,
                start_seconds: 1.0,
                text: "Hello world".to_owned(),
            }]
        );
        assert!(index.search("", 8).is_empty());
        assert!(index.search("line", 0).is_empty());
    }

    #[test]
    fn a_styled_script_is_searched_and_stepped_through_by_what_is_said() {
        let script = "[Events]\n\
            Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
            Dialogue: 0,0:00:04.00,0:00:05.00,Default,,0,0,0,,Good\\Nnight, all\n\
            Dialogue: 0,0:00:01.00,0:00:02.00,Sign,,0,0,0,,{\\an8\\c&H0000FF&}Harbour\n";
        for name in ["film.ass", "film.ssa"] {
            let path = Path::new(name);
            assert!(is_supported_subtitle_path(path));
            let index = SubtitleCueIndex::from_path_text(path, Some(script)).unwrap();
            let found = index.search("good NIGHT, all", 8);
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].start_seconds, 4.0);
            assert_eq!(index.search("harbour", 8)[0].text, "Harbour");
            assert!(index.search("an8", 8).is_empty());
            let step = |from, way| index.adjacent_start(from, way);
            assert_seconds(step(1.0, SubtitleCueDirection::Next), Some(4.0));
            assert_seconds(step(4.5, SubtitleCueDirection::Previous), Some(4.0));
        }
    }

    #[test]
    fn lrc_search_uses_only_timed_non_empty_lines() {
        let index = SubtitleCueIndex::from_lrc_text(Some(
            "[ti:Example]\n[00:01.00] First line\n[00:02.00]\n[00:03.50] Final chorus",
        ));

        assert_eq!(index.len(), 2);
        assert_eq!(index.search("CHORUS", 1)[0].start_seconds, 3.5);
        assert!(SubtitleCueIndex::from_lrc_text(Some("plain lyrics")).is_empty());
    }

    #[test]
    fn sentence_split_across_nearby_cues_seeks_to_the_first_without_false_neighbours() {
        let index = SubtitleCueIndex::from_srt_text(Some(
            "1\n00:00:01,000 --> 00:00:02,000\nЗапиши мой\n\n\
             2\n00:00:03,500 --> 00:00:04,000\nновый адрес\n\n\
             3\n00:00:06,000 --> 00:00:07,000\nздесь\n",
        ));
        assert_eq!(
            index.search("МОЙ    новый", 8),
            vec![SubtitleSearchMatch {
                cue_index: 0,
                start_seconds: 1.0,
                text: "Запиши мой новый адрес".to_owned()
            }]
        );
        assert_eq!(index.search("новый адрес", 8).len(), 1);
        assert_eq!(index.search("новый адрес", 1)[0].cue_index, 1);
        assert!(index.search("адрес здесь", 8).is_empty());
    }

    #[test]
    fn dialogue_replay_respects_delay_gaps_and_paused_playhead() {
        let index = SubtitleCueIndex::from_srt_text(Some(
            "1\n00:00:02,000 --> 00:00:04,000\nFirst\n\n\
             2\n00:00:05,000 --> 00:00:08,000\nSecond\n",
        ));
        let plan = |now, delay, paused| dialogue_replay(Some(&index), now, delay, paused).unwrap();
        let active = plan(6.0, 0.75, false);
        assert_seconds(Some(active.seek_to), Some(5.4));
        assert_eq!(active.until, 8.75);
        assert!(active.matched_cue);
        assert_eq!(plan(6.0, 0.75, true).until, 6.0);
        let gap = plan(5.1, 0.75, false);
        assert_seconds(Some(gap.seek_to), Some(2.4));
        assert_eq!(gap.until, 5.1);
        assert_eq!(plan(0.8, -2.0, false).seek_to, 0.0);
        let silence = plan(20.0, 0.0, false);
        assert_eq!(silence.seek_to, 14.0);
        assert!(!silence.matched_cue);
        assert_eq!(dialogue_replay(None, 20.0, 0.0, false), Some(silence));
        assert_eq!(dialogue_replay(None, 0.0, 0.0, false), None);
        assert_eq!(dialogue_replay(None, f64::NAN, 0.0, false), None);
    }

    #[test]
    fn two_point_drift_correction_anchors_both_ends_and_scales_durations() {
        let index = SubtitleCueIndex::from_srt_text(Some(
            "1\n00:00:01,000 --> 00:00:02,000\nBefore\n\n\
             2\n00:00:10,000 --> 00:00:12,000\nFirst\n\n\
             3\n00:01:00,000 --> 00:01:02,000\nשלום\n\n\
             4\n00:01:50,000 --> 00:01:52,000\nLast\n",
        ));
        let first = DialogueAnchor {
            cue: 10.0,
            movie: 8.0,
        };
        let second = DialogueAnchor {
            cue: 110.0,
            movie: 109.0,
        };
        let text = retime_srt(&index, first, second).unwrap();
        let parsed = srt::parse(Some(&text));
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].start_seconds, 8.0);
        assert_eq!(parsed[1].start_seconds, 58.5);
        assert_eq!(parsed[1].text, "שלום");
        assert_seconds(Some(parsed[1].end_seconds), Some(60.52));
        assert_eq!(parsed[2].start_seconds, 109.0);
        for point in [
            first,
            DialogueAnchor {
                cue: 12.0,
                movie: 10.0,
            },
            DialogueAnchor {
                cue: 110.0,
                movie: 121.0,
            },
            DialogueAnchor {
                cue: 110.0,
                movie: f64::NAN,
            },
        ] {
            assert!(retime_srt(&index, first, point).is_err());
        }
        let lrc = SubtitleCueIndex::from_lrc_text(Some("[00:01.00] First"));
        assert!(retime_srt(&lrc, first, second).is_err());
    }

    #[test]
    fn a_corrected_copy_keeps_the_lines_and_a_search_still_reads_across_them() {
        let srt = "1\n00:00:10,000 --> 00:00:12,000\n<i>- Ты где?</i>\n- Дома --> тут.\n\n\
                   2\n00:00:30,000 --> 00:00:32,000\nОдна строка\n";
        let index = SubtitleCueIndex::from_srt_text(Some(srt));
        assert_eq!(index.search("где? - дома", 5).len(), 1);
        let anchor = |cue: f64| DialogueAnchor {
            cue,
            movie: cue + 1.0,
        };
        assert_eq!(
            retime_srt(&index, anchor(10.0), anchor(30.0)).unwrap(),
            "1\n00:00:11,000 --> 00:00:13,000\n- Ты где?\n- Дома --› тут.\n\n\
             2\n00:00:31,000 --> 00:00:33,000\nОдна строка\n\n"
        );
    }

    #[test]
    fn lrc_replay_caps_inferred_end_at_the_next_line_or_a_short_timeout() {
        let index = SubtitleCueIndex::from_lrc_text(Some(
            "[00:01.00] One\n[00:03.00] Two\n[00:17.00] Three",
        ));
        let replay = |now| dialogue_replay(Some(&index), now, 0.0, false).unwrap();
        assert_eq!(replay(1.5).until, 3.0);
        assert_eq!(replay(4.0).until, 8.0);
        assert_eq!(replay(17.0).until, 20.0);
        assert!(!replay(16.0).matched_cue);
    }

    #[test]
    fn adjacent_start_selects_previous_and_next_cue_starts() {
        let index = SubtitleCueIndex::new(vec![
            SubtitleCue {
                lines: String::new(),
                start_seconds: 9.0,
                end_seconds: Some(10.0),
                text: "three".to_owned(),
            },
            SubtitleCue {
                lines: String::new(),
                start_seconds: 1.0,
                end_seconds: Some(2.0),
                text: "one".to_owned(),
            },
            SubtitleCue {
                lines: String::new(),
                start_seconds: 4.0,
                end_seconds: Some(5.0),
                text: "two".to_owned(),
            },
        ]);

        assert_seconds(
            index.adjacent_start(4.02, SubtitleCueDirection::Previous),
            Some(1.0),
        );
        assert_seconds(
            index.adjacent_start(4.2, SubtitleCueDirection::Next),
            Some(9.0),
        );
        assert_seconds(
            index.adjacent_start(0.0, SubtitleCueDirection::Previous),
            None,
        );
        assert_seconds(index.adjacent_start(9.5, SubtitleCueDirection::Next), None);
    }

    #[test]
    fn the_lines_around_a_moment_stay_in_order_and_fill_the_list_at_both_ends() {
        let cue = |start: f64| SubtitleCue {
            lines: String::new(),
            start_seconds: start,
            end_seconds: Some(start + 1.0),
            text: start.to_string(),
        };
        let index = SubtitleCueIndex::new((0..20).map(|n| cue(f64::from(n) * 10.0)).collect());
        let starts = |position| -> Vec<usize> {
            index
                .around(position, 5)
                .iter()
                .map(|hit| hit.cue_index)
                .collect()
        };
        assert_eq!(starts(100.0), [9, 10, 11, 12, 13]);
        assert_eq!(starts(99.0), [8, 9, 10, 11, 12]);
        assert_eq!(starts(-4.0), [0, 1, 2, 3, 4]);
        assert_eq!(starts(900.0), [15, 16, 17, 18, 19]);
        assert_eq!(index.around(100.0, 5)[1].start_seconds, 100.0);
        assert_eq!(
            SubtitleCueIndex::new(vec![cue(3.0)]).around(0.0, 5).len(),
            1
        );
        assert!(SubtitleCueIndex::default().around(0.0, 5).is_empty());
    }

    #[test]
    fn delayed_seek_target_tracks_rendered_cue_time() {
        assert_seconds(delayed_cue_seek_target(10.0, 0.75), Some(10.75));
        assert_seconds(delayed_cue_seek_target(0.25, -1.0), Some(0.0));
        assert_seconds(delayed_cue_seek_target(f64::NAN, 0.0), None);
        assert_seconds(delayed_cue_seek_target(1.0, f64::INFINITY), None);
    }

    #[test]
    fn aligning_a_search_hit_and_seeking_to_it_are_inverses() {
        for (start, position, expected) in [
            (60.0, 61.5, 1.5),
            (60.0, 59.125, -0.875),
            (0.0, 0.0, 0.0),
            (600.0, 0.0, -600.0),
            (0.0, 600.0, 600.0),
        ] {
            let delay = delay_for_cue_at_position(start, position).unwrap();
            assert_seconds(Some(delay), Some(expected));
            assert_seconds(delayed_cue_seek_target(start, delay), Some(position));
        }
    }

    #[test]
    fn aligning_rejects_invalid_times_and_offsets_beyond_the_player_range() {
        for invalid in [-0.01, f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 600.001] {
            assert_eq!(delay_for_cue_at_position(invalid, 0.0), None);
            assert_eq!(delay_for_cue_at_position(0.0, invalid), None);
        }
    }

    #[test]
    fn empty_or_unsupported_tracks_degrade_cleanly() {
        let empty = SubtitleCueIndex::from_srt_text(None);

        assert!(empty.is_empty());
        assert!(empty.search("anything", 8).is_empty());
        assert_eq!(empty.adjacent_start(12.0, SubtitleCueDirection::Next), None);
        assert!(SubtitleCueIndex::from_path_text(Path::new("movie.sub"), Some("x")).is_none());
        let script = SubtitleCueIndex::from_path_text(Path::new("movie.ASS"), Some("x"));
        assert!(script.is_some_and(|index| index.is_empty()));
        assert!(!is_supported_subtitle_path(Path::new("movie.vtt")));
    }
}
