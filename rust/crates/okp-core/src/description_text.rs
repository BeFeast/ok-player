//! What a viewer can click in a video's description: time codes and web links.
//!
//! The text is untrusted. It is only ever cut into pieces, never changed and
//! never read as markup: the pieces joined together are the original text.
//!
//! **Links.** `http://` and `https://` addresses, `www.` addresses, and bare
//! addresses of a few well-known endings (`example.com`, `patreon.com/name`).
//! Nothing else becomes a link: no other scheme, no address with a user name
//! in it, no e-mail address.
//!
//! **Time codes.** `M:SS` or `H:MM:SS`: one to three digits first, then exactly
//! two digits from 00 to 59 in every other group. It has to stand on its own
//! (not inside a word, a longer number or a link) and lie before the end of a
//! video of known length. A clock time is not a time code: one followed by
//! `am`, `pm`, `Uhr` or a time zone (`UTC`, `EST`, …), or an offset such as
//! `UTC+5:30`. So `3:2`, `16:9` and `10:30 PM` stay text. `12:30` with none of
//! these marks is a time code even when the author meant a clock or a score,
//! as on YouTube: a wrong guess costs one seek, and only after a click.

use serde::{Deserialize, Serialize};

/// A run of the description. At most one of `seconds` and `url` is set; with
/// neither it is plain text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DescriptionPart {
    pub text: String,
    /// Where in this video a click goes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seconds: Option<u32>,
    /// The `http` or `https` address a click opens in the browser.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// Cut `text` into what is plain, what seeks and what opens a page. `length`
/// is the video's length in seconds; without one (a live stream, or not known
/// yet) no time code is offered.
#[must_use]
pub fn parts(text: &str, length: Option<f64>) -> Vec<DescriptionPart> {
    let mut parts = Vec::new();
    let mut plain_from = 0;
    let mut at = 0;
    while let Some(next) = text[at..].chars().next() {
        let found = if let Some(link) = link_at(text, at) {
            Some(link)
        } else if next.is_ascii_digit() || next == ':' {
            let (end, found) = time_at(text, at, length);
            if found.is_none() {
                at = end;
                continue;
            }
            found
        } else {
            None
        };
        let Some(found) = found else {
            at += next.len_utf8();
            continue;
        };
        let Found { start, end, target } = found;
        if let Some(target) = target {
            if plain_from < start {
                parts.push(DescriptionPart {
                    text: text[plain_from..start].to_owned(),
                    ..Default::default()
                });
            }
            let text = text[start..end].to_owned();
            parts.push(match target {
                Target::Time(seconds) => DescriptionPart {
                    text,
                    seconds: Some(seconds),
                    url: None,
                },
                Target::Link(url) => DescriptionPart {
                    text,
                    seconds: None,
                    url: Some(url),
                },
            });
            plain_from = end;
        }
        at = end;
    }
    if plain_from < text.len() {
        parts.push(DescriptionPart {
            text: text[plain_from..].to_owned(),
            ..Default::default()
        });
    }
    parts
}

enum Target {
    Time(u32),
    Link(String),
}

/// `target` is `None` for a stretch that must be left alone as a whole.
struct Found {
    start: usize,
    end: usize,
    target: Option<Target>,
}

/// Endings a bare address may have. Without a path only the first three count:
/// `Thanks.to` and `about.me` are more often words than addresses.
const BARE_ENDINGS: [&str; 24] = [
    "com", "org", "net", "tv", "fm", "io", "co", "me", "gg", "be", "ly", "ee", "to", "app", "dev",
    "link", "page", "info", "uk", "de", "fr", "eu", "ru", "il",
];

fn link_at(text: &str, start: usize) -> Option<Found> {
    let rest = &text[start..];
    let first = rest.chars().next()?;
    if !first.is_ascii_alphanumeric() {
        return None;
    }
    let before = text[..start].chars().next_back();
    if before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    let scheme = ["https://", "http://"].into_iter().find(|scheme| {
        rest.get(..scheme.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(scheme))
    });
    if scheme.is_none() {
        // The middle of an e-mail address, a path or a longer host name.
        if before.is_some_and(|c| matches!(c, '@' | '.' | '-' | '/' | ':')) {
            return None;
        }
        let host_end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '-')))
            .unwrap_or(rest.len());
        let host = rest[..host_end].trim_end_matches('.');
        let after = &rest[host.len()..];
        if after.starts_with('@') || !is_host(host) {
            return None;
        }
        let ending = host.rsplit('.').next()?;
        let known = BARE_ENDINGS
            .iter()
            .position(|known| known.eq_ignore_ascii_case(ending));
        let www = host.len() > 4 && host[..4].eq_ignore_ascii_case("www.");
        if !(www && host[4..].contains('.')
            || known.is_some_and(|index| index < 3 || after.starts_with('/')))
        {
            return None;
        }
    }
    let end = address_end(rest);
    let shown = &rest[..end];
    let address = match scheme {
        Some(scheme) => format!("{scheme}{}", &shown[scheme.len()..]),
        None => format!("https://{shown}"),
    };
    let authority = address
        .split_once("://")?
        .1
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    let usable = authority.starts_with(char::is_alphanumeric)
        && !authority.contains('@')
        && !address.contains('\\');
    Some(Found {
        start,
        end: start + end,
        target: usable.then_some(Target::Link(address)),
    })
}

fn is_host(host: &str) -> bool {
    host.contains('.')
        && host
            .split('.')
            .all(|label| !label.is_empty() && !label.starts_with('-') && !label.ends_with('-'))
}

/// Where the address at the start of `text` ends: before white space, a quote
/// or an invisible character, and without the sentence's own punctuation.
fn address_end(text: &str) -> usize {
    let whole = text
        .find(|c: char| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, '<' | '>' | '"' | '\'' | '«' | '»')
                // Zero-width and direction marks, quotes, and CJK punctuation.
                || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2018}'..='\u{201f}'
                    | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}'
                    | '\u{3001}'..='\u{3002}' | '\u{3008}'..='\u{3011}'
                    | '\u{ff01}' | '\u{ff08}'..='\u{ff09}' | '\u{ff0c}' | '\u{ff1a}'..='\u{ff1b}'
                    | '\u{ff1f}')
        })
        .unwrap_or(text.len());
    let count = |c: char| text[..whole].matches(c).count();
    // How many closing brackets have no opening one inside the address.
    let mut spare = [('(', ')'), ('[', ']'), ('{', '}')]
        .map(|(open, close)| (close, count(close).saturating_sub(count(open))));
    let mut end = whole;
    while let Some(last) = text[..end].chars().next_back() {
        let strip = matches!(last, '.' | ',' | ';' | ':' | '!' | '?' | '…')
            || spare
                .iter_mut()
                .find(|(close, spare)| *close == last && *spare > 0)
                .map(|(_, spare)| *spare -= 1)
                .is_some();
        if !strip {
            break;
        }
        end -= last.len_utf8();
    }
    end
}

/// Read the run of digits and colons at `start`. Returns its end, and the time
/// code when it is one.
fn time_at(text: &str, start: usize, length: Option<f64>) -> (usize, Option<Found>) {
    let run = &text[start..];
    let run = &run[..run
        .find(|c: char| !(c.is_ascii_digit() || c == ':'))
        .unwrap_or(run.len())];
    let run_end = start + run.len();
    // `Intro:0:00` and `0:00: Intro`.
    let code_start = start + usize::from(run.starts_with(':'));
    let code_end = (run_end - usize::from(run.ends_with(':'))).max(code_start);
    let code = &text[code_start..code_end];
    let time = length
        .and_then(|length| seconds(code).filter(|seconds| f64::from(*seconds) < length))
        .filter(|_| {
            stands_alone(&text[..code_start], &text[code_end..])
                && !is_clock(code, &text[code_end..])
        });
    (
        run_end,
        time.map(|seconds| Found {
            start: code_start,
            end: code_end,
            target: Some(Target::Time(seconds)),
        }),
    )
}

fn seconds(code: &str) -> Option<u32> {
    let (first, rest) = code.split_once(':')?;
    if !(1..=3).contains(&first.len()) || !first.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut total: u32 = first.parse().ok()?;
    let mut groups = 0;
    for group in rest.split(':') {
        groups += 1;
        if groups > 2 || group.len() != 2 {
            return None;
        }
        total = total * 60 + group.parse::<u32>().ok().filter(|value| *value < 60)?;
    }
    Some(total)
}

/// Not part of a word, a number (`1:20.5`, `10/12:30`) or a zone offset.
/// Letters of scripts written without spaces or with attached prefixes
/// (Chinese, Hebrew, …) have no case, and they may touch a time code.
fn stands_alone(before: &str, after: &str) -> bool {
    let word = |c: char| c.is_lowercase() || c.is_uppercase() || c.is_numeric() || c == '_';
    let joins = |c: char| matches!(c, '.' | ',' | '/');
    let digit = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit());
    let mut left = before.chars().rev();
    let mut right = after.chars();
    let (near_left, near_right) = (left.next(), right.next());
    let offset = before
        .strip_suffix(['-', '\u{2212}'])
        .is_some_and(|zone| zone.ends_with("UTC") || zone.ends_with("GMT"));
    !near_left.is_some_and(|c| word(c) || c == '+')
        && !near_right.is_some_and(word)
        && !(near_left.is_some_and(joins) && digit(left.next()))
        && !(near_right.is_some_and(joins) && digit(right.next()))
        && !offset
}

/// Whether the words after `code` make it a time of day. In `10:30-11:30 PM`
/// the mark after the second time counts for the first one too.
fn is_clock(code: &str, after: &str) -> bool {
    let spaces = |c: char| matches!(c, ' ' | '\t' | '\u{a0}' | '\u{202f}');
    let mut after = after.trim_start_matches(spaces);
    if let Some(range) = after.strip_prefix(['-', '\u{2013}', '\u{2014}']) {
        let range = range.trim_start_matches(spaces);
        let end = range
            .find(|c: char| !(c.is_ascii_digit() || c == ':'))
            .unwrap_or(range.len());
        if seconds(&range[..end]).is_some() {
            after = range[end..].trim_start_matches(spaces);
        }
    }
    let marked = |marks: &[&str]| {
        marks.iter().any(|mark| {
            after
                .strip_prefix(mark)
                .is_some_and(|rest| !rest.starts_with(char::is_alphanumeric))
        })
    };
    // `0:45 Am I Wrong` is a song, and no clock shows 45:10 pm.
    let hour = code.split(':').next().and_then(|hour| hour.parse().ok());
    let twelve_hours = hour.is_some_and(|hour: u32| hour <= 12);
    twelve_hours && marked(&["am", "pm", "AM", "PM", "a.m", "p.m", "A.M", "P.M"])
        || marked(&[
            "UTC", "GMT", "CET", "CEST", "EST", "EDT", "CST", "CDT", "PST", "PDT", "MSK", "Uhr",
        ])
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: Option<f64> = Some(3600.0);

    /// The clickable pieces, and proof that no character was lost.
    fn found(text: &str, length: Option<f64>) -> Vec<(String, String)> {
        let parts = parts(text, length);
        let joined: String = parts.iter().map(|part| part.text.as_str()).collect();
        assert_eq!(joined, text);
        assert!(parts.iter().all(|part| !part.text.is_empty()));
        parts
            .into_iter()
            .filter_map(|part| {
                let target = match (part.seconds, part.url) {
                    (Some(seconds), None) => seconds.to_string(),
                    (None, Some(url)) => url,
                    (None, None) => return None,
                    both => panic!("{both:?}"),
                };
                Some((part.text, target))
            })
            .collect()
    }

    fn times(text: &str, length: Option<f64>) -> Vec<u32> {
        found(text, length)
            .into_iter()
            .map(|(_, target)| target.parse().expect(text))
            .collect()
    }

    #[test]
    fn time_codes_in_every_usual_shape_become_seconds() {
        for (text, expected) in [
            ("0:00 Intro", vec![0]),
            ("00:00\n01:05 Verse\r\n12:34 End", vec![0, 65, 754]),
            ("1:02:03", vec![3723]),
            ("75:30 of a long set", vec![4530]),
            ("(1:20) [2:05] {3:10} «4:00»", vec![80, 125, 190, 240]),
            (
                "1:20-2:05, 3:00 – 3:30, 4:00—4:10",
                vec![80, 125, 180, 210, 240, 250],
            ),
            ("Intro:0:00, 0:30: Verse. 1:00.", vec![0, 30, 60]),
            ("see 0:45 Am I Wrong", vec![45]),
        ] {
            assert_eq!(times(text, Some(7200.0)), expected, "{text}");
        }
        assert_eq!(
            parts("a 1:20-2:05", HOUR),
            [
                DescriptionPart {
                    text: "a ".into(),
                    ..Default::default()
                },
                DescriptionPart {
                    text: "1:20".into(),
                    seconds: Some(80),
                    url: None
                },
                DescriptionPart {
                    text: "-".into(),
                    ..Default::default()
                },
                DescriptionPart {
                    text: "2:05".into(),
                    seconds: Some(125),
                    url: None
                },
            ]
        );
    }

    #[test]
    fn a_time_outside_the_video_stays_text() {
        assert_eq!(times("0:00 9:59 10:00 10:01", Some(600.0)), [0, 599]);
        assert!(times("0:00 1:20", None).is_empty(), "no known length");
        assert!(times("0:00", Some(f64::NAN)).is_empty());
    }

    #[test]
    fn clock_times_scores_and_other_numbers_stay_text() {
        for text in [
            "at 10:30 PM",
            "at 10:30PM",
            "10:30 a.m. sharp",
            "10:30\u{a0}pm",
            "Live 9:00-10:30 PM",
            "20:15 Uhr",
            "18:00 UTC",
            "14:00 – 15:30 CET",
            "UTC+5:30",
            "GMT-3:30",
            "UTC\u{2212}3:30",
            "won 3:2",
            "16:9",
            "1:100",
            "1:2:03",
            "12:60",
            "1:60:00",
            "1:20:30:15",
            "1234:00",
            "::1:20",
            "1:20.5",
            "0.1:20",
            "2026-12-24T10:30",
            "v1:20",
            "1:20x",
            "1:20_a",
            "10/12:30",
            ":",
            "::",
            "12:",
            ":30",
        ] {
            assert!(times(text, Some(1e6)).is_empty(), "{text}");
        }
    }

    #[test]
    fn other_scripts_and_directions_keep_their_time_codes() {
        for (text, expected) in [
            ("片头0:00开始 1:20副歌", vec![0, 80]),
            ("0:30 пролог, с 1:00", vec![30, 60]),
            ("\u{200f}0:15 פתיחה, מ-1:20", vec![15, 80]),
            ("مقدمة 0:05 ثم 1:10", vec![5, 70]),
            ("🎵0:10🎶", vec![10]),
        ] {
            assert_eq!(times(text, HOUR), expected, "{text}");
        }
        assert!(times("5:30утра", HOUR).is_empty());
        assert!(times("１：２０ ٣:٢٠", HOUR).is_empty(), "ASCII digits only");
    }

    #[test]
    fn web_addresses_become_links_without_the_sentence_around_them() {
        for (text, shown, url) in [
            (
                "Go https://example.org/a?x=1&y=2, now",
                "https://example.org/a?x=1&y=2",
                "",
            ),
            (
                "(http://example.com/path(1)).",
                "http://example.com/path(1)",
                "",
            ),
            (
                "Site:HTTPS://Example.org!",
                "HTTPS://Example.org",
                "https://Example.org",
            ),
            (
                "see https://example.org/v?t=1:20 ok",
                "https://example.org/v?t=1:20",
                "",
            ),
            ("「https://example.org/曲」", "https://example.org/曲", ""),
            (
                "www.example.co.jp/x.",
                "www.example.co.jp/x",
                "https://www.example.co.jp/x",
            ),
            (
                "patreon.com/name",
                "patreon.com/name",
                "https://patreon.com/name",
            ),
            ("Shop example.com.", "example.com", "https://example.com"),
            ("bit.ly/2x", "bit.ly/2x", "https://bit.ly/2x"),
            ("GitHub.IO/name", "GitHub.IO/name", "https://GitHub.IO/name"),
        ] {
            let url = if url.is_empty() { shown } else { url };
            assert_eq!(
                found(text, HOUR),
                [(shown.to_owned(), url.to_owned())],
                "{text}"
            );
        }
    }

    #[test]
    fn nothing_but_plain_web_addresses_is_a_link() {
        for text in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "mailto:fan@example.com",
            "first.last@example.com",
            "fan@mail.example.com",
            "https://",
            "https:///x",
            "http://?q",
            "https://google.com@evil.test/1:20",
            "https://example.org\\evil",
            "xhttps://example.org",
            "Thanks.to everyone",
            "e.g. this",
            "1.5",
            "..com",
            "<b>bold</b> <a href=x>",
        ] {
            assert!(found(text, HOUR).is_empty(), "{text}");
        }
        // A direction override cannot hide the end of an address.
        assert_eq!(
            found("https://example.org/\u{202e}gpj.exe", HOUR)[0].1,
            "https://example.org/"
        );
    }

    #[test]
    fn a_very_long_description_is_cut_in_time_that_grows_with_its_length() {
        let text = "0:10 https://example.org/a) text, ".repeat(20_000);
        assert_eq!(found(&text, HOUR).len(), 40_000);
        for hostile in [")", "a.", "1:", "https://", "a-", "www."] {
            found(&hostile.repeat(300_000), HOUR);
        }
        found(&format!("https://e.org/{}", ")".repeat(500_000)), HOUR);
    }
}
