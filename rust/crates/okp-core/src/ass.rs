//! The spoken text of an ASS or SSA script, for the search and for the steps from line to line.
//!
//! libass draws the script. Here only `Dialogue` lines count, without their styling, and a line
//! that cannot be read costs only itself.

use std::collections::HashSet;

use crate::subtitle_search::SubtitleCue;

/// Where a line of `[Events]` has its fields. The text is the last one and may hold commas.
struct Fields {
    count: usize,
    start: usize,
    end: usize,
}

impl Fields {
    /// As libass takes them when a script does not name them.
    const USUAL: Self = Self {
        count: 10,
        start: 1,
        end: 2,
    };

    fn named(line: &str) -> Option<Self> {
        let names: Vec<_> = line.split(',').map(str::trim).collect();
        let at = |wanted: &str| {
            let mut names = names.iter();
            names.position(|name| name.eq_ignore_ascii_case(wanted))
        };
        let (start, end) = (at("Start")?, at("End")?);
        let last = names.len() - 1;
        (at("Text") == Some(last) && start < last && end < last).then_some(Self {
            count: names.len(),
            start,
            end,
        })
    }
}

/// In the order of time. A line that lies over itself, for a shadow or an outline, is there once.
#[must_use]
pub fn parse(text: &str) -> Vec<SubtitleCue> {
    let mut in_events = false;
    let mut fields = Some(Fields::USUAL);
    let mut cues = Vec::new();
    for line in text.trim_start_matches('\u{feff}').split(['\r', '\n']) {
        let line = line.trim_start();
        if line.starts_with('[') {
            in_events = line.trim_end().eq_ignore_ascii_case("[Events]");
        } else if !in_events {
        } else if let Some(names) = line.strip_prefix("Format:") {
            fields = Fields::named(names);
        } else if let (Some(event), Some(fields)) = (line.strip_prefix("Dialogue:"), &fields) {
            cues.extend(cue(event, fields));
        }
    }
    cues.sort_by(|left: &SubtitleCue, right| left.start_seconds.total_cmp(&right.start_seconds));
    let mut seen = HashSet::new();
    cues.retain(|cue| {
        let end = cue.end_seconds.map(f64::to_bits);
        seen.insert((cue.start_seconds.to_bits(), end, cue.text.clone()))
    });
    cues
}

fn cue(event: &str, fields: &Fields) -> Option<SubtitleCue> {
    let values: Vec<_> = event.splitn(fields.count, ',').collect();
    if values.len() != fields.count {
        return None;
    }
    let (start, end) = (time(values[fields.start])?, time(values[fields.end])?);
    if end <= start {
        return None; // it is never on the screen
    }
    let spoken = spoken(values[fields.count - 1]);
    let lines: Vec<_> = spoken
        .split('\n')
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| !line.is_empty())
        .collect();
    (!lines.is_empty()).then(|| SubtitleCue {
        lines: if lines.len() > 1 {
            lines.join("\n")
        } else {
            String::new()
        },
        start_seconds: start,
        end_seconds: Some(end),
        text: lines.join(" "),
    })
}

/// `H:MM:SS.cc`.
fn time(value: &str) -> Option<f64> {
    let mut parts = value.trim().splitn(3, ':');
    let mut whole = || parts.next()?.trim().parse::<u32>().ok().map(f64::from);
    let (hours, minutes) = (whole()?, whole()?);
    let seconds = parts.next()?.trim();
    let digits = |text: &str| text.bytes().all(|b| b.is_ascii_digit());
    let (whole, part) = seconds.split_once('.').unwrap_or((seconds, ""));
    if whole.is_empty() || !digits(whole) || !digits(part) {
        return None;
    }
    let seconds: f64 = seconds.parse().ok()?;
    Some(hours.mul_add(3600.0, minutes * 60.0) + seconds)
}

/// What a viewer reads: no override blocks, no comments in them, and no drawings.
fn spoken(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut drawing = false;
    let mut rest = text;
    // Once nothing closes a brace, nothing closes a later one: it is not looked for again, or a
    // long line of open braces would take the square of its length.
    let mut closes = true;
    while let Some(next) = rest.chars().next() {
        // An opening brace that nothing closes is a brace.
        let block = (closes && next == '{').then(|| rest.find('}'));
        if block == Some(None) {
            closes = false;
        }
        if let Some(Some(end)) = block {
            for tag in rest[1..end].split('\\').skip(1) {
                // `\p1` begins a drawing and `\p0` ends it; `\pos` and `\pbo` are others.
                if let Some(scale) = tag.trim().strip_prefix('p')
                    && let Ok(scale) = scale.trim().parse::<u32>()
                {
                    drawing = scale > 0;
                }
            }
            rest = &rest[end + 1..];
            continue;
        }
        let escaped = ["\\N", "\\n", "\\h", "\\{", "\\}"]
            .into_iter()
            .find(|escape| rest.starts_with(escape));
        let (length, letter) = match escaped {
            Some("\\N" | "\\n") => (2, '\n'),
            Some("\\h") => (2, ' '),
            Some(brace) => (2, if brace == "\\{" { '{' } else { '}' }),
            None => (next.len_utf8(), next),
        };
        if !drawing {
            shown.push(letter);
        }
        rest = &rest[length..];
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;

    fn script(events: &str) -> String {
        format!(
            "\u{feff}[Script Info]\r\nTitle: A, B\r\n\r\n[V4+ Styles]\r\n\
             Format: Name, Fontname\r\nStyle: Default,Arial\r\n\r\n[Events]\r\n\
             Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\r\n{events}"
        )
    }

    fn line(start: &str, end: &str, text: &str) -> String {
        format!("Dialogue: 0,{start},{end},Default,,0,0,0,,{text}\r\n")
    }

    fn texts(events: &str) -> Vec<String> {
        let cues = parse(&script(events));
        cues.into_iter().map(|cue| cue.text).collect()
    }

    fn said(text: &str) -> Vec<String> {
        texts(&line("0:00:01.00", "0:00:02.00", text))
    }

    #[test]
    fn only_the_dialogue_is_read_and_its_text_keeps_its_commas() {
        let events = line("0:00:04.50", "0:00:06.00", "Later")
            + "Comment: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,A note\r\n"
            + &line("1:02:03.45", "1:02:04.00", "One, two, three")
            + &line("0:00:01.00", "0:00:02.00", "First")
            + "\r\n[Fonts]\r\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,No event\r\n";
        let cues = parse(&script(&events));
        let seen: Vec<_> = cues
            .iter()
            .map(|cue| (cue.start_seconds, cue.end_seconds, cue.text.as_str()))
            .collect();
        assert_eq!(
            seen,
            [
                (1.0, Some(2.0), "First"),
                (4.5, Some(6.0), "Later"),
                (3723.45, Some(3724.0), "One, two, three"),
            ]
        );
    }

    #[test]
    fn the_script_says_in_what_order_its_fields_are() {
        let text = "[events]\nFormat: End, Marked, Start, Text\n\
                    Dialogue: 0:00:09.00,Marked=0,0:00:07.00,Seven, or so\n";
        let cues = parse(text);
        assert_eq!(cues.len(), 1);
        assert_eq!(
            (cues[0].start_seconds, cues[0].end_seconds),
            (7.0, Some(9.0))
        );
        assert_eq!(cues[0].text, "Seven, or so");
        // Without the names the usual order holds; with a text that is not the last, none.
        let usual = "[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,Usual\n";
        assert_eq!(parse(usual)[0].text, "Usual");
        let odd = "[Events]\nFormat: Start, Text, End\nDialogue: 0:00:01.00,Odd,0:00:02.00\n";
        assert!(parse(odd).is_empty());
    }

    #[test]
    fn styling_comments_and_drawings_are_no_text() {
        assert_eq!(
            said(r"{\an8\c&H0000FF&}Red {\b1}bold{\b0} end"),
            ["Red bold end"]
        );
        assert_eq!(said(r"{a note}Said\hso"), ["Said so"]);
        assert_eq!(said(r"{\p1}m 0 0 l 100 0{\p0}After"), ["After"]);
        assert_eq!(said(r"{\pos(10,20)\pbo4}Placed"), ["Placed"]);
        assert_eq!(said(r"{\p1}m 0 0 l 100 0 100 100"), [""; 0]);
        assert_eq!(said(r"{\k20}ka{\k30}ra"), ["kara"]);
        assert_eq!(said(r"\{not a tag\} {open"), ["{not a tag} {open"]);
    }

    #[test]
    fn two_lines_are_found_as_one_and_kept_as_two() {
        let cues = parse(&script(&line("0:00:01.00", "0:00:02.00", r"Up\NDown\nEnd")));
        assert_eq!(cues[0].text, "Up Down End");
        assert_eq!(cues[0].lines, "Up\nDown\nEnd");
        assert_eq!(
            parse(&script(&line("0:00:01.00", "0:00:02.00", r"One\N")))[0].lines,
            ""
        );
    }

    #[test]
    fn hebrew_stays_in_the_order_it_was_written_in() {
        assert_eq!(
            said(r"{\an8}שלום, David.\Nמה שלומך?"),
            ["שלום, David. מה שלומך?"]
        );
    }

    #[test]
    fn a_line_that_lies_over_itself_is_there_once() {
        let layers = line("0:00:01.00", "0:00:02.00", r"{\bord4}Glow")
            + &line("0:00:01.00", "0:00:02.00", "Other")
            + &line("0:00:01.00", "0:00:02.00", "Glow")
            + &line("0:00:03.00", "0:00:04.00", "Glow");
        assert_eq!(texts(&layers), ["Glow", "Other", "Glow"]);
    }

    #[test]
    fn a_long_line_of_open_braces_is_read_at_once() {
        let braces = "{".repeat(1_000_000);
        let begun = std::time::Instant::now();
        let said = said(&format!("{{\\i1}}{braces}end"));
        assert_eq!(said, [format!("{braces}end")]);
        assert!(begun.elapsed().as_secs() < 5, "{:?}", begun.elapsed());
    }

    #[test]
    fn a_broken_line_costs_only_itself() {
        let events = "Dialogue: 0,0:00:01.00\r\n".to_owned()
            + "Dialogue:\r\n"
            + &line("soon", "0:00:02.00", "No time")
            + &line("0:00:-1.00", "0:00:02.00", "Before the film")
            + &line("0:00:05.00", "0:00:05.00", "Never shown")
            + &line("0:00:01.00", "0:00:02.00", r"{\an8} \N ")
            + &line("0:00:01.00", "0:00:02.00", "Good");
        assert_eq!(texts(&events), ["Good"]);
        assert!(parse("").is_empty());
        assert!(parse("<html>No script</html>").is_empty());
    }
}
