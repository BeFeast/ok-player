//! Sanitized, classified `yt-dlp` failure text for the failure card and the
//! application log (#1251).
//!
//! `yt-dlp` stderr can carry the page URL with private query parameters,
//! signed stream URLs, cookie or authorization headers echoed back from
//! `--add-header`, cookie file paths and opaque tokens. Everything a shell
//! shows or logs about an extractor failure goes through
//! [`sanitize_extractor_text`] first, and [`ExtractorFailureClass`] names the
//! failure so a log line tells a bot check from a timeout without the raw text.

/// What kind of extractor failure an Open URL ran into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtractorFailureClass {
    /// YouTube's "confirm you're not a bot" wall.
    BotCheck,
    /// The site wants a signed-in account (login, age or membership gate).
    SignInRequired,
    /// Private, removed, region-locked or otherwise unavailable media.
    Unavailable,
    /// `yt-dlp` did not answer within the deadline.
    TimedOut,
    /// `yt-dlp` is not installed or could not be found.
    ToolMissing,
    /// No extractor handles the link.
    Unsupported,
    /// The extractor looks out of date for the site.
    OutdatedExtractor,
    /// The open was cancelled; nothing failed.
    Cancelled,
    /// Any other extractor error.
    ExtractorError,
}

impl ExtractorFailureClass {
    /// Stable, grep-friendly name used in the application log.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BotCheck => "bot-check",
            Self::SignInRequired => "sign-in-required",
            Self::Unavailable => "unavailable",
            Self::TimedOut => "timeout",
            Self::ToolMissing => "tool-missing",
            Self::Unsupported => "unsupported",
            Self::OutdatedExtractor => "outdated-extractor",
            Self::Cancelled => "cancelled",
            Self::ExtractorError => "extractor-error",
        }
    }
}

/// The longest reason shown or logged, in characters.
pub const MAX_REASON_CHARS: usize = 200;

const REDACTED: &str = "[redacted]";
const LOCAL_PATH: &str = "[local path]";
/// What stands in for dropped URL parts: no brackets, so a URL sanitized twice
/// reads the same.
const ELIDED: &str = "…";

/// Header names whose value is private wherever they appear.
const PRIVATE_HEADERS: &[&str] = &[
    "cookie:",
    "set-cookie:",
    "authorization:",
    "proxy-authorization:",
    "x-goog-authuser:",
    "x-youtube-identity-token:",
    "x-goog-visitor-id:",
];

/// Command-line options whose next argument is a private file.
const PATH_OPTIONS: &[&str] = &["--cookies", "--load-info-json", "--netrc-location"];

/// Command-line options whose next argument is private.
const PRIVATE_OPTIONS: &[&str] = &[
    "--cookies",
    "--add-header",
    "--password",
    "--video-password",
    "--username",
    "--ap-password",
    "--ap-username",
    "--twofactor",
    "--extractor-args",
];

/// Query parameters that only identify public media and are worth keeping.
const PUBLIC_QUERY_KEYS: &[&str] = &["v", "t", "index"];

/// Remove private data from extractor text and fold it into one line.
///
/// URLs keep their scheme, host and path, lose any user info and fragment,
/// and keep only public query parameters (`v`, `t`, `index`); every other
/// parameter, name and value, and every opaque path segment become `…`. Private headers, option arguments, `key=value`
/// secrets, bearer tokens, long opaque tokens and home-directory paths are
/// redacted too.
#[must_use]
pub fn sanitize_extractor_text(text: &str) -> String {
    let flat: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let flat = redact_private_headers(&flat);

    let mut out: Vec<String> = Vec::new();
    let mut redact_next = false;
    let mut path_next = false;
    let mut bearer_next = false;
    for word in flat.split_whitespace() {
        if redact_next {
            redact_next = false;
            out.push(REDACTED.to_owned());
            continue;
        }
        if path_next {
            path_next = false;
            // "--cookies for the authentication" is advice, not a file.
            if word.contains(['/', '\\', '.']) {
                out.push(REDACTED.to_owned());
                continue;
            }
        }
        if bearer_next {
            bearer_next = false;
            out.push(REDACTED.to_owned());
            continue;
        }
        let lower = word.to_ascii_lowercase();
        if let Some((option, _)) = lower.split_once('=')
            && PRIVATE_OPTIONS.contains(&option)
        {
            out.push(format!("{}={REDACTED}", &word[..option.len()]));
            continue;
        }
        if PATH_OPTIONS.contains(&lower.as_str()) {
            path_next = true;
            out.push(word.to_owned());
            continue;
        }
        if PRIVATE_OPTIONS.contains(&lower.as_str()) {
            redact_next = true;
            out.push(word.to_owned());
            continue;
        }
        if lower == "bearer" || lower == "basic" {
            bearer_next = true;
            out.push(word.to_owned());
            continue;
        }
        out.push(sanitize_word(word));
    }
    out.join(" ")
}

/// [`sanitize_extractor_text`], cut to [`MAX_REASON_CHARS`] with an ellipsis.
#[must_use]
pub fn sanitize_extractor_reason(text: &str) -> String {
    let clean = sanitize_extractor_text(text);
    if clean.chars().count() <= MAX_REASON_CHARS {
        return clean;
    }
    let mut cut: String = clean.chars().take(MAX_REASON_CHARS).collect();
    cut.push('…');
    cut
}

/// Replace everything after a private header name with `[redacted]`, up to a
/// closing quote or the end of the text.
fn redact_private_headers(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let first = PRIVATE_HEADERS
        .iter()
        .filter_map(|header| {
            find_word_start(&lower, header).map(|start| (start, start + header.len()))
        })
        .min_by_key(|(start, _)| *start);
    let Some((_, value_start)) = first else {
        return text.to_owned();
    };
    let rest = &text[value_start..];
    if let Some(after) = rest.trim_start().strip_prefix(REDACTED) {
        // Already redacted: keep the marker, look further on.
        let end = text.len() - after.len();
        return format!("{}{}", &text[..end], redact_private_headers(after));
    }
    let end = rest
        .find(['"', '\'', ']', ')'])
        .map_or(text.len(), |offset| value_start + offset);
    let tail = redact_private_headers(&text[end..]);
    format!("{} {REDACTED}{tail}", text[..value_start].trim_end())
}

/// The first occurrence of `needle` in `haystack` that starts a word.
fn find_word_start(haystack: &str, needle: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(offset) = haystack[from..].find(needle) {
        let at = from + offset;
        let starts_word = haystack[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '-' && c != '_');
        if starts_word {
            return Some(at);
        }
        from = at + needle.len();
    }
    None
}

fn sanitize_word(word: &str) -> String {
    // Keep surrounding punctuation (quotes, brackets, a trailing period) out of
    // the token being judged.
    let start = word
        .find(|c: char| !matches!(c, '"' | '\'' | '(' | '[' | '<' | '`'))
        .unwrap_or(word.len());
    let core_and_tail = &word[start..];
    let end = core_and_tail
        .rfind(|c: char| {
            !matches!(
                c,
                '"' | '\'' | ')' | ']' | '>' | '`' | ',' | ';' | '.' | ':'
            )
        })
        .map_or(0, |index| {
            index
                + core_and_tail[index..]
                    .chars()
                    .next()
                    .map_or(1, char::len_utf8)
        });
    let (lead, core, tail) = (&word[..start], &core_and_tail[..end], &core_and_tail[end..]);
    if core.is_empty() || word.contains(REDACTED) {
        return word.to_owned();
    }
    let clean = if is_local_path(core) {
        LOCAL_PATH.to_owned()
    } else if core.contains("://") {
        sanitize_url(core)
    } else if let Some((key, _)) = core.split_once('=')
        && is_private_key(key)
    {
        format!("{key}={REDACTED}")
    } else if is_opaque_token(core) {
        REDACTED.to_owned()
    } else {
        core.to_owned()
    };
    format!("{lead}{clean}{tail}")
}

fn sanitize_url(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let (before_fragment, had_fragment) = match rest.split_once('#') {
        Some((before, _)) => (before, true),
        None => (rest, false),
    };
    let (location, query) = match before_fragment.split_once('?') {
        Some((location, query)) => (location, Some(query)),
        None => (before_fragment, None),
    };
    let (authority, path) = match location.find('/') {
        Some(index) => (&location[..index], &location[index..]),
        None => (location, ""),
    };
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let path: Vec<String> = path
        .split('/')
        .map(|segment| {
            if is_opaque_token(segment) {
                ELIDED.to_owned()
            } else {
                segment.to_owned()
            }
        })
        .collect();
    let mut out = format!("{scheme}://{host}{}", path.join("/"));
    if let Some(query) = query {
        let mut pairs: Vec<String> = Vec::new();
        let mut dropped = false;
        for pair in query.split('&').filter(|pair| !pair.is_empty()) {
            match pair.split_once('=') {
                Some((key, value))
                    if PUBLIC_QUERY_KEYS.contains(&key) && !is_opaque_token(value) =>
                {
                    pairs.push(format!("{key}={value}"));
                }
                _ => dropped = true,
            }
        }
        if dropped {
            pairs.push(ELIDED.to_owned());
        }
        if !pairs.is_empty() {
            out.push('?');
            out.push_str(&pairs.join("&"));
        }
    }
    if had_fragment {
        out.push('#');
        out.push_str(ELIDED);
    }
    out
}

fn is_private_key(key: &str) -> bool {
    let key = key.trim_start_matches('-').to_ascii_lowercase();
    const PRIVATE_KEY_PARTS: &[&str] = &[
        "token",
        "secret",
        "password",
        "passwd",
        "auth",
        "session",
        "cookie",
        "sig",
        "key",
        "sid",
        "pot",
        "visitor",
        "credential",
        "bearer",
    ];
    !key.is_empty() && PRIVATE_KEY_PARTS.iter().any(|part| key.contains(part))
}

fn is_local_path(word: &str) -> bool {
    const HOME_PREFIXES: &[&str] = &["/home/", "/Users/", "/root/", "/var/home/", "~/"];
    let lower = word.to_ascii_lowercase();
    HOME_PREFIXES.iter().any(|prefix| word.starts_with(prefix))
        || lower.starts_with("file:")
        || lower
            .get(1..)
            .is_some_and(|rest| rest.starts_with(":\\users\\"))
}

/// A long run of token characters with both letters and digits: a signature,
/// PO token, session id or similar, never a word of an error message.
fn is_opaque_token(word: &str) -> bool {
    word.len() >= 32
        && word.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+' | '/' | '=' | '.' | '%')
        })
        && word.chars().any(|c| c.is_ascii_digit())
        && word.chars().any(|c| c.is_ascii_alphabetic())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_keep_public_media_ids_and_lose_private_parameters() {
        assert_eq!(
            sanitize_extractor_text(
                "Unable to download webpage: https://user:pw@www.youtube.com/watch?v=yAOEZbQL2H0&si=abc123&pp=xyz#t=1"
            ),
            "Unable to download webpage: https://www.youtube.com/watch?v=yAOEZbQL2H0&…#…"
        );
        let signed = sanitize_extractor_text(
            "HTTP Error 403: Forbidden (https://rr3---sn-abc.googlevideo.com/videoplayback/expire/1765800000/ei/Zm9vYmFyYmF6cXV4MTIzNDU2Nzg5MGFiY2RlZg?sig=AOq0QJ8wRQIgSecret&lsig=x)",
        );
        assert!(!signed.contains("AOq0QJ8w"), "{signed}");
        assert!(!signed.contains("sig="), "{signed}");
        assert_eq!(
            sanitize_extractor_text("https://www.youtube.com/playlist?list=PLprivate&si=x"),
            "https://www.youtube.com/playlist?…"
        );
        assert!(!signed.contains("Zm9vYmFy"), "{signed}");
        assert!(
            signed.starts_with(
                "HTTP Error 403: Forbidden (https://rr3---sn-abc.googlevideo.com/videoplayback/"
            ),
            "{signed}"
        );
        assert!(signed.ends_with(')'), "{signed}");
    }

    #[test]
    fn headers_options_tokens_and_paths_are_redacted() {
        let text = sanitize_extractor_text(
            "ERROR: request failed with Cookie: SID=abc123; HSID=def456 and Authorization: Bearer ya29.a0Secret",
        );
        assert!(!text.contains("abc123"), "{text}");
        assert!(!text.contains("def456"), "{text}");
        assert!(!text.contains("ya29"), "{text}");
        assert!(text.contains("Cookie: [redacted]"), "{text}");

        let options = sanitize_extractor_text(
            "invalid --cookies /home/alice/.config/ok-player/yt-cookies.txt --add-header X-Token:42 --password=hunter2",
        );
        assert!(!options.contains("alice"), "{options}");
        assert!(!options.contains("X-Token:42"), "{options}");
        assert!(!options.contains("hunter2"), "{options}");
        assert!(options.contains("--cookies [redacted]"), "{options}");

        let pairs =
            sanitize_extractor_text("po_token=MnNlY3JldA visitor_data=Cgt2aXNpdG9y video_id=abc");
        assert_eq!(
            pairs,
            "po_token=[redacted] visitor_data=[redacted] video_id=abc"
        );

        let path = sanitize_extractor_text("could not read '/Users/bob/Library/cookies.sqlite'.");
        assert_eq!(path, "could not read '[local path]'.");

        let opaque =
            sanitize_extractor_text("token rejected: MnRhbmQ0NWZpdmUxMjM0NTY3ODkwYWJjZGVmZ2hpams");
        assert_eq!(opaque, "token rejected: [redacted]");
    }

    #[test]
    fn cookie_advice_is_not_mistaken_for_a_cookie_file() {
        assert_eq!(
            sanitize_extractor_text(
                "Use --cookies-from-browser or --cookies for the authentication."
            ),
            "Use --cookies-from-browser or --cookies for the authentication."
        );
        assert_eq!(
            sanitize_extractor_text("--cookies cookies.txt --password hunter2"),
            "--cookies [redacted] --password [redacted]"
        );
    }

    #[test]
    fn sanitizing_twice_changes_nothing() {
        for text in [
            "Cookie: SID=abc123 and more",
            "see (https://www.youtube.com/watch?v=abc&si=x#frag) now",
            "--password=hunter2 po_token=abc '/home/alice/x'.",
            "https://rr3---sn-abc.googlevideo.com/videoplayback/ei/Zm9vYmFyYmF6cXV4MTIzNDU2Nzg5MGFiY2RlZg",
        ] {
            let once = sanitize_extractor_text(text);
            assert_eq!(sanitize_extractor_text(&once), once, "{text}");
        }
    }

    #[test]
    fn ordinary_error_text_passes_through_on_one_line() {
        assert_eq!(
            sanitize_extractor_text(
                "[youtube] abc: Video unavailable.\r\nThis video has been removed by the uploader"
            ),
            "[youtube] abc: Video unavailable. This video has been removed by the uploader"
        );
        assert_eq!(
            sanitize_extractor_text("Unsupported URL: http://127.0.0.1:8080/live"),
            "Unsupported URL: http://127.0.0.1:8080/live"
        );
    }

    #[test]
    fn reasons_are_capped() {
        let long = "word ".repeat(100);
        let reason = sanitize_extractor_reason(&long);
        assert_eq!(reason.chars().count(), MAX_REASON_CHARS + 1);
        assert!(reason.ends_with('…'));
    }

    #[test]
    fn class_names_are_stable_log_keys() {
        assert_eq!(ExtractorFailureClass::BotCheck.as_str(), "bot-check");
        assert_eq!(
            ExtractorFailureClass::SignInRequired.as_str(),
            "sign-in-required"
        );
        assert_eq!(ExtractorFailureClass::TimedOut.as_str(), "timeout");
        assert_eq!(ExtractorFailureClass::ToolMissing.as_str(), "tool-missing");
        assert_eq!(
            ExtractorFailureClass::ExtractorError.as_str(),
            "extractor-error"
        );
    }
}
