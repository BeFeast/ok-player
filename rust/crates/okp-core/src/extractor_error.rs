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

/// Header names whose value is private wherever they appear, bare
/// (`Cookie: …`) or quoted as in a Python or JSON dump (`"Cookie": "…"`).
const PRIVATE_HEADERS: &[&str] = &[
    "cookie",
    "set-cookie",
    "authorization",
    "proxy-authorization",
    "x-goog-authuser",
    "x-youtube-identity-token",
    "x-goog-visitor-id",
];

/// Command-line options whose next argument is a private file.
const PATH_OPTIONS: &[&str] = &["--cookies", "--load-info-json", "--netrc-location"];

/// Command-line options whose next argument is private.
const PRIVATE_OPTIONS: &[&str] = &[
    "--cookies",
    "--cookies-from-browser",
    "--add-header",
    "--password",
    "--video-password",
    "--username",
    "--ap-password",
    "--ap-username",
    "--twofactor",
    "--extractor-args",
];

/// Browser names `yt-dlp --cookies-from-browser` accepts, used to distinguish
/// an actual option argument from prose advice (`--cookies-from-browser or`).
const COOKIE_BROWSERS: &[&str] = &[
    "brave",
    "chrome",
    "chromium",
    "edge",
    "firefox",
    "librewolf",
    "opera",
    "safari",
    "vivaldi",
    "whale",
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
    // A quoted home path may hold spaces: replace it whole before the text is
    // split into words.
    let flat = redact_quoted_local_paths(&flat);

    let words: Vec<&str> = flat.split_whitespace().collect();
    let mut out: Vec<String> = Vec::new();
    let mut redact_next = false;
    let mut path_next = false;
    let mut browser_next = false;
    let mut bearer_next = false;
    let mut index = 0;
    while index < words.len() {
        let word = words[index];
        index += 1;
        if redact_next {
            redact_next = false;
            out.push(REDACTED.to_owned());
            continue;
        }
        if path_next {
            path_next = false;
            // An unquoted file argument may hold spaces
            // (`--cookies D:/My Files/cookies.txt`): hide all of it. A bare
            // word that no path part follows ("--cookies for the
            // authentication") is advice, not a file.
            let end = path_span_end(&words, index - 1);
            if end > index - 1 || word.contains(['/', '\\', '.']) {
                index = end + 1;
                out.push(REDACTED.to_owned());
                continue;
            }
        }
        if browser_next {
            browser_next = false;
            // A browser spec (`firefox`, `chrome:Profile 1`, `brave+gnomekeyring:/home/...`)
            // is private, whereas `--cookies-from-browser or --cookies` is advice.
            let end = path_span_end(&words, index - 1);
            if word == REDACTED || end > index - 1 || is_browser_cookie_spec(word) {
                index = end + 1;
                out.push(REDACTED.to_owned());
                continue;
            }
        }
        if bearer_next {
            bearer_next = false;
            out.push(redact_core(word));
            continue;
        }
        let lower = word.to_ascii_lowercase();
        if let Some((option, _)) = lower.split_once('=')
            && PRIVATE_OPTIONS.contains(&option)
        {
            out.push(format!("{}={REDACTED}", &word[..option.len()]));
            continue;
        }
        if lower == "--cookies-from-browser" {
            browser_next = true;
            out.push(word.to_owned());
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
        let (_, core, tail) = split_punctuation(&lower);
        if core == "bearer" || core == "basic" {
            // A closing quote right after the scheme ends the value.
            bearer_next = tail.is_empty();
            out.push(word.to_owned());
            continue;
        }
        let (lead, core, _) = split_punctuation(word);
        if is_local_path(core) {
            // An unquoted home path may hold spaces
            // (`/home/Alice Mary Smith/cookies.txt`): hide the whole span and
            // keep only the punctuation around it.
            let end = path_span_end(&words, index - 1);
            let (_, _, tail) = split_punctuation(words[end]);
            out.push(format!("{lead}{LOCAL_PATH}{tail}"));
            index = end + 1;
            continue;
        }
        out.push(sanitize_word(word));
    }
    out.join(" ")
}

fn is_browser_cookie_spec(word: &str) -> bool {
    let (_, core, _) = split_punctuation(word);
    if core.is_empty() {
        return false;
    }
    if core.contains([':', '+', '/', '\\']) {
        return true;
    }
    let lower = core.to_ascii_lowercase();
    COOKIE_BROWSERS.contains(&lower.as_str())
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

/// Replace the value of every private header with `[redacted]`. A quoted
/// value (`Authorization: "Bearer abc"`) is replaced up to its closing
/// quote; a bare one up to a quote, a closing bracket or the end of the text.
fn redact_private_headers(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let Some(value_start) = PRIVATE_HEADERS
        .iter()
        .filter_map(|name| header_value_start(&lower, name))
        .min()
    else {
        return text.to_owned();
    };
    let head = &text[..value_start];
    let rest = &text[value_start..];
    let value = rest.trim_start();
    let gap = &rest[..rest.len() - value.len()];
    if let Some(quote) = value.chars().next().filter(|c| matches!(c, '"' | '\'')) {
        let inner = &value[1..];
        return match find_closing_quote(inner, quote) {
            Some(close) => format!(
                "{head}{gap}{quote}{REDACTED}{quote}{}",
                redact_private_headers(&inner[close + 1..])
            ),
            None => format!("{head}{gap}{quote}{REDACTED}"),
        };
    }
    if let Some(after) = value.strip_prefix(REDACTED) {
        // Already redacted: keep the marker, look further on.
        return format!("{head}{gap}{REDACTED}{}", redact_private_headers(after));
    }
    let end = value
        .find(['"', '\'', ']', ')', '}'])
        .unwrap_or(value.len());
    format!(
        "{} {REDACTED}{}",
        head.trim_end(),
        redact_private_headers(&value[end..])
    )
}

/// Where the value of header `name` starts in `lower`: just after the colon
/// that follows the name, which may carry a closing quote (`'Cookie': …`).
fn header_value_start(lower: &str, name: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(offset) = lower[from..].find(name) {
        let at = from + offset;
        from = at + name.len();
        let starts_word = lower[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '-' && c != '_');
        if !starts_word {
            continue;
        }
        let after = &lower[from..];
        let after = after
            .strip_prefix(['"', '\''])
            .unwrap_or(after)
            .trim_start();
        if let Some(value) = after.strip_prefix(':') {
            return Some(lower.len() - value.len());
        }
    }
    None
}

/// The byte offset of the first `quote` in `text` that a backslash does not
/// escape.
fn find_closing_quote(text: &str, quote: char) -> Option<usize> {
    let mut escaped = false;
    for (index, c) in text.char_indices() {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == quote {
            return Some(index);
        }
    }
    None
}

/// Replace the inside of every quoted string that is a home-directory path
/// with `[local path]`, spaces included.
fn redact_quoted_local_paths(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find(['"', '\'']) {
        let quote = char::from(rest.as_bytes()[open]);
        let inner = &rest[open + 1..];
        out.push_str(&rest[..=open]);
        match inner.find(quote) {
            Some(close) if is_local_path(&inner[..close]) => {
                out.push_str(LOCAL_PATH);
                out.push(quote);
                rest = &inner[close + 1..];
            }
            // Not a path, or an apostrophe: the next quote may open one.
            _ => rest = inner,
        }
    }
    out.push_str(rest);
    out
}

/// Split `word` into leading punctuation, the token being judged and
/// trailing punctuation (quotes, brackets, a trailing period).
fn split_punctuation(word: &str) -> (&str, &str, &str) {
    let start = word
        .find(|c: char| !matches!(c, '"' | '\'' | '(' | '[' | '<' | '`' | '{'))
        .unwrap_or(word.len());
    let core_and_tail = &word[start..];
    let end = core_and_tail
        .rfind(|c: char| {
            !matches!(
                c,
                '"' | '\'' | ')' | ']' | '>' | '`' | ',' | ';' | '.' | ':' | '}'
            )
        })
        .map_or(0, |index| {
            index
                + core_and_tail[index..]
                    .chars()
                    .next()
                    .map_or(1, char::len_utf8)
        });
    (&word[..start], &core_and_tail[..end], &core_and_tail[end..])
}

/// `word` with its token replaced by `[redacted]`, punctuation kept.
fn redact_core(word: &str) -> String {
    let quoted = word.trim_start_matches(['"', '\'', '(', '<', '`', '{']);
    if let Some(rest) = quoted.strip_prefix(REDACTED) {
        // Already redacted: keep the marker, judge what follows it.
        let lead = &word[..word.len() - quoted.len()];
        return format!("{lead}{REDACTED}{}", sanitize_word(rest));
    }
    let (lead, core, tail) = split_punctuation(word);
    if core.is_empty() {
        return word.to_owned();
    }
    format!("{lead}{REDACTED}{tail}")
}

fn sanitize_word(word: &str) -> String {
    // Only the marker itself is left alone: whatever sits beside it
    // (`token=[redacted]&password=…`) is judged on its own. A URL is judged
    // whole, so its query and user info are dropped as usual.
    if !word.contains("://")
        && let Some((before, after)) = word.split_once(REDACTED)
    {
        return format!(
            "{}{REDACTED}{}",
            sanitize_word(before),
            sanitize_word(after)
        );
    }
    let (lead, core, tail) = split_punctuation(word);
    if core.is_empty() {
        return word.to_owned();
    }
    let clean = if is_local_path(core) {
        LOCAL_PATH.to_owned()
    } else if core.contains("://") {
        sanitize_url(core)
    } else if core.contains('=') {
        core.split('&')
            .map(sanitize_pair)
            .collect::<Vec<_>>()
            .join("&")
    } else if is_opaque_token(core) {
        REDACTED.to_owned()
    } else {
        core.to_owned()
    };
    format!("{lead}{clean}{tail}")
}

/// One `key=value` pair (or a bare word between `&`s).
fn sanitize_pair(pair: &str) -> String {
    match pair.split_once('=') {
        Some((key, value)) if is_private_key(key) => {
            if value.is_empty() {
                pair.to_owned()
            } else {
                format!("{key}={REDACTED}")
            }
        }
        _ if is_opaque_token(pair) => REDACTED.to_owned(),
        _ => pair.to_owned(),
    }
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
    const HOME_VARIABLES: &[&str] = &["$home/", "${home}/", "%userprofile%", "%homepath%"];
    let lower = word.to_ascii_lowercase();
    HOME_PREFIXES.iter().any(|prefix| word.starts_with(prefix))
        || HOME_VARIABLES
            .iter()
            .any(|prefix| lower.starts_with(prefix))
        || lower.starts_with("file:")
        || lower.get(1..).is_some_and(|rest| {
            // C:\Users\… and C:/Users/…
            rest.starts_with(":\\users\\") || rest.starts_with(":/users/")
        })
}

/// How many space-separated words without a path separator an unquoted path
/// may hold before its next separator (`C:/Users/Anna Maria de/…` holds two).
const MAX_PATH_NAME_WORDS: usize = 3;

/// The index of the last word of the unquoted path that starts at
/// `words[start]`. A directory or file name with spaces keeps the path going
/// (`/home/Alice Mary Smith/cookies.txt`): a later word with a path separator
/// after only bare name words belongs to it. Trailing punctuation (`c.txt:`),
/// an option, a URL or a new path ends it.
fn path_span_end(words: &[&str], start: usize) -> usize {
    let mut end = start;
    loop {
        let (_, _, tail) = split_punctuation(words[end]);
        if !tail.is_empty() {
            return end;
        }
        let mut next = None;
        for (offset, word) in words[end + 1..]
            .iter()
            .take(MAX_PATH_NAME_WORDS + 1)
            .enumerate()
        {
            let (lead, core, tail) = split_punctuation(word);
            if !lead.is_empty()
                || core.is_empty()
                || core.starts_with(['-', '/', '\\'])
                || core.contains("://")
                || core.contains(REDACTED)
                || is_local_path(core)
            {
                break;
            }
            if core.contains(['/', '\\']) {
                next = Some(end + 1 + offset);
                break;
            }
            if !tail.is_empty() {
                break;
            }
        }
        match next {
            Some(index) => end = index,
            None => return end,
        }
    }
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

    /// Review of #1253: a quoted header value, or a quoted header name as in
    /// a Python or JSON dump, is redacted whole.
    #[test]
    fn quoted_header_names_and_values_are_redacted() {
        assert_eq!(
            sanitize_extractor_text(r#"request had Authorization: "Bearer abc123" set"#),
            r#"request had Authorization: "[redacted]" set"#
        );
        assert_eq!(
            sanitize_extractor_text(
                "headers {'Authorization': 'Bearer abc123', 'Cookie': 'SID=xyz789; HSID=q1w2'}"
            ),
            "headers {'Authorization': '[redacted]', 'Cookie': '[redacted]'}"
        );
        assert_eq!(
            sanitize_extractor_text(r#"{"Cookie": "SID=xyz789", "User-Agent": "Mozilla"}"#),
            r#"{"Cookie": "[redacted]", "User-Agent": "Mozilla"}"#
        );
        assert_eq!(
            sanitize_extractor_text(r#"{"authorization":"Basic dXNlcjpwYXNz \"x\" y"} ok"#),
            r#"{"authorization":"[redacted]"} ok"#
        );
        // A quoted scheme outside any header still hides its credential.
        let bare = sanitize_extractor_text(r#"server refused "Bearer abc123" and 'Basic zz99'."#);
        assert_eq!(
            bare,
            r#"server refused "Bearer [redacted]" and 'Basic [redacted]'."#
        );
        for text in [
            r#"Authorization: "Bearer abc123""#,
            "{'Authorization': 'Bearer abc123'}",
            r#"refused "Bearer abc123""#,
        ] {
            let clean = sanitize_extractor_text(text);
            assert!(!clean.contains("abc123"), "{clean}");
        }
    }

    /// Review of #1253: a `[redacted]` marker already in the text must not
    /// shield the secrets beside it.
    #[test]
    fn a_redaction_marker_does_not_shield_its_neighbours() {
        assert_eq!(
            sanitize_extractor_text("token=[redacted]&password=canary"),
            "token=[redacted]&password=[redacted]"
        );
        assert_eq!(
            sanitize_extractor_text("x=1&session=canary&[redacted]"),
            "x=1&session=[redacted]&[redacted]"
        );
        let url = sanitize_extractor_text(
            "see https://user:canarypw@example.com/a?k=[redacted]&sig=canary#frag",
        );
        assert_eq!(url, "see https://example.com/a?…#…");
        let glued =
            sanitize_extractor_text("[redacted]MnRhbmQ0NWZpdmUxMjM0NTY3ODkwYWJjZGVmZ2hpams");
        assert_eq!(glued, "[redacted][redacted]");
        let path = sanitize_extractor_text("[redacted]/home/alice/cookies.txt");
        assert!(!path.contains("alice"), "{path}");
    }

    /// Review of #1253: Windows paths with forward slashes and home paths with
    /// spaces are hidden whole.
    #[test]
    fn home_paths_with_forward_slashes_or_spaces_are_hidden_whole() {
        assert_eq!(
            sanitize_extractor_text("cannot open C:/Users/alice/AppData/cookies.txt"),
            "cannot open [local path]"
        );
        assert_eq!(
            sanitize_extractor_text("could not read '/home/alice smith/.config/ok-player/c.txt'."),
            "could not read '[local path]'."
        );
        assert_eq!(
            sanitize_extractor_text(
                r#"can't open "C:\Users\Alice Smith\AppData\Roaming\cookies.txt": denied"#
            ),
            r#"can't open "[local path]": denied"#
        );
        assert_eq!(
            sanitize_extractor_text("cannot open /Users/alice smith/Library/c.sqlite: denied"),
            "cannot open [local path]: denied"
        );
        assert_eq!(
            sanitize_extractor_text(r"no file C:\Users\Alice Smith\cookies.txt here"),
            "no file [local path] here"
        );
    }

    /// #1257: an unquoted home path whose directory names hold several
    /// words is hidden whole, not up to its first bare word.
    #[test]
    fn unquoted_multi_word_home_paths_are_hidden_whole() {
        for (text, expected) in [
            (
                "cannot open C:/Users/Alice Mary Smith/cookies.txt",
                "cannot open [local path]",
            ),
            (
                "cannot open /home/Alice Mary Smith/cookies.txt",
                "cannot open [local path]",
            ),
            (
                r"no file C:\Users\Alice Mary Smith\AppData\cookies.txt here",
                "no file [local path] here",
            ),
            (
                "open /Users/Alice Mary/My Cookies/c.txt: Permission denied",
                "open [local path]: Permission denied",
            ),
            (
                "from (/home/Alice Mary Smith/c.txt) failed",
                "from ([local path]) failed",
            ),
        ] {
            let clean = sanitize_extractor_text(text);
            assert_eq!(clean, expected, "{text}");
            for secret in ["Alice", "Mary", "Smith", "Cookies", "AppData"] {
                assert!(!clean.contains(secret), "{secret:?} leaked into {clean:?}");
            }
        }
    }

    /// #1257: an unquoted `--cookies` argument with spaces is hidden whole.
    #[test]
    fn unquoted_multi_word_cookie_file_arguments_are_hidden_whole() {
        for (text, expected) in [
            (
                "invalid --cookies C:/Users/Alice Mary Smith/cookies.txt given",
                "invalid --cookies [redacted] given",
            ),
            (
                "invalid --cookies /home/Alice Mary Smith/cookies.txt --password hunter2",
                "invalid --cookies [redacted] --password [redacted]",
            ),
            (
                r"--cookies D:\My Private Files\cookies.txt is not a Netscape file",
                "--cookies [redacted] is not a Netscape file",
            ),
            (
                "--cookies My Cookies/cookies.txt: No such file or directory",
                "--cookies [redacted] No such file or directory",
            ),
        ] {
            let clean = sanitize_extractor_text(text);
            assert_eq!(clean, expected, "{text}");
            for secret in [
                "Alice", "Mary", "Smith", "Private", "Files", "Cookies/", "hunter2",
            ] {
                assert!(!clean.contains(secret), "{secret:?} leaked into {clean:?}");
            }
        }
    }

    /// #1257 negative controls: the error words after a path stay readable.
    #[test]
    fn error_words_after_a_home_path_are_kept() {
        for (text, expected) in [
            (
                "ERROR: /home/alice/c.txt does not look like a Netscape format cookies file",
                "ERROR: [local path] does not look like a Netscape format cookies file",
            ),
            (
                "unable to open /home/alice/c.txt: No such file or directory",
                "unable to open [local path]: No such file or directory",
            ),
            (
                "C:/Users/Alice Mary/c.txt and /home/bob/d.txt are both missing",
                "[local path] and [local path] are both missing",
            ),
            (
                "/home/alice/c.txt failed, see https://example.com/help/x for help",
                "[local path] failed, see https://example.com/help/x for help",
            ),
            (
                "--cookies /home/alice/c.txt --add-header X-Token:42 ok",
                "--cookies [redacted] --add-header [redacted] ok",
            ),
        ] {
            assert_eq!(sanitize_extractor_text(text), expected, "{text}");
        }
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
        assert_eq!(
            sanitize_extractor_text(
                "failed with --cookies-from-browser firefox:default-release and --cookies-from-browser=chrome+gnomekeyring:/home/alice/Profile"
            ),
            "failed with --cookies-from-browser [redacted] and --cookies-from-browser=[redacted]"
        );
        assert_eq!(
            sanitize_extractor_text("--cookies-from-browser firefox"),
            "--cookies-from-browser [redacted]"
        );
    }

    #[test]
    fn sanitizing_twice_changes_nothing() {
        for text in [
            "Cookie: SID=abc123 and more",
            "see (https://www.youtube.com/watch?v=abc&si=x#frag) now",
            "--password=hunter2 po_token=abc '/home/alice/x'.",
            "https://rr3---sn-abc.googlevideo.com/videoplayback/ei/Zm9vYmFyYmF6cXV4MTIzNDU2Nzg5MGFiY2RlZg",
            r#"Authorization: "Bearer abc123" and {'Cookie': 'a=b'}"#,
            "token=[redacted]&password=canary x=1&[redacted]",
            "open '/home/alice smith/x.txt' or C:/Users/bob/c.txt or /home/carol d/e.txt: no",
            r#"refused "Bearer abc123""#,
            "open C:/Users/Alice Mary Smith/c.txt or --cookies /home/A B/c d/e.txt now",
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
