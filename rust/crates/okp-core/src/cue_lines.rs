//! Cuts timed words into short subtitle cues: at most two rows, at most seven
//! seconds, broken where a phrase ends, where the speaker pauses, or at
//! punctuation. The words can come from any source; whoever has them supplies
//! the text with its own spacing. A cue starts with its first word and may
//! linger for a second so the viewer has time to read it.

use std::fmt::Write;

/// Longest row of a cue, in characters.
const ROW_CHARS: usize = 42;
const ROWS: usize = 2;
const MAX_SECONDS: f64 = 7.0;
/// A cue this full reads comfortably; shorter and longer ones cost more.
const TARGET_CHARS: f64 = 50.0;
/// Words can sit this close and still belong to one breath.
const PAUSE_SECONDS: f64 = 0.45;
const LONG_PAUSE_SECONDS: f64 = 1.0;
/// A silence this long is never bridged by a cue.
const SILENCE_SECONDS: f64 = 2.0;
/// A cue shorter than this may stay up into the silence after it.
const READABLE_SECONDS: f64 = 1.0;
/// No cue holds more words than this, which bounds the search.
const MAX_WORDS: usize = 84;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TokenKind {
    #[default]
    Word,
    /// Laughter, music and the like: not shown, but a good place to break.
    Event,
}

/// One word as it was spoken.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TimedWord {
    /// The word with its punctuation, without the space before it.
    pub text: String,
    /// Whether a space separates it from the word before it.
    pub space_before: bool,
    /// Start and end in seconds, when the source knows them.
    pub time: Option<(f64, f64)>,
    pub speaker: Option<String>,
    pub kind: TokenKind,
}

/// One subtitle: its rows are separated by a line break.
#[derive(Debug, Clone, PartialEq)]
pub struct Cue {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

/// Why words cannot become cues.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CueError {
    /// A time that is negative, not finite, or ends before it starts.
    InvalidTime,
    /// A word that starts before the word ahead of it.
    Unordered,
}

/// A word with a time, and the untimed text that hangs on it.
struct Unit {
    text: String,
    space_before: bool,
    chars: usize,
    start: f64,
    end: f64,
    event_before: bool,
    /// Someone else speaks from here on.
    turn: bool,
}

/// Cuts `words` into cues. A word without a time is shown with the word before
/// it, or with the next one when nothing precedes it. Words of which none has a
/// time give no cues.
pub fn cut(words: &[TimedWord]) -> Result<Vec<Cue>, CueError> {
    let units = units(words)?;
    let mut cues: Vec<Cue> = Vec::new();
    let mut from = 0;
    while from < units.len() {
        let to = (from + 1..units.len())
            .find(|&i| units[i].turn || units[i].start - units[i - 1].end >= SILENCE_SECONDS)
            .unwrap_or(units.len());
        for (a, b) in best_cuts(&units[from..to]) {
            cues.push(cue(&units[from + a..from + b]));
        }
        from = to;
    }
    // Adjacent voices can start just milliseconds apart. Share a cue where
    // both fit, otherwise let the two cues be visible together.
    let mut shown: Vec<Cue> = Vec::with_capacity(cues.len());
    for mut next in cues {
        next.end = next
            .end
            .clamp(next.start + READABLE_SECONDS, next.start + MAX_SECONDS);
        if let Some(last) = shown.last_mut() {
            if next.start >= last.start + READABLE_SECONDS {
                last.end = last.end.min(next.start);
            } else if next.end <= last.start + MAX_SECONDS && join_lines(last, &next) {
                last.end = last.end.max(next.end);
                continue;
            }
        }
        shown.push(next);
    }
    Ok(shown)
}

fn join_lines(last: &mut Cue, next: &Cue) -> bool {
    if next.text.contains('\n') {
        return false;
    }
    let dash = next.text.starts_with("- ") && !last.text.starts_with("- ");
    let separator = if last.text.contains('\n') {
        let tail = last.text.lines().last().unwrap_or_default();
        if tail.chars().count() + 1 + next.text.chars().count() > ROW_CHARS {
            return false;
        }
        ' '
    } else {
        '\n'
    };
    if dash {
        last.text.insert_str(0, "- ");
    }
    last.text.push(separator);
    last.text.push_str(&next.text);
    true
}

fn units(words: &[TimedWord]) -> Result<Vec<Unit>, CueError> {
    let mut units: Vec<Unit> = Vec::new();
    let mut waiting = String::new();
    let mut waiting_space = false;
    let mut event_before = false;
    let mut speaker: Option<&str> = None;
    let mut turn = false;
    for word in words {
        if word.kind == TokenKind::Event {
            event_before = true;
            continue;
        }
        if let Some((start, end)) = word.time
            && !(start.is_finite() && end.is_finite() && start >= 0.0 && end >= start)
        {
            return Err(CueError::InvalidTime);
        }
        let text = word.text.trim();
        if text.is_empty() {
            continue;
        }
        if let Some(name) = word.speaker.as_deref().filter(|name| !name.is_empty()) {
            turn |= speaker.is_some_and(|before| before != name);
            speaker = Some(name);
        }
        match (word.time, units.last_mut()) {
            // An untimed word of a new speaker waits for a time of theirs.
            (None, Some(last)) if !turn && waiting.is_empty() => {
                if word.space_before {
                    last.text.push(' ');
                }
                last.text.push_str(text);
                last.chars = last.text.chars().count();
            }
            (None, _) => {
                if waiting.is_empty() {
                    waiting_space = word.space_before;
                } else if word.space_before {
                    waiting.push(' ');
                }
                waiting.push_str(text);
            }
            (Some((start, end)), last) => {
                if last.is_some_and(|last| start < last.start) {
                    return Err(CueError::Unordered);
                }
                let (text, space_before) = if waiting.is_empty() {
                    (text.to_owned(), word.space_before)
                } else {
                    let gap = if word.space_before { " " } else { "" };
                    (
                        format!("{}{gap}{text}", std::mem::take(&mut waiting)),
                        waiting_space,
                    )
                };
                units.push(Unit {
                    chars: text.chars().count(),
                    text,
                    space_before,
                    start,
                    end,
                    event_before: std::mem::take(&mut event_before),
                    turn: std::mem::take(&mut turn),
                });
            }
        }
    }
    if !waiting.is_empty()
        && let Some(last) = units.last_mut()
    {
        let _ = write!(
            last.text,
            "{}{waiting}",
            if waiting_space { " " } else { "" }
        );
        last.chars = last.text.chars().count();
    }
    Ok(units)
}

/// The cheapest way to cut a stretch of speech without silence, as ranges.
fn best_cuts(units: &[Unit]) -> Vec<(usize, usize)> {
    let mut best = vec![(f64::INFINITY, 0); units.len() + 1];
    best[0].0 = 0.0;
    for to in 1..=units.len() {
        let mut chars = 0;
        for from in (to.saturating_sub(MAX_WORDS)..to).rev() {
            let unit = &units[from];
            chars += unit.chars + usize::from(from + 1 < to && units[from + 1].space_before);
            let seconds = units[to - 1].end - unit.start;
            let alone = to - from == 1;
            if !alone && (seconds > MAX_SECONDS || chars > ROW_CHARS * ROWS) {
                break;
            }
            // Two rows of 42 do not always hold 84 characters: words do not split.
            if !alone && chars > ROW_CHARS && split(&units[from..to]).is_none() {
                continue;
            }
            let fill = (chars as f64 - TARGET_CHARS) / TARGET_CHARS;
            let whole = from == 0 && to == units.len();
            let short = if to - from <= 2 && !whole { 2.0 } else { 0.0 };
            let edge = if from == 0 {
                0.0
            } else {
                break_cost(&units[from - 1], unit)
            };
            let cost = best[from].0 + 3.0 + fill * fill + short + edge;
            if cost < best[to].0 {
                best[to] = (cost, from);
            }
        }
    }
    let mut cuts = Vec::new();
    let mut to = units.len();
    while to > 0 {
        cuts.push((best[to].1, to));
        to = best[to].1;
    }
    cuts.reverse();
    cuts
}

/// How natural a break between two words is: negative is a good place.
fn break_cost(before: &Unit, after: &Unit) -> f64 {
    let gap = after.start - before.end;
    let mut cost = 0.0;
    match last_mark(&before.text) {
        Some('.' | '!' | '?' | '…' | '。' | '！' | '？' | '؟' | '׃') => cost -= 3.6,
        Some(',' | ';' | ':' | '،' | '؛' | '、' | '，' | '—' | '–') => cost -= 0.9,
        _ => {}
    }
    if gap >= LONG_PAUSE_SECONDS {
        cost -= 3.6;
    } else if gap >= PAUSE_SECONDS {
        cost -= 2.0;
    }
    if after.event_before {
        cost -= 1.5;
    }
    if cost < 0.0 { cost } else { 2.0 }
}

/// The last character of a word, not counting quotes and brackets around it.
fn last_mark(text: &str) -> Option<char> {
    text.chars()
        .rev()
        .find(|c| !matches!(c, '"' | '\'' | '”' | '’' | '»' | ')' | ']' | '“'))
}

fn joined(units: &[Unit]) -> String {
    let mut text = String::new();
    for (i, unit) in units.iter().enumerate() {
        if i > 0 && unit.space_before {
            text.push(' ');
        }
        text.push_str(&unit.text);
    }
    text
}

/// Where the second row begins when both rows fit: close to the middle, and
/// after punctuation when there is some.
fn split(units: &[Unit]) -> Option<usize> {
    let total: usize = joined(units).chars().count();
    let mut left = 0;
    let mut found: Option<(f64, usize)> = None;
    for at in 1..units.len() {
        left += units[at - 1].chars + usize::from(at > 1 && units[at - 1].space_before);
        let right = total - left - usize::from(units[at].space_before);
        if left > ROW_CHARS || right > ROW_CHARS {
            continue;
        }
        let cost = left.abs_diff(right) as f64 / 10.0 + break_cost(&units[at - 1], &units[at]);
        if found.is_none_or(|(best, _)| cost < best) {
            found = Some((cost, at));
        }
    }
    found.map(|(_, at)| at)
}

fn cue(units: &[Unit]) -> Cue {
    let whole = joined(units);
    let text = match split(units) {
        Some(at) if whole.chars().count() > ROW_CHARS => {
            format!("{}\n{}", joined(&units[..at]), joined(&units[at..]))
        }
        _ => whole,
    };
    Cue {
        start: units[0].start,
        end: units.iter().map(|unit| unit.end).fold(0.0, f64::max),
        // A dash says that someone else speaks now.
        text: if units[0].turn {
            format!("- {text}")
        } else {
            text
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(text: &str, start: f64, end: f64) -> TimedWord {
        TimedWord {
            text: text.into(),
            space_before: true,
            time: Some((start, end)),
            ..TimedWord::default()
        }
    }

    /// Even speech: `step` seconds for a word, with a tenth of silence in it.
    fn speech(text: &str, from: f64, step: f64) -> Vec<TimedWord> {
        text.split(' ')
            .enumerate()
            .map(|(i, text)| {
                let start = from + i as f64 * step;
                word(text, start, start + step - 0.1)
            })
            .collect()
    }

    /// What every result must satisfy, whatever the words were.
    fn check(words: &[TimedWord]) -> Vec<Cue> {
        let cues = cut(words).unwrap();
        for cue in &cues {
            assert!(cue.end > cue.start, "{cue:?}");
            assert!(cue.end - cue.start <= MAX_SECONDS + 1e-9, "{cue:?}");
            let rows: Vec<_> = cue.text.trim_start_matches("- ").lines().collect();
            assert!(rows.len() <= ROWS, "{cue:?}");
            assert!(
                rows.iter().all(|row| row.chars().count() <= ROW_CHARS),
                "{cue:?}"
            );
            assert!(
                words
                    .iter()
                    .any(|word| word.time.is_some_and(|(start, _)| start == cue.start)),
                "{cue:?} starts at no word"
            );
        }
        assert!(
            cues.windows(2).all(|pair| pair[0].end <= pair[1].start),
            "{cues:?}"
        );
        let flat = |text: String| text.split_whitespace().collect::<Vec<_>>().join(" ");
        let shown = cues
            .iter()
            .map(|cue| cue.text.trim_start_matches("- ").to_owned())
            .collect::<Vec<_>>()
            .join(" ");
        let spoken = words
            .iter()
            .filter(|word| word.kind == TokenKind::Word)
            .map(|word| word.text.clone())
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(flat(shown), flat(spoken), "no word is lost or moved");
        cues
    }

    #[test]
    fn long_speech_becomes_short_cues_in_english_russian_and_hebrew() {
        for text in [
            "We went down to the harbour before sunrise, and nobody was there. The boats were \
             still tied up, so we waited on the wall until the first fishermen came. They \
             told us that the storm had moved the buoys and that we should not go out today.",
            "Мы пришли в гавань до рассвета, и там никого не было. Лодки ещё стояли у причала, \
             поэтому мы ждали на стене, пока не пришли первые рыбаки. Они рассказали, что шторм \
             сдвинул буи и что сегодня выходить в море не стоит.",
            "הגענו לנמל לפני הזריחה, ואף אחד לא היה שם. הסירות עדיין היו קשורות, אז חיכינו על \
             הקיר עד שהגיעו הדייגים הראשונים. הם סיפרו לנו שהסערה הזיזה את המצופים ושלא כדאי \
             לצאת היום לים.",
        ] {
            let cues = check(&speech(text, 3.0, 0.4));
            assert!(cues.len() >= 3, "{cues:?}");
            let sentences = text.matches(['.', '?']).count();
            let ends = cues.iter().filter(|cue| cue.text.ends_with('.')).count();
            assert_eq!(ends, sentences, "every sentence ends a cue: {cues:?}");
        }
    }

    #[test]
    fn a_cue_breaks_at_the_pause_and_takes_its_times_from_the_words() {
        let mut words = speech("we looked for the old road", 10.0, 0.4);
        words.extend(speech("and then it started to rain", 13.5, 0.4));
        let cues = check(&words);
        assert_eq!(cues[0].text, "we looked for the old road");
        assert_eq!((cues[0].start, cues[0].end), words_span(&words[..6]));
        assert_eq!(cues[1].text, "and then it started to rain");
        assert_eq!((cues[1].start, cues[1].end), words_span(&words[6..]));
    }

    fn words_span(words: &[TimedWord]) -> (f64, f64) {
        (
            words[0].time.unwrap().0,
            words.last().unwrap().time.unwrap().1,
        )
    }

    #[test]
    fn no_cue_stays_through_a_silence_or_longer_than_seven_seconds() {
        let mut words = speech("yes", 1.0, 0.5);
        words.extend(speech("no", 9.0, 0.5));
        let cues = check(&words);
        assert_eq!(cues.len(), 2);
        assert!(cues[0].end <= 2.0, "{cues:?}");
        // One slow voice: few characters, a lot of time.
        check(&speech("a b c d e f g h i j k l", 0.0, 1.5));
    }

    #[test]
    fn a_new_speaker_starts_a_cue_with_a_dash() {
        let mut words = speech("Are you coming?", 0.0, 0.4);
        words.extend(speech("In a minute.", 1.2, 0.4));
        words.extend(speech("Good.", 2.4, 0.4));
        for (i, word) in words.iter_mut().enumerate() {
            word.speaker = Some(if (3..6).contains(&i) { "b" } else { "a" }.into());
        }
        let cues = check(&words);
        let texts: Vec<_> = cues.iter().map(|cue| cue.text.as_str()).collect();
        assert_eq!(texts, ["Are you coming?", "- In a minute.", "- Good."]);
    }

    #[test]
    fn a_word_without_a_time_is_shown_with_its_neighbour() {
        let untimed = |text: &str| TimedWord {
            text: text.into(),
            space_before: true,
            ..TimedWord::default()
        };
        let mut words = vec![untimed("Well")];
        words.extend(speech("we saw", 5.0, 0.4));
        words.push(untimed("Ivrit"));
        words.extend(speech("signs", 6.2, 0.4));
        words.push(untimed("everywhere"));
        let cues = check(&words);
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].text, "Well we saw Ivrit signs everywhere");
        assert_eq!(
            (cues[0].start, cues[0].end),
            (5.0, words[4].time.unwrap().1)
        );
        assert_eq!(cut(&[untimed("nothing"), untimed("timed")]), Ok(vec![]));
    }

    #[test]
    fn an_event_is_not_shown_and_spacing_is_kept_as_given() {
        let mut words = speech("one two", 0.0, 0.4);
        words.push(TimedWord {
            text: "(laughter)".into(),
            kind: TokenKind::Event,
            time: Some((0.8, 1.2)),
            ..TimedWord::default()
        });
        words.push(word("three", 1.2, 1.5));
        assert!(
            check(&words)
                .iter()
                .all(|cue| !cue.text.contains("laughter"))
        );
        let cues = cut(&[
            word("你好", 0.0, 0.5),
            TimedWord {
                space_before: false,
                ..word("世界", 0.5, 1.0)
            },
        ]);
        assert_eq!(cues.unwrap()[0].text, "你好世界");
    }

    #[test]
    fn nearly_simultaneous_speakers_are_readable_for_a_second() {
        let mut words = [word("Yes", 1.0, 1.4), word("No", 1.005, 1.8)];
        words[0].speaker = Some("Ada".into());
        words[1].speaker = Some("Ben".into());
        let cues = cut(&words).unwrap();
        assert!(cues.iter().all(|c| c.end - c.start >= 1.0), "{cues:?}");
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].text, "- Yes\n- No");
    }

    #[test]
    fn overlapping_voices_and_equal_starts_leave_an_ordered_track() {
        let mut words = vec![
            word("first", 1.0, 4.0),
            word("second", 1.0, 1.4),
            word("third", 1.2, 3.0),
        ];
        for (word, name) in words.iter_mut().zip(["a", "b", "a"]) {
            word.speaker = Some(name.into());
        }
        let cues = cut(&words).unwrap();
        assert!(
            cues.windows(2).all(|pair| pair[0].end <= pair[1].start),
            "{cues:?}"
        );
        assert!(cues.iter().all(|cue| cue.end > cue.start), "{cues:?}");
        let all = cues.iter().map(|cue| cue.text.as_str()).collect::<String>();
        assert!(
            ["first", "second", "third"]
                .iter()
                .all(|text| all.contains(text)),
            "{all}"
        );
    }

    #[test]
    fn broken_times_are_refused() {
        for (start, end) in [
            (-1.0, 1.0),
            (2.0, 1.0),
            (f64::NAN, 1.0),
            (0.0, f64::INFINITY),
        ] {
            assert_eq!(cut(&[word("x", start, end)]), Err(CueError::InvalidTime));
        }
        let words = [word("late", 5.0, 5.5), word("early", 4.0, 4.5)];
        assert_eq!(cut(&words), Err(CueError::Unordered));
    }
}
