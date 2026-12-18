//! How a YouTube page that answers "Sign in to confirm you're not a bot" still
//! plays (#1117).
//!
//! The resolver walks one chain, in this order, and stops at the first step that
//! yields a stream:
//!
//! 1. [`AccessStep::Default`]: the current `yt-dlp` with its own client choice,
//!    without a JavaScript runtime.
//! 1. [`AccessStep::JsRuntime`]: the same with the player's own Deno, which
//!    unlocks yt-dlp's JavaScript-backed clients.
//! 2. [`AccessStep::AlternativeClients`]: the YouTube player clients that need no
//!    sign-in ([`ALTERNATIVE_PLAYER_CLIENTS`]).
//! 3. [`AccessStep::PoToken`]: a proof-of-origin token the shell minted in a
//!    web view it owns, without an account ([`PoToken`]).
//! 4. [`AccessStep::SignedIn`]: the cookies of the YouTube sign-in the user made
//!    in a web view the player owns, handed to `yt-dlp` as a private, temporary
//!    Netscape cookies file ([`CookieFile`]).
//!
//! Steps 1 and 2 need nothing from the shell. Steps 3 and 4 need material only a
//! shell with a web view can supply; the session asks for it
//! (`okp-session`'s `youtube_access` events) and resumes the chain at that step.
//! Nothing here reads any browser's data: the cookies come from the player's own
//! web view store, and only while the session is not private.

use std::collections::HashMap;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::playback_failure::{PlaybackFailureDiagnostic, PlaybackFailureKind};
use crate::url_resolver::{self, ResolveControl, ResolvedUrlStream, UrlResolveError};
use crate::youtube_open;

/// The YouTube player clients tried after the default ones hit the bot wall:
/// `tv` (which resolved a bot-walled video on the affected Mac, #1117), then
/// those yt-dlp documents as working without a PO token or an account
/// (`android_vr`, `web_embedded`, `ios_producer`, `tv_embedded`,
/// `android_sdkless`). `tv_embedded` and `android_sdkless` recover adaptive
/// streams when `tv` hits bot-check/DRM, `android_vr` skips HTTPS formats
/// without a GVS PO token, and `web_embedded` hits SABR-only (#1331).
/// `default` is left out: [`AccessStep::Default`] and [`AccessStep::JsRuntime`]
/// already ran yt-dlp's default clients, and repeating them adds seconds to
/// every bot-walled open (#1250). `tv_simply`, `web_safari` and `mweb` are
/// left out: there they failed with "The page needs to be reloaded" or
/// "Requested format is not available". yt-dlp asks every client in one run
/// and keeps the formats of those that answer, so one run covers the set.
pub const ALTERNATIVE_PLAYER_CLIENTS: &str =
    "tv,android_vr,web_embedded,ios_producer,tv_embedded,android_sdkless";

/// The client a web-view PO token is minted for: yt-dlp's PO Token Guide
/// recommends `mweb` with a GVS token.
pub const PO_TOKEN_CLIENT: &str = "mweb";

/// The longest a PO token is kept. yt-dlp's guide says a token may expire in
/// as little as 12 hours; the player keeps it for half that and never on disk.
pub const MAX_PO_TOKEN_LIFETIME: Duration = Duration::from_secs(6 * 60 * 60);

/// The cookie domains a YouTube sign-in uses. Only these leave the web view.
pub const ACCOUNT_COOKIE_DOMAINS: &[&str] = &["youtube.com", "google.com"];

/// One step of the recovery chain, in the order the resolver takes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessStep {
    Default,
    JsRuntime,
    AlternativeClients,
    PoToken,
    SignedIn,
}

impl AccessStep {
    /// Every step, in chain order.
    pub const ORDER: [Self; 5] = [
        Self::Default,
        Self::JsRuntime,
        Self::AlternativeClients,
        Self::PoToken,
        Self::SignedIn,
    ];

    /// Where a fresh resolve starts after the engine was refused the stream
    /// that `produced_by` resolved (#1273). The step after it, so the new
    /// stream comes from another client set; never past the alternative
    /// clients, the last step that needs nothing from the shell. The chain
    /// goes on from there as usual.
    #[must_use]
    pub fn after_engine_refusal(produced_by: Option<Self>) -> Self {
        match produced_by {
            None | Some(Self::Default) => Self::JsRuntime,
            Some(_) => Self::AlternativeClients,
        }
    }

    /// What the step is, as the failure message lists it.
    #[must_use]
    pub fn description(self) -> &'static str {
        match self {
            Self::Default => "the current yt-dlp",
            Self::JsRuntime => "yt-dlp with its JavaScript runtime",
            Self::AlternativeClients => "alternative YouTube player clients",
            Self::PoToken => "a YouTube web token from the player's own web view",
            Self::SignedIn => "your YouTube sign-in",
        }
    }
}

/// Whether the failure card may offer "Sign in to YouTube".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInOffer {
    /// This shell has no player-owned web view to sign in with.
    Unavailable,
    /// This shell has no embedded web view, but the user can configure opt-in
    /// browser cookies, a cookies file, or a session PO token in Settings (#1264).
    ConfigureSettings,
    /// A private session never uses the sign-in.
    PrivateSession,
    /// Not signed in yet: the card offers it.
    Offered,
    /// The sign-in was used and YouTube still refused.
    AlreadySignedIn,
}

/// Browsers supported by `yt-dlp --cookies-from-browser` on Linux desktop shells.
pub const SUPPORTED_COOKIE_BROWSERS: &[(&str, &str)] = &[
    ("firefox", "Firefox"),
    ("chrome", "Google Chrome"),
    ("chromium", "Chromium"),
    ("brave", "Brave"),
    ("edge", "Microsoft Edge"),
    ("vivaldi", "Vivaldi"),
    ("opera", "Opera"),
];

/// Explicit opt-in cookie supply for shells without an embedded web view (#1264).
/// Never active by default and never used during a private session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalCookies {
    /// Read cookies from a browser profile via `yt-dlp --cookies-from-browser <spec>`.
    Browser(String),
    /// Read YouTube/Google cookies from a Netscape `cookies.txt` file, filtered to
    /// [`is_account_cookie_domain`] and copied into a private `0600` temporary
    /// [`CookieFile`] so the user's file is never modified and unrelated domains
    /// are never handed to `yt-dlp`.
    File(PathBuf),
}

/// True when `spec` is a safe `yt-dlp --cookies-from-browser` argument:
/// non-empty, bounded length, no control characters, never starting with `-`
/// (option injection), and starting with a valid ASCII browser identifier.
#[must_use]
pub fn is_safe_browser_spec(spec: &str) -> bool {
    let spec = spec.trim();
    if spec.is_empty() || spec.len() > 256 || spec.starts_with('-') {
        return false;
    }
    if spec.chars().any(|c| c.is_control()) {
        return false;
    }
    let browser = spec
        .split([':', '+', '/', '\\'])
        .next()
        .unwrap_or("")
        .trim();
    !browser.is_empty()
        && browser
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// A session-scoped proof-of-origin token supplied by the user on a shell without
/// an embedded web view (#1264). Held in memory only (at most
/// [`MAX_PO_TOKEN_LIFETIME`]), never written to disk, and never used in a private
/// session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionPoToken {
    /// The GVS / player PO token string.
    pub content_token: String,
    /// Optional visitor data paired with the token.
    pub visitor_data: Option<String>,
}

impl SessionPoToken {
    /// `None` unless every part is safe to place in `--extractor-args`.
    #[must_use]
    pub fn validated(self) -> Option<Self> {
        let content_token = self.content_token.trim().to_owned();
        let visitor_data = self
            .visitor_data
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        let safe = is_safe_token(&content_token)
            && visitor_data.as_deref().is_none_or(is_safe_visitor_data);
        safe.then_some(Self {
            content_token,
            visitor_data,
        })
    }

    /// Bind this session token to a specific validated YouTube `video_id`.
    #[must_use]
    pub fn for_video(&self, video_id: &str) -> Option<PoToken> {
        PoToken {
            video_id: video_id.to_owned(),
            visitor_data: self.visitor_data.clone(),
            content_token: self.content_token.clone(),
            session_token: None,
        }
        .validated()
    }
}

/// A proof-of-origin token minted by YouTube's own web client in a web view the
/// player owns, without an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoToken {
    /// The video the content-bound token was minted for.
    pub video_id: String,
    /// The guest session's visitor data the web view minted under.
    pub visitor_data: Option<String>,
    /// Token bound to the video id (`mws({c: video_id})`).
    pub content_token: String,
    /// Token bound to the visitor data, for a GVS binding by session.
    pub session_token: Option<String>,
}

impl PoToken {
    /// `None` unless every part is safe to place in `--extractor-args`, whose
    /// syntax uses `;`, `,`, `+` and `=` as separators.
    #[must_use]
    pub fn validated(self) -> Option<Self> {
        let safe = is_safe_token(&self.content_token)
            && is_video_id(&self.video_id)
            && self.session_token.as_deref().is_none_or(is_safe_token)
            && self
                .visitor_data
                .as_deref()
                .is_none_or(is_safe_visitor_data);
        safe.then_some(self)
    }
}

/// A token is base64url, with `=` padding at most.
fn is_safe_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && value
            .trim_end_matches('=')
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// Visitor data is URL-encoded base64 (`…%3D%3D`): the token alphabet plus `%`.
fn is_safe_visitor_data(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'%' | b'='))
}

/// PO tokens by video id, each until its lifetime ends. In memory only.
#[derive(Debug, Default)]
pub struct PoTokenCache {
    entries: HashMap<String, (PoToken, Instant)>,
}

impl PoTokenCache {
    /// Keep `token` for `lifetime`, at most [`MAX_PO_TOKEN_LIFETIME`]. A zero
    /// lifetime keeps nothing.
    pub fn insert(&mut self, token: PoToken, lifetime: Duration, now: Instant) {
        let lifetime = lifetime.min(MAX_PO_TOKEN_LIFETIME);
        if lifetime.is_zero() {
            self.entries.remove(&token.video_id);
            return;
        }
        self.entries
            .insert(token.video_id.clone(), (token, now + lifetime));
    }

    /// The live token for `video_id`; an expired one is dropped.
    pub fn get(&mut self, video_id: &str, now: Instant) -> Option<PoToken> {
        self.entries.retain(|_, (_, expires)| *expires > now);
        self.entries.get(video_id).map(|(token, _)| token.clone())
    }

    /// Forget the token for `video_id` (YouTube refused it).
    pub fn remove(&mut self, video_id: &str) {
        self.entries.remove(video_id);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// The decoder may hand back a placeholder or a stream locator when it
/// drops the media-title property. Neither identifies the public video.
#[must_use]
pub fn is_video_title(title: &str) -> bool {
    let title = title.trim();
    !title.is_empty()
        && !title.eq_ignore_ascii_case("Untitled media")
        && !title.eq_ignore_ascii_case("videoplayback")
        && !title.starts_with("videoplayback?")
        && !title.starts_with("watch?v=")
        && !title.starts_with("YouTube · ")
        && !title.contains("://")
        && !contains_video_link(title)
        && !contains_private_locator(title)
}

// A queue without metadata can supply only the last segment of the
// original link, including a share query or a private fragment.
fn contains_video_link(title: &str) -> bool {
    if title.starts_with("//")
        || title.split_once(['?', '#']).is_some_and(|(id, suffix)| {
            is_video_id(id) && !suffix.is_empty() && !suffix.contains(char::is_whitespace)
        })
        || title
            .split_once('?')
            .and_then(|(_, query)| query.split_once('='))
            .is_some_and(|(key, _)| !key.contains(char::is_whitespace))
    {
        return true;
    }
    let lower = title.to_ascii_lowercase();
    ["youtu.be/", "youtube.com/", "youtube-nocookie.com/"]
        .iter()
        .any(|host| lower.contains(host))
}

/// Queue copies without metadata use a numbered label. It describes the
/// row's position in that particular queue, not the original video.
#[must_use]
pub fn is_saved_video_title(title: &str) -> bool {
    let label = title.trim();
    is_video_title(label)
        && !["Video ", "YouTube video "].into_iter().any(|prefix| {
            label
                .strip_prefix(prefix)
                .is_some_and(|n| n.parse::<usize>().is_ok())
        })
}

/// Public page details for Media Information. The engine URL, extractor's
/// webpage URL and the user's tracking/query parameters are never forwarded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct YoutubeVideo {
    pub page_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl YoutubeVideo {
    /// Browser destinations need stricter checks than the resolver's host hint.
    /// Accept only unambiguous single-video pages and retain just their ID.
    #[must_use]
    pub fn from_page(
        original: &str,
        resolved_id: Option<&str>,
        description: Option<&str>,
    ) -> Option<Self> {
        crate::media_download::validate_public_http_url(original).ok()?;
        if original.chars().any(char::is_control) || original.contains('\\') {
            return None;
        }
        let (_, rest) = original.split_once("://")?;
        let page = rest.split('#').next()?;
        let (base, query) = page.split_once('?').unwrap_or((page, ""));
        let (host, path) = base.split_once('/')?;
        let path = path.strip_suffix('/').unwrap_or(path);
        if query.split('&').any(|pair| {
            pair.split_once('=')
                .is_some_and(|(key, _)| key.contains('%'))
        }) {
            return None;
        }
        let mut ids = query.split('&').filter_map(|pair| pair.strip_prefix("v="));
        let host = host.to_ascii_lowercase();
        let id = match host.as_str() {
            "youtu.be" | "www.youtu.be" => path,
            "youtube-nocookie.com" | "www.youtube-nocookie.com" => path.strip_prefix("embed/")?,
            "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com" => {
                if path == "watch" {
                    ids.next()?
                } else {
                    let ("shorts" | "embed" | "live" | "v", id) = path.split_once('/')? else {
                        return None;
                    };
                    id
                }
            }
            _ => return None,
        };
        if !is_video_id(id)
            || ids.next().is_some()
            || resolved_id.is_some_and(|reported| reported != id)
        {
            return None;
        }
        Some(Self {
            page_url: format!("https://www.youtube.com/watch?v={id}"),
            description: description
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(|text| text.chars().take(5000).collect::<String>())
                .filter(|text| !contains_private_locator(text)),
        })
    }
}

fn contains_private_locator(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "googlevideo.com/",
        "://127.",
        "://localhost",
        "://[::1]",
        "file://",
        "token=",
        "sig=",
        "signature=",
        "api_key=",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

/// The 11-character id of a YouTube video URL (`watch?v=`, `youtu.be/`,
/// `/shorts/`, `/embed/`, `/live/`, `/v/`).
#[must_use]
pub fn youtube_video_id(url: &str) -> Option<String> {
    let url = url.trim();
    if !youtube_open::is_youtube_url(url) {
        return None;
    }
    let host = youtube_open::url_host(url)?.to_ascii_lowercase();
    let (_, rest) = url.split_once("://")?;
    let after_host = rest
        .find(['/', '?', '#'])
        .map_or("", |index| &rest[index..]);
    let (path, query) = match after_host.split_once('?') {
        Some((path, query)) => (path, query.split('#').next().unwrap_or(query)),
        None => (after_host.split('#').next().unwrap_or(after_host), ""),
    };
    let mut segments = path.split('/').filter(|segment| !segment.is_empty());
    let candidate = if youtube_open::host_matches_domain(&host, "youtu.be") {
        segments.next().map(str::to_owned)
    } else {
        match segments.next() {
            Some("watch") | None => query
                .split('&')
                .find_map(|pair| pair.strip_prefix("v="))
                .map(str::to_owned),
            Some("shorts" | "embed" | "live" | "v") => segments.next().map(str::to_owned),
            Some(_) => None,
        }
    }?;
    is_video_id(&candidate).then_some(candidate)
}

fn is_video_id(value: &str) -> bool {
    value.len() == 11
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// A public thumbnail address available before the extractor starts.
#[must_use]
pub fn preview_thumbnail(video_id: &str) -> Option<String> {
    is_video_id(video_id).then(|| format!("https://i.ytimg.com/vi/{video_id}/mqdefault.jpg"))
}

/// Best-effort public title lookup, independent of extraction and sign-in.
/// Only the validated video id is sent, omitting the original URL's query.
#[must_use]
pub fn preview_title(video_id: &str) -> Option<String> {
    if !is_video_id(video_id) {
        return None;
    }
    #[derive(Deserialize)]
    struct OEmbed {
        title: String,
    }
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(3)))
            .max_redirects(0)
            .build(),
    );
    let mut response = agent
        .get(format!(
            "https://www.youtube.com/oembed?url=https%3A%2F%2Fwww.youtube.com%2Fwatch%3Fv%3D{video_id}&format=json"
        ))
        .call()
        .ok()?;
    let metadata: OEmbed =
        serde_json::from_reader(response.body_mut().as_reader().take(32 * 1024)).ok()?;
    let title = metadata.title.trim();
    (!title.is_empty()).then(|| title.to_owned())
}

/// The `yt-dlp` arguments that point it at the player's own Deno
/// (`--js-runtimes deno:<path>`), which it needs for full YouTube support.
/// Deno changes the clients yt-dlp asks, so it is a step of its own
/// ([`AccessStep::JsRuntime`]) rather than part of every run.
#[must_use]
pub fn js_runtime_args(deno: &Path) -> Vec<String> {
    vec![
        "--js-runtimes".to_owned(),
        format!("deno:{}", deno.display()),
    ]
}

/// The `yt-dlp` arguments of the alternative-clients step.
#[must_use]
pub fn alternative_clients_args() -> Vec<String> {
    vec![
        "--extractor-args".to_owned(),
        format!("youtube:player_client={ALTERNATIVE_PLAYER_CLIENTS}"),
    ]
}

/// The `yt-dlp` arguments of the PO-token step: the `mweb` client with the
/// token for its GVS and player requests. `session_bound` uses the token bound
/// to the visitor data for GVS instead of the content-bound one. The visitor
/// data goes with `player_skip=webpage,configs`, as yt-dlp's README asks.
#[must_use]
pub fn po_token_args(token: &PoToken, session_bound: bool) -> Vec<String> {
    let gvs = match (&token.session_token, session_bound) {
        (Some(session), true) => session.as_str(),
        _ => token.content_token.as_str(),
    };
    let mut value = format!(
        "youtube:player_client={PO_TOKEN_CLIENT};po_token={PO_TOKEN_CLIENT}.gvs+{gvs},{PO_TOKEN_CLIENT}.player+{}",
        token.content_token
    );
    if let Some(visitor) = &token.visitor_data {
        value.push_str(";player_skip=webpage,configs;visitor_data=");
        value.push_str(visitor);
    }
    vec!["--extractor-args".to_owned(), value]
}

/// One cookie of the player's own web view store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebCookie {
    pub name: String,
    pub value: String,
    /// As the store reports it: a leading `.` covers subdomains.
    pub domain: String,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    /// Unix seconds; `None` for a session cookie.
    #[serde(default)]
    pub expires: Option<i64>,
}

/// True for `youtube.com`, `google.com` and their subdomains.
#[must_use]
pub fn is_account_cookie_domain(domain: &str) -> bool {
    let host = domain
        .trim()
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    ACCOUNT_COOKIE_DOMAINS
        .iter()
        .any(|account| youtube_open::host_matches_domain(&host, account))
}

fn cookie_field_ok(value: &str) -> bool {
    !value.contains(['\t', '\n', '\r'])
}

fn writable_cookie(cookie: &WebCookie) -> bool {
    is_account_cookie_domain(&cookie.domain)
        && !cookie.name.is_empty()
        && [&cookie.name, &cookie.value, &cookie.domain, &cookie.path]
            .iter()
            .all(|field| cookie_field_ok(field))
}

/// The Netscape cookies file `yt-dlp --cookies` reads, holding only the
/// account cookies ([`is_account_cookie_domain`]). HttpOnly cookies carry
/// the `#HttpOnly_` prefix yt-dlp understands; a session cookie expires `0`.
#[must_use]
pub fn netscape_cookie_text(cookies: &[WebCookie]) -> String {
    let mut text = String::from("# Netscape HTTP Cookie File\n");
    for cookie in cookies.iter().filter(|cookie| writable_cookie(cookie)) {
        let domain = cookie.domain.trim();
        let flag = if domain.starts_with('.') {
            "TRUE"
        } else {
            "FALSE"
        };
        let path = if cookie.path.is_empty() {
            "/"
        } else {
            cookie.path.as_str()
        };
        let secure = if cookie.secure { "TRUE" } else { "FALSE" };
        let expires = cookie.expires.unwrap_or(0).max(0);
        let prefix = if cookie.http_only { "#HttpOnly_" } else { "" };
        text.push_str(&format!(
            "{prefix}{domain}\t{flag}\t{path}\t{secure}\t{expires}\t{}\t{}\n",
            cookie.name, cookie.value
        ));
    }
    text
}

/// Read a Netscape cookies file back (yt-dlp rewrites it when it exits).
#[must_use]
pub fn parse_netscape_cookie_text(text: &str) -> Vec<WebCookie> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim_end_matches('\r');
            let (http_only, line) = match line.strip_prefix("#HttpOnly_") {
                Some(rest) => (true, rest),
                None if line.starts_with('#') || line.trim().is_empty() => return None,
                None => (false, line),
            };
            let fields: Vec<&str> = line.split('\t').collect();
            let [domain, _flag, path, secure, expires, name, value] = fields.as_slice() else {
                return None;
            };
            let expires = expires
                .trim()
                .parse::<i64>()
                .ok()
                .filter(|value| *value > 0);
            Some(WebCookie {
                name: (*name).to_owned(),
                value: (*value).to_owned(),
                domain: (*domain).to_owned(),
                path: (*path).to_owned(),
                secure: secure.eq_ignore_ascii_case("TRUE"),
                http_only,
                expires,
            })
        })
        .collect()
}

/// The account cookies yt-dlp changed or added: what the shell writes back to
/// its store so a rotation by YouTube during the resolve does not leave the
/// store with a stale session.
#[must_use]
pub fn rotated_cookies(before: &[WebCookie], after: &[WebCookie]) -> Vec<WebCookie> {
    let key = |cookie: &WebCookie| {
        (
            cookie.domain.trim_start_matches('.').to_ascii_lowercase(),
            cookie.path.clone(),
            cookie.name.clone(),
        )
    };
    let earlier: HashMap<_, &WebCookie> =
        before.iter().map(|cookie| (key(cookie), cookie)).collect();
    after
        .iter()
        .filter(|cookie| writable_cookie(cookie))
        .filter(|cookie| {
            earlier.get(&key(cookie)).is_none_or(|previous| {
                previous.value != cookie.value
                    || previous.expires.unwrap_or(0) != cookie.expires.unwrap_or(0)
            })
        })
        .cloned()
        .collect()
}

/// A Netscape cookies file only this user can read (`0600`), deleted when
/// dropped.
pub struct CookieFile {
    file: tempfile::NamedTempFile,
}

impl CookieFile {
    /// Write the account cookies of `cookies` to a new private file in `dir`.
    pub fn write(dir: &Path, cookies: &[WebCookie]) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let mut file = tempfile::Builder::new()
            .prefix("okp-youtube-cookies-")
            .suffix(".txt")
            .tempfile_in(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(file.path(), fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(netscape_cookie_text(cookies).as_bytes())?;
        file.flush()?;
        Ok(Self { file })
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        self.file.path()
    }

    /// The cookies the file holds now.
    pub fn read_back(&self) -> io::Result<Vec<WebCookie>> {
        Ok(parse_netscape_cookie_text(&fs::read_to_string(
            self.file.path(),
        )?))
    }
}

/// What the shell-assisted steps may use on this run.
#[derive(Debug, Clone, Default)]
pub struct AccessMaterial {
    /// Points yt-dlp at the managed JavaScript runtime ([`js_runtime_args`]);
    /// empty without one. Every step after the first uses it.
    pub js_runtime: Vec<String>,
    /// Checks that a resolved YouTube stream is actually served
    /// ([`probe_stream`]); `None` accepts every resolved stream.
    pub stream_check: Option<fn(&ResolvedUrlStream) -> StreamCheck>,
    pub po_token: Option<PoToken>,
    /// The signed-in web view's cookies; `None` when not to be used.
    pub cookies: Option<Vec<WebCookie>>,
    /// Explicit opt-in external cookies (browser or Netscape file) for shells
    /// without an embedded web view; `None` when off or in a private session.
    pub external_cookies: Option<ExternalCookies>,
    /// Where the temporary cookies file is written.
    pub cookie_dir: PathBuf,
}

/// The end of one walk along the chain.
#[derive(Debug)]
pub struct RecoveryOutcome {
    pub result: Result<ResolvedUrlStream, UrlResolveError>,
    /// The steps this walk ran, in order.
    pub tried: Vec<AccessStep>,
    /// Cookies yt-dlp rotated during the signed-in step.
    pub rotated_cookies: Vec<WebCookie>,
}

/// Whether YouTube serves a resolved stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamCheck {
    Served,
    /// YouTube refused the stream URL with this HTTP status.
    Refused(u16),
}

/// Ask for the first bytes of the resolved video (and audio) URL with the
/// headers yt-dlp reported. 403, 410 and 429 mean YouTube refuses to serve it
/// (a client whose streams need a token this run did not have); anything else,
/// network errors included, lets the stream through for the engine to try.
#[must_use]
pub fn probe_stream(stream: &ResolvedUrlStream) -> StreamCheck {
    probe_statuses(stream, Duration::from_secs(3))
        .into_iter()
        .flatten()
        .find(|status| matches!(status, 403 | 410 | 429))
        .map_or(StreamCheck::Served, StreamCheck::Refused)
}

/// A guest stream stays only when both media requests succeed; it is checked
/// alongside its playback, and anything else (a refusal, an error status, a
/// network failure, a missing audio URL) hands the open to the extractor.
#[must_use]
pub fn check_guest_stream(stream: &ResolvedUrlStream) -> StreamCheck {
    if stream.audio_url.is_none() {
        return StreamCheck::Refused(0);
    }
    // A single failure hands playback to the racing extractor. Do not wait out
    // the other track's HTTP deadline once the pair cannot play (#1316, #1331).
    let responses = parallel_probes(stream, Duration::from_secs(3));
    for _ in 0..2 {
        match responses.recv() {
            Ok(Some(200 | 206)) => {}
            Ok(status) => return StreamCheck::Refused(status.unwrap_or(0)),
            Err(_) => return StreamCheck::Refused(0),
        }
    }
    StreamCheck::Served
}

fn parallel_probes(
    stream: &ResolvedUrlStream,
    timeout: Duration,
) -> std::sync::mpsc::Receiver<Option<u16>> {
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .timeout_connect(Some(timeout.min(Duration::from_secs(2))))
            .max_redirects(5)
            .http_status_as_error(false)
            .build(),
    );
    let (send, responses) = std::sync::mpsc::channel();
    for url in std::iter::once(&stream.media_url).chain(stream.audio_url.as_ref()) {
        let send = send.clone();
        let agent = agent.clone();
        let url = url.clone();
        let user_agent = stream.user_agent.clone();
        let referrer = stream.referrer.clone();
        let _ = std::thread::Builder::new()
            .name("okp-stream-probe".to_owned())
            .spawn(move || {
                let mut request = agent.get(&url).header("Range", "bytes=0-1023");
                if let Some(user_agent) = &user_agent {
                    request = request.header("User-Agent", user_agent);
                }
                if let Some(referrer) = &referrer {
                    request = request.header("Referer", referrer);
                }
                let status = request
                    .call()
                    .ok()
                    .map(|response| response.status().as_u16());
                let _ = send.send(status);
            });
    }
    drop(send);
    responses
}

fn probe_statuses(stream: &ResolvedUrlStream, timeout: Duration) -> Vec<Option<u16>> {
    // On the path to the first frame: short timeouts, video and audio at once.
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .timeout_connect(Some(timeout.min(Duration::from_secs(2))))
            .max_redirects(5)
            .http_status_as_error(false)
            .build(),
    );
    std::thread::scope(|scope| {
        let checks: Vec<_> = std::iter::once(&stream.media_url)
            .chain(stream.audio_url.as_ref())
            .map(|url| {
                let agent = agent.clone();
                scope.spawn(move || {
                    let mut request = agent.get(url).header("Range", "bytes=0-1023");
                    if let Some(user_agent) = &stream.user_agent {
                        request = request.header("User-Agent", user_agent);
                    }
                    if let Some(referrer) = &stream.referrer {
                        request = request.header("Referer", referrer);
                    }
                    request
                        .call()
                        .ok()
                        .map(|response| response.status().as_u16())
                })
            })
            .collect();
        checks
            .into_iter()
            .map(|check| check.join().ok().flatten())
            .collect()
    })
}

/// True when the chain goes on after `error` at `step`. A timeout is not
/// terminal: another client set may answer faster, so the chain falls back
/// instead of ending the open (#1345). Only a cancel or a missing tool stops
/// it at once; other failures on the first step are reported as-is.
fn continues_after(step: AccessStep, error: &UrlResolveError) -> bool {
    match error {
        UrlResolveError::BotWall { .. } | UrlResolveError::TimedOut => true,
        UrlResolveError::Cancelled | UrlResolveError::ToolMissing => false,
        _ => step != AccessStep::Default,
    }
}

/// Resolve `url` through `executable`, walking the chain from `start`. A
/// non-YouTube URL runs the default step only. Steps whose material is missing
/// are skipped. A failure that went past the bot wall reports
/// [`UrlResolveError::BotWall`] with the steps tried.
#[allow(clippy::too_many_arguments)]
pub fn resolve_with_recovery(
    executable: &Path,
    url: &str,
    format: &str,
    timeout: Duration,
    control: &Arc<ResolveControl>,
    start: AccessStep,
    material: &AccessMaterial,
    mut started: impl FnMut(AccessStep),
) -> RecoveryOutcome {
    // After a timeout the fallback steps get half the previous budget, so a
    // chain of slow steps stays bounded instead of costing a full timeout
    // per step (#1345).
    let mut step_timeout = timeout;
    let plain = |extra: &[String], timeout: Duration| {
        url_resolver::resolve_with_yt_dlp_args(executable, url, format, timeout, control, extra)
    };
    if !youtube_open::is_youtube_url(url) {
        started(AccessStep::Default);
        return RecoveryOutcome {
            result: plain(&[], timeout),
            tried: vec![AccessStep::Default],
            rotated_cookies: Vec::new(),
        };
    }
    let mut tried = Vec::new();
    let mut rotated = Vec::new();
    let mut bot_wall: Option<String> = None;
    let mut last_error: Option<UrlResolveError> = None;
    let mut jump_to_signed_in = false;
    let has_signed_in_material = material.cookies.is_some() || material.external_cookies.is_some();
    // Every step after the first runs with the JavaScript runtime, and a
    // resolved stream YouTube refuses to serve counts as the bot wall.
    let checked = |result: Result<ResolvedUrlStream, UrlResolveError>| {
        let stream = result?;
        if control.is_cancelled() {
            return Err(UrlResolveError::Cancelled);
        }
        match material.stream_check.map(|check| check(&stream)) {
            Some(StreamCheck::Refused(status)) => Err(UrlResolveError::BotWall {
                detail: format!("YouTube refused the resolved stream (HTTP {status})"),
                tried: Vec::new(),
                sign_in: SignInOffer::Unavailable,
            }),
            _ => Ok(stream),
        }
    };
    let run = |extra: &[String], timeout: Duration| {
        let args: Vec<String> = material.js_runtime.iter().chain(extra).cloned().collect();
        checked(plain(&args, timeout))
    };
    for step in AccessStep::ORDER.into_iter().filter(|step| *step >= start) {
        if jump_to_signed_in && step != AccessStep::SignedIn {
            continue;
        }
        let begun = Instant::now();
        let result = match step {
            AccessStep::Default => {
                started(step);
                checked(plain(&[], step_timeout))
            }
            AccessStep::JsRuntime => {
                if material.js_runtime.is_empty() {
                    continue;
                }
                started(step);
                run(&[], step_timeout)
            }
            AccessStep::AlternativeClients => {
                started(step);
                run(&alternative_clients_args(), step_timeout)
            }
            AccessStep::PoToken => {
                let Some(token) = material.po_token.as_ref() else {
                    continue;
                };
                started(step);
                match run(&po_token_args(token, false), step_timeout) {
                    Err(UrlResolveError::BotWall { .. }) if token.session_token.is_some() => {
                        run(&po_token_args(token, true), step_timeout)
                    }
                    other => other,
                }
            }
            AccessStep::SignedIn => {
                if let Some(cookies) = material.cookies.as_ref() {
                    started(step);
                    match CookieFile::write(&material.cookie_dir, cookies) {
                        Ok(file) => {
                            let mut args = vec!["--cookies".to_owned()];
                            args.push(file.path().to_string_lossy().into_owned());
                            let result = run(&args, step_timeout);
                            if let Ok(after) = file.read_back() {
                                rotated = rotated_cookies(cookies, &after);
                            }
                            drop(file);
                            result
                        }
                        Err(error) => Err(UrlResolveError::Failed {
                            detail: format!("Could not write the YouTube cookies file: {error}"),
                        }),
                    }
                } else if let Some(external) = material.external_cookies.as_ref() {
                    started(step);
                    match external {
                        ExternalCookies::Browser(spec) => {
                            let spec = spec.trim();
                            if !is_safe_browser_spec(spec) {
                                Err(UrlResolveError::Failed {
                                    detail: "Configured browser cookie source is invalid."
                                        .to_owned(),
                                })
                            } else {
                                run(
                                    &["--cookies-from-browser".to_owned(), spec.to_owned()],
                                    step_timeout,
                                )
                            }
                        }
                        ExternalCookies::File(path) => match fs::read_to_string(path) {
                            Ok(raw) => {
                                let account: Vec<WebCookie> = parse_netscape_cookie_text(&raw)
                                    .into_iter()
                                    .filter(writable_cookie)
                                    .collect();
                                if account.is_empty() {
                                    Err(UrlResolveError::Failed {
                                        detail: "The configured cookies file contains no YouTube or Google cookies."
                                            .to_owned(),
                                    })
                                } else {
                                    match CookieFile::write(&material.cookie_dir, &account) {
                                        Ok(file) => {
                                            let args = vec![
                                                "--cookies".to_owned(),
                                                file.path().to_string_lossy().into_owned(),
                                            ];
                                            let result = run(&args, step_timeout);
                                            drop(file);
                                            result
                                        }
                                        Err(_) => Err(UrlResolveError::Failed {
                                            detail: "Could not prepare the YouTube cookies file."
                                                .to_owned(),
                                        }),
                                    }
                                }
                            }
                            Err(_) => Err(UrlResolveError::Failed {
                                detail: "Could not read the configured YouTube cookies file."
                                    .to_owned(),
                            }),
                        },
                    }
                } else {
                    continue;
                }
            }
        };
        // `OKP_OPEN_TRACE` shows where an open's time goes (#1250).
        crate::open_trace::mark(&format!(
            "resolve step {step:?} ran {} ms: {}",
            begun.elapsed().as_millis(),
            match &result {
                Ok(_) => "stream",
                Err(UrlResolveError::BotWall { .. }) => "bot wall",
                Err(UrlResolveError::Cancelled) => "cancelled",
                Err(_) => "error",
            }
        ));
        tried.push(step);
        match result {
            Ok(stream) => {
                return RecoveryOutcome {
                    result: Ok(stream),
                    tried,
                    rotated_cookies: rotated,
                };
            }
            Err(error @ UrlResolveError::SignInRequired { .. })
                if step < AccessStep::SignedIn && has_signed_in_material =>
            {
                jump_to_signed_in = true;
                last_error = Some(error);
            }
            Err(error) if continues_after(step, &error) => {
                if matches!(error, UrlResolveError::TimedOut) {
                    step_timeout = (step_timeout / 2).max(Duration::from_millis(1));
                }
                if let UrlResolveError::BotWall { detail, .. } = &error
                    && bot_wall.is_none()
                {
                    bot_wall = Some(detail.clone());
                }
                last_error = Some(error);
            }
            Err(error) => {
                return RecoveryOutcome {
                    result: Err(error),
                    tried,
                    rotated_cookies: rotated,
                };
            }
        }
    }
    let result = match (bot_wall, last_error) {
        (Some(detail), _) => Err(UrlResolveError::BotWall {
            detail,
            tried: tried.clone(),
            sign_in: SignInOffer::Unavailable,
        }),
        (None, Some(error)) => Err(error),
        (None, None) => Err(UrlResolveError::Failed {
            detail: "No YouTube access step was available to run.".to_owned(),
        }),
    };
    RecoveryOutcome {
        result,
        tried,
        rotated_cookies: rotated,
    }
}

/// The failure card of a page YouTube kept behind its bot wall: what the player
/// tried, and what the user can do. Never yt-dlp's own text.
#[must_use]
pub fn bot_wall_diagnostic(
    tried: &[AccessStep],
    sign_in: SignInOffer,
) -> PlaybackFailureDiagnostic {
    let mut steps: Vec<AccessStep> = tried.to_vec();
    steps.sort();
    steps.dedup();
    if steps.is_empty() {
        steps.push(AccessStep::Default);
    }
    let list = join_steps(&steps);
    let (kind, message) = match sign_in {
        SignInOffer::Offered => (
            PlaybackFailureKind::SignInRequired,
            format!(
                "YouTube asked OK Player to confirm it is not a bot. OK Player tried {list}. Sign in to YouTube in OK Player once to play this video."
            ),
        ),
        SignInOffer::ConfigureSettings => (
            PlaybackFailureKind::SignInRequired,
            format!(
                "YouTube asked OK Player to confirm it is not a bot. OK Player tried {list}. Configure browser cookies, a cookies file, or a PO token in Settings → Integration → Online video, then retry."
            ),
        ),
        SignInOffer::PrivateSession => (
            PlaybackFailureKind::Application,
            format!(
                "YouTube asked OK Player to confirm it is not a bot. OK Player tried {list}. A private session does not use your YouTube sign-in; turn Private session off and retry."
            ),
        ),
        SignInOffer::AlreadySignedIn => (
            PlaybackFailureKind::Application,
            format!(
                "YouTube refused this video even with your sign-in. OK Player tried {list}. Retry later."
            ),
        ),
        SignInOffer::Unavailable => (
            PlaybackFailureKind::Application,
            format!(
                "YouTube asked OK Player to confirm it is not a bot. OK Player tried {list}. Retry later."
            ),
        ),
    };
    PlaybackFailureDiagnostic {
        kind,
        title: "YouTube blocked this video".to_owned(),
        message,
        detail: format!("YouTube bot check; tried {list}"),
    }
}

fn join_steps(steps: &[AccessStep]) -> String {
    let names: Vec<&str> = steps.iter().map(|step| step.description()).collect();
    match names.as_slice() {
        [] => String::new(),
        [only] => (*only).to_owned(),
        [head @ .., last] => format!("{}, then {last}", head.join(", then ")),
    }
}

#[cfg(test)]
#[path = "youtube_access_tests.rs"]
mod tests;
