//! Local context for recap, search and question answering. Filter the track
//! before downstream processing, so later dialogue never enters the input.
//! Time bounds describe the media timeline, not proof that a person watched
//! every second. After seeking, callers can shorten the window to the last
//! continuously watched interval.

use crate::{subtitle_delay::MAX_ENTRY_SECONDS, subtitle_search::SubtitleCueIndex};
use serde::Serialize;
use std::collections::HashSet;

#[derive(Debug, Clone, Copy)]
pub struct SceneWindow {
    pub position_seconds: f64,
    /// Positive delay displays the track later, just as in mpv.
    pub subtitle_delay_seconds: f64,
    pub lookback_seconds: f64,
    pub max_cues: usize,
    /// Total Unicode scalar values of the returned text, excluding metadata.
    /// This is neither a byte count nor a model-specific token budget.
    pub max_chars: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SceneCue<'a> {
    /// Zero-based position in the original, sorted SubtitleCueIndex.
    pub cue_index: usize,
    /// Start and end on the media timeline, including subtitle delay.
    pub start_seconds: f64,
    pub end_seconds: f64,
    /// Original subtitle times for citations that survive a delay change.
    pub source_start_seconds: f64,
    pub source_end_seconds: f64,
    pub text: &'a str,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize)]
pub struct SceneContext<'a> {
    /// Oldest to newest, with equal starts kept in track order.
    pub cues: Vec<SceneCue<'a>>,
    /// A whole eligible cue would not fit. No future lines are counted here.
    pub truncated: bool,
}

/// Return the most recent complete lines wholly inside the requested window.
/// End times equal to the cutoff qualify. Open-ended cues (including plain
/// LRC), malformed intervals and partial lines at either edge do not. A
/// missing end cannot be inferred from the next start when speakers overlap.
/// Invalid times return no context. Never split a line to meet a budget.
///
/// ```
/// use okp_core::{scene_context::{scene_context, SceneWindow}, subtitle_search::SubtitleCueIndex};
///
/// let track = SubtitleCueIndex::from_srt_text(Some(
///     "1\n00:00:02,000 --> 00:00:04,000\nThe letter.\n\n2\n00:00:04,000 --> 00:00:07,000\nThe answer.",
/// ));
/// let scene = scene_context(&track, SceneWindow {
///     position_seconds: 5.0, subtitle_delay_seconds: 0.5, lookback_seconds: 30.0,
///     max_cues: 12, max_chars: 800,
/// });
/// assert_eq!(scene.cues.len(), 1);
/// assert_eq!(scene.cues[0].text, "The letter.");
/// assert_eq!(scene.cues[0].start_seconds, 2.5);
/// ```
#[must_use]
pub fn scene_context(index: &SubtitleCueIndex, window: SceneWindow) -> SceneContext<'_> {
    let mut context = SceneContext::default();
    let delay = window.subtitle_delay_seconds;
    let cutoff = window.position_seconds;
    if !cutoff.is_finite()
        || cutoff < 0.0
        || !delay.is_finite()
        || delay.abs() > MAX_ENTRY_SECONDS
        || !window.lookback_seconds.is_finite()
        || window.lookback_seconds <= 0.0
    {
        return context;
    }

    let earliest = (cutoff - window.lookback_seconds).max(0.0);
    let track = index.cues();
    let stop = track.partition_point(|cue| cue.start_seconds + delay < cutoff);
    let mut remaining = window.max_chars;
    for (cue_index, cue) in track[..stop].iter().enumerate().rev() {
        let start = cue.start_seconds + delay;
        if start < earliest {
            break;
        }
        let Some(source_end) = cue.end_seconds else {
            continue;
        };
        let end = source_end + delay;
        if !end.is_finite() || end <= start || end > cutoff || cue.text.trim().is_empty() {
            continue;
        }
        let chars = cue.text.chars().take(remaining.saturating_add(1)).count();
        if context.cues.len() == window.max_cues || chars > remaining {
            context.truncated = true;
            break;
        }
        remaining -= chars;
        context.cues.push(SceneCue {
            cue_index,
            start_seconds: start,
            end_seconds: end,
            source_start_seconds: cue.start_seconds,
            source_end_seconds: source_end,
            text: &cue.text,
        });
    }
    context.cues.reverse();
    context
}

/// Only window-local offsets cross the shell boundary. Inserting an extra line
/// in a skipped scene must not change even the IDs used by a quote selector.
#[derive(Debug, Serialize)]
pub struct SceneExcerpt<'a> {
    pub lines: Vec<SceneLine<'a>>,
    pub picks: Vec<ScenePick>,
    pub truncated: bool,
    pub lyrics: bool,
}

#[derive(Debug, Serialize)]
pub struct SceneLine<'a> {
    pub start_seconds: f64,
    /// A lyric timestamp locates a line for search, but cannot prove its end.
    pub end_seconds: Option<f64>,
    pub seek_seconds: f64,
    pub text: &'a str,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct ScenePick {
    pub first: usize,
    pub last: usize,
    pub kind: SceneMatch,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SceneMatch {
    Phrase,
    Words,
    Quote,
}

/// Search through the playhead, or, without a query, extract up to three
/// citations from the last two minutes of the supplied uninterrupted span.
/// A search can locate LRC lines by start stamp. They never enter a recap.
#[must_use]
pub fn scene_excerpt<'a>(
    index: &'a SubtitleCueIndex,
    lyrics: bool,
    position: f64,
    delay: f64,
    since: f64,
    query: Option<&str>,
) -> Option<SceneExcerpt<'a>> {
    if !position.is_finite()
        || !since.is_finite()
        || since < 0.0
        || since > position
        || !delay.is_finite()
        || delay.abs() > MAX_ENTRY_SECONDS
    {
        return None;
    }
    let recap = query.is_none();
    let start = if recap {
        since.max(position - 120.0)
    } else {
        since
    };
    let window = SceneWindow {
        position_seconds: position,
        subtitle_delay_seconds: delay,
        lookback_seconds: position - start,
        max_cues: if recap { 96 } else { 4096 },
        max_chars: if recap { 8_000 } else { 256_000 },
    };
    let mut excerpt = SceneExcerpt {
        lines: Vec::new(),
        picks: Vec::new(),
        truncated: false,
        lyrics,
    };
    let line = |at: f64, end, text: &'a str| SceneLine {
        start_seconds: at,
        end_seconds: end,
        seek_seconds: (at - 2.0).max(start),
        text,
    };
    if lyrics && !recap {
        let mut remaining = window.max_chars;
        for cue in index.cues().iter().rev() {
            let at = cue.start_seconds + delay;
            if at < start {
                break;
            }
            if at >= position || cue.text.trim().is_empty() {
                continue;
            }
            let chars = cue.text.chars().take(remaining + 1).count();
            if excerpt.lines.len() == window.max_cues || chars > remaining {
                excerpt.truncated = true;
                break;
            }
            remaining -= chars;
            excerpt.lines.push(line(at, None, &cue.text));
        }
        excerpt.lines.reverse();
    } else {
        let context = scene_context(index, window);
        excerpt.truncated = context.truncated;
        excerpt.lines = context
            .cues
            .into_iter()
            .filter(|cue| cue.start_seconds >= start)
            .map(|cue| line(cue.start_seconds, Some(cue.end_seconds), cue.text))
            .collect();
    }
    excerpt.picks = match query {
        Some(text) => search_lines(&excerpt.lines, text),
        None => quote_lines(&excerpt.lines),
    };
    Some(excerpt)
}

fn quote_lines(lines: &[SceneLine<'_>]) -> Vec<ScenePick> {
    let mut seen = HashSet::new();
    let mut distinct: Vec<_> = (0..lines.len())
        .rev()
        .filter(|&i| seen.insert(lines[i].text))
        .collect();
    distinct.reverse();
    if distinct.len() > 3 {
        let last = distinct.len() - 1;
        distinct = vec![distinct[0], distinct[last / 2], distinct[last]];
    }
    distinct
        .into_iter()
        .map(|first| ScenePick {
            first,
            last: first,
            kind: SceneMatch::Quote,
        })
        .collect()
}

fn searchable(text: &str) -> String {
    let mut result = String::new();
    let mut space = false;
    for ch in text.chars() {
        match ch {
            // Hebrew cantillation and vowel points. Preserve the original for display.
            '\u{0591}'..='\u{05bd}'
            | '\u{05bf}'
            | '\u{05c1}'
            | '\u{05c2}'
            | '\u{05c4}'
            | '\u{05c5}'
            | '\u{05c7}' => continue,
            _ if ch.is_alphanumeric() => {
                if space {
                    result.push(' ');
                }
                result.extend(ch.to_lowercase());
                space = false;
            }
            _ => space = !result.is_empty(),
        }
    }
    result
}

fn search_lines(lines: &[SceneLine<'_>], query: &str) -> Vec<ScenePick> {
    let query = searchable(query);
    if query.is_empty() {
        return vec![];
    }
    let phrase: Vec<_> = query.split_whitespace().collect();
    let words: HashSet<_> = phrase.iter().copied().collect();
    let normalized: Vec<_> = lines.iter().map(|line| searchable(line.text)).collect();
    let mut phrases = Vec::new();
    let mut reordered = Vec::new();
    for first in 0..lines.len() {
        let mut passage = Vec::new();
        let mut first_len = 0;
        for last in first..(first + 3).min(lines.len()) {
            if last > first {
                let Some(previous) = lines[last - 1].end_seconds else {
                    break;
                };
                if lines[last].start_seconds > previous + 3.0
                    || lines[last]
                        .end_seconds
                        .is_none_or(|end| end - lines[first].start_seconds > 15.0)
                {
                    break;
                }
            }
            passage.extend(normalized[last].split_whitespace());
            if last == first {
                first_len = passage.len();
                if !passage.iter().any(|word| words.contains(word)) {
                    break;
                }
            }
            if passage.len() < phrase.len() || !words.is_subset(&passage.iter().copied().collect())
            {
                continue;
            }
            // A phrase starting on the next line gets its own, shorter citation.
            if passage
                .windows(phrase.len())
                .take(first_len)
                .any(|part| part == phrase.as_slice())
            {
                phrases.push(ScenePick {
                    first,
                    last,
                    kind: SceneMatch::Phrase,
                });
            } else if last == first
                || !words.is_subset(&passage[first_len..].iter().copied().collect())
            {
                reordered.push(ScenePick {
                    first,
                    last,
                    kind: SceneMatch::Words,
                });
            }
            break;
        }
        if phrases.len() == 3 {
            break;
        }
    }
    for hit in reordered {
        if phrases.len() == 3 {
            break;
        }
        if !phrases
            .iter()
            .any(|seen| seen.first <= hit.last && hit.first <= seen.last)
        {
            phrases.push(hit);
        }
    }
    phrases
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subtitle_search::SubtitleCue;

    fn cue(start: f64, end: f64, text: &str) -> SubtitleCue {
        SubtitleCue {
            lines: String::new(),
            start_seconds: start,
            end_seconds: Some(end),
            text: text.into(),
        }
    }

    fn window() -> SceneWindow {
        SceneWindow {
            position_seconds: 10.0,
            subtitle_delay_seconds: 0.0,
            lookback_seconds: 6.0,
            max_cues: 20,
            max_chars: 400,
        }
    }

    #[test]
    fn after_a_jump_only_completed_lines_in_the_new_span_affect_any_output() {
        let report = |mut before: Vec<SubtitleCue>, future: &str| {
            before.extend([
                cue(1079.499, 1081.0, "crosses left by one ms"),
                cue(1079.5, 1081.0, "We turned back."),
                cue(1090.0, 1092.0, "No tickets."),
                cue(1092.0, 1094.0, "No tickets."),
                cue(1100.0, 1101.0, "It was late."),
                cue(1113.0, 1114.5, "Home at last."),
                cue(1113.5, 1114.501, "crosses right by one ms"),
                cue(1115.0, 1117.0, future),
            ]);
            let index = SubtitleCueIndex::new(before);
            let excerpt = scene_excerpt(&index, false, 1115.0, 0.5, 1080.0, None).unwrap();
            assert_eq!(excerpt.lines.len(), 5);
            assert_eq!(excerpt.lines[0].seek_seconds, 1080.0);
            assert_eq!(excerpt.lines[4].seek_seconds, 1111.5);
            assert_eq!(
                excerpt
                    .picks
                    .iter()
                    .map(|hit| excerpt.lines[hit.first].text)
                    .collect::<Vec<_>>(),
                ["We turned back.", "No tickets.", "Home at last."]
            );
            serde_json::to_vec(&excerpt).unwrap()
        };
        assert_eq!(
            report(vec![cue(600.0, 603.0, "hidden")], "ending"),
            report(vec![], "another ending")
        );
    }

    #[test]
    fn recap_caps_the_span_and_rejects_bad_bounds() {
        let track = SubtitleCueIndex::new(vec![cue(1.0, 2.0, "old"), cue(60.0, 62.0, "recent")]);
        let report = scene_excerpt(&track, false, 180.0, 0.0, 0.0, None).unwrap();
        assert_eq!(report.lines.len(), 1);
        assert_eq!(report.lines[0].text, "recent");
        assert_eq!(report.lines[0].seek_seconds, 60.0);
        for (position, delay, since) in [
            (f64::NAN, 0.0, 0.0),
            (10.0, f64::INFINITY, 0.0),
            (10.0, 0.0, 11.0),
            (10.0, 0.0, -1.0),
        ] {
            assert!(scene_excerpt(&track, false, position, delay, since, Some("old")).is_none());
        }
    }

    #[test]
    fn phrases_span_nearby_cues_and_outrank_disordered_words_without_joining_across_gaps() {
        let track = SubtitleCueIndex::new(vec![
            cue(1.0, 2.0, "Trip? Cancel."),
            cue(5.0, 6.0, "Cancel"),
            cue(30.0, 31.0, "trip"),
            cue(33.0, 34.0, "CANCEL"),
            cue(34.0, 35.0, "trip."),
            cue(36.0, 40.0, "Cancel trip again"),
        ]);
        let excerpt = scene_excerpt(&track, false, 39.0, 0.0, 0.0, Some("cancel trip")).unwrap();
        assert_eq!(excerpt.lines.len(), 5);
        assert_eq!(
            excerpt.picks,
            [
                ScenePick {
                    first: 3,
                    last: 4,
                    kind: SceneMatch::Phrase
                },
                ScenePick {
                    first: 0,
                    last: 0,
                    kind: SceneMatch::Words
                },
            ]
        );
    }

    #[test]
    fn lyrics_use_start_stamps_only_for_search_and_keep_original_rtl_text() {
        let index = SubtitleCueIndex::from_lrc_text(Some(
            "[00:05.00]קַו 18 ב־07:30\n[00:06.00]קַו 18\n[00:07.00]future",
        ));
        let report = scene_excerpt(&index, true, 6.5, 0.5, 0.0, Some("קו 18 ב-07:30")).unwrap();
        assert_eq!(report.lines.len(), 1);
        assert_eq!(report.lines[report.picks[0].first].text, "קַו 18 ב־07:30");
        assert_eq!(report.lines[0].end_seconds, None);
        assert_eq!(report.lines[0].seek_seconds, 3.5);
        assert!(
            scene_excerpt(&index, true, 60.0, 0.0, 0.0, None)
                .unwrap()
                .lines
                .is_empty()
        );
    }

    #[test]
    fn both_edges_are_inclusive_but_overlaps_are_checked_independently() {
        let track = SubtitleCueIndex::new(vec![
            cue(10.0, 11.0, "next"),
            cue(3.0, 4.5, "partial left"),
            cue(4.0, 4.5, "first"),
            cue(5.0, 10.01, "still visible"),
            cue(6.0, 7.5, "second"),
            cue(6.0, 8.0, "third"),
            cue(9.0, 10.0, "last"),
            cue(11.0, 12.0, "future"),
        ]);
        let context = scene_context(&track, window());
        assert_eq!(
            context
                .cues
                .iter()
                .map(|c| (c.cue_index, c.text))
                .collect::<Vec<_>>(),
            [(1, "first"), (3, "second"), (4, "third"), (5, "last")]
        );
        assert!(!context.truncated);
        let payload = serde_json::to_string(&context).unwrap();
        for excluded in ["next", "future", "partial left", "still visible"] {
            assert!(!payload.contains(excluded));
        }
    }

    #[test]
    fn changes_in_delay_or_playhead_recompute_eligibility_without_mutating_the_track() {
        let track = SubtitleCueIndex::new(vec![cue(7.0, 9.5, "early"), cue(10.0, 10.5, "late")]);
        let mut bounds = window();
        bounds.subtitle_delay_seconds = 0.5;
        let scene = scene_context(&track, bounds);
        assert_eq!(
            scene.cues,
            vec![SceneCue {
                cue_index: 0,
                start_seconds: 7.5,
                end_seconds: 10.0,
                source_start_seconds: 7.0,
                source_end_seconds: 9.5,
                text: "early"
            }]
        );
        bounds.subtitle_delay_seconds = -0.5;
        assert_eq!(scene_context(&track, bounds).cues[1].text, "late");
        bounds.position_seconds = 8.99;
        assert!(scene_context(&track, bounds).cues.is_empty());
        bounds.lookback_seconds = 100.0;
        let at_origin =
            SubtitleCueIndex::new(vec![cue(0.0, 1.0, "partial"), cue(0.5, 1.5, "complete")]);
        let scene = scene_context(&at_origin, bounds);
        assert_eq!(scene.cues.len(), 1);
        assert_eq!(scene.cues[0].start_seconds, 0.0);
        assert_eq!(scene.cues[0].text, "complete");
    }

    #[test]
    fn no_guessing_ends_from_other_lines_and_no_malformed_cues() {
        let track = SubtitleCueIndex::new(vec![
            cue(f64::NAN, 9.0, "bad start"),
            cue(-1.0, 5.0, "negative"),
            SubtitleCue {
                lines: String::new(),
                start_seconds: 5.0,
                end_seconds: None,
                text: "open".into(),
            },
            cue(5.1, f64::INFINITY, "infinite"),
            cue(5.2, f64::NAN, "nan"),
            cue(6.0, 6.0, "empty interval"),
            cue(7.0, 6.0, "reversed"),
            cue(8.0, 9.0, "  \n"),
            cue(9.0, 10.0, "good"),
        ]);
        let scene = scene_context(&track, window());
        assert_eq!(scene.cues.len(), 1);
        assert_eq!(scene.cues[0].text, "good");
        let lyrics = SubtitleCueIndex::from_lrc_text(Some("[00:05.00] first\n[00:07.00] second"));
        assert!(scene_context(&lyrics, window()).cues.is_empty());
    }

    #[test]
    fn invalid_window_cannot_expose_a_line() {
        let track = SubtitleCueIndex::new(vec![cue(4.0, 5.0, "line")]);
        for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0, 0.0] {
            let mut bounds = window();
            bounds.position_seconds = invalid;
            assert!(scene_context(&track, bounds).cues.is_empty());
            bounds = window();
            bounds.lookback_seconds = invalid;
            assert!(scene_context(&track, bounds).cues.is_empty());
        }
        for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -601.0, 601.0] {
            let mut bounds = window();
            bounds.subtitle_delay_seconds = invalid;
            assert!(scene_context(&track, bounds).cues.is_empty());
        }
    }

    #[test]
    fn budgets_prefer_the_newest_contiguous_whole_lines_without_cutting_unicode() {
        let track = SubtitleCueIndex::new(vec![
            cue(5.0, 6.0, "A"),
            cue(6.0, 7.0, "ёж"),
            cue(7.0, 8.0, "👩‍🚀"),
        ]);
        let mut bounds = window();
        bounds.max_chars = 5;
        let scene = scene_context(&track, bounds);
        assert_eq!(
            scene.cues.iter().map(|c| c.text).collect::<Vec<_>>(),
            ["ёж", "👩‍🚀"]
        );
        assert!(scene.truncated);
        bounds.max_chars = 2;
        let scene = scene_context(&track, bounds);
        assert!(scene.cues.is_empty() && scene.truncated);
        bounds.max_chars = usize::MAX;
        bounds.max_cues = 1;
        assert_eq!(scene_context(&track, bounds).cues[0].cue_index, 2);
        bounds.max_cues = 0;
        assert!(scene_context(&track, bounds).cues.is_empty());
        bounds.max_cues = 3;
        assert!(!scene_context(&track, bounds).truncated);
        bounds.max_chars = 0;
        assert!(scene_context(&track, bounds).cues.is_empty());
    }
}
