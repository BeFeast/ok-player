//! Read-only signed Innertube catalogue client for the YouTube manager.
//!
//! One HTTPS `POST` per page to `/youtubei/v1/browse` (subscriptions feed,
//! subscribed channels, a channel's uploads) or `/youtubei/v1/search`, as the
//! `WEB` client. Nothing here writes to the account: no likes, no
//! subscriptions, no Watch Later edits and no watch-time pings (PRD §10.2.2).
//!
//! Privacy rules, enforced before any request is built:
//! - [`BrowseIdentity::PrivateSession`] never reads account cookies. Account
//!   feeds refuse without touching the network, and public pages (search, a
//!   channel's uploads) go out cookie-free.
//! - Account feeds need a live browse sign-in
//!   ([`has_youtube_browse_sign_in`]: `LOGIN_INFO` plus an `*APISID` cookie).
//! - Only `youtube.com` cookies are sent, and only to the youtube.com origin.
//!   The channel ([`AccountChannel`]) goes with them.
//!
//! The reply parser walks the JSON tree under hard depth and node limits and
//! understands both card families YouTube serves during its migration: the
//! legacy `videoRenderer` / `gridVideoRenderer` / `reelItemRenderer` and the
//! newer `lockupViewModel` / `shortsLockupViewModel`. Unknown renderers are
//! skipped, never fatal.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::youtube_access::{WebCookie, has_youtube_browse_sign_in};
use crate::youtube_channel::AccountChannel;
use crate::youtube_signing::{
    YOUTUBE_ORIGIN, YOUTUBE_WEB_HOST, build_sapisidhash, filter_youtube_cookies,
    format_cookie_header, parse_set_cookie_headers, read_bounded,
};

/// Innertube `WEB` client name, numeric id and version.
pub const WEB_CLIENT_NAME: &str = "WEB";
pub const WEB_CLIENT_ID: &str = "1";
pub const WEB_CLIENT_VERSION: &str = "2.20260708.00.00";
const WEB_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/141.0.0.0 Safari/537.36";

const BROWSE_PATH: &str = "/youtubei/v1/browse?prettyPrint=false";
const SEARCH_PATH: &str = "/youtubei/v1/search?prettyPrint=false";
/// `browseId` of the chronological subscriptions feed.
pub const SUBSCRIPTIONS_BROWSE_ID: &str = "FEsubscriptions";
/// `browseId` of the subscribed-channels list.
pub const CHANNELS_BROWSE_ID: &str = "FEchannels";
/// `params` that select a channel's Videos tab.
const CHANNEL_VIDEOS_PARAMS: &str = "EgZ2aWRlb3PyBgQKAjoA";

const MAX_REPLY_BYTES: usize = 8 * 1024 * 1024;
const MAX_WALK_DEPTH: usize = 64;
const MAX_WALK_NODES: usize = 250_000;
const MAX_INNER_DEPTH: usize = 16;
const MAX_ITEMS_PER_PAGE: usize = 500;
/// Longest search query sent, in characters.
pub const MAX_QUERY_CHARS: usize = 200;
/// Longest continuation token accepted, from a reply or for a request. A
/// channel's Videos tab sends about 2 KB on its first page and about 5 KB
/// from the second page on.
const MAX_CONTINUATION_CHARS: usize = 16 * 1024;
/// YouTube's own progress at or above this percentage counts as viewed.
pub const YT_VIEWED_PERCENT: u8 = 90;

/// One video card from a feed, search or channel page.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FeedVideo {
    pub video_id: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumbnail_url: Option<String>,
    /// As YouTube words it, for example `3 days ago` or `Streamed 2 weeks ago`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_text: Option<String>,
    /// Fetch time minus the relative age in [`Self::published_text`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_unix_estimate: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub view_count_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description_snippet: Option<String>,
    pub is_short: bool,
    pub is_live: bool,
    pub is_upcoming_premiere: bool,
    pub is_members_only: bool,
    /// Read-only progress YouTube shows on the thumbnail, `0..=100`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub yt_watched_percent: Option<u8>,
}

impl FeedVideo {
    /// The canonical watch URL the player opens.
    #[must_use]
    pub fn watch_url(&self) -> String {
        format!("https://www.youtube.com/watch?v={}", self.video_id)
    }

    /// Lower-case text the keyword filters and taste signals match against.
    #[must_use]
    pub fn match_text(&self) -> String {
        let mut text = self.title.to_lowercase();
        if let Some(snippet) = &self.description_snippet {
            text.push('\n');
            text.push_str(&snippet.to_lowercase());
        }
        text
    }
}

/// One channel card (subscribed-channels list, search results).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FeedChannel {
    pub channel_id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumbnail_url: Option<String>,
}

/// What one reply contained.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedFeed {
    pub videos: Vec<FeedVideo>,
    pub channels: Vec<FeedChannel>,
    /// Token for the next page; `None` on the last page.
    pub continuation: Option<String>,
    pub visitor_data: Option<String>,
    /// Page title, for example the channel name on a channel page.
    pub title: Option<String>,
    /// The reply says the request was not signed in.
    pub logged_out: bool,
}

/// One fetched page. Its `Debug` output never shows cookie values
/// ([`WebCookie`] redacts them).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BrowsePage {
    pub videos: Vec<FeedVideo>,
    pub channels: Vec<FeedChannel>,
    pub continuation: Option<String>,
    pub visitor_data: Option<String>,
    pub title: Option<String>,
    /// The request carried the account cookies.
    pub signed: bool,
    /// `Set-Cookie` rotations from a signed reply. The shell writes them back
    /// to its cookie store ([`crate::youtube_signing::apply_cookie_updates`]).
    /// Always empty for an unsigned request.
    pub rotated_cookies: Vec<WebCookie>,
}

/// Which account material a request may use.
#[derive(Clone, Copy)]
pub enum BrowseIdentity<'a> {
    /// A private session: account cookies are never read.
    PrivateSession,
    /// No connected account.
    SignedOut,
    /// The player's own YouTube sign-in.
    Account(&'a [WebCookie]),
}

impl std::fmt::Debug for BrowseIdentity<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PrivateSession => f.write_str("PrivateSession"),
            Self::SignedOut => f.write_str("SignedOut"),
            Self::Account(cookies) => write!(f, "Account(<{} cookies>)", cookies.len()),
        }
    }
}

/// Why a page could not be fetched. `Display` is the shell message
/// ([`Self::user_message`]); `Debug` never shows cookie values.
#[derive(Clone, PartialEq, Eq)]
pub enum BrowseError {
    /// Account feeds are off in a private session. No request was made.
    PrivateSession,
    /// No live browse sign-in. No request was made.
    SignInRequired,
    /// YouTube refused the signed request or answered logged out.
    SessionExpired {
        rotated_cookies: Vec<WebCookie>,
    },
    /// HTTP 429: back off, do not retry at once.
    RateLimited,
    /// The request was rejected before sending (bad channel id, empty query...).
    InvalidRequest(&'static str),
    Http(u16),
    Network,
    ReplyTooLarge,
    InvalidReply,
}

impl std::fmt::Debug for BrowseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PrivateSession => f.write_str("PrivateSession"),
            Self::SignInRequired => f.write_str("SignInRequired"),
            Self::SessionExpired { rotated_cookies } => write!(
                f,
                "SessionExpired {{ rotated_cookies: <{} cookies> }}",
                rotated_cookies.len()
            ),
            Self::RateLimited => f.write_str("RateLimited"),
            Self::InvalidRequest(what) => write!(f, "InvalidRequest({what:?})"),
            Self::Http(status) => write!(f, "Http({status})"),
            Self::Network => f.write_str("Network"),
            Self::ReplyTooLarge => f.write_str("ReplyTooLarge"),
            Self::InvalidReply => f.write_str("InvalidReply"),
        }
    }
}

impl std::fmt::Display for BrowseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.user_message())
    }
}

impl std::error::Error for BrowseError {}

impl BrowseError {
    /// A calm one-line message a shell can show.
    #[must_use]
    pub fn user_message(&self) -> &'static str {
        match self {
            Self::PrivateSession => "Private session — YouTube account feeds are paused.",
            Self::SignInRequired => "Sign in to YouTube to see your subscriptions.",
            Self::SessionExpired { .. } => "YouTube session expired — sign in again.",
            Self::RateLimited => "YouTube asked us to slow down. Try again in a minute.",
            Self::InvalidRequest(_) => "That YouTube request is not valid.",
            Self::Http(_) | Self::Network => "YouTube could not be reached.",
            Self::ReplyTooLarge | Self::InvalidReply => {
                "YouTube sent a page OK Player cannot read."
            }
        }
    }
}

enum Signing {
    Signed {
        authorization: String,
        cookie: String,
    },
    Unsigned,
}

/// Read-only Innertube client for the YouTube manager.
#[derive(Clone)]
pub struct YoutubeBrowseClient {
    origin: String,
    timeout: Duration,
    auth_user: u32,
    page_id: Option<String>,
    fixed_now: Option<u64>,
    rotated: Option<Arc<Mutex<Vec<WebCookie>>>>,
}

impl std::fmt::Debug for YoutubeBrowseClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Neither the account's channel nor its cookies.
        f.debug_struct("YoutubeBrowseClient")
            .field("origin", &self.origin)
            .finish_non_exhaustive()
    }
}

impl Default for YoutubeBrowseClient {
    fn default() -> Self {
        Self {
            origin: YOUTUBE_ORIGIN.to_owned(),
            timeout: Duration::from_secs(8),
            auth_user: 0,
            page_id: None,
            fixed_now: None,
            rotated: None,
        }
    }
}

impl YoutubeBrowseClient {
    /// A client that talks to a loopback test server at a fixed clock.
    #[cfg(any(test, feature = "loopback-fixtures"))]
    #[must_use]
    pub fn for_loopback_test(origin: String, now_unix: u64) -> Self {
        Self {
            origin,
            timeout: Duration::from_secs(5),
            fixed_now: Some(now_unix),
            ..Self::default()
        }
    }

    /// Select the signed-in account (`X-Goog-AuthUser`) and, for a Brand
    /// Account, its page (`X-Goog-PageId`, the `DELEGATED_SESSION_ID`).
    #[must_use]
    pub fn with_account(mut self, auth_user: u32, page_id: Option<String>) -> Self {
        self.auth_user = auth_user;
        self.page_id =
            page_id.filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric()));
        self
    }

    /// Read the account's lists as this channel, or without one as YouTube does
    /// for a request that names none: the personal channel.
    #[must_use]
    pub fn with_channel(self, channel: Option<&AccountChannel>) -> Self {
        match channel {
            Some(channel) => {
                self.with_account(channel.auth_user(), channel.page_id().map(str::to_owned))
            }
            None => self.with_account(0, None),
        }
    }

    /// Collect the cookies YouTube rotates in every signed reply, also in one
    /// that is an error ([`BrowsePage::rotated_cookies`] has those of a page).
    #[must_use]
    pub fn collecting_rotated(mut self, into: Arc<Mutex<Vec<WebCookie>>>) -> Self {
        self.rotated = Some(into);
        self
    }

    fn now(&self) -> u64 {
        self.fixed_now.unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
        })
    }

    /// Ask YouTube's own web page which channel of the account is active. Only
    /// the cookies say who asks. Account only, one request, no redirects.
    pub fn fetch_active_channel(
        &self,
        identity: BrowseIdentity<'_>,
    ) -> Result<AccountChannel, BrowseError> {
        let Signing::Signed { cookie, .. } = self.account_signing(identity)? else {
            return Err(BrowseError::SignInRequired);
        };
        let response = self
            .agent()
            .get(format!("{}/", self.origin))
            .header("User-Agent", WEB_USER_AGENT)
            .header("Accept", "text/html")
            .header("Cookie", cookie.as_str())
            .call()
            .map_err(|_| BrowseError::Network)?;
        self.rotations(&response);
        let status = response.status().as_u16();
        if status != 200 {
            return Err(BrowseError::Http(status));
        }
        let page = read_bounded(response.into_body(), MAX_REPLY_BYTES)
            .ok_or(BrowseError::ReplyTooLarge)?;
        AccountChannel::from_page(&String::from_utf8_lossy(&page)).ok_or(BrowseError::InvalidReply)
    }

    /// The chronological subscriptions feed (`FEsubscriptions`). Account only.
    pub fn fetch_subscriptions(
        &self,
        identity: BrowseIdentity<'_>,
        continuation: Option<&str>,
    ) -> Result<BrowsePage, BrowseError> {
        let signing = self.account_signing(identity)?;
        let body = browse_body(SUBSCRIPTIONS_BROWSE_ID, None, continuation)?;
        self.fetch(BROWSE_PATH, body, signing)
    }

    /// The subscribed-channels list (`FEchannels`). Account only.
    pub fn fetch_channels(
        &self,
        identity: BrowseIdentity<'_>,
        continuation: Option<&str>,
    ) -> Result<BrowsePage, BrowseError> {
        let signing = self.account_signing(identity)?;
        let body = browse_body(CHANNELS_BROWSE_ID, None, continuation)?;
        self.fetch(BROWSE_PATH, body, signing)
    }

    /// A channel's uploads (Videos tab). Public: signed when a live sign-in
    /// exists (so YouTube's progress bars come back), cookie-free otherwise
    /// and always cookie-free in a private session.
    ///
    /// Continuation replies carry no channel header, so a caller paging on
    /// passes the name it got from the first page as `channel_name`; it fills
    /// [`BrowsePage::title`] and every card's channel name when the reply
    /// has none.
    pub fn fetch_channel_videos(
        &self,
        identity: BrowseIdentity<'_>,
        channel_id: &str,
        continuation: Option<&str>,
        channel_name: Option<&str>,
    ) -> Result<BrowsePage, BrowseError> {
        if !is_channel_id(channel_id) {
            return Err(BrowseError::InvalidRequest("channel_id"));
        }
        let signing = self.optional_signing(identity);
        let body = browse_body(channel_id, Some(CHANNEL_VIDEOS_PARAMS), continuation)?;
        let mut page = self.fetch(BROWSE_PATH, body, signing)?;
        if page.title.is_none() {
            page.title = channel_name
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(|name| name.chars().take(MAX_QUERY_CHARS).collect());
        }
        for video in &mut page.videos {
            if video.channel_id.is_none() {
                video.channel_id = Some(channel_id.to_owned());
            }
            if video.channel_name.is_none() {
                video.channel_name.clone_from(&page.title);
            }
        }
        Ok(page)
    }

    /// Global YouTube search. Works signed in and signed out; cookie-free in a
    /// private session.
    pub fn search_youtube(
        &self,
        identity: BrowseIdentity<'_>,
        query: &str,
        continuation: Option<&str>,
    ) -> Result<BrowsePage, BrowseError> {
        let signing = self.optional_signing(identity);
        let mut body = base_body();
        match continuation {
            Some(token) => {
                body.insert(
                    "continuation".into(),
                    Value::String(valid_continuation(token)?),
                );
            }
            None => {
                let query = query.trim();
                if query.is_empty() || query.chars().count() > MAX_QUERY_CHARS {
                    return Err(BrowseError::InvalidRequest("query"));
                }
                body.insert("query".into(), Value::String(query.to_owned()));
            }
        }
        self.fetch(SEARCH_PATH, Value::Object(body), signing)
    }

    fn account_signing(&self, identity: BrowseIdentity<'_>) -> Result<Signing, BrowseError> {
        match identity {
            BrowseIdentity::PrivateSession => Err(BrowseError::PrivateSession),
            BrowseIdentity::SignedOut => Err(BrowseError::SignInRequired),
            BrowseIdentity::Account(cookies) => {
                self.sign(cookies).ok_or(BrowseError::SignInRequired)
            }
        }
    }

    fn optional_signing(&self, identity: BrowseIdentity<'_>) -> Signing {
        match identity {
            BrowseIdentity::Account(cookies) => self.sign(cookies).unwrap_or(Signing::Unsigned),
            BrowseIdentity::PrivateSession | BrowseIdentity::SignedOut => Signing::Unsigned,
        }
    }

    fn sign(&self, cookies: &[WebCookie]) -> Option<Signing> {
        let now = self.now();
        if !has_youtube_browse_sign_in(cookies, now) {
            return None;
        }
        let active = filter_youtube_cookies(cookies, now);
        let authorization = build_sapisidhash(&active, now)?;
        let cookie = format_cookie_header(&active);
        (!cookie.is_empty()).then_some(Signing::Signed {
            authorization,
            cookie,
        })
    }

    fn agent(&self) -> ureq::Agent {
        ureq::Agent::new_with_config(
            ureq::Agent::config_builder()
                .timeout_global(Some(self.timeout))
                .timeout_connect(Some(self.timeout.min(Duration::from_secs(3))))
                .max_redirects(0)
                .http_status_as_error(false)
                .build(),
        )
    }

    /// The cookies a reply to a signed request replaces.
    fn rotations(&self, response: &ureq::http::Response<ureq::Body>) -> Vec<WebCookie> {
        let rotated = parse_set_cookie_headers(
            response
                .headers()
                .get_all("set-cookie")
                .iter()
                .filter_map(|value| value.to_str().ok()),
            YOUTUBE_WEB_HOST,
            self.now(),
        );
        if let Some(collected) = &self.rotated {
            collected
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend(rotated.iter().cloned());
        }
        rotated
    }

    fn fetch(&self, path: &str, body: Value, signing: Signing) -> Result<BrowsePage, BrowseError> {
        let now = self.now();
        let mut request = self
            .agent()
            .post(format!("{}{path}", self.origin))
            .header("User-Agent", WEB_USER_AGENT)
            .header("Content-Type", "application/json")
            .header("Origin", YOUTUBE_ORIGIN)
            .header("X-Origin", YOUTUBE_ORIGIN)
            .header("X-YouTube-Client-Name", WEB_CLIENT_ID)
            .header("X-YouTube-Client-Version", WEB_CLIENT_VERSION);
        let signed = matches!(signing, Signing::Signed { .. });
        if let Signing::Signed {
            authorization,
            cookie,
        } = &signing
        {
            request = request
                .header("Authorization", authorization.as_str())
                .header("Cookie", cookie.as_str())
                .header("X-Goog-AuthUser", self.auth_user.to_string())
                .header("X-Youtube-Bootstrap-Logged-In", "true");
            if let Some(page_id) = &self.page_id {
                request = request.header("X-Goog-PageId", page_id.as_str());
            }
        }
        let response = request
            .send(body.to_string().as_bytes())
            .map_err(|_| BrowseError::Network)?;
        let status = response.status().as_u16();
        let rotated_cookies = if signed {
            self.rotations(&response)
        } else {
            Vec::new()
        };
        if status == 429 {
            return Err(BrowseError::RateLimited);
        }
        if signed && matches!(status, 401 | 403) {
            return Err(BrowseError::SessionExpired { rotated_cookies });
        }
        if !(200..300).contains(&status) {
            return Err(BrowseError::Http(status));
        }
        let bytes = read_bounded(response.into_body(), MAX_REPLY_BYTES)
            .ok_or(BrowseError::ReplyTooLarge)?;
        let value: Value = serde_json::from_slice(&bytes).map_err(|_| BrowseError::InvalidReply)?;
        let parsed = parse_browse_reply(&value, now);
        if signed && parsed.logged_out {
            return Err(BrowseError::SessionExpired { rotated_cookies });
        }
        Ok(BrowsePage {
            videos: parsed.videos,
            channels: parsed.channels,
            continuation: parsed.continuation,
            visitor_data: parsed.visitor_data,
            title: parsed.title,
            signed,
            rotated_cookies,
        })
    }
}

fn base_body() -> Map<String, Value> {
    let mut body = Map::new();
    body.insert(
        "context".into(),
        json!({
            "client": {
                "clientName": WEB_CLIENT_NAME,
                "clientVersion": WEB_CLIENT_VERSION,
                "hl": "en",
            }
        }),
    );
    body
}

fn browse_body(
    browse_id: &str,
    params: Option<&str>,
    continuation: Option<&str>,
) -> Result<Value, BrowseError> {
    let mut body = base_body();
    match continuation {
        Some(token) => {
            body.insert(
                "continuation".into(),
                Value::String(valid_continuation(token)?),
            );
        }
        None => {
            body.insert("browseId".into(), Value::String(browse_id.to_owned()));
            if let Some(params) = params {
                body.insert("params".into(), Value::String(params.to_owned()));
            }
        }
    }
    Ok(Value::Object(body))
}

fn valid_continuation(token: &str) -> Result<String, BrowseError> {
    let token = token.trim();
    if is_continuation_token(token) {
        Ok(token.to_owned())
    } else {
        Err(BrowseError::InvalidRequest("continuation"))
    }
}

fn is_continuation_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= MAX_CONTINUATION_CHARS
        && token.bytes().all(|b| b.is_ascii_graphic())
}

/// An 11-character YouTube video id.
#[must_use]
pub fn is_video_id(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// A `UC…` channel id (24 characters).
#[must_use]
pub fn is_channel_id(id: &str) -> bool {
    id.len() == 24
        && id.starts_with("UC")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// Parse one browse or search reply (first page or continuation).
#[must_use]
pub fn parse_browse_reply(reply: &Value, now_unix: u64) -> ParsedFeed {
    let mut walker = Walker {
        now: i64::try_from(now_unix).unwrap_or(i64::MAX),
        nodes: 0,
        shelf_depth: 0,
        feed: ParsedFeed::default(),
        seen_videos: HashSet::new(),
        seen_channels: HashSet::new(),
    };
    walker.walk(reply, 0);
    let mut feed = walker.feed;
    feed.visitor_data = reply
        .pointer("/responseContext/visitorData")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty() && v.len() <= 512)
        .map(str::to_owned);
    feed.logged_out = reply
        .pointer("/responseContext/mainAppWebResponseContext/loggedOut")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    feed.title = [
        "/metadata/channelMetadataRenderer/title",
        "/header/pageHeaderRenderer/pageTitle",
        "/header/c4TabbedHeaderRenderer/title",
    ]
    .iter()
    .find_map(|pointer| reply.pointer(pointer).and_then(Value::as_str))
    .map(str::trim)
    .filter(|title| !title.is_empty())
    .map(str::to_owned);
    feed
}

/// Renderers whose own continuations page something other than the feed:
/// a horizontal shelf's `Show more`, and the page header's side panels (a
/// channel's About panel lives in an engagement panel under the header, and
/// paging it returns the About card instead of the next uploads).
const NESTED_SHELF_KEYS: &[&str] = &[
    "richShelfRenderer",
    "reelShelfRenderer",
    "horizontalListRenderer",
    "horizontalCardListRenderer",
    "gridShelfViewModel",
    "engagementPanelSectionListRenderer",
    "pageHeaderRenderer",
    "c4TabbedHeaderRenderer",
];
/// How deep a collaboration byline hides its channels: the link opens a
/// dialog that lists each channel with its own `browseEndpoint`.
const MAX_DIALOG_DEPTH: usize = 40;

struct Walker {
    now: i64,
    nodes: usize,
    /// How many nested shelves or header panels enclose the node being walked.
    shelf_depth: usize,
    feed: ParsedFeed,
    seen_videos: HashSet<String>,
    seen_channels: HashSet<String>,
}

impl Walker {
    fn walk(&mut self, value: &Value, depth: usize) {
        if depth > MAX_WALK_DEPTH || self.nodes >= MAX_WALK_NODES {
            return;
        }
        self.nodes += 1;
        match value {
            Value::Array(items) => {
                for item in items {
                    self.walk(item, depth + 1);
                }
            }
            Value::Object(map) => {
                for (key, child) in map {
                    match key.as_str() {
                        "videoRenderer"
                        | "gridVideoRenderer"
                        | "compactVideoRenderer"
                        | "playlistVideoRenderer" => {
                            let video = parse_video_renderer(child, self.now);
                            self.push_video(video);
                        }
                        "reelItemRenderer" => {
                            let video = parse_reel_item(child);
                            self.push_video(video);
                        }
                        "lockupViewModel" => {
                            let video = parse_lockup(child, self.now);
                            self.push_video(video);
                        }
                        "shortsLockupViewModel" => {
                            let video = parse_shorts_lockup(child);
                            self.push_video(video);
                        }
                        "channelRenderer" | "gridChannelRenderer" => {
                            if let Some(channel) = parse_channel_renderer(child)
                                && self.feed.channels.len() < MAX_ITEMS_PER_PAGE
                                && self.seen_channels.insert(channel.channel_id.clone())
                            {
                                self.feed.channels.push(channel);
                            }
                        }
                        "continuationItemRenderer" | "continuationItemViewModel" => {
                            if self.shelf_depth == 0
                                && let Some(token) = find_continuation_token(child)
                            {
                                self.feed.continuation = Some(token);
                            }
                        }
                        "nextContinuationData" => {
                            if self.shelf_depth == 0
                                && let Some(token) = child
                                    .get("continuation")
                                    .and_then(Value::as_str)
                                    .filter(|t| is_continuation_token(t))
                            {
                                self.feed.continuation = Some(token.to_owned());
                            }
                        }
                        shelf if NESTED_SHELF_KEYS.contains(&shelf) => {
                            self.shelf_depth += 1;
                            self.walk(child, depth + 1);
                            self.shelf_depth -= 1;
                        }
                        "responseContext" | "frameworkUpdates" | "topbar" | "trackingParams" => {}
                        _ => self.walk(child, depth + 1),
                    }
                }
            }
            _ => {}
        }
    }

    fn push_video(&mut self, video: Option<FeedVideo>) {
        let Some(video) = video else { return };
        if self.feed.videos.len() < MAX_ITEMS_PER_PAGE
            && self.seen_videos.insert(video.video_id.clone())
        {
            self.feed.videos.push(video);
        }
    }
}

/// `simpleText`, `runs[].text` or a view model's `content`.
fn renderer_text(value: Option<&Value>) -> Option<String> {
    let value = value?;
    let text = if let Some(text) = value.get("simpleText").and_then(Value::as_str) {
        text.to_owned()
    } else if let Some(runs) = value.get("runs").and_then(Value::as_array) {
        runs.iter()
            .filter_map(|run| run.get("text").and_then(Value::as_str))
            .collect::<String>()
    } else if let Some(text) = value.get("content").and_then(Value::as_str) {
        text.to_owned()
    } else {
        value.as_str()?.to_owned()
    };
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn last_thumbnail(list: Option<&Value>) -> Option<String> {
    list?
        .as_array()?
        .iter()
        .rev()
        .find_map(|thumb| thumb.get("url").and_then(Value::as_str))
        .map(normalize_url)
}

fn normalize_url(url: &str) -> String {
    if let Some(rest) = url.strip_prefix("//") {
        format!("https://{rest}")
    } else {
        url.to_owned()
    }
}

/// Collect every value stored under `key` below `value`, within `max_depth`.
fn collect_key<'a>(
    value: &'a Value,
    key: &str,
    depth: usize,
    max_depth: usize,
    out: &mut Vec<&'a Value>,
) {
    if depth > max_depth || out.len() >= 64 {
        return;
    }
    match value {
        Value::Object(map) => {
            for (k, child) in map {
                if k == key {
                    out.push(child);
                } else {
                    collect_key(child, key, depth + 1, max_depth, out);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_key(item, key, depth + 1, max_depth, out);
            }
        }
        _ => {}
    }
}

fn find_key<'a>(value: &'a Value, key: &str) -> Vec<&'a Value> {
    find_key_within(value, key, MAX_INNER_DEPTH)
}

fn find_key_within<'a>(value: &'a Value, key: &str, max_depth: usize) -> Vec<&'a Value> {
    let mut out = Vec::new();
    collect_key(value, key, 0, max_depth, &mut out);
    out
}

fn first_channel_id(value: &Value) -> Option<String> {
    first_channel_id_within(value, MAX_INNER_DEPTH)
}

fn first_channel_id_within(value: &Value, max_depth: usize) -> Option<String> {
    find_key_within(value, "browseEndpoint", max_depth)
        .into_iter()
        .filter_map(|endpoint| endpoint.get("browseId").and_then(Value::as_str))
        .find(|id| is_channel_id(id))
        .map(str::to_owned)
}

fn find_continuation_token(value: &Value) -> Option<String> {
    find_key(value, "continuationCommand")
        .into_iter()
        .filter_map(|command| command.get("token").and_then(Value::as_str))
        .find(|token| is_continuation_token(token))
        .map(str::to_owned)
}

fn percent(value: Option<&Value>) -> Option<u8> {
    let raw = value?.as_f64()?;
    raw.is_finite().then(|| raw.clamp(0.0, 100.0).round() as u8)
}

/// `12:34` or `1:02:03` to seconds.
#[must_use]
pub fn parse_duration_text(text: &str) -> Option<u32> {
    let parts: Vec<&str> = text.trim().split(':').collect();
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    let mut total: u32 = 0;
    for (index, part) in parts.iter().enumerate() {
        let leading = index == 0;
        let width_ok = if leading {
            (1..=3).contains(&part.len())
        } else {
            part.len() == 2
        };
        if !width_ok || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let value: u32 = part.parse().ok()?;
        if !leading && value >= 60 {
            return None;
        }
        total = total.checked_mul(60)?.checked_add(value)?;
    }
    Some(total)
}

/// The age in a phrase like `3 days ago` or `Streamed 2 weeks ago`, in seconds.
#[must_use]
pub fn parse_relative_age(text: &str) -> Option<i64> {
    let lower = text.to_lowercase();
    let tokens: Vec<&str> = lower.split_whitespace().collect();
    let ago = tokens.iter().position(|token| *token == "ago")?;
    if ago < 2 {
        return None;
    }
    let count: i64 = tokens[ago - 2].parse().ok()?;
    let unit = tokens[ago - 1].trim_end_matches('s');
    let seconds = match unit {
        "second" => 1,
        "minute" => 60,
        "hour" => 3_600,
        "day" => 86_400,
        "week" => 7 * 86_400,
        "month" => 30 * 86_400,
        "year" => 365 * 86_400,
        _ => return None,
    };
    count.checked_mul(seconds)
}

fn looks_like_age(text: &str) -> bool {
    parse_relative_age(text).is_some()
        || starts_with_ci(text, "scheduled for")
        || starts_with_ci(text, "premieres")
}

fn starts_with_ci(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// `12,345 views`, `1.2K views`, `No views`, `900 watching` (live) or
/// `123 waiting` (an upcoming premiere). A leading digit is required, so a
/// channel called `The View` or `Bird Watching TV` is not a view count.
fn looks_like_views(text: &str) -> bool {
    let lower = text.trim().to_lowercase();
    if lower == "no views" {
        return true;
    }
    lower.starts_with(|c: char| c.is_ascii_digit())
        && [" view", " watching", " waiting"]
            .iter()
            .any(|word| lower.contains(word))
}

fn apply_age(video: &mut FeedVideo, text: Option<String>, now: i64) {
    if let Some(text) = text {
        if starts_with_ci(&text, "scheduled for") || starts_with_ci(&text, "premieres") {
            video.is_upcoming_premiere = true;
        }
        video.published_unix_estimate =
            parse_relative_age(&text).map(|age| now.saturating_sub(age));
        video.published_text = Some(text);
    }
}

fn apply_view_text(video: &mut FeedVideo, text: Option<String>) {
    if let Some(text) = text {
        let lower = text.to_lowercase();
        if lower.contains("watching") {
            video.is_live = true;
        } else if lower.contains("waiting") {
            video.is_upcoming_premiere = true;
        }
        video.view_count_text = Some(text);
    }
}

fn mark_shorts_url(video: &mut FeedVideo, endpoint: Option<&Value>) {
    let Some(endpoint) = endpoint else { return };
    let url = endpoint
        .pointer("/commandMetadata/webCommandMetadata/url")
        .and_then(Value::as_str)
        .unwrap_or("");
    if url.starts_with("/shorts/") || endpoint.get("reelWatchEndpoint").is_some() {
        video.is_short = true;
    }
}

fn parse_video_renderer(renderer: &Value, now: i64) -> Option<FeedVideo> {
    let video_id = renderer
        .get("videoId")?
        .as_str()
        .filter(|id| is_video_id(id))?;
    let title =
        renderer_text(renderer.get("title")).or_else(|| renderer_text(renderer.get("headline")))?;
    let mut video = FeedVideo {
        video_id: video_id.to_owned(),
        title,
        ..FeedVideo::default()
    };
    let owner = ["ownerText", "longBylineText", "shortBylineText"]
        .iter()
        .find_map(|key| renderer.get(*key));
    video.channel_name = renderer_text(owner);
    video.channel_id = owner.and_then(first_channel_id).or_else(|| {
        renderer
            .get("channelThumbnailSupportedRenderers")
            .and_then(first_channel_id)
    });
    video.thumbnail_url = last_thumbnail(renderer.pointer("/thumbnail/thumbnails"));
    apply_age(
        &mut video,
        renderer_text(renderer.get("publishedTimeText")),
        now,
    );
    apply_view_text(
        &mut video,
        renderer_text(renderer.get("viewCountText"))
            .or_else(|| renderer_text(renderer.get("shortViewCountText"))),
    );
    video.description_snippet = renderer_text(renderer.get("descriptionSnippet"))
        .or_else(|| renderer_text(renderer.pointer("/detailedMetadataSnippets/0/snippetText")));
    video.duration_seconds = renderer_text(renderer.get("lengthText"))
        .as_deref()
        .and_then(parse_duration_text);
    for overlay in renderer
        .get("thumbnailOverlays")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(status) = overlay.get("thumbnailOverlayTimeStatusRenderer") {
            match status.get("style").and_then(Value::as_str) {
                Some("SHORTS") => video.is_short = true,
                Some("LIVE") => video.is_live = true,
                Some("UPCOMING") => video.is_upcoming_premiere = true,
                _ => {
                    if video.duration_seconds.is_none() {
                        video.duration_seconds = renderer_text(status.get("text"))
                            .as_deref()
                            .and_then(parse_duration_text);
                    }
                }
            }
        }
        if let Some(resume) = overlay.get("thumbnailOverlayResumePlaybackRenderer") {
            video.yt_watched_percent = percent(resume.get("percentDurationWatched"));
        }
    }
    for badge in renderer
        .get("badges")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(badge) = badge.get("metadataBadgeRenderer") else {
            continue;
        };
        let style = badge.get("style").and_then(Value::as_str).unwrap_or("");
        let label = badge.get("label").and_then(Value::as_str).unwrap_or("");
        if style == "BADGE_STYLE_TYPE_LIVE_NOW" {
            video.is_live = true;
        }
        if style == "BADGE_STYLE_TYPE_MEMBERS_ONLY" || label.eq_ignore_ascii_case("members only") {
            video.is_members_only = true;
        }
    }
    if renderer.get("upcomingEventData").is_some() {
        video.is_upcoming_premiere = true;
    }
    mark_shorts_url(&mut video, renderer.get("navigationEndpoint"));
    Some(video)
}

fn parse_reel_item(renderer: &Value) -> Option<FeedVideo> {
    let video_id = renderer
        .get("videoId")?
        .as_str()
        .filter(|id| is_video_id(id))?;
    let title =
        renderer_text(renderer.get("headline")).or_else(|| renderer_text(renderer.get("title")))?;
    Some(FeedVideo {
        video_id: video_id.to_owned(),
        title,
        thumbnail_url: last_thumbnail(renderer.pointer("/thumbnail/thumbnails")),
        view_count_text: renderer_text(renderer.get("viewCountText")),
        is_short: true,
        ..FeedVideo::default()
    })
}

fn parse_lockup(lockup: &Value, now: i64) -> Option<FeedVideo> {
    let content_type = lockup.get("contentType").and_then(Value::as_str);
    if !matches!(
        content_type,
        None | Some("LOCKUP_CONTENT_TYPE_VIDEO" | "LOCKUP_CONTENT_TYPE_SHORT")
    ) {
        return None;
    }
    let video_id = lockup
        .get("contentId")
        .and_then(Value::as_str)
        .or_else(|| {
            lockup
                .pointer(
                    "/rendererContext/commandContext/onTap/innertubeCommand/watchEndpoint/videoId",
                )
                .and_then(Value::as_str)
        })
        .filter(|id| is_video_id(id))?;
    let metadata = lockup.pointer("/metadata/lockupMetadataViewModel")?;
    let title = renderer_text(metadata.get("title"))?;
    let mut video = FeedVideo {
        video_id: video_id.to_owned(),
        title,
        is_short: content_type == Some("LOCKUP_CONTENT_TYPE_SHORT"),
        ..FeedVideo::default()
    };
    // A collaboration's byline (`A and B`) opens a dialog listing the
    // channels; the first one listed is the uploader.
    video.channel_id =
        first_channel_id(metadata).or_else(|| first_channel_id_within(metadata, MAX_DIALOG_DEPTH));

    let rows = metadata
        .pointer("/metadata/contentMetadataViewModel/metadataRows")
        .and_then(Value::as_array);
    let mut age = None;
    let mut views = None;
    for (row_index, row) in rows.into_iter().flatten().enumerate() {
        for (part_index, part) in row
            .get("metadataParts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
        {
            let Some(text) = renderer_text(part.get("text")) else {
                continue;
            };
            let links_channel = part
                .get("text")
                .is_some_and(|text| first_channel_id(text).is_some());
            if links_channel {
                video.channel_name.get_or_insert(text);
            } else if looks_like_age(&text) {
                age.get_or_insert(text);
            } else if looks_like_views(&text) {
                views.get_or_insert(text);
            } else if video.channel_name.is_none()
                && (links_channel || (row_index == 0 && part_index == 0))
            {
                video.channel_name = Some(text);
            }
        }
        for badge in find_key(row, "badgeViewModel") {
            mark_badge(&mut video, badge);
        }
    }
    apply_age(&mut video, age, now);
    apply_view_text(&mut video, views);

    if let Some(image) = lockup.pointer("/contentImage/thumbnailViewModel") {
        video.thumbnail_url = last_thumbnail(image.pointer("/image/sources"));
        for badge in find_key(image, "thumbnailBadgeViewModel") {
            let text = badge.get("text").and_then(Value::as_str).unwrap_or("");
            let style = badge
                .get("badgeStyle")
                .and_then(Value::as_str)
                .unwrap_or("");
            if style == "THUMBNAIL_OVERLAY_BADGE_STYLE_LIVE" || text.eq_ignore_ascii_case("live") {
                video.is_live = true;
            } else if style.contains("UPCOMING")
                || text.eq_ignore_ascii_case("upcoming")
                || text.eq_ignore_ascii_case("premiere")
            {
                video.is_upcoming_premiere = true;
            } else if text.eq_ignore_ascii_case("shorts") {
                video.is_short = true;
            } else if let Some(seconds) = parse_duration_text(text) {
                video.duration_seconds.get_or_insert(seconds);
            }
        }
        if let Some(progress) = find_key(image, "thumbnailOverlayProgressBarViewModel").first() {
            video.yt_watched_percent = percent(progress.get("startPercent"));
        }
    }
    for badge in find_key(metadata, "metadataBadgeViewModel") {
        mark_badge(&mut video, badge);
    }
    mark_shorts_url(
        &mut video,
        lockup.pointer("/rendererContext/commandContext/onTap/innertubeCommand"),
    );
    Some(video)
}

fn mark_badge(video: &mut FeedVideo, badge: &Value) {
    let style = badge
        .get("badgeStyle")
        .and_then(Value::as_str)
        .unwrap_or("");
    let text = badge.get("badgeText").and_then(Value::as_str).unwrap_or("");
    if style.contains("MEMBERS") || text.eq_ignore_ascii_case("members only") {
        video.is_members_only = true;
    }
    if style.contains("LIVE") || text.eq_ignore_ascii_case("live") {
        video.is_live = true;
    }
}

fn parse_shorts_lockup(lockup: &Value) -> Option<FeedVideo> {
    let video_id = lockup
        .pointer("/onTap/innertubeCommand/reelWatchEndpoint/videoId")
        .and_then(Value::as_str)
        .or_else(|| {
            lockup
                .get("entityId")
                .and_then(Value::as_str)
                .and_then(|id| id.strip_prefix("shorts-shelf-item-"))
        })
        .filter(|id| is_video_id(id))?;
    let title = renderer_text(lockup.pointer("/overlayMetadata/primaryText"))
        .or_else(|| renderer_text(lockup.get("accessibilityText")))?;
    Some(FeedVideo {
        video_id: video_id.to_owned(),
        title,
        thumbnail_url: last_thumbnail(lockup.pointer("/thumbnail/sources")).or_else(|| {
            last_thumbnail(lockup.pointer("/thumbnailViewModel/thumbnailViewModel/image/sources"))
        }),
        view_count_text: renderer_text(lockup.pointer("/overlayMetadata/secondaryText")),
        is_short: true,
        ..FeedVideo::default()
    })
}

fn parse_channel_renderer(renderer: &Value) -> Option<FeedChannel> {
    let channel_id = renderer
        .get("channelId")?
        .as_str()
        .filter(|id| is_channel_id(id))?;
    let name = renderer_text(renderer.get("title"))?;
    let handle = renderer
        .pointer("/navigationEndpoint/browseEndpoint/canonicalBaseUrl")
        .and_then(Value::as_str)
        .and_then(|url| url.strip_prefix('/'))
        .filter(|handle| handle.starts_with('@'))
        .map(str::to_owned);
    Some(FeedChannel {
        channel_id: channel_id.to_owned(),
        name,
        handle,
        thumbnail_url: last_thumbnail(renderer.pointer("/thumbnail/thumbnails")),
    })
}

#[cfg(test)]
#[path = "youtube_browse_tests.rs"]
pub(crate) mod tests;
