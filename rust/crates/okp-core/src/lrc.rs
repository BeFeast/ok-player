//! Parser for the LRC lyric format — port of `src/OkPlayer.Core/Lrc.cs`; the C# suite in
//! `tests/OkPlayer.Tests/LrcTests.cs` is the executable spec (divergences are recorded in
//! `docs/core-compatibility.md`). The line-level synced format LRCLIB and the karaoke service
//! emit: `[mm:ss.xx] text`, optional ID tags, optional multiple stamps per line, optional
//! `[offset:±ms]`. Tolerant by design — a malformed tag is skipped, never a failure — because
//! lyric sheets are crowd-sourced and ragged. Enhanced word-level tags (`<mm:ss.xx>`) are
//! retained separately from the clean line text for Karaoke Stage.

use serde::{Deserialize, Serialize};
use std::sync::Arc;

use crate::srt::normalize_spaces;

pub mod practice;

/// C# `TimeSpan` bounds. The port keeps times as `f64` seconds but honours the same range guards
/// so pathological stamps and offsets are skipped exactly where the C# parser skips them.
const TIMESPAN_MAX_SECONDS: f64 = i64::MAX as f64 * (1.0 / 10_000_000.0);
const TIMESPAN_MAX_MILLISECONDS: f64 = (i64::MAX / 10_000) as f64;

/// One timed word segment inside an enhanced LRC line (`<mm:ss.xx>word`).
#[derive(Debug, Clone, PartialEq)]
pub struct LrcWord {
    pub time_seconds: f64,
    pub text: String,
}

/// One lyric line. `time_seconds` is when it becomes the active line; `text` is the line with any
/// enhanced word-timestamp tags stripped; `words` carries parsed enhanced `<mm:ss.xx>` word
/// timings when present (empty for plain line-timed LRC). An empty `text` is a deliberate gap (an
/// instrumental break carried in the sheet), kept so the highlight dwells on nothing during it.
#[derive(Debug, Clone, PartialEq)]
pub struct LrcLine {
    pub time_seconds: f64,
    /// The first sung word can precede the curated line stamp. Only Stage uses this time.
    pub stage_time_seconds: f64,
    pub text: String,
    pub words: Vec<LrcWord>,
    // A repeated chorus shares the markers, shifted from its first line stamp.
    markers: Arc<[WordMarker]>,
    marker_shift: f64,
}

impl LrcLine {
    /// Rebuild the line-level view when a shell already has word timings.
    pub fn from_words(time_seconds: f64, text: String, words: Vec<LrcWord>) -> Self {
        Self {
            time_seconds,
            stage_time_seconds: time_seconds,
            text,
            words,
            markers: Arc::default(),
            marker_shift: 0.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct WordMarker {
    time_seconds: f64,
    // An optional final timestamp with no text ends the last sung word.
    word: Option<WordRange>,
}

/// UTF-16 code units in the normalized lyric line, in logical (not visual) order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WordRange {
    pub location: usize,
    pub length: usize,
}

/// A complete display change at an absolute media time. Null word means line-only.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageCue {
    pub at_seconds: f64,
    pub line_index: Option<usize>,
    pub word: Option<WordRange>,
}

/// A parsed LRC lyric sheet. `has_timings` distinguishes a real synced sheet (lines carry
/// `[mm:ss.xx]` stamps, sorted ascending — drive the karaoke highlight off [`active_index`]) from
/// plain lyrics (no stamps — every line sits at zero; render as a static scroll). ID tags
/// (`ti`/`ar`/`al`/`length`) are surfaced when present.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LrcDocument {
    /// Lines in ascending time order when `has_timings`; document order otherwise.
    pub lines: Vec<LrcLine>,
    /// True when the sheet carries real timestamps (synced karaoke); false for plain text lyrics.
    pub has_timings: bool,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    /// The `[length:mm:ss]` tag if present — a cheap sanity check against the track duration.
    pub length_seconds: Option<f64>,
}

impl LrcDocument {
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }
}

#[derive(Default)]
struct IdTags {
    title: Option<String>,
    artist: Option<String>,
    album: Option<String>,
    length_seconds: Option<f64>,
    offset_ms: f64,
}

/// Parse LRC text into a document. Returns the empty document for `None`/blank input. When no
/// line carries a timestamp the result is plain lyrics (`has_timings` false).
pub fn parse(text: Option<&str>) -> LrcDocument {
    let Some(text) = text else {
        return LrcDocument::default();
    };
    if text.trim().is_empty() {
        return LrcDocument::default();
    }

    let mut tags = IdTags::default();
    let mut timed: Vec<LrcLine> = Vec::new();
    let mut plain: Vec<String> = Vec::new();

    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    for raw in normalized.split('\n') {
        // Peel off the leading "[...]" groups: each is either a time stamp or an ID tag.
        let bytes = raw.as_bytes();
        let mut stamps: Vec<f64> = Vec::new();
        let mut i = 0;
        while i < bytes.len() && bytes[i] == b'[' {
            let Some(gap) = raw[i + 1..].find(']') else {
                break;
            };
            let close = i + 1 + gap;
            let tag = &raw[i + 1..close];
            if let Some(seconds) = parse_time_tag(tag) {
                stamps.push(seconds);
            } else if !apply_id_tag(tag, &mut tags) {
                break; // an unrecognized bracket (e.g. a "[Chorus]" section header) — keep it as lyric text
            }
            i = close + 1;
        }

        let (content, markers) = parse_words(&raw[i..]);

        if stamps.is_empty() {
            if !content.is_empty() {
                plain.push(content); // a text line with no stamp — only meaningful if the sheet has no timings at all
            }
        } else {
            let first = stamps[0];
            for seconds in stamps {
                let words = parse_word_tags(&raw[i..], seconds);
                timed.push(LrcLine {
                    time_seconds: seconds,
                    stage_time_seconds: seconds,
                    text: content.clone(),
                    words,
                    markers: Arc::clone(&markers),
                    marker_shift: seconds - first,
                }); // offset + sort applied once, below
            }
        }
    }

    if !timed.is_empty() {
        // A positive [offset] makes lyrics appear earlier, i.e. subtract it from each stamp; clamp
        // at zero. A pathological offset (huge / NaN) is ignored rather than allowed to overflow.
        let offset_seconds =
            if !tags.offset_ms.is_nan() && tags.offset_ms.abs() < TIMESPAN_MAX_MILLISECONDS {
                tags.offset_ms / 1000.0
            } else {
                0.0
            };
        for line in &mut timed {
            // Curated tags can trail the first sung word by up to two seconds
            // in Sonereli. Anchor repeats to their own line stamps.
            if line.marker_shift == 0.0
                && let Some(first) = line.markers.first()
            {
                let lead = line.time_seconds - first.time_seconds;
                if lead > 2.0 {
                    line.markers = Arc::default();
                } else if lead > 0.0 {
                    line.stage_time_seconds = first.time_seconds;
                }
            }
            line.time_seconds = (line.time_seconds - offset_seconds).max(0.0);
            for word in &mut line.words {
                word.time_seconds = (word.time_seconds - offset_seconds).max(0.0);
            }
            line.stage_time_seconds = (line.stage_time_seconds - offset_seconds).max(0.0);
            line.marker_shift -= offset_seconds;
        }
        timed.sort_by(|a, b| a.time_seconds.total_cmp(&b.time_seconds));
        // Never move a sung word across the preceding line or alter legacy line ordering.
        let mut floor = 0.0;
        for line in &mut timed {
            line.stage_time_seconds = line.stage_time_seconds.max(floor).min(line.time_seconds);
            floor = line.stage_time_seconds + 0.001;
        }
        return LrcDocument {
            lines: timed,
            has_timings: true,
            title: tags.title,
            artist: tags.artist,
            album: tags.album,
            length_seconds: tags.length_seconds,
        };
    }

    // No timestamps anywhere → plain lyrics. Keep line order; every line sits at zero.
    LrcDocument {
        lines: plain
            .into_iter()
            .map(|text| LrcLine {
                time_seconds: 0.0,
                stage_time_seconds: 0.0,
                text,
                words: Vec::new(),
                markers: Arc::default(),
                marker_shift: 0.0,
            })
            .collect(),
        has_timings: false,
        title: tags.title,
        artist: tags.artist,
        album: tags.album,
        length_seconds: tags.length_seconds,
    }
}

// An absolute+exact seek can land one audio sample early (22.7 µs at 44.1 kHz).
const HIGHLIGHT_TOLERANCE_SECONDS: f64 = 0.001;

/// Index of the last line whose timestamp is at most 1 ms ahead of the position.
/// Returns `None` before that window, for negative positions, or for an empty list.
/// Assumes `lines` is ascending by time (as [`parse`] produces for a synced sheet). Pure and
/// allocation-free so it can run on every `time-pos` tick.
pub fn active_index(lines: &[LrcLine], position_seconds: f64) -> Option<usize> {
    if position_seconds < 0.0 {
        return None;
    }
    lines
        .partition_point(|line| line.time_seconds <= position_seconds + HIGHLIGHT_TOLERANCE_SECONDS)
        .checked_sub(1)
}

/// Index of the active word at `position_seconds` within a line's enhanced word timings: the last
/// word whose timestamp is at most 1 ms ahead of the position. Returns `None` for
/// negative or non-finite positions, or before the first word's window.
pub fn active_word_index(words: &[LrcWord], position_seconds: f64) -> Option<usize> {
    if !position_seconds.is_finite() || position_seconds < 0.0 {
        return None;
    }
    words
        .partition_point(|word| word.time_seconds <= position_seconds + HIGHLIGHT_TOLERANCE_SECONDS)
        .checked_sub(1)
}

/// Compute `(start_seconds, end_seconds)` for a two-line practice loop starting at `start_index`
/// in a synced lyric sheet. Uses the timestamp of `start_index + 2` when present, otherwise falls
/// back to `duration_seconds` or a 4-second tail past the last included line.
pub fn two_line_loop_bounds(
    lines: &[LrcLine],
    start_index: usize,
    duration_seconds: Option<f64>,
) -> Option<(f64, f64)> {
    let start = lines.get(start_index)?.time_seconds;
    if !start.is_finite() {
        return None;
    }
    let end = if let Some(after) = lines.get(start_index + 2) {
        after.time_seconds
    } else if let Some(duration) = duration_seconds.filter(|d| d.is_finite() && *d > start + 0.25) {
        duration
    } else if let Some(next) = lines.get(start_index + 1) {
        next.time_seconds + 4.0
    } else {
        start + 4.0
    };
    (end.is_finite() && end > start + 0.1).then_some((start, end))
}

/// Stage alone uses the first sung word as a possible earlier seek target.
#[must_use]
pub fn stage_index(lines: &[LrcLine], position_seconds: f64) -> Option<usize> {
    if position_seconds < 0.0 {
        return None;
    }
    let next = lines.partition_point(|line| line.stage_time_seconds <= position_seconds);
    let current = next.checked_sub(1);
    // A shifted Stage start can be only 1 ms after the previous one.
    // Keep the previous line reachable at its own seek point.
    if let Some(line) = lines.get(next) {
        let lead = line.stage_time_seconds - position_seconds;
        if lead <= HIGHLIGHT_TOLERANCE_SECONDS
            && current.is_none_or(|index| lead < position_seconds - lines[index].stage_time_seconds)
        {
            return Some(next);
        }
    }
    current
}

/// Project the current highlight and imminent transitions for a synced sheet. A short,
/// bounded lookahead lets shells schedule fast words between 100 ms playhead updates
/// without querying or serializing the full lyric sheet at display refresh rate.
#[must_use]
pub fn stage_cues(document: &LrcDocument, position_seconds: f64) -> Vec<StageCue> {
    if !document.has_timings || !position_seconds.is_finite() {
        return Vec::new();
    }
    let lines = &document.lines;
    let mut cues = Vec::new();
    let mut at = position_seconds;
    while cues.len() < 16 && at <= position_seconds + 0.25 {
        let line_index = stage_index(lines, at);
        let mut next = lines
            .get(line_index.map_or(0, |i| i + 1))
            .map_or(f64::INFINITY, |line| line.stage_time_seconds);
        let word = line_index.and_then(|i| {
            let line = &lines[i];
            let time = |marker: &WordMarker| (marker.time_seconds + line.marker_shift).max(0.0);
            let end = line
                .markers
                .partition_point(|marker| time(marker) <= at + HIGHLIGHT_TOLERANCE_SECONDS);
            if let Some(marker) = line.markers.get(end) {
                next = next.min(time(marker));
            }
            line.markers.get(end.checked_sub(1)?)?.word
        });
        cues.push(StageCue {
            at_seconds: at,
            line_index,
            word,
        });
        if !next.is_finite() {
            break;
        }
        at = next;
    }
    // A stationary line-only highlight is already described by active_index.
    if cues.len() == 1 && cues[0].word.is_none() {
        cues.clear();
    }
    cues
}

/// Parse a bracket time tag body: minutes:seconds(.fraction). Minutes may exceed 59; the fraction
/// is 1–3 digits after a '.' or ':', read as a decimal fraction of a second by digit count
/// (tenths/centi/milli) — so `[mm:ss:03]` and `[mm:ss.03]` both mean +0.03 s, and `[mm:ss:500]`
/// is +0.5 s (not +5 s). Mirrors the C# `^(\d+):([0-5]?\d)(?:[.:](\d{1,3}))?$`. A pathological
/// field (overflowing minutes, out-of-range total) skips the stamp — the "never fails" contract.
fn parse_time_tag(tag: &str) -> Option<f64> {
    let tag = tag.trim();
    let bytes = tag.as_bytes();

    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 || i >= bytes.len() || bytes[i] != b':' {
        return None;
    }
    let minutes = tag[..i].parse::<i64>().ok()?;

    // [0-5]?\d — one or two digits; a two-digit value must stay below 60.
    let seconds_start = i + 1;
    let mut j = seconds_start;
    while j < bytes.len() && bytes[j].is_ascii_digit() {
        j += 1;
    }
    let seconds = match j - seconds_start {
        1 => u32::from(bytes[seconds_start] - b'0'),
        2 if bytes[seconds_start] <= b'5' => {
            u32::from(bytes[seconds_start] - b'0') * 10 + u32::from(bytes[seconds_start + 1] - b'0')
        }
        _ => return None,
    };

    let mut fraction = 0.0;
    if j < bytes.len() {
        if bytes[j] != b'.' && bytes[j] != b':' {
            return None;
        }
        let digits = &bytes[j + 1..];
        if digits.is_empty() || digits.len() > 3 || !digits.iter().all(u8::is_ascii_digit) {
            return None;
        }
        let value = tag[j + 1..].parse::<u32>().ok()?;
        fraction = f64::from(value) / 10f64.powi(digits.len() as i32);
    }

    let total = minutes as f64 * 60.0 + f64::from(seconds) + fraction;
    if !(0.0..=TIMESPAN_MAX_SECONDS).contains(&total) {
        return None; // out of range — skip rather than overflow
    }
    Some(total)
}

/// Apply a recognized ID tag (`ti`/`ar`/`al`/`length`/`offset`) and report whether it was one.
/// Returns false for anything else — including a plain bracketed section header like `[Chorus]` —
/// so the caller keeps that text as a lyric line instead of silently swallowing it.
fn apply_id_tag(tag: &str, tags: &mut IdTags) -> bool {
    let Some(colon) = tag.find(':') else {
        return false;
    };
    if colon == 0 {
        return false;
    }
    let key = tag[..colon].trim().to_lowercase();
    let value = tag[colon + 1..].trim();
    match key.as_str() {
        "ti" => {
            tags.title = none_if_empty(value);
            true
        }
        "ar" => {
            tags.artist = none_if_empty(value);
            true
        }
        "al" => {
            tags.album = none_if_empty(value);
            true
        }
        "length" => {
            if let Some(seconds) = parse_time_tag(value) {
                tags.length_seconds = Some(seconds);
            }
            true
        }
        "offset" => {
            if let Some(ms) = parse_offset_millis(value) {
                tags.offset_ms = ms;
            }
            true
        }
        _ => false,
    }
}

/// C# `double.TryParse` with `NumberStyles.Integer | AllowLeadingSign`: an optional sign then
/// digits only — no decimals or exponents, but values beyond integer precision still round to
/// the nearest double like the C# original.
fn parse_offset_millis(value: &str) -> Option<f64> {
    let digits = value.strip_prefix(['+', '-']).unwrap_or(value);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

/// Extract enhanced per-word stamps (`<mm:ss.xx>text`) from a raw line body. Returns an empty
/// vector when the line carries no valid word tags so line-timed sheets keep zero overhead.
fn parse_word_tags(text: &str, line_time: f64) -> Vec<LrcWord> {
    let bytes = text.as_bytes();
    let mut tags: Vec<(usize, usize, f64)> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<'
            && let Some(end) = match_word_tag(bytes, i)
            && let Some(seconds) = parse_time_tag(&text[i + 1..end - 1])
        {
            tags.push((i, end, seconds));
            i = end;
            continue;
        }
        i += 1;
    }
    if tags.is_empty() {
        return Vec::new();
    }
    let mut words = Vec::with_capacity(tags.len() + 1);
    let leading = normalize_spaces(&text[..tags[0].0]);
    if !leading.is_empty() {
        words.push(LrcWord {
            time_seconds: line_time,
            text: leading,
        });
    }
    for (idx, &(_, end, seconds)) in tags.iter().enumerate() {
        let next_start = tags.get(idx + 1).map_or(text.len(), |&(start, _, _)| start);
        let segment = normalize_spaces(&text[end..next_start]);
        if !segment.is_empty() {
            words.push(LrcWord {
                time_seconds: seconds,
                text: segment,
            });
        }
    }
    words.sort_by(|a, b| a.time_seconds.total_cmp(&b.time_seconds));
    words
}

/// Preserve the clean text of the original line-only parser, including its whitespace
/// rules. Sonereli emits tag-led words and an optional trailing sung-end tag. Invalid
/// or non-monotonic markers degrade just this line to a line-only highlight.
fn parse_words(text: &str) -> (String, Arc<[WordMarker]>) {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut markers = Vec::<WordMarker>::new();
    let mut valid = true;
    let mut utf16_len = 0;
    let mut start = 0;
    let mut i = 0;
    loop {
        let end = if i == bytes.len() {
            None
        } else if bytes[i] == b'<'
            && let Some(end) = match_word_tag(bytes, i)
        {
            Some(end)
        } else {
            i += 1;
            continue;
        };
        let fragment = normalize_spaces(&text[start..i]);
        valid &= !fragment.contains(['<', '>']);
        if !fragment.is_empty() && !out.is_empty() {
            out.push(' ');
            utf16_len += 1;
        }
        let length = fragment.encode_utf16().count();
        if let Some(marker) = markers.last_mut() {
            if length > 0 {
                marker.word = Some(WordRange {
                    location: utf16_len,
                    length,
                });
            } else if end.is_some() {
                valid = false;
            }
        } else if length > 0 {
            valid = false;
        }
        out.push_str(&fragment);
        utf16_len += length;
        let Some(end) = end else { break };
        if let Some(time_seconds) = parse_time_tag(&text[i + 1..end - 1]) {
            valid &= markers
                .last()
                .is_none_or(|last| last.time_seconds < time_seconds);
            markers.push(WordMarker {
                time_seconds,
                word: None,
            });
        } else {
            valid = false;
        }
        start = end;
        i = end;
    }
    if !valid || out.is_empty() {
        markers.clear();
    }
    (out, markers.into())
}

/// Match `<\d+:\d{1,2}(?:[.:]\d{1,3})?>` at `start` (a '<'), returning the position just past the
/// '>'. Digit runs longer than the groups allow can never match: the following literal would land
/// on a digit, so no backtracking of the C# regex ever succeeds there.
fn match_word_tag(bytes: &[u8], start: usize) -> Option<usize> {
    let digit_run_end = |mut k: usize| {
        while k < bytes.len() && bytes[k].is_ascii_digit() {
            k += 1;
        }
        k
    };

    let minutes_end = digit_run_end(start + 1);
    if minutes_end == start + 1 || minutes_end >= bytes.len() || bytes[minutes_end] != b':' {
        return None;
    }

    let seconds_start = minutes_end + 1;
    let seconds_end = digit_run_end(seconds_start);
    if !(1..=2).contains(&(seconds_end - seconds_start)) {
        return None;
    }

    if seconds_end < bytes.len() && (bytes[seconds_end] == b'.' || bytes[seconds_end] == b':') {
        let fraction_start = seconds_end + 1;
        let fraction_end = digit_run_end(fraction_start);
        if (1..=3).contains(&(fraction_end - fraction_start))
            && fraction_end < bytes.len()
            && bytes[fraction_end] == b'>'
        {
            return Some(fraction_end + 1);
        }
        return None;
    }
    if seconds_end < bytes.len() && bytes[seconds_end] == b'>' {
        return Some(seconds_end + 1);
    }
    None
}

fn none_if_empty(value: &str) -> Option<String> {
    if value.trim().is_empty() {
        None
    } else {
        Some(value.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_seconds(actual: f64, expected: f64) {
        okp_test_fixtures::assert_close(actual, expected, 1e-9);
    }

    fn texts(doc: &LrcDocument) -> Vec<&str> {
        doc.lines.iter().map(|line| line.text.as_str()).collect()
    }

    #[test]
    fn empty_or_blank_is_empty_document() {
        assert!(parse(None).is_empty());
        assert!(parse(Some("")).is_empty());
        assert!(parse(Some("   \n\t ")).is_empty());
        assert!(!parse(None).has_timings);
    }

    #[test]
    fn synced_lines_are_parsed_sorted_and_carry_metadata() {
        let doc = parse(Some(
            "[ar:A][ti:T][al:Al]\n[00:01.00]one\n[00:03.50]three\n[00:02.00]two\n",
        ));
        assert!(doc.has_timings);
        assert_eq!(texts(&doc), ["one", "two", "three"]);
        assert_seconds(doc.lines[0].time_seconds, 1.0);
        assert_seconds(doc.lines[1].time_seconds, 2.0);
        assert_seconds(doc.lines[2].time_seconds, 3.5);
        assert_eq!(doc.artist.as_deref(), Some("A"));
        assert_eq!(doc.title.as_deref(), Some("T"));
        assert_eq!(doc.album.as_deref(), Some("Al"));
    }

    #[test]
    fn multiple_stamps_on_one_line_fan_out_to_one_line_each() {
        let doc = parse(Some("[00:12.00][00:47.10]La la la"));
        assert_eq!(doc.lines.len(), 2);
        assert!(doc.lines.iter().all(|line| line.text == "La la la"));
        assert_seconds(doc.lines[0].time_seconds, 12.0);
        assert_seconds(doc.lines[1].time_seconds, 47.1);
    }

    #[test]
    fn fraction_and_minute_forms_parse_to_seconds() {
        let cases = [
            ("[01:02]x", 62.0),       // no fraction
            ("[01:02.5]x", 62.5),     // 1-digit = tenths
            ("[01:02.50]x", 62.5),    // 2-digit = centiseconds
            ("[01:02.500]x", 62.5),   // 3-digit = milliseconds
            ("[01:02.05]x", 62.05),   // leading-zero centiseconds
            ("[100:00.00]x", 6000.0), // minutes may exceed 59
        ];
        for (line, expected_seconds) in cases {
            let doc = parse(Some(line));
            assert_eq!(doc.lines.len(), 1, "{line}");
            assert_seconds(doc.lines[0].time_seconds, expected_seconds);
        }
    }

    #[test]
    fn offset_positive_shifts_earlier_negative_shifts_later_clamped_at_zero() {
        assert_seconds(
            parse(Some("[offset:500]\n[00:10.00]a")).lines[0].time_seconds,
            9.5,
        );
        assert_seconds(
            parse(Some("[offset:-500]\n[00:10.00]a")).lines[0].time_seconds,
            10.5,
        );
        assert_seconds(
            parse(Some("[offset:5000]\n[00:01.00]a")).lines[0].time_seconds,
            0.0,
        );
    }

    #[test]
    fn fractions_are_length_based_regardless_of_separator() {
        let cases = [
            ("[01:02:03]x", 62.03), // 2-digit = centiseconds (colon separator)
            ("[01:02:50]x", 62.5),
            ("[01:02:500]x", 62.5), // 3-digit colon = milliseconds — must be +0.5s, NOT +5s (=67s)
            ("[01:02:5]x", 62.5),   // 1-digit = tenths
            ("[01:02.500]x", 62.5), // the '.' separator parses identically (length-based)
        ];
        for (line, expected_seconds) in cases {
            let doc = parse(Some(line));
            assert_eq!(doc.lines.len(), 1, "{line}");
            assert_seconds(doc.lines[0].time_seconds, expected_seconds);
        }
    }

    #[test]
    fn bracketed_section_headers_are_preserved_in_plain_lyrics() {
        // A plain (untimed) sheet with [Chorus]/[Verse] markers: those header-only lines must
        // survive, not be swallowed as unknown tags and dropped.
        let doc = parse(Some(
            "[Chorus]\nWe're no strangers to love\n[Verse 1]\nYou know the rules",
        ));
        assert!(!doc.has_timings);
        assert_eq!(
            texts(&doc),
            [
                "[Chorus]",
                "We're no strangers to love",
                "[Verse 1]",
                "You know the rules"
            ]
        );
    }

    #[test]
    fn enhanced_word_tags_are_stripped_to_clean_line_text() {
        let doc = parse(Some("[00:05.00]<00:05.00>Hello <00:05.50>world"));
        assert_eq!(doc.lines.len(), 1);
        assert_eq!(doc.lines[0].text, "Hello world");
    }

    #[test]
    fn stage_uses_logical_utf16_ranges_for_repeats_rtl_and_sung_end() {
        let doc = parse(Some(
            "[00:01]<00:01>  🎤שלום   <00:01.04>go<00:01.08>go  <00:01.12>\n[00:03]next",
        ));
        assert_eq!(doc.lines[0].text, "🎤שלום go go");
        let cues = stage_cues(&doc, 0.99);
        assert_eq!(cues.len(), 5);
        assert_eq!(cues[0].line_index, None);
        assert_eq!(
            cues[1].word,
            Some(WordRange {
                location: 0,
                length: 6
            })
        );
        assert_eq!(
            cues[2].word,
            Some(WordRange {
                location: 7,
                length: 2
            })
        );
        assert_eq!(
            cues[3].word,
            Some(WordRange {
                location: 10,
                length: 2
            })
        );
        assert_eq!(cues[4].word, None);
        assert_eq!(cues[4].line_index, Some(0));
        assert_seconds(cues[4].at_seconds, 1.12);
        assert!(stage_cues(&doc, 1.12).is_empty());
        // Scrubbing back from the break recovers the exact occurrence, even mid-word.
        assert_eq!(stage_cues(&doc, 1.09)[0].word, cues[3].word);
        assert_eq!(stage_cues(&doc, 1.04)[0].word, cues[2].word);
    }

    #[test]
    fn stage_shifts_repeated_choruses_with_late_offset_and_clips_at_gaps() {
        let doc = parse(Some(
            "[00:01][00:08]<00:01>one <00:01.5>two\n[00:09]\n[offset:+1250]",
        ));
        assert_eq!(stage_cues(&doc, 0.0)[0].word.unwrap().location, 0);
        assert_eq!(stage_cues(&doc, 0.25)[0].word.unwrap().location, 4);
        let cues = stage_cues(&doc, 7.15);
        assert_eq!(cues[0].line_index, Some(1));
        assert_eq!(cues[0].word.unwrap().location, 0);
        assert_eq!(cues[1].word.unwrap().location, 4);
        assert_seconds(cues[1].at_seconds, 7.25);
        let gap = stage_cues(&doc, 7.7)[1];
        assert_eq!(gap.line_index, Some(2));
        assert_eq!(gap.word, None);
        let delayed = parse(Some("[offset:-500]\n[00:02]<00:02.1>one <00:02.5>two"));
        assert!(stage_cues(&delayed, 2.5)[0].word.is_none());
        assert_eq!(stage_cues(&delayed, 3.0)[0].word.unwrap().location, 4);
    }

    #[test]
    fn early_sung_words_keep_previous_lines_reachable_and_ignore_large_drift() {
        let doc = parse(Some(
            "[00:01.3]<00:01>early\n[00:03]before\n[00:03.1]<00:02.5>lead\n[00:09]<00:03>bad",
        ));
        assert_seconds(doc.lines[0].time_seconds, 1.3);
        assert_seconds(doc.lines[0].stage_time_seconds, 1.0);
        assert_eq!(stage_index(&doc.lines, 3.0), Some(1));
        let just_before_stage_start = doc.lines[2].stage_time_seconds - 1.0 / 44_100.0;
        assert_eq!(stage_index(&doc.lines, just_before_stage_start), Some(2));
        assert_eq!(stage_index(&doc.lines, 3.05), Some(2));
        assert_eq!(active_index(&doc.lines, 3.05), Some(1));
        assert_seconds(doc.lines[3].stage_time_seconds, 9.0);
        assert!(stage_cues(&doc, 9.0).is_empty());
    }

    #[test]
    fn stage_rejects_broken_word_timing_without_losing_the_line_or_other_rows() {
        for body in [
            "<00:01.5>one <00:01>two",
            "<00:01>one <00:01>two",
            "<00:01>one <00:90>two",
            "<00:01>one <00:01.4> <00:02>two",
            "one <00:02>two",
        ] {
            let doc = parse(Some(&format!("[00:01]{body}\n[00:03]<00:03>fine")));
            assert_eq!(doc.lines[0].text, "one two");
            assert!(stage_cues(&doc, 1.5).is_empty(), "{body}");
            assert_eq!(stage_cues(&doc, 3.0)[0].word.unwrap().length, 4);
        }
        assert!(stage_cues(&parse(Some("plain lyrics")), 0.0).is_empty());
        assert!(stage_cues(&parse(Some("[00:00]line")), f64::NAN).is_empty());
    }

    #[test]
    fn gap_line_with_no_text_is_preserved() {
        let doc = parse(Some("[00:01.00]a\n[00:02.00]\n[00:03.00]b"));
        assert_eq!(doc.lines.len(), 3);
        assert_eq!(doc.lines[1].text, "");
    }

    #[test]
    fn malformed_lines_are_skipped_not_failures_in_a_synced_sheet() {
        let doc = parse(Some("[bad:tag]junk\n[00:01.00]good\n[not-a-time]more junk"));
        assert!(doc.has_timings);
        assert_eq!(texts(&doc), ["good"]);
    }

    #[test]
    fn no_timestamps_falls_back_to_plain_lyrics_in_order() {
        let doc = parse(Some("first line\nsecond line\nthird line"));
        assert!(!doc.has_timings);
        assert_eq!(texts(&doc), ["first line", "second line", "third line"]);
        assert!(doc.lines.iter().all(|line| line.time_seconds == 0.0));
    }

    #[test]
    fn overflow_minutes_are_skipped_not_failures() {
        // The parser must honour its "never fails" contract on pathological input and keep the
        // good line.
        let bad_lines = [
            "[99999999999:00.00]bad", // minutes fit i64 but overflow the TimeSpan range guard
            "[123456789012345678901:00.00]bad", // minutes overflow the i64 parse
        ];
        for bad_line in bad_lines {
            let doc = parse(Some(&format!("{bad_line}\n[00:01.00]good")));
            assert!(doc.has_timings, "{bad_line}");
            assert_eq!(texts(&doc), ["good"], "{bad_line}");
        }
    }

    #[test]
    fn huge_offset_is_ignored_not_overflowed() {
        // A pathological [offset:…] must not overflow the TimeSpan-range guard — it is ignored,
        // leaving the stamp untouched.
        let doc = parse(Some("[offset:999999999999999999]\n[00:10.00]a"));
        assert_eq!(doc.lines.len(), 1);
        assert_seconds(doc.lines[0].time_seconds, 10.0);
    }

    #[test]
    fn length_tag_is_captured() {
        let doc = parse(Some("[length:03:20]\n[00:01.00]a"));
        assert_seconds(doc.length_seconds.expect("length tag captured"), 200.0);
    }

    // ---- active_index ----

    fn sheet() -> Vec<LrcLine> {
        parse(Some("[00:01]one\n[00:02]two\n[00:03.5]three")).lines
    }

    #[test]
    fn active_index_picks_the_last_line_at_or_before_position() {
        let cases = [
            (0.0, None), // before the first line
            (0.99, None),
            (1.0, Some(0)), // exactly on a stamp → that line is active
            (1.5, Some(0)),
            (2.0, Some(1)),
            (3.49, Some(1)),
            (3.5, Some(2)),
            (120.0, Some(2)), // after the last line stays on the last
        ];
        for (position, expected) in cases {
            assert_eq!(active_index(&sheet(), position), expected, "at {position}");
        }
    }

    #[test]
    fn active_index_tolerates_one_sample_of_seek_rounding_on_all_18_lines() {
        let lrc: String = (1..=18)
            .map(|second| format!("[00:{second:02}]Line {second}\n"))
            .collect();
        let lines = parse(Some(&lrc)).lines;
        assert_eq!(lines.len(), 18);
        for (index, line) in lines.iter().enumerate() {
            assert_eq!(
                active_index(&lines, line.time_seconds - 1.0 / 44_100.0),
                Some(index)
            );
            assert_eq!(
                active_index(&lines, line.time_seconds - 0.002),
                index.checked_sub(1)
            );
        }
    }

    #[test]
    fn active_index_selects_the_last_eligible_line_for_close_or_equal_times() {
        let mut lines = parse(Some("[00:01]First\n[00:02]Second\n[00:03]Third")).lines;
        lines[1].time_seconds = 1.0005;
        lines[2].time_seconds = lines[1].time_seconds;
        assert_eq!(active_index(&lines, 1.0), Some(2));
    }

    #[test]
    fn active_lyrics_stay_inactive_at_negative_positions() {
        let doc = parse(Some("[00:00]<00:00>First <00:01>word"));
        assert_eq!(active_index(&doc.lines, -0.0005), None);
        assert_eq!(active_word_index(&doc.lines[0].words, -0.0005), None);
        assert_eq!(stage_index(&doc.lines, -0.0005), None);
    }

    #[test]
    fn first_karaoke_word_tolerates_one_sample_of_seek_rounding() {
        let doc = parse(Some("[00:01]<00:01>First <00:02>word"));
        let position = 1.0 - 1.0 / 44_100.0;
        assert_eq!(active_word_index(&doc.lines[0].words, position), Some(0));
        let cues = stage_cues(&doc, position);
        assert_eq!(cues[0].line_index, Some(0));
        assert_eq!(
            cues[0].word,
            Some(WordRange {
                location: 0,
                length: 5
            })
        );
    }

    #[test]
    fn active_index_on_empty_or_negative_is_none() {
        assert_eq!(active_index(&[], 10.0), None);
        assert_eq!(active_index(&sheet(), -5.0), None);
    }

    #[test]
    fn enhanced_lrc_parses_word_timings_and_tracks_active_word() {
        let doc = parse(Some(
            "[offset:500]\n[00:10.00]<00:10.00>City <00:10.60>lights <00:11.20>fade\n[00:15.00]Plain synced line\n",
        ));
        assert!(doc.has_timings);
        assert_eq!(doc.lines.len(), 2);
        assert_eq!(doc.lines[0].text, "City lights fade");
        assert_eq!(doc.lines[0].words.len(), 3);
        assert_seconds(doc.lines[0].words[0].time_seconds, 9.5);
        assert_eq!(doc.lines[0].words[0].text, "City");
        assert_seconds(doc.lines[0].words[1].time_seconds, 10.1);
        assert_eq!(doc.lines[0].words[1].text, "lights");
        assert_seconds(doc.lines[0].words[2].time_seconds, 10.7);
        assert_eq!(doc.lines[0].words[2].text, "fade");
        assert!(doc.lines[1].words.is_empty());

        assert_eq!(active_word_index(&doc.lines[0].words, 9.4), None);
        assert_eq!(active_word_index(&doc.lines[0].words, 9.5), Some(0));
        assert_eq!(active_word_index(&doc.lines[0].words, 10.2), Some(1));
        assert_eq!(active_word_index(&doc.lines[0].words, 11.0), Some(2));
        assert_eq!(active_word_index(&doc.lines[1].words, 15.5), None);
    }

    #[test]
    fn two_line_loop_bounds_span_two_lines_or_fallback_to_duration() {
        let lines = sheet();
        let (a, b) = two_line_loop_bounds(&lines, 0, Some(10.0)).expect("two-line span");
        assert_seconds(a, 1.0);
        assert_seconds(b, 3.5);

        let (a, b) = two_line_loop_bounds(&lines, 1, Some(10.0)).expect("tail to duration");
        assert_seconds(a, 2.0);
        assert_seconds(b, 10.0);

        let (a, b) = two_line_loop_bounds(&lines, 2, None).expect("tail fallback");
        assert_seconds(a, 3.5);
        assert_seconds(b, 7.5);
        assert_eq!(two_line_loop_bounds(&lines, 5, Some(10.0)), None);
    }
}
