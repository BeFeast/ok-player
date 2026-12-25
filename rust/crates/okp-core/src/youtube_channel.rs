//! Which channel of a Google account its YouTube lists belong to.
//!
//! One Google account can have a personal channel and Brand Accounts, each with
//! subscriptions of its own. YouTube picks one by two request headers
//! (`X-Goog-AuthUser`, `X-Goog-PageId`), and only its own web page says which
//! one is active: `ytcfg` names it `DELEGATED_SESSION_ID`.
//!
//! The id of a channel is account data. It goes to www.youtube.com with the
//! lists of the account and nowhere else, a shell keeps it only where it keeps
//! the cookies, and `Debug` never shows it.

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::youtube_access::WebCookie;
use crate::youtube_signing::is_youtube_cookie_domain;

/// Whose the lists are that were read while the channel was not known.
pub const UNKNOWN_CHANNEL: &str = "?";

const MAX_PAGE_ID_DIGITS: usize = 32;
const MAX_LISTS_CHARS: usize = 64;
/// How many `ytcfg.set(` calls of a page are looked at.
const MAX_CONFIGS: usize = 64;

/// The channel a sign-in reads its lists as.
#[derive(Clone, PartialEq, Eq)]
pub struct AccountChannel {
    auth_user: u32,
    /// `None` for the personal channel.
    page_id: Option<String>,
    /// A random name for the lists read as this channel. It is the only part
    /// that may be written next to them, and says nothing about the account.
    lists: String,
}

impl std::fmt::Debug for AccountChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AccountChannel(<redacted>)")
    }
}

fn is_page_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_PAGE_ID_DIGITS && id.bytes().all(|b| b.is_ascii_digit())
}

impl AccountChannel {
    fn new(auth_user: u32, page_id: Option<String>) -> Self {
        Self {
            auth_user,
            page_id,
            lists: Uuid::new_v4().simple().to_string(),
        }
    }

    /// Read back what [`Self::to_text`] wrote. Anything else is no channel, so
    /// that YouTube is asked again.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('.');
        let (Some("1"), Some(user), Some(page), Some(lists), None) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            return None;
        };
        let named = !lists.is_empty()
            && lists.len() <= MAX_LISTS_CHARS
            && lists.bytes().all(|b| b.is_ascii_alphanumeric());
        if !named || !(page.is_empty() || is_page_id(page)) {
            return None;
        }
        Some(Self {
            auth_user: user.parse().ok()?,
            page_id: (!page.is_empty()).then(|| page.to_owned()),
            lists: lists.to_owned(),
        })
    }

    /// One line for the place where the shell keeps the cookies. Only digits,
    /// letters and dots.
    #[must_use]
    pub fn to_text(&self) -> String {
        let page = self.page_id.as_deref().unwrap_or_default();
        format!("1.{}.{page}.{}", self.auth_user, self.lists)
    }

    /// The channel the web page of a signed-in viewer is on. `None` when the
    /// page does not say, which is not the same as the personal channel.
    #[must_use]
    pub fn from_page(html: &str) -> Option<Self> {
        let config = page_config(html);
        if config.get("LOGGED_IN") != Some(&Value::Bool(true)) {
            return None;
        }
        let auth_user = match config.get("SESSION_INDEX") {
            None | Some(Value::Null) => 0,
            Some(Value::String(index)) => index.parse().ok()?,
            Some(index) => u32::try_from(index.as_u64()?).ok()?,
        };
        let page_id = match config.get("DELEGATED_SESSION_ID") {
            Some(Value::String(id)) if !id.is_empty() => Some(id.as_str()),
            None | Some(Value::Null | Value::String(_)) => {
                // The same in another place: `channel||account` for a Brand
                // Account, `account||` for the personal channel. Nothing else
                // proves the personal one, and a shell keeps what is said here.
                let (first, second) = config.get("DATASYNC_ID")?.as_str()?.split_once("||")?;
                if first.is_empty() || first.contains('|') || second.contains('|') {
                    return None;
                }
                (!second.is_empty()).then_some(first)
            }
            Some(_) => return None,
        };
        if page_id.is_some_and(|id| !is_page_id(id)) {
            return None;
        }
        Some(Self::new(auth_user, page_id.map(str::to_owned)))
    }

    pub(crate) fn auth_user(&self) -> u32 {
        self.auth_user
    }

    pub(crate) fn page_id(&self) -> Option<&str> {
        self.page_id.as_deref()
    }

    /// The name of the lists read as this channel.
    #[must_use]
    pub fn lists(&self) -> &str {
        &self.lists
    }
}

/// The settings a page hands to its own scripts, later ones over earlier ones.
fn page_config(html: &str) -> Map<String, Value> {
    const CALL: &str = "ytcfg.set(";
    let mut config = Map::new();
    for (at, _) in html.match_indices(CALL).take(MAX_CONFIGS) {
        let argument = html[at + CALL.len()..].trim_start();
        if !argument.starts_with('{') {
            continue;
        }
        // The value ends where its JSON ends; the rest of the page follows.
        if let Some(Ok(set)) = serde_json::Deserializer::from_str(argument)
            .into_iter::<Map<String, Value>>()
            .next()
        {
            config.extend(set);
        }
    }
    config
}

/// The cookies that tell one sign-in, and one channel of it, from another.
fn sign_in_cookies(cookies: &[WebCookie]) -> Vec<(&str, &str)> {
    let mut of_sign_in: Vec<(&str, &str)> = cookies
        .iter()
        .filter(|cookie| {
            is_youtube_cookie_domain(&cookie.domain)
                && matches!(
                    cookie.name.as_str(),
                    "SAPISID" | "__Secure-3PAPISID" | "LOGIN_INFO"
                )
        })
        .map(|cookie| (cookie.name.as_str(), cookie.value.as_str()))
        .collect();
    of_sign_in.sort_unstable();
    of_sign_in.dedup();
    of_sign_in
}

/// Whether two sets of cookies are of the same sign-in and channel.
#[must_use]
pub fn same_sign_in(one: &[WebCookie], other: &[WebCookie]) -> bool {
    sign_in_cookies(one) == sign_in_cookies(other)
}

/// A name for the lists of a sign-in and its channel, for a shell that has no
/// place to keep a channel between starts. The same cookies are recognised again
/// ([`is_mark_of`]), and nothing leads back from the name to them or to the
/// channel: it is a salted hash of long random values. `earlier` is the name
/// saved lists have; it comes back when they are of the same sign-in and channel.
/// Without a channel the name ends in [`UNKNOWN_CHANNEL`].
#[must_use]
pub fn lists_mark(
    earlier: &str,
    cookies: &[WebCookie],
    channel: Option<&AccountChannel>,
) -> String {
    let salt = match earlier.split_once('-') {
        Some((salt, _)) if is_mark_of(earlier, cookies) => salt.to_owned(),
        _ => Uuid::new_v4().simple().to_string(),
    };
    let sign_in = digest(&salt, cookies, None);
    let channel = channel.map_or_else(
        || UNKNOWN_CHANNEL.to_owned(),
        |channel| digest(&salt, cookies, Some(channel)),
    );
    format!("{salt}-{sign_in}-{channel}")
}

fn digest(salt: &str, cookies: &[WebCookie], channel: Option<&AccountChannel>) -> String {
    let mut hash = Sha256::new();
    let mut add = |part: &str| {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part);
    };
    add(salt);
    for (name, value) in sign_in_cookies(cookies) {
        add(name);
        add(value);
    }
    if let Some(channel) = channel {
        add(&channel.auth_user.to_string());
        add(channel.page_id.as_deref().unwrap_or_default());
    }
    hash.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Whether lists with this name were read with these cookies.
#[must_use]
pub fn is_mark_of(name: &str, cookies: &[WebCookie]) -> bool {
    let mut parts = name.split('-');
    match (parts.next(), parts.next()) {
        (Some(salt), Some(sign_in)) => digest(salt, cookies, None) == sign_in,
        _ => false,
    }
}

#[cfg(test)]
#[path = "youtube_channel_tests.rs"]
pub(crate) mod tests;
