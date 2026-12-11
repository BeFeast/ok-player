//! A start time carried inside a page URL: `https://youtu.be/ID?t=123`,
//! `…&t=1h2m3s`, `…?start=90`, `…#t=1:30`.
//!
//! The time is a way to open the video, not a different video: History,
//! posters, the replay cache and `yt-dlp` see the URL without it
//! ([`split_start_time`]), and playback starts at that second.

use crate::media_formats;
use crate::url_resolver::{self, UrlRoute};

/// Longest start accepted (about 115 days); anything longer is not a time.
const MAX_START_SECONDS: f64 = 10_000_000.0;

/// A URL with its start time split off.
#[derive(Debug, Clone, PartialEq)]
pub struct UrlStart {
    /// The URL without the start time: the source's identity.
    pub url: String,
    /// Where playback starts, in seconds, when the URL named a time.
    pub start: Option<f64>,
}

/// Split the start time off `url`.
///
/// For a web page (any URL that resolves through `yt-dlp`) the query parameters
/// `t` and `start` are a start time when their value reads as one (`123`,
/// `123s`, `1h2m3s`, `2m`, `1:02:03`); a `t=` media fragment (`#t=90`,
/// `#t=npt:1:30,2:00`) is one for any `http(s)` URL. Parameters that are not a
/// time (`t=abc`) stay. A URL without a start comes back unchanged.
#[must_use]
pub fn split_start_time(url: &str) -> UrlStart {
    let unchanged = || UrlStart {
        url: url.to_owned(),
        start: None,
    };
    let route = url_resolver::url_route(url);
    let is_web = url.split_once("://").is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
    });
    if !is_web {
        return unchanged();
    }

    let (before_fragment, fragment) = match url.split_once('#') {
        Some((before, fragment)) => (before, Some(fragment)),
        None => (url, None),
    };
    let (base, query) = match before_fragment.split_once('?') {
        Some((base, query)) => (base, Some(query)),
        None => (before_fragment, None),
    };

    let mut start = None;
    let query = query.map(|query| {
        if route == UrlRoute::Direct {
            return query.to_owned();
        }
        strip_time_params(query, '&', &["t", "start"], &mut start)
    });
    let fragment = fragment.map(|fragment| strip_time_params(fragment, '&', &["t"], &mut start));
    if start.is_none() {
        return unchanged();
    }

    let mut out = base.to_owned();
    if let Some(query) = query.filter(|query| !query.is_empty()) {
        out.push('?');
        out.push_str(&query);
    }
    if let Some(fragment) = fragment.filter(|fragment| !fragment.is_empty()) {
        out.push('#');
        out.push_str(&fragment);
    }
    UrlStart { url: out, start }
}

/// The URL `url` is known by, without its start time.
#[must_use]
pub fn url_identity(url: &str) -> String {
    split_start_time(url).url
}

/// Remove every `name=value` pair of `names` whose value is a time; the first
/// such time goes into `start` unless it already holds one.
fn strip_time_params(
    params: &str,
    separator: char,
    names: &[&str],
    start: &mut Option<f64>,
) -> String {
    let kept: Vec<&str> = params
        .split(separator)
        .filter(|pair| {
            let Some((name, value)) = pair.split_once('=') else {
                return true;
            };
            if !names.contains(&name) {
                return true;
            }
            let decoded = media_formats::percent_decode_lenient(value);
            let Some(seconds) = std::str::from_utf8(&decoded)
                .ok()
                .and_then(parse_start_time)
            else {
                return true;
            };
            start.get_or_insert(seconds);
            false
        })
        .collect();
    kept.join(&separator.to_string())
}

/// Read a start time: seconds (`123`, `12.5`, `123s`), units (`1h2m3s`,
/// `2m`, `90s`), a clock (`1:02:03`, `2:05`), each optionally prefixed by the
/// media-fragment `npt:` and followed by `,<end>`.
#[must_use]
pub fn parse_start_time(text: &str) -> Option<f64> {
    let text = text.trim();
    let text = text.strip_prefix("npt:").unwrap_or(text);
    let text = text.split(',').next().unwrap_or_default().trim();
    if text.is_empty() {
        return None;
    }
    let seconds = if text.contains(':') {
        parse_clock(text)?
    } else if text.ends_with(['h', 'm', 's', 'H', 'M', 'S']) {
        parse_units(text)?
    } else {
        parse_number(text)?
    };
    (seconds.is_finite() && (0.0..MAX_START_SECONDS).contains(&seconds)).then_some(seconds)
}

fn parse_number(text: &str) -> Option<f64> {
    if text.is_empty()
        || !text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.')
    {
        return None;
    }
    text.parse().ok()
}

fn parse_clock(text: &str) -> Option<f64> {
    let parts: Vec<&str> = text.split(':').collect();
    if parts.len() > 3 {
        return None;
    }
    let (last, whole) = parts.split_last()?;
    let mut seconds = 0.0;
    for part in whole {
        if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        seconds = seconds * 60.0 + part.parse::<f64>().ok()?;
    }
    Some(seconds * 60.0 + parse_number(last)?)
}

fn parse_units(text: &str) -> Option<f64> {
    let mut seconds = 0.0;
    let mut number = String::new();
    let mut last_unit = 0;
    for character in text.chars() {
        if character.is_ascii_digit() || character == '.' {
            number.push(character);
            continue;
        }
        let (rank, scale) = match character.to_ascii_lowercase() {
            'h' => (1, 3600.0),
            'm' => (2, 60.0),
            's' => (3, 1.0),
            _ => return None,
        };
        if rank <= last_unit {
            return None;
        }
        last_unit = rank;
        seconds += parse_number(&number)? * scale;
        number.clear();
    }
    number.is_empty().then_some(seconds)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_times_read_in_every_form_and_junk_is_not_a_time() {
        for (text, seconds) in [
            ("123", 123.0),
            ("12.5", 12.5),
            ("123s", 123.0),
            ("1h2m3s", 3723.0),
            ("1H2M3S", 3723.0),
            ("2m", 120.0),
            ("1h", 3600.0),
            ("1m30s", 90.0),
            ("1:02:03", 3723.0),
            ("2:05", 125.0),
            ("npt:90", 90.0),
            ("10,20", 10.0),
            ("0", 0.0),
        ] {
            assert_eq!(parse_start_time(text), Some(seconds), "{text}");
        }
        for junk in [
            "", "abc", "1x", "3s2m", "1h1h", "-5", "1::2", "1:2:3:4", "s", "1e9",
        ] {
            assert_eq!(parse_start_time(junk), None, "{junk}");
        }
    }

    #[test]
    fn a_youtube_start_parameter_is_split_off_the_identity() {
        for (url, identity, start) in [
            ("https://youtu.be/ID?t=123", "https://youtu.be/ID", 123.0),
            (
                "https://youtu.be/ID?t=1h2m3s",
                "https://youtu.be/ID",
                3723.0,
            ),
            (
                "https://www.youtube.com/watch?v=ID&t=42s",
                "https://www.youtube.com/watch?v=ID",
                42.0,
            ),
            (
                "https://www.youtube.com/watch?t=42&v=ID&list=PL1",
                "https://www.youtube.com/watch?v=ID&list=PL1",
                42.0,
            ),
            (
                "https://www.youtube.com/embed/ID?start=90&rel=0",
                "https://www.youtube.com/embed/ID?rel=0",
                90.0,
            ),
            ("https://youtu.be/ID#t=1:30", "https://youtu.be/ID", 90.0),
            (
                "https://vimeo.com/123456#t=1m5s",
                "https://vimeo.com/123456",
                65.0,
            ),
            (
                "https://cdn.example.com/clip.mp4#t=10,20",
                "https://cdn.example.com/clip.mp4",
                10.0,
            ),
            (
                "https://youtu.be/ID?t=5&si=abc#t=99",
                "https://youtu.be/ID?si=abc",
                5.0,
            ),
        ] {
            assert_eq!(
                split_start_time(url),
                UrlStart {
                    url: identity.to_owned(),
                    start: Some(start)
                },
                "{url}"
            );
            assert_eq!(url_identity(url), identity);
            assert_eq!(url_identity(identity), identity, "idempotent");
        }
    }

    #[test]
    fn urls_without_a_start_time_stay_exactly_as_they_are() {
        for url in [
            "https://youtu.be/ID",
            "https://www.youtube.com/watch?v=ID&list=PL1",
            "https://example.com/watch?t=abc",
            "https://example.com/page#chapter",
            "https://cdn.example.com/clip.mp4?t=123",
            "rtsp://camera.local/live#t=5",
            "https://x.com/user/status/123?s=20",
        ] {
            assert_eq!(
                split_start_time(url),
                UrlStart {
                    url: url.to_owned(),
                    start: None
                },
                "{url}"
            );
        }
    }
}
