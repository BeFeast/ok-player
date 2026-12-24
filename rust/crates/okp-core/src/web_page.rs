//! Public facts about a Facebook or Instagram video, for Media Information
//! (#1128). YouTube has its own [`crate::youtube_access::YoutubeVideo`].
//!
//! Everything here is what the resolver already read to play the video. It is
//! kept in memory with the resolved stream and never written to disk.

use serde::{Deserialize, Serialize};

use crate::youtube_access::{YoutubeVideoDetails, public_text};

/// Facebook posts can be far longer than a YouTube description. Bound what is
/// kept in memory and sent on every refresh of the sheet.
const MAX_DESCRIPTION_CHARS: usize = 10_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebPage {
    /// `Facebook` or `Instagram`.
    pub site: String,
    /// The page the viewer opened, without tracking parameters.
    pub page_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, flatten)]
    pub details: YoutubeVideoDetails,
}

impl WebPage {
    /// `None` unless `original` is the page of one Facebook or Instagram
    /// video. Only the parts of the address that name the video are kept.
    #[must_use]
    pub fn from_page(original: &str) -> Option<Self> {
        let address = Address::parse(original)?;
        let mut page_url = format!("https://{}/{}", address.host, address.path);
        let mut named = false;
        if address.site == "Facebook" {
            for key in ["v", "story_fbid", "id"] {
                let mut values = address
                    .query
                    .split('&')
                    .filter_map(|pair| pair.strip_prefix(key)?.strip_prefix('='));
                let Some(value) = values.next() else { continue };
                if values.next().is_some() || !is_id(value) {
                    return None;
                }
                page_url.push(if named { '&' } else { '?' });
                page_url.push_str(&format!("{key}={value}"));
                named |= key != "id";
            }
        }
        let depth = address.path.split('/').count();
        (named || depth > 1 || address.host == "fb.watch").then(|| Self {
            site: address.site.to_owned(),
            page_url,
            description: None,
            details: YoutubeVideoDetails::default(),
        })
    }

    #[must_use]
    pub fn with_details(mut self, description: Option<&str>, details: YoutubeVideoDetails) -> Self {
        self.description = description.and_then(|text| public_text(text, MAX_DESCRIPTION_CHARS));
        self.details = details.sanitized();
        self
    }

    /// The author's page from what the extractor knows about them: an address,
    /// Facebook's numeric id or an Instagram user name.
    pub(crate) fn author_url(
        &self,
        address: Option<&str>,
        id: Option<&str>,
        user_name: Option<&str>,
    ) -> Option<String> {
        address.and_then(author_page).or_else(|| {
            if self.site == "Instagram" {
                author_page(&format!("https://www.instagram.com/{}", user_name?))
            } else {
                let id = id.filter(|id| id.bytes().all(|b| b.is_ascii_digit()))?;
                author_page(&format!("https://www.facebook.com/{id}"))
            }
        })
    }
}

/// `raw` as the page of one Facebook or Instagram author.
pub(crate) fn author_page(raw: &str) -> Option<String> {
    let address = Address::parse(raw)?;
    if address.host == "fb.watch" {
        return None;
    }
    if address.path == "profile.php" {
        let id = address
            .query
            .split('&')
            .find_map(|p| p.strip_prefix("id="))?;
        return is_id(id).then(|| format!("https://{}/profile.php?id={id}", address.host));
    }
    (!address.path.contains('/')).then(|| format!("https://{}/{}", address.host, address.path))
}

struct Address<'a> {
    site: &'static str,
    host: &'static str,
    path: &'a str,
    query: &'a str,
}

impl<'a> Address<'a> {
    fn parse(raw: &'a str) -> Option<Self> {
        crate::media_download::validate_public_http_url(raw).ok()?;
        if raw.contains('\\') || raw.chars().any(char::is_control) {
            return None;
        }
        let page = raw.split_once("://")?.1.split('#').next()?;
        let (base, query) = page.split_once('?').unwrap_or((page, ""));
        let (host, path) = base.split_once('/')?;
        let host = host.to_ascii_lowercase();
        let (site, host) = match host.as_str() {
            "facebook.com"
            | "www.facebook.com"
            | "m.facebook.com"
            | "web.facebook.com"
            | "mbasic.facebook.com"
            | "touch.facebook.com"
            | "fb.com"
            | "www.fb.com" => ("Facebook", "www.facebook.com"),
            "fb.watch" | "www.fb.watch" => ("Facebook", "fb.watch"),
            "instagram.com" | "www.instagram.com" | "m.instagram.com" => {
                ("Instagram", "www.instagram.com")
            }
            _ => return None,
        };
        let path = path.strip_suffix('/').unwrap_or(path);
        path.split('/').all(is_segment).then_some(Self {
            site,
            host,
            path,
            query,
        })
    }
}

fn is_segment(segment: &str) -> bool {
    !matches!(segment, "" | "." | "..")
        && segment.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'~' | b'=' | b'%')
        })
}

fn is_id(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_original_page_is_kept_without_its_tracking() {
        for (raw, site, page) in [
            (
                "https://m.facebook.com/watch/?v=123&ref=sharing&token=private",
                "Facebook",
                "https://www.facebook.com/watch?v=123",
            ),
            (
                "https://www.facebook.com/Some.Page/videos/a-title/123/?fbclid=x#c",
                "Facebook",
                "https://www.facebook.com/Some.Page/videos/a-title/123",
            ),
            (
                "https://facebook.com/story.php?id=7&story_fbid=pfbid0a",
                "Facebook",
                "https://www.facebook.com/story.php?story_fbid=pfbid0a&id=7",
            ),
            (
                "https://fb.watch/aB-c_1/?mibextid=x",
                "Facebook",
                "https://fb.watch/aB-c_1",
            ),
            (
                "http://Instagram.com/reel/Cx_1-a/?igsh=private",
                "Instagram",
                "https://www.instagram.com/reel/Cx_1-a",
            ),
        ] {
            let found = WebPage::from_page(raw).expect(raw);
            assert_eq!((found.site.as_str(), found.page_url.as_str()), (site, page));
            // The shells check the address against its own canonical form.
            assert_eq!(WebPage::from_page(page).unwrap().page_url, page);
        }
    }

    #[test]
    fn other_addresses_are_not_a_video_page() {
        for raw in [
            "https://www.facebook.com.evil.test/watch/?v=1",
            "https://evil.facebook.com/watch/?v=1",
            "https://user@www.facebook.com/watch/?v=1",
            "https://www.facebook.com:8443/watch/?v=1",
            "https://www.facebook.com/watch/?v=1&v=2",
            "https://www.facebook.com/watch/?v=%31",
            "https://www.facebook.com/watch",
            "https://www.facebook.com/profile.php?id=7",
            "https://www.facebook.com/a/../b",
            "https://www.facebook.com/a//b",
            "https://www.instagram.com/someone/",
            "https://www.instagram.com/p/a\\b",
            "https://scontent.cdninstagram.com/v/video.mp4",
            "https://www.youtube.com/watch?v=fixture0001",
            "file://www.facebook.com/a/b",
        ] {
            assert_eq!(WebPage::from_page(raw), None, "{raw}");
        }
    }

    #[test]
    fn the_author_link_leads_only_to_an_author() {
        let page = |raw| WebPage::from_page(raw).unwrap();
        let facebook = page("https://www.facebook.com/reel/1");
        let instagram = page("https://www.instagram.com/p/a");
        assert_eq!(
            facebook
                .author_url(None, Some("100"), Some("Name"))
                .as_deref(),
            Some("https://www.facebook.com/100")
        );
        assert_eq!(
            facebook
                .author_url(
                    Some("https://facebook.com/profile.php?id=5&ref=x"),
                    None,
                    None
                )
                .as_deref(),
            Some("https://www.facebook.com/profile.php?id=5")
        );
        assert_eq!(
            instagram
                .author_url(None, Some("100"), Some("some.one_1"))
                .as_deref(),
            Some("https://www.instagram.com/some.one_1")
        );
        assert_eq!(facebook.author_url(None, Some("name"), None), None);
        assert_eq!(instagram.author_url(None, None, Some("Two Words")), None);
        assert_eq!(instagram.author_url(None, None, Some("a/b")), None);
        assert_eq!(author_page("https://evil.test/someone"), None);
    }
}
