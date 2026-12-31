//! How a YouTube page that answers "Sign in to confirm you're not a bot" still
//! plays (#1117).
//!
//! A user who opted into account playback starts at [`AccessStep::SignedIn`]
//! with the player's own sign-in. All other opens walk this chain until a step
//! yields a stream:
//!
//! 1. [`AccessStep::Default`]: the current `yt-dlp` with its own client choice,
//!    using the player's Deno immediately for the managed macOS directory build.
//! 1. [`AccessStep::JsRuntime`]: add the player's own Deno if the default
//!    attempt did not already use it.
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
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::playback_failure::{PlaybackFailureDiagnostic, PlaybackFailureKind};
use crate::url_resolver::{self, ResolveControl, ResolvedUrlStream, UrlResolveError};
use crate::{youtube_open, youtube_stream};

/// Combine two existing public clients in one managed macOS invocation.
/// Keep the guest client available to the extractor for incomplete replies.
const PRIMARY_PLAYER_CLIENTS: &str = "tv_samsung,tv";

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

/// Fallback clients after [`PRIMARY_PLAYER_CLIENTS`] (`tv_samsung,tv`) when
/// the direct guest lane did not already check `visionos`.
const FALLBACK_AFTER_PRIMARY_CLIENTS: &str =
    "visionos,android_vr,web_embedded,ios_producer,tv_embedded,android_sdkless";

/// Fallback clients after [`PRIMARY_PLAYER_CLIENTS`] (`tv_samsung,tv`) when
/// the direct guest lane already checked `visionos`.
const FALLBACK_AFTER_PRIMARY_AND_GUEST_CLIENTS: &str =
    "android_vr,web_embedded,ios_producer,tv_embedded,android_sdkless";

/// Keep visionos in reserve until its direct request has had time to
/// reply. The two public sets remain disjoint in either order.
fn remaining_clients(recovery_first: bool, guest_refused: bool) -> &'static str {
    match (recovery_first, guest_refused) {
        (false, false) => FALLBACK_AFTER_PRIMARY_CLIENTS,
        (false, true) => FALLBACK_AFTER_PRIMARY_AND_GUEST_CLIENTS,
        (true, false) => "tv_samsung,tv,visionos",
        (true, true) => PRIMARY_PLAYER_CLIENTS,
    }
}

/// How long the first signed-in run waits for a silent connection. yt-dlp asks
/// again on a new one, and with its usual 15 seconds two silent connections
/// outlast the whole lookup (#1686).
const FAST_SOCKET_TIMEOUT_SECONDS: &str = "5";

/// The same for the full signed-in run after it: more patient with a network
/// that is only slow, and two silent connections still fit the lookup.
const FULL_SOCKET_TIMEOUT_SECONDS: &str = "8";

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
    /// A private session was on during the lookup, which left the sign-in out. A retry uses it.
    LeftOut,
    /// Not signed in yet: the card offers it.
    Offered,
    /// Playback was authorized but the app's store has no live session.
    AccountUnavailable,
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
    ("helium", "Helium"),
];

/// Chromium-based browsers `yt-dlp` does not know by name, as `(id, user data dir under
/// $XDG_CONFIG_HOME or ~/.config)`. Their cookie store has the Chromium layout, so the spec
/// is rewritten to `chromium:<user data dir>[/<profile>]`.
const CHROMIUM_FORK_COOKIE_BROWSERS: &[(&str, &str)] = &[("helium", "net.imput.helium")];

/// The `--cookies-from-browser` argument `yt-dlp` gets for a configured browser spec.
///
/// Browsers `yt-dlp` supports pass through unchanged. A Chromium fork it does not know
/// (Helium, the default browser on Omarchy) becomes `chromium:<its user data dir>`, with
/// an optional `:<profile>` suffix appended to that directory.
#[must_use]
pub fn expand_browser_spec(spec: &str, config_home: Option<&std::path::Path>) -> String {
    let spec = spec.trim();
    let (browser, profile) = match spec.split_once(':') {
        Some((browser, profile)) => (browser, Some(profile)),
        None => (spec, None),
    };
    let Some((_, dir_name)) = CHROMIUM_FORK_COOKIE_BROWSERS
        .iter()
        .find(|(id, _)| id.eq_ignore_ascii_case(browser))
    else {
        return spec.to_owned();
    };
    let Some(config_home) = config_home else {
        return spec.to_owned();
    };
    let mut dir = config_home.join(dir_name);
    if let Some(profile) = profile.map(str::trim).filter(|p| !p.is_empty()) {
        dir = dir.join(profile);
    }
    format!("chromium:{}", dir.display())
}

fn user_config_home() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|home| home.join(".config"))
        })
}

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

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Limit dialog speculation to ordinary YouTube web links. The general
/// video-id parser also accepts non-web locators and URL credentials.
#[must_use]
pub fn can_prefetch_video(url: &str) -> bool {
    let Ok(uri) = url.parse::<ureq::http::Uri>() else {
        return false;
    };
    let Some(authority) = uri.authority() else {
        return false;
    };
    matches!(uri.scheme_str(), Some("http" | "https"))
        && !authority.as_str().contains(['@', ':', '%', '\\'])
        && !url.contains(['\\', '\0'])
        && crate::media_formats::is_playable_url(Some(url))
        && youtube_video_id(url).is_some()
}

/// Only ordinary HTTPS video links on the playback hosts can request account
/// access. A privacy embed, URL credentials or an alternate port cannot.
#[must_use]
pub fn is_account_video(url: &str) -> bool {
    youtube_video_id(url).is_some()
        && !url.contains(['\\', '\0'])
        && url.parse::<ureq::http::Uri>().is_ok_and(|uri| {
            uri.scheme_str() == Some("https")
                && uri.authority().is_some_and(|authority| {
                    [
                        "youtube.com",
                        "www.youtube.com",
                        "m.youtube.com",
                        "music.youtube.com",
                        "youtu.be",
                    ]
                    .iter()
                    .any(|allowed| authority.as_str().eq_ignore_ascii_case(allowed))
                })
        })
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
    /// What the watch page shows beside the description (#1328).
    #[serde(default, flatten)]
    pub details: YoutubeVideoDetails,
}

/// The watch page's public facts besides its description and comments: the
/// channel, the publication date, the counts, the category and the tags.
/// Construct through [`YoutubeVideoDetails::sanitized`] so that the same
/// bounds and privacy filter as the description apply.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct YoutubeVideoDetails {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// The channel's (or author's) own page, always `https`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_url: Option<String>,
    /// `YYYY-MM-DD`, from the extractor's `YYYYMMDD` upload or release date.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub like_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

/// YouTube allows 500 characters of tags in total; a hundred labels is ample.
const MAX_LABELS: usize = 100;
const MAX_LABEL_CHARS: usize = 100;
const MAX_CHANNEL_CHARS: usize = 200;

impl YoutubeVideoDetails {
    /// Trim and bound every text, drop labels that echo a private locator, and
    /// keep only a real calendar date.
    #[must_use]
    pub fn sanitized(self) -> Self {
        Self {
            channel: self
                .channel
                .as_deref()
                .and_then(|text| label(text, MAX_CHANNEL_CHARS)),
            channel_url: self
                .channel_url
                .as_deref()
                .and_then(|raw| channel_page(raw).or_else(|| crate::web_page::author_page(raw))),
            published: self.published.as_deref().and_then(published_date),
            view_count: self.view_count,
            like_count: self.like_count,
            categories: labels(self.categories),
            tags: labels(self.tags),
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Take every fact `newer` knows, keeping what it does not.
    pub(crate) fn merge(&mut self, newer: Self) {
        if newer.channel.is_some() {
            self.channel = newer.channel;
        }
        if newer.channel_url.is_some() {
            self.channel_url = newer.channel_url;
        }
        if newer.published.is_some() {
            self.published = newer.published;
        }
        if newer.view_count.is_some() {
            self.view_count = newer.view_count;
        }
        if newer.like_count.is_some() {
            self.like_count = newer.like_count;
        }
        if !newer.categories.is_empty() {
            self.categories = newer.categories;
        }
        if !newer.tags.is_empty() {
            self.tags = newer.tags;
        }
    }
}

/// A channel id (`UC…`) or a channel's address as its `www.youtube.com` page.
fn channel_page(raw: &str) -> Option<String> {
    let is_id = |id: &str| id.len() == 24 && id.starts_with("UC") && is_name(id);
    if is_id(raw) {
        return Some(format!("https://www.youtube.com/channel/{raw}"));
    }
    let (scheme, rest) = raw.split_once("://")?;
    let (host, path) = rest.split_once('/')?;
    if !matches!(scheme, "http" | "https")
        || !matches!(host, "www.youtube.com" | "youtube.com" | "m.youtube.com")
    {
        return None;
    }
    let path = path.strip_suffix('/').unwrap_or(path);
    let known = match path.split_once('/') {
        Some(("channel", id)) => is_id(id),
        Some(("user" | "c", name)) => is_name(name),
        Some(_) => false,
        None => path.strip_prefix('@').is_some_and(is_name),
    };
    known.then(|| format!("https://www.youtube.com/{path}"))
}

/// A path segment with nothing in it that could change where it leads.
fn is_name(text: &str) -> bool {
    !matches!(text, "" | "." | "..")
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'%'))
}

/// The creator's text, trimmed and at most `limit` characters long. A longer
/// text ends at a space, so that no address or time code is cut in half.
/// `None` when it is empty or echoes a private address.
pub(crate) fn public_text(text: &str, limit: usize) -> Option<String> {
    let text = text.trim();
    let mut kept = text;
    if let Some((end, _)) = text.char_indices().nth(limit) {
        kept = &text[..end];
        if !text[end..].starts_with(char::is_whitespace)
            && let Some(space) = kept.rfind(char::is_whitespace)
        {
            kept = &kept[..space];
        }
        kept = kept.trim_end();
    }
    (!kept.is_empty() && !contains_private_locator(kept)).then(|| kept.to_owned())
}

/// One line of public text: whitespace runs (including line breaks and other
/// control characters) collapse to a single space.
pub(crate) fn label(text: &str, limit: usize) -> Option<String> {
    let line = text
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let line: String = line.chars().take(limit).collect();
    (!line.is_empty() && !contains_private_locator(&line)).then_some(line)
}

fn labels(items: Vec<String>) -> Vec<String> {
    let mut kept: Vec<String> = Vec::new();
    for item in items {
        if kept.len() == MAX_LABELS {
            break;
        }
        if let Some(text) = label(&item, MAX_LABEL_CHARS)
            && !kept.iter().any(|seen| seen.eq_ignore_ascii_case(&text))
        {
            kept.push(text);
        }
    }
    kept
}

/// `20261220` or `2026-12-20` → `2026-12-20`; anything else is not a date.
pub(crate) fn published_date(raw: &str) -> Option<String> {
    let digits: String = raw.trim().chars().filter(|c| *c != '-').collect();
    if digits.len() != 8 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year: u32 = digits[..4].parse().ok()?;
    let month: u32 = digits[4..6].parse().ok()?;
    let day: u32 = digits[6..].parse().ok()?;
    let leap = (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    (year >= 2005 && (1..=days).contains(&day)).then(|| format!("{year:04}-{month:02}-{day:02}"))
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
        // An encoded key could be a second spelling of the video parameter.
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
            // YouTube descriptions are limited to 5,000 characters. Bound the
            // amount retained in memory and sent on every sheet refresh.
            description: description.and_then(|text| public_text(text, 5000)),
            details: YoutubeVideoDetails::default(),
        })
    }

    /// Attach the watch page's other public facts.
    #[must_use]
    pub fn with_details(mut self, details: YoutubeVideoDetails) -> Self {
        self.details = details.sanitized();
        self
    }

    /// The full extractor may finish after the guest stream starts. Take what
    /// it knows about the same page without erasing what is already shown.
    pub fn update_details(&mut self, full: Self) {
        if self.page_url != full.page_url {
            return;
        }
        if full.description.is_some() {
            self.description = full.description;
        }
        self.details.merge(full.details);
    }
}

/// Keep public links in the creator's text, but withhold descriptions that
/// echo a playback endpoint or an authorization parameter.
pub(crate) fn contains_private_locator(text: &str) -> bool {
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
/// Other installations retain the separate [`AccessStep::JsRuntime`] retry.
#[must_use]
pub fn js_runtime_args(deno: &Path) -> Vec<String> {
    vec![
        "--js-runtimes".to_owned(),
        format!("deno:{}", deno.display()),
    ]
}

/// The `yt-dlp` arguments restricting YouTube extraction to `clients`.
#[must_use]
fn player_clients_args(clients: &str) -> Vec<String> {
    vec![
        "--extractor-args".to_owned(),
        format!("youtube:player_client={clients}"),
    ]
}

/// Managed VOD opens skip per-client config fetches (`~200-400 ms`) while
/// preserving webpage metadata, chapters, subtitles, and 1080p streams.
#[must_use]
fn vod_player_clients_args(clients: &str) -> Vec<String> {
    vec![
        "--extractor-args".to_owned(),
        format!("youtube:player_client={clients};player_skip=configs"),
    ]
}

/// The client arguments of the first attempt of a paired managed VOD open.
/// After a recent recovery it starts with the fallback set, and that set
/// fetches its client configs: without them `web_embedded`, the only client
/// left when YouTube bot-walls the rest, answers ERROR and the open fails with
/// the bot wall (#1377). The primary `tv_samsung,tv` pair keeps the skip.
fn paired_first_clients_args(recovery_first: bool) -> Vec<String> {
    if recovery_first {
        player_clients_args(FALLBACK_AFTER_PRIMARY_AND_GUEST_CLIENTS)
    } else {
        vod_player_clients_args(PRIMARY_PLAYER_CLIENTS)
    }
}

#[must_use]
pub fn is_managed_vod_target(url: &str, format: &str) -> bool {
    format == url_resolver::DEFAULT_YTDL_FORMAT
        && youtube_video_id(url).is_some()
        && !url
            .split(['?', '#'])
            .next()
            .unwrap_or_default()
            .contains("/live/")
}

/// The `yt-dlp` arguments of the alternative-clients step.
#[must_use]
pub fn alternative_clients_args() -> Vec<String> {
    player_clients_args(ALTERNATIVE_PLAYER_CLIENTS)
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
///
/// `Debug` never prints [`Self::value`]: these are live account credentials,
/// and anything that formats an error, a page or a protocol message with
/// `{:?}` would otherwise copy them into a log.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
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

impl std::fmt::Debug for WebCookie {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let value = if self.value.is_empty() {
            ""
        } else {
            "<redacted>"
        };
        f.debug_struct("WebCookie")
            .field("name", &self.name)
            .field("value", &value)
            .field("domain", &self.domain)
            .field("path", &self.path)
            .field("secure", &self.secure)
            .field("http_only", &self.http_only)
            .field("expires", &self.expires)
            .finish()
    }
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

/// The app checks the sign-in marker again at the extraction boundary. A
/// consent or preferences cookie on its own is not a YouTube sign-in.
#[must_use]
pub fn has_youtube_sign_in(cookies: &[WebCookie], now: u64) -> bool {
    cookies.iter().any(|cookie| {
        live_secure_youtube_cookie(cookie, now)
            && matches!(
                cookie.name.as_str(),
                "SAPISID" | "__Secure-3PAPISID" | "LOGIN_INFO"
            )
    })
}

fn live_secure_youtube_cookie(cookie: &WebCookie, now: u64) -> bool {
    writable_cookie(cookie)
        && cookie.secure
        && !cookie.value.is_empty()
        && cookie
            .expires
            .is_none_or(|expiry| expiry > 0 && expiry as u64 > now)
        && youtube_open::host_matches_domain(
            &cookie.domain.trim_start_matches('.').to_ascii_lowercase(),
            "youtube.com",
        )
}

/// The stricter sign-in check for signed account feeds (`/youtubei/v1/browse`).
///
/// YouTube clears `LOGIN_INFO` when it logs a session out but can leave a
/// rotated `__Secure-3PAPISID` behind, so an `*APISID` cookie alone is a stale
/// session. A browse session needs a live `LOGIN_INFO` and at least one of
/// `SAPISID`, `__Secure-1PAPISID` or `__Secure-3PAPISID` (the rule yt-dlp's
/// `is_authenticated` applies).
#[must_use]
pub fn has_youtube_browse_sign_in(cookies: &[WebCookie], now: u64) -> bool {
    let live = |names: &[&str]| {
        cookies.iter().any(|cookie| {
            live_secure_youtube_cookie(cookie, now) && names.contains(&cookie.name.as_str())
        })
    };
    live(&["LOGIN_INFO"]) && live(&["SAPISID", "__Secure-1PAPISID", "__Secure-3PAPISID"])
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
    /// Extra child environment variables for managed JS runtime invocations
    /// (for example, local EJS broker socket & `--config` env vars).
    pub extra_env: Vec<(String, OsString)>,
    /// The current managed extractor and Deno are available as a pair.
    /// Supply that runtime on the default YouTube attempt exactly once.
    pub js_on_default: bool,
    /// Use the paired public clients on the managed directory release.
    pub prefer_direct_vod: bool,
    /// A recent managed HD load in this session needed the recovery clients.
    pub recovery_first: bool,
    /// Opt-in experiment for a refused guest VOD handoff.
    pub parallel_guest_refusal: bool,
    /// Shared flag set by [`crate::youtube_direct::GuestPlayer`] only when its
    /// direct guest request actually returned LOGIN_REQUIRED.
    pub guest_visionos_replied: Option<Arc<AtomicBool>>,
    /// Dedicated `yt-dlp` cache directory (`--cache-dir`) for public opens.
    pub cache_dir: Option<PathBuf>,
    /// Dedicated `DENO_DIR` cache directory for public, unauthenticated extraction.
    pub js_cache_dir: Option<PathBuf>,
    /// Optional pre-spawned idle `yt-dlp --batch-file -` worker for public opens.
    pub standby: Option<url_resolver::SharedStandby>,
    /// Keep Private and authenticated extraction out of persistent caches.
    pub no_cache: bool,
    /// Checks that a resolved YouTube stream is actually served
    /// ([`probe_stream`]); `None` accepts every resolved stream.
    pub stream_check: Option<fn(&ResolvedUrlStream) -> StreamCheck>,
    /// Capture validated open HTTP responses for public, cookie-free VOD tracks
    /// during the pre-open probe for one-shot handoff into `run_prewarm`.
    pub capture_public_vod_probe: bool,
    /// Capture validated open HTTP responses on an isolated per-stream agent
    /// for non-Private cookie-authenticated VOD tracks (`SignedIn`).
    pub capture_isolated_vod_probe: bool,
    /// A dialog worker may keep a response only after the same Open adopts it.
    pub dialog_confirmed: Option<Arc<AtomicBool>>,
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
    /// True only for a public 1080p VOD resolved by the recovery set alone.
    /// The session must still verify the engine loaded it before using the hint.
    pub recovered_hd: bool,
    /// Move-only validated HTTP responses captured for public VOD handoff.
    pub probed_tracks: Option<youtube_stream::ProbedVodTracks>,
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
    check_responses(probe_statuses(stream))
}

/// During resolution, either track can rule out the pair. Only an explicit
/// refusal is decisive early. A playable result still needs every probe.
#[must_use]
pub fn probe_stream_for_open(stream: &ResolvedUrlStream) -> StreamCheck {
    if stream.audio_url.is_none() {
        return probe_stream(stream);
    }
    check_open_probes(probe_requests(stream), probe_status)
}

/// Check a public, cookie-free open. Callers must use [`probe_stream_for_open`]
/// for Private playback and signed-in material. Only pool direct tracks that
/// the YouTube VOD reader can actually play over the same connection.
#[must_use]
pub fn probe_public_vod_for_open(stream: &ResolvedUrlStream) -> StreamCheck {
    let urls = std::iter::once(&stream.media_url).chain(stream.audio_url.as_ref());
    if !stream.is_youtube_vod() || !urls.clone().all(|url| public_probe_target(url)) {
        return probe_stream_for_open(stream);
    }
    let requests = urls.map(|url| {
        (
            url.clone(),
            stream.user_agent.clone(),
            stream.referrer.clone(),
        )
    });
    check_open_probes(requests, |(url, user_agent, referrer)| {
        public_probe_status(url, user_agent.as_deref(), referrer.as_deref())
    })
}

/// Check a public, cookie-free YouTube VOD open and capture validated open
/// HTTP responses (`bytes=0-N`) for one-shot handoff into `run_prewarm`.
/// Cancellation is controlled exclusively by this coordinator loop so a sibling
/// worker never observes premature cancellation ahead of another track's `Refused`.
#[must_use]
pub fn probe_public_vod_for_open_with_control(
    stream: &ResolvedUrlStream,
    control: &ResolveControl,
) -> (StreamCheck, Option<youtube_stream::ProbedVodTracks>) {
    probe_public_vod_for_open_with_budget(stream, control, youtube_stream::PROBE_TOTAL_TIMEOUT)
}

/// Check a non-Private authenticated YouTube VOD open using an isolated
/// per-stream HTTP agent (never pooled) and capture one-shot validated HTTP
/// responses (`bytes=0-N`) for `run_prewarm`.
#[must_use]
pub fn probe_isolated_vod_for_open_with_control(
    stream: &ResolvedUrlStream,
    control: &ResolveControl,
) -> (StreamCheck, Option<youtube_stream::ProbedVodTracks>) {
    probe_vod_pair(
        stream,
        control,
        youtube_stream::PROBE_TOTAL_TIMEOUT,
        cfg!(test),
        true,
    )
}

/// What the loopback fixtures give a probe in place of `PROBE_TOTAL_TIMEOUT`.
/// Their callers check the handoff of tracks that do answer, which on a loaded
/// host can take longer than the 3 s a player waits.
#[cfg(feature = "loopback-fixtures")]
const FIXTURE_PROBE_BUDGET: Duration = Duration::from_secs(60);

/// Exercise the actual HTTP handoff in a dependent crate's engine tests.
/// This entry point is absent from application builds.
#[cfg(feature = "loopback-fixtures")]
#[doc(hidden)]
pub fn probe_loopback_vod_fixture(
    stream: &ResolvedUrlStream,
    control: &ResolveControl,
) -> (StreamCheck, Option<youtube_stream::ProbedVodTracks>) {
    assert!(
        std::iter::once(&stream.media_url)
            .chain(stream.audio_url.as_ref())
            .all(|url| youtube_stream::is_test_loopback_stream_url(url))
    );
    probe_vod_pair(stream, control, FIXTURE_PROBE_BUDGET, true, false)
}

/// Exercise the isolated signed-in HTTP handoff in a dependent crate's engine
/// tests. Absent from application builds.
#[cfg(feature = "loopback-fixtures")]
#[doc(hidden)]
pub fn probe_loopback_isolated_vod_fixture(
    stream: &ResolvedUrlStream,
    control: &ResolveControl,
) -> (StreamCheck, Option<youtube_stream::ProbedVodTracks>) {
    assert!(
        std::iter::once(&stream.media_url)
            .chain(stream.audio_url.as_ref())
            .all(|url| youtube_stream::is_test_loopback_stream_url(url))
    );
    probe_vod_pair(stream, control, FIXTURE_PROBE_BUDGET, true, true)
}

fn probe_public_vod_for_open_with_budget(
    stream: &ResolvedUrlStream,
    control: &ResolveControl,
    budget: Duration,
) -> (StreamCheck, Option<youtube_stream::ProbedVodTracks>) {
    probe_vod_pair(stream, control, budget, cfg!(test), false)
}

fn probe_vod_pair(
    stream: &ResolvedUrlStream,
    control: &ResolveControl,
    budget: Duration,
    allow_loopback: bool,
    isolated: bool,
) -> (StreamCheck, Option<youtube_stream::ProbedVodTracks>) {
    let all_eligible = stream.is_youtube_vod()
        && std::iter::once(&stream.media_url)
            .chain(stream.audio_url.as_ref())
            .all(|url| {
                youtube_stream::is_eligible_stream_url(url)
                    || (allow_loopback && youtube_stream::is_test_loopback_stream_url(url))
            });
    if !all_eligible {
        return (probe_stream_for_open(stream), None);
    }
    if control.is_cancelled() {
        return (StreamCheck::Served, None);
    }

    let cancel_pair = Arc::new(AtomicBool::new(false));
    let expected = if stream.audio_url.is_some() { 2 } else { 1 };
    let pair_deadline = Instant::now() + budget;
    let isolated_agent = isolated.then(youtube_stream::private_stream_agent);
    let (send, responses) = std::sync::mpsc::channel();
    let tracks = [(false, stream.media_url.clone(), stream.media_content_length)]
        .into_iter()
        .chain(
            stream
                .audio_url
                .clone()
                .map(|url| (true, url, stream.audio_content_length)),
        );

    for (is_audio, url, content_length) in tracks {
        let send = send.clone();
        let cancel = Arc::clone(&cancel_pair);
        let user_agent = stream.user_agent.clone();
        let referrer = stream.referrer.clone();
        let track_agent = isolated_agent.clone();
        std::thread::spawn(move || {
            let outcome = if let Some(agent) = track_agent {
                youtube_stream::probe_isolated_vod_track_with_agent_and_budget(
                    url,
                    user_agent,
                    referrer,
                    content_length,
                    is_audio,
                    &cancel,
                    allow_loopback,
                    budget,
                    agent,
                )
            } else if isolated {
                youtube_stream::probe_isolated_vod_track_with_budget(
                    url,
                    user_agent,
                    referrer,
                    content_length,
                    is_audio,
                    &cancel,
                    allow_loopback,
                    budget,
                )
            } else {
                youtube_stream::probe_public_vod_track_with_budget(
                    url,
                    user_agent,
                    referrer,
                    content_length,
                    is_audio,
                    &cancel,
                    allow_loopback,
                    budget,
                )
            };
            let _ = send.send((is_audio, outcome));
        });
    }
    drop(send);

    let mut video = None;
    let mut audio = None;
    let mut received = 0usize;
    while received < expected {
        if control.is_cancelled() {
            cancel_pair.store(true, Ordering::Release);
            return (StreamCheck::Served, None);
        }
        let Some(remaining) = pair_deadline.checked_duration_since(Instant::now()) else {
            cancel_pair.store(true, Ordering::Release);
            break;
        };
        match responses.recv_timeout(Duration::from_millis(25).min(remaining)) {
            Ok((_, youtube_stream::ProbeTrackOutcome::Refused(status))) => {
                cancel_pair.store(true, Ordering::Release);
                return (StreamCheck::Refused(status), None);
            }
            Ok((_, youtube_stream::ProbeTrackOutcome::Cancelled)) => {
                if control.is_cancelled() {
                    return (StreamCheck::Served, None);
                }
                received += 1;
            }
            Ok((false, youtube_stream::ProbeTrackOutcome::Served(range))) => {
                video = range;
                received += 1;
            }
            Ok((true, youtube_stream::ProbeTrackOutcome::Served(range))) => {
                audio = range;
                received += 1;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    if control.is_cancelled() {
        cancel_pair.store(true, Ordering::Release);
        return (StreamCheck::Served, None);
    }
    let probed = youtube_stream::ProbedVodTracks { video, audio };
    (StreamCheck::Served, (!probed.is_empty()).then_some(probed))
}

fn check_open_probes<T: Send + 'static>(
    requests: impl Iterator<Item = T>,
    probe: fn(T) -> Option<u16>,
) -> StreamCheck {
    if requests.size_hint().1 == Some(1) {
        return check_responses(requests.map(probe));
    }
    check_responses(parallel_probes(requests, probe))
}

fn parallel_probes<T: Send + 'static>(
    requests: impl Iterator<Item = T>,
    probe: fn(T) -> Option<u16>,
) -> std::sync::mpsc::Receiver<Option<u16>> {
    let (send, responses) = std::sync::mpsc::channel();
    for request in requests {
        let send = send.clone();
        // A slow sibling keeps its original HTTP deadline. It owns only its
        // request and this attempt's sender, never the session or the retry.
        std::thread::spawn(move || {
            let _ = send.send(probe(request));
        });
    }
    drop(send);
    responses
}

fn check_responses(statuses: impl IntoIterator<Item = Option<u16>>) -> StreamCheck {
    statuses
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
    // A single failure hands playback to the racing extractor. Do not
    // wait out the other track's HTTP deadline once the pair cannot play.
    let responses = parallel_probes(probe_requests(stream), probe_status);
    for _ in 0..2 {
        match responses.recv() {
            Ok(Some(200 | 206)) => {}
            Ok(status) => return StreamCheck::Refused(status.unwrap_or(0)),
            Err(_) => return StreamCheck::Refused(0),
        }
    }
    StreamCheck::Served
}

type ProbeRequest = ureq::RequestBuilder<ureq::typestate::WithoutBody>;

fn probe_requests(stream: &ResolvedUrlStream) -> impl Iterator<Item = ProbeRequest> {
    let timeout = Duration::from_secs(3);
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .timeout_connect(Some(timeout.min(Duration::from_secs(2))))
            .max_redirects(5)
            .http_status_as_error(false)
            .build(),
    );
    std::iter::once(&stream.media_url)
        .chain(stream.audio_url.as_ref())
        .map(move |url| {
            probe_request(
                &agent,
                url,
                stream.user_agent.as_deref(),
                stream.referrer.as_deref(),
            )
        })
}

fn probe_request(
    agent: &ureq::Agent,
    url: &str,
    user_agent: Option<&str>,
    referrer: Option<&str>,
) -> ProbeRequest {
    let mut request = agent.get(url).header("Range", "bytes=0-1023");
    if let Some(user_agent) = user_agent {
        request = request.header("User-Agent", user_agent);
    }
    if let Some(referrer) = referrer {
        request = request.header("Referer", referrer);
    }
    request
}

fn public_probe_target(url: &str) -> bool {
    youtube_stream::is_eligible_stream_url(url)
        || (cfg!(test) && youtube_stream::is_test_loopback_stream_url(url))
}

fn public_probe_status(
    mut url: String,
    user_agent: Option<&str>,
    referrer: Option<&str>,
) -> Option<u16> {
    let agent = youtube_stream::shared_http_agent();
    let deadline = Instant::now() + Duration::from_secs(3);
    for _ in 0..=youtube_stream::MAX_REDIRECTS {
        if !public_probe_target(&url) {
            return Some(403);
        }
        let remaining = deadline.checked_duration_since(Instant::now())?;
        let mut response = probe_request(&agent, &url, user_agent, referrer)
            .config()
            .max_redirects(0)
            .timeout_global(Some(remaining))
            .timeout_connect(Some(Duration::from_secs(2)))
            .timeout_recv_body(Some(PROBE_DRAIN))
            .build()
            .call()
            .ok()?;
        let status = response.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let Some(location) = response
                .headers()
                .get("Location")
                .and_then(|v| v.to_str().ok())
            else {
                return Some(403);
            };
            url = location.trim().to_owned();
            continue;
        }
        if status == 206 {
            drain_probe_range(&mut response, deadline);
        }
        return Some(status);
    }
    Some(403)
}

const PROBE_DRAIN: Duration = Duration::from_millis(40);

fn drain_probe_range(response: &mut ureq::http::Response<ureq::Body>, deadline: Instant) {
    let Some(length @ 1..=1024) = response.body().content_length() else {
        return;
    };
    let Some((0, end, total)) = response
        .headers()
        .get("Content-Range")
        .and_then(|v| v.to_str().ok())
        .and_then(youtube_stream::parse_content_range)
    else {
        return;
    };
    if end != length - 1
        || total.is_some_and(|size| size <= end)
        || response.headers().contains_key("Content-Encoding")
        || response.headers().contains_key("Transfer-Encoding")
    {
        return;
    }
    // ureq puts a length-delimited socket back in the pool on the EOF read.
    // A short or slow body only forfeits reuse. The HTTP status still wins.
    let until = deadline.min(Instant::now() + PROBE_DRAIN);
    let mut body = response.body_mut().as_reader();
    let mut buf = [0; 1024];
    while Instant::now() < until && matches!(body.read(&mut buf), Ok(1..)) {}
}

fn probe_status(request: ProbeRequest) -> Option<u16> {
    request
        .call()
        .ok()
        .map(|response| response.status().as_u16())
}

// Alongside playback, keep both results in video/audio order.
fn probe_statuses(stream: &ResolvedUrlStream) -> Vec<Option<u16>> {
    std::thread::scope(|scope| {
        let checks: Vec<_> = probe_requests(stream)
            .map(|request| scope.spawn(move || probe_status(request)))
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

/// A reduced client set can lack the requested formats, particularly
/// on a live watch page. Only format misses qualify for this retry.
fn missing_formats(error: &UrlResolveError) -> bool {
    let UrlResolveError::NotPlayableMedia { detail } = error else {
        return false;
    };
    let msg = detail.to_ascii_lowercase();
    msg.contains("requested format is not available") || msg.contains("no video formats found")
}

fn youtube_managed_base_args(
    managed_youtube_video: bool,
    no_cache: bool,
    allowed_cache_dir: Option<&Path>,
    ignore_config: bool,
) -> Vec<String> {
    let mut args = Vec::new();
    if ignore_config {
        args.push("--ignore-config".to_owned());
    }
    if managed_youtube_video {
        args.push("--no-plugin-dirs".to_owned());
    }
    if no_cache {
        args.push("--no-cache-dir".to_owned());
    } else if let Some(dir) = allowed_cache_dir.filter(|dir| !dir.as_os_str().is_empty()) {
        args.push("--cache-dir".to_owned());
        args.push(dir.to_string_lossy().into_owned());
    }
    args
}

fn create_isolated_deno_dir(parent: &Path) -> io::Result<tempfile::TempDir> {
    if !parent.as_os_str().is_empty() {
        fs::create_dir_all(parent)?;
        tempfile::Builder::new()
            .prefix("okp-deno-")
            .tempdir_in(parent)
    } else {
        tempfile::Builder::new().prefix("okp-deno-").tempdir()
    }
}

/// Exact standby worker key matching [`resolve_with_recovery`] Attempt 1 for a
/// public, cookie-free managed YouTube VOD open.
#[must_use]
pub fn public_vod_standby_key(
    executable: &Path,
    format: &str,
    cache_dir: Option<&Path>,
    js_cache_dir: Option<&Path>,
    js_runtime: &[String],
    extra_env: &[(String, OsString)],
    recovery_first: bool,
) -> url_resolver::StandbyKey {
    let mut combined = youtube_managed_base_args(true, false, cache_dir, true);
    combined.extend(js_runtime.iter().cloned());
    combined.extend(paired_first_clients_args(recovery_first));
    let mut env = Vec::new();
    if let Some(dir) = js_cache_dir.filter(|dir| !dir.as_os_str().is_empty()) {
        env.push(("DENO_DIR".to_owned(), dir.as_os_str().to_owned()));
        env.push(("DENO_NO_UPDATE_CHECK".to_owned(), OsString::from("1")));
    } else if !js_runtime.is_empty() {
        env.push(("DENO_NO_UPDATE_CHECK".to_owned(), OsString::from("1")));
    }
    for (key, value) in extra_env {
        if !env.iter().any(|(existing, _)| existing == key) {
            env.push((key.clone(), value.clone()));
        }
    }
    url_resolver::StandbyKey {
        executable: executable.to_path_buf(),
        args: url_resolver::yt_dlp_batch_args_with(format, &combined),
        env,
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
    if material.parallel_guest_refusal
        && material.prefer_direct_vod
        && material.js_on_default
        && !material.js_runtime.is_empty()
        && !material.no_cache
        && material.cookies.is_none()
        && material.external_cookies.is_none()
        && material.po_token.is_none()
        && start == AccessStep::Default
        && is_managed_vod_target(url, format)
    {
        started(AccessStep::Default);
        started(AccessStep::AlternativeClients);
        return race_guest_refusal(executable, url, format, timeout, control, material);
    }
    resolve_recovery_steps(
        executable, url, format, timeout, control, start, material, started, None,
    )
}

fn race_guest_refusal(
    executable: &Path,
    url: &str,
    format: &str,
    timeout: Duration,
    control: &ResolveControl,
    material: &AccessMaterial,
) -> RecoveryOutcome {
    let budget = timeout.min(Duration::from_secs(4));
    let deadline = Instant::now() + budget;
    let (sender, receiver) = std::sync::mpsc::channel();
    let controls = [
        Arc::new(ResolveControl::new()),
        Arc::new(ResolveControl::new()),
    ];
    for (recovery, child) in [false, true].into_iter().zip(&controls) {
        let (executable, url, format) =
            (executable.to_path_buf(), url.to_owned(), format.to_owned());
        let (sender, child, mut material) = (sender.clone(), Arc::clone(child), material.clone());
        material.standby = None;
        std::thread::spawn(move || {
            let outcome = resolve_recovery_steps(
                &executable,
                &url,
                &format,
                budget,
                &child,
                AccessStep::Default,
                &material,
                |_| {},
                Some(recovery),
            );
            let _ = sender.send(outcome);
        });
    }
    drop(sender);

    let mut best: Option<RecoveryOutcome> = None;
    let mut failure = None;
    let mut remaining = controls.len();
    let mut cutoff = deadline;
    while remaining > 0 && !control.is_cancelled() {
        let wait = cutoff.saturating_duration_since(Instant::now());
        match receiver.recv_timeout(wait.min(Duration::from_millis(20))) {
            Ok(candidate) => {
                remaining -= 1;
                match &candidate.result {
                    Ok(stream) => {
                        let height = stream.video_height;
                        if best.is_none() && height.is_some_and(|height| height >= 720) {
                            cutoff = cutoff.min(Instant::now() + Duration::from_millis(1500));
                        }
                        if best.as_ref().is_none_or(|best| {
                            height
                                > best
                                    .result
                                    .as_ref()
                                    .ok()
                                    .and_then(|stream| stream.video_height)
                        }) {
                            best = Some(candidate);
                        }
                        if height.is_some_and(|height| height >= 1080) {
                            break;
                        }
                    }
                    Err(_) => failure = Some(candidate),
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) if Instant::now() < cutoff => {}
            Err(_) => break,
        }
    }
    for child in controls {
        child.cancel();
    }

    let tried = vec![AccessStep::Default, AccessStep::AlternativeClients];
    if !control.is_cancelled()
        && let Some(mut outcome) = best.or(failure)
    {
        if outcome.tried.last() == Some(&AccessStep::Default) {
            outcome.tried = vec![AccessStep::AlternativeClients, AccessStep::Default];
        } else {
            outcome.tried = tried;
        }
        return outcome;
    }
    RecoveryOutcome {
        result: Err(if control.is_cancelled() {
            UrlResolveError::Cancelled
        } else {
            UrlResolveError::TimedOut
        }),
        tried,
        rotated_cookies: Vec::new(),
        recovered_hd: false,
        probed_tracks: None,
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_recovery_steps(
    executable: &Path,
    url: &str,
    format: &str,
    timeout: Duration,
    control: &Arc<ResolveControl>,
    start: AccessStep,
    material: &AccessMaterial,
    mut started: impl FnMut(AccessStep),
    single_pass: Option<bool>,
) -> RecoveryOutcome {
    // After a timeout the fallback steps get half the previous budget, so a
    // chain of slow steps stays bounded instead of costing a full timeout
    // per step (#1345).
    let mut step_timeout = timeout;
    if !youtube_open::is_youtube_url(url) {
        started(AccessStep::Default);
        crate::open_trace::mark("extractor process start");
        let result = url_resolver::resolve_with_yt_dlp_args_and_env(
            executable,
            url,
            format,
            timeout,
            control,
            &[],
            &[],
        );
        crate::open_trace::mark(match &result {
            Ok(_) => "extractor process ready",
            Err(_) => "extractor process failed",
        });
        return RecoveryOutcome {
            result,
            tried: vec![AccessStep::Default],
            rotated_cookies: Vec::new(),
            recovered_hd: false,
            probed_tracks: None,
        };
    }
    let no_cache =
        material.no_cache || material.cookies.is_some() || material.external_cookies.is_some();
    let allow_persistent_cache = !no_cache && material.po_token.is_none();
    let ignore_config = no_cache || material.cache_dir.is_some() || material.prefer_direct_vod;
    let managed_youtube_video = youtube_video_id(url).is_some() && ignore_config;
    let allowed_cache_dir = allow_persistent_cache
        .then_some(material.cache_dir.as_deref())
        .flatten()
        .filter(|dir| !dir.as_os_str().is_empty());
    if let Some(dir) = allowed_cache_dir {
        let _ = fs::create_dir_all(dir);
    }
    let base_args = youtube_managed_base_args(
        managed_youtube_video,
        no_cache,
        allowed_cache_dir,
        ignore_config,
    );
    let mut _ephemeral_deno_dir = None;
    let mut child_env_owned: Vec<(String, OsString)> = Vec::new();
    if allow_persistent_cache
        && let Some(dir) = material
            .js_cache_dir
            .as_deref()
            .filter(|dir| !dir.as_os_str().is_empty())
    {
        let _ = fs::create_dir_all(dir);
        child_env_owned.push(("DENO_DIR".to_owned(), dir.as_os_str().to_owned()));
        child_env_owned.push(("DENO_NO_UPDATE_CHECK".to_owned(), OsString::from("1")));
    } else if !allow_persistent_cache {
        let Ok(temp_dir) = create_isolated_deno_dir(&material.cookie_dir) else {
            return RecoveryOutcome {
                result: Err(UrlResolveError::Failed {
                    detail: "Could not create an isolated temporary cache for private or authenticated YouTube playback."
                        .to_owned(),
                }),
                tried: vec![start],
                rotated_cookies: Vec::new(),
                recovered_hd: false,
                probed_tracks: None,
            };
        };
        child_env_owned.push((
            "DENO_DIR".to_owned(),
            temp_dir.path().as_os_str().to_owned(),
        ));
        child_env_owned.push(("DENO_NO_UPDATE_CHECK".to_owned(), OsString::from("1")));
        _ephemeral_deno_dir = Some(temp_dir);
    } else if !material.js_runtime.is_empty() {
        child_env_owned.push(("DENO_NO_UPDATE_CHECK".to_owned(), OsString::from("1")));
    }
    for (key, value) in &material.extra_env {
        if !child_env_owned.iter().any(|(existing, _)| existing == key) {
            child_env_owned.push((key.clone(), value.clone()));
        }
    }
    let child_env: Vec<(&str, &OsStr)> = child_env_owned
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_os_str()))
        .collect();
    let mut tried = Vec::new();
    let mut rotated = Vec::new();
    let mut bot_wall: Option<String> = None;
    let mut last_error: Option<UrlResolveError> = None;
    // The step whose refusal led straight to the signed-in one, and the place to go on from.
    let mut jumped_from: Option<(usize, AccessStep)> = None;
    let has_signed_in_material = material.cookies.is_some() || material.external_cookies.is_some();
    let mut degraded_fallback: Option<ResolvedUrlStream> = None;
    // A resolved stream YouTube refuses to serve counts as the bot wall.
    let js_on_default = material.js_on_default && !material.js_runtime.is_empty();
    let paired = material.prefer_direct_vod
        && js_on_default
        && start == AccessStep::Default
        && allow_persistent_cache
        && !material.no_cache
        && material.po_token.is_none()
        && material.cookies.is_none()
        && material.external_cookies.is_none()
        && is_managed_vod_target(url, format);
    let take_matching_standby =
        |combined: &[String], allow_standby: bool| -> Option<url_resolver::StandbyYtDlp> {
            if !allow_standby
                || !allow_persistent_cache
                || !paired
                || start != AccessStep::Default
                || material.cookies.is_some()
                || material.external_cookies.is_some()
                || material.po_token.is_some()
                || combined
                    .iter()
                    .any(|arg| arg == "--cookies" || arg == "--cookies-from-browser")
                || !url_resolver::StandbyYtDlp::is_valid_batch_url(url)
            {
                return None;
            }
            let holder = material.standby.as_ref()?;
            let expected = url_resolver::StandbyKey {
                executable: executable.to_path_buf(),
                args: url_resolver::yt_dlp_batch_args_with(format, combined),
                env: child_env_owned
                    .iter()
                    .map(|(k, v)| ((*k).to_owned(), v.clone()))
                    .collect(),
            };
            let (matched, stale) = {
                let mut guard = holder
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let matches = guard
                    .as_mut()
                    .is_some_and(|standby| standby.matches_and_alive(&expected));
                if matches {
                    (guard.take(), None)
                } else if guard
                    .as_mut()
                    .is_some_and(url_resolver::StandbyYtDlp::is_expired_or_dead)
                {
                    (None, guard.take())
                } else {
                    (None, None)
                }
            };
            drop(stale);
            matched
        };
    let plain_with_standby = |extra: &[String], budget: Duration, allow_standby: bool| {
        let mut combined = base_args.clone();
        combined.extend(extra.iter().cloned());
        let standby = take_matching_standby(&combined, allow_standby);
        // Mark only phase boundaries; never emit arguments or locators.
        crate::open_trace::mark("extractor process start");
        let result = if let Some(standby) = standby {
            standby.resolve_url(url, format, budget, control)
        } else {
            url_resolver::resolve_with_yt_dlp_args_and_env(
                executable, url, format, budget, control, &combined, &child_env,
            )
        };
        crate::open_trace::mark(match &result {
            Ok(_) => "extractor process ready",
            Err(_) => "extractor process failed",
        });
        result
    };
    let plain = |extra: &[String], budget: Duration| plain_with_standby(extra, budget, false);
    let allow_probe_capture = material.capture_public_vod_probe
        && format == url_resolver::DEFAULT_YTDL_FORMAT
        && allow_persistent_cache;
    let allow_isolated_probe_capture = material.capture_isolated_vod_probe
        && format == url_resolver::DEFAULT_YTDL_FORMAT
        && material.cookies.is_some();
    let checked = |result: Result<ResolvedUrlStream, UrlResolveError>| {
        let stream = result?;
        if control.is_cancelled() {
            return Err(UrlResolveError::Cancelled);
        }
        let (status, probed) = if let Some(check) = material.stream_check {
            (Some(check(&stream)), None)
        } else if allow_probe_capture
            && material
                .dialog_confirmed
                .as_ref()
                .is_none_or(|flag| flag.load(Ordering::Acquire))
        {
            let (check, tracks) = probe_public_vod_for_open_with_control(&stream, control);
            (Some(check), tracks)
        } else if allow_isolated_probe_capture
            && material
                .dialog_confirmed
                .as_ref()
                .is_none_or(|flag| flag.load(Ordering::Acquire))
        {
            let (check, tracks) = probe_isolated_vod_for_open_with_control(&stream, control);
            (Some(check), tracks)
        } else if material.capture_public_vod_probe || material.capture_isolated_vod_probe {
            let check = if allow_persistent_cache {
                probe_public_vod_for_open(&stream)
            } else {
                probe_stream_for_open(&stream)
            };
            (Some(check), None)
        } else {
            (None, None)
        };
        if let Some(outcome) = status {
            crate::open_trace::mark(match outcome {
                StreamCheck::Refused(_) => "extractor probe refused",
                StreamCheck::Served => "extractor probe passed",
            });
        }
        if control.is_cancelled() {
            return Err(UrlResolveError::Cancelled);
        }
        match status {
            Some(StreamCheck::Refused(status)) => Err(UrlResolveError::BotWall {
                detail: format!("YouTube refused the resolved stream (HTTP {status})"),
                tried: Vec::new(),
                sign_in: SignInOffer::Unavailable,
            }),
            _ => Ok((stream, probed)),
        }
    };
    let run_with_standby = |extra: &[String], budget: Duration, allow_standby: bool| {
        let args: Vec<String> = material.js_runtime.iter().chain(extra).cloned().collect();
        checked(plain_with_standby(&args, budget, allow_standby))
    };
    let run = |extra: &[String], budget: Duration| run_with_standby(extra, budget, false);
    if let Some(recovery) = single_pass {
        let (result, probed_tracks) = match run(&paired_first_clients_args(recovery), step_timeout)
        {
            Ok((stream, tracks)) => (Ok(stream), tracks),
            Err(error) => (Err(error), None),
        };
        return RecoveryOutcome {
            result,
            tried: vec![if recovery {
                AccessStep::AlternativeClients
            } else {
                AccessStep::Default
            }],
            rotated_cookies: Vec::new(),
            recovered_hd: false,
            probed_tracks,
        };
    }
    let withdrawn = || material.external_cookies.is_some() && control.viewer_cookies_withdrawn();
    let mut next = 0;
    while let Some(step) = AccessStep::ORDER.get(next).copied() {
        next += 1;
        if step < start || (jumped_from.is_some() && step != AccessStep::SignedIn) {
            continue;
        }
        let begun = Instant::now();
        let mut recovery_set = false;
        let result = match step {
            AccessStep::Default => {
                started(step);
                if paired {
                    recovery_set = material.recovery_first;
                    run_with_standby(&paired_first_clients_args(recovery_set), step_timeout, true)
                } else if js_on_default {
                    run(&[], step_timeout)
                } else {
                    checked(plain(&[], step_timeout))
                }
            }
            AccessStep::JsRuntime => {
                if material.js_runtime.is_empty() || (start == AccessStep::Default && js_on_default)
                {
                    continue;
                }
                started(step);
                run(&[], step_timeout)
            }
            AccessStep::AlternativeClients => {
                started(step);
                let visionos_replied = material
                    .guest_visionos_replied
                    .as_ref()
                    .is_some_and(|flag| flag.load(Ordering::Acquire));
                let clients = if paired {
                    recovery_set = !material.recovery_first && visionos_replied;
                    remaining_clients(material.recovery_first, visionos_replied)
                } else {
                    ALTERNATIVE_PLAYER_CLIENTS
                };
                let extra = player_clients_args(clients);
                if degraded_fallback.is_some() {
                    // Already playable. Bound the optional higher-quality lookup.
                    let args: Vec<_> = material.js_runtime.iter().cloned().chain(extra).collect();
                    checked(plain(&args, step_timeout.min(Duration::from_secs(4))))
                } else {
                    run(&extra, step_timeout)
                }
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
            AccessStep::SignedIn if withdrawn() => Err(UrlResolveError::Cancelled),
            AccessStep::SignedIn => {
                if let Some(cookies) = material.cookies.as_ref() {
                    started(step);
                    match CookieFile::write(&material.cookie_dir, cookies) {
                        Ok(file) => {
                            let mut args = vec!["--cookies".to_owned()];
                            args.push(file.path().to_string_lossy().into_owned());
                            let result =
                                if material.js_on_default && is_managed_vod_target(url, format) {
                                    let mut fast_args = args.clone();
                                    fast_args.push("--extractor-args".to_owned());
                                    fast_args.push("youtube:player_skip=configs".to_owned());
                                    fast_args.push("--socket-timeout".to_owned());
                                    fast_args.push(FAST_SOCKET_TIMEOUT_SECONDS.to_owned());
                                    match run(&fast_args, step_timeout) {
                                        Ok(stream) => Ok(stream),
                                        Err(UrlResolveError::Cancelled) => {
                                            Err(UrlResolveError::Cancelled)
                                        }
                                        Err(_) => {
                                            args.push("--socket-timeout".to_owned());
                                            args.push(FULL_SOCKET_TIMEOUT_SECONDS.to_owned());
                                            run(&args, step_timeout)
                                        }
                                    }
                                } else {
                                    run(&args, step_timeout)
                                };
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
                                let spec = expand_browser_spec(spec, user_config_home().as_deref());
                                run(&["--cookies-from-browser".to_owned(), spec], step_timeout)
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
        if step == AccessStep::SignedIn && withdrawn() && !control.is_cancelled() {
            // A private session began. What this step found is not used, and the steps that
            // were passed over for it run after all, as they do without the cookies.
            if let Some((index, refused)) = jumped_from.take()
                && last_error
                    .as_ref()
                    .is_some_and(|error| continues_after(refused, error))
            {
                next = index;
            }
            continue;
        }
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
        let recovered_hd = recovery_set
            && result.as_ref().is_ok_and(|(stream, _)| {
                stream.is_youtube_vod() && stream.video_height == Some(1080)
            });
        if let Some(fallback) = degraded_fallback.take() {
            // A confirmed lower-resolution VOD is still useful when the
            // optional lookup times out. Never publish it after cancellation.
            let (result, probed_tracks) = match result {
                _ if control.is_cancelled() => (Err(UrlResolveError::Cancelled), None),
                Err(UrlResolveError::Cancelled) => (Err(UrlResolveError::Cancelled), None),
                Ok((stream, probed)) if stream.video_height > fallback.video_height => {
                    (Ok(stream), probed)
                }
                _ => (Ok(fallback), None),
            };
            return RecoveryOutcome {
                result,
                tried,
                rotated_cookies: rotated,
                recovered_hd,
                probed_tracks,
            };
        }
        match result {
            Ok((stream, probed)) => {
                if paired
                    && step == AccessStep::Default
                    && stream.is_youtube_vod()
                    && stream.video_height.is_some_and(|height| height < 1080)
                {
                    // Partial client hits (e.g. `tv` yielding only muxed 360p)
                    // must not short-circuit recovery ahead of higher-res clients.
                    // Drop the open probe response rather than holding sockets idle.
                    drop(probed);
                    degraded_fallback = Some(stream);
                    continue;
                }
                return RecoveryOutcome {
                    result: Ok(stream),
                    tried,
                    rotated_cookies: rotated,
                    recovered_hd,
                    probed_tracks: probed,
                };
            }
            Err(error @ UrlResolveError::SignInRequired { .. })
                if step < AccessStep::SignedIn && has_signed_in_material && !withdrawn() =>
            {
                jumped_from = Some((next, step));
                last_error = Some(error);
            }
            Err(error) if paired && step == AccessStep::Default && missing_formats(&error) => {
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
                    recovered_hd: false,
                    probed_tracks: None,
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
        recovered_hd: false,
        probed_tracks: None,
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
                "YouTube asked OK Player to confirm it is not a bot. OK Player tried {list}. A private session does not use your YouTube sign-in. Turn it off if it is on, and open the video again."
            ),
        ),
        SignInOffer::LeftOut => (
            PlaybackFailureKind::Application,
            format!(
                "YouTube asked OK Player to confirm it is not a bot. OK Player tried {list}. Your YouTube sign-in was not used because a private session was on. Retry to use it."
            ),
        ),
        SignInOffer::AccountUnavailable => (
            PlaybackFailureKind::Application,
            "Your YouTube sign-in is unavailable. Sign in again in Settings → Integration → YouTube and retry.".to_owned(),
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
