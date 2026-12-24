//! Resolved page streams kept in memory, so a page opened again soon after
//! starts without running `yt-dlp` again.
//!
//! A YouTube resolve costs several seconds of `yt-dlp` (more with its
//! JavaScript runtime) for stream addresses that YouTube keeps valid for hours:
//! each one carries its own end in an `expire=<unix seconds>` query parameter.
//! An entry lives until the earliest such end, less [`EXPIRY_MARGIN`], and at
//! most [`MAX_ENTRY_LIFETIME`]; a stream without one lives
//! [`UNDATED_ENTRY_LIFETIME`]. A live stream is never kept.
//!
//! Entries are keyed by the page's identity and the format selector: every URL
//! shape of one YouTube video (`watch?v=`, `youtu.be/`, extra `pp=`/`si=`
//! parameters) shares a key. Nothing here touches disk.

use std::collections::HashMap;
use std::time::Duration;

use crate::url_resolver::ResolvedUrlStream;
use crate::youtube_access;

/// The most entries kept; the one used longest ago goes first.
pub const MAX_ENTRIES: usize = 32;

/// The longest an entry lives, whatever its stream addresses allow.
pub const MAX_ENTRY_LIFETIME: Duration = Duration::from_secs(3 * 60 * 60);

/// How long before its addresses expire an entry stops being used, so a
/// stream that starts near the end of its validity still has time to play.
pub const EXPIRY_MARGIN: Duration = Duration::from_secs(30 * 60);

/// The lifetime of an entry whose addresses carry no `expire=` parameter.
pub const UNDATED_ENTRY_LIFETIME: Duration = Duration::from_secs(10 * 60);

/// The identity a page URL is cached under: `youtube:<video id>` for any
/// YouTube video URL, otherwise the trimmed URL itself.
#[must_use]
pub fn page_key(url: &str) -> String {
    match youtube_access::youtube_video_id(url) {
        Some(id) => format!("youtube:{id}"),
        None => url.trim().to_owned(),
    }
}

/// The earliest `expire=` (unix seconds) among the stream's addresses.
#[must_use]
pub fn stream_expiry(stream: &ResolvedUrlStream) -> Option<u64> {
    std::iter::once(stream.media_url.as_str())
        .chain(stream.audio_url.as_deref())
        .filter_map(url_expire_param)
        .min()
}

/// The `expire` query parameter of `url` (googlevideo addresses carry it), or
/// the `/expire/<n>/` path segment of a manifest address.
fn url_expire_param(url: &str) -> Option<u64> {
    let without_fragment = url.split('#').next().unwrap_or(url);
    if let Some((_, query)) = without_fragment.split_once('?')
        && let Some(value) = query
            .split('&')
            .find_map(|pair| pair.strip_prefix("expire="))
        && let Ok(seconds) = value.parse()
    {
        return Some(seconds);
    }
    let path = without_fragment
        .split('?')
        .next()
        .unwrap_or(without_fragment);
    let mut segments = path.split('/');
    while let Some(segment) = segments.next() {
        if segment == "expire" {
            return segments.next().and_then(|value| value.parse().ok());
        }
    }
    None
}

struct Entry {
    stream: ResolvedUrlStream,
    /// Unix seconds after which the entry is not used.
    usable_until: u64,
    last_used: u64,
}

/// Resolved streams by page and format selector, in memory only.
#[derive(Default)]
pub struct ResolvedStreamCache {
    entries: HashMap<(String, String), Entry>,
}

impl ResolvedStreamCache {
    /// Keep `stream`, resolved for `url` with `format`, at `now` (unix
    /// seconds). A live stream, or one whose addresses are already within
    /// [`EXPIRY_MARGIN`] of expiring, is not kept.
    pub fn insert(&mut self, url: &str, format: &str, stream: ResolvedUrlStream, now: u64) {
        let key = (page_key(url), format.to_owned());
        if stream.is_live {
            self.entries.remove(&key);
            return;
        }
        let ceiling = now.saturating_add(MAX_ENTRY_LIFETIME.as_secs());
        let usable_until = match stream_expiry(&stream) {
            Some(expire) => expire.saturating_sub(EXPIRY_MARGIN.as_secs()).min(ceiling),
            None => now.saturating_add(UNDATED_ENTRY_LIFETIME.as_secs()),
        };
        if usable_until <= now {
            self.entries.remove(&key);
            return;
        }
        self.entries.insert(
            key,
            Entry {
                stream,
                usable_until,
                last_used: now,
            },
        );
        while self.entries.len() > MAX_ENTRIES {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            self.entries.remove(&oldest);
        }
    }

    /// The stream kept for `url` and `format`, still usable at `now`, with its
    /// `original_url` set to `url`. An expired entry is dropped.
    pub fn get(&mut self, url: &str, format: &str, now: u64) -> Option<ResolvedUrlStream> {
        self.entries.retain(|_, entry| entry.usable_until > now);
        let entry = self.entries.get_mut(&(page_key(url), format.to_owned()))?;
        entry.last_used = now;
        let mut stream = entry.stream.clone();
        stream.original_url = url.to_owned();
        Some(stream)
    }

    /// Inspect just the public page metadata without copying playback URLs or
    /// keeping a stream in the LRU because a diagnostics panel is open.
    #[must_use]
    pub fn youtube_page(
        &self,
        url: &str,
        format: &str,
        now: u64,
    ) -> Option<&youtube_access::YoutubeVideo> {
        self.peek(url, format, now)?.youtube.as_ref()
    }

    /// The same for a Facebook or Instagram video.
    #[must_use]
    pub fn web_page(&self, url: &str, format: &str, now: u64) -> Option<&crate::web_page::WebPage> {
        self.peek(url, format, now)?.web_page.as_ref()
    }

    fn peek(&self, url: &str, format: &str, now: u64) -> Option<&ResolvedUrlStream> {
        self.entries
            .get(&(page_key(url), format.to_owned()))
            .filter(|entry| entry.usable_until > now)
            .map(|entry| &entry.stream)
    }

    /// Forget the stream kept for `url` and `format` (YouTube refused it).
    pub fn remove(&mut self, url: &str, format: &str) {
        self.entries.remove(&(page_key(url), format.to_owned()));
    }

    /// Forget every entry.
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

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    fn stream(media: &str, audio: Option<&str>) -> ResolvedUrlStream {
        ResolvedUrlStream {
            original_url: "https://www.youtube.com/watch?v=Tai4Dh1suDY".to_owned(),
            media_url: media.to_owned(),
            audio_url: audio.map(str::to_owned),
            title: Some("Kept".to_owned()),
            youtube: None,
            web_page: None,
            duration: Some(600.0),
            is_live: false,
            user_agent: None,
            referrer: None,
            chapters: Vec::new(),
            storyboard: None,
            storyboard_timeline: None,
            thumbnail_url: None,
            media_content_length: None,
            audio_content_length: None,
            media_ext: None,
            audio_ext: None,
            video_height: None,
        }
    }

    fn googlevideo(expire: u64) -> String {
        format!("https://rr1.googlevideo.example/videoplayback?expire={expire}&itag=137&sig=x")
    }

    #[test]
    fn replay_metadata_obeys_stream_identity_format_and_expiry() {
        let mut cache = ResolvedStreamCache::default();
        let mut kept = stream(&googlevideo(NOW + EXPIRY_MARGIN.as_secs() + 60), None);
        let page = "https://youtu.be/Tai4Dh1suDY";
        kept.youtube = youtube_access::YoutubeVideo::from_page(page, None, Some("First"));
        cache.insert(page, "best", kept, NOW);
        let watch = "https://www.youtube.com/watch?v=Tai4Dh1suDY";
        assert_eq!(
            cache
                .youtube_page(watch, "best", NOW + 59)
                .and_then(|page| page.description.as_deref()),
            Some("First")
        );
        assert!(cache.youtube_page(watch, "worst", NOW).is_none());
        assert!(cache.youtube_page(watch, "best", NOW + 60).is_none());
    }

    /// #1357: a page opened again from the cache keeps its hover storyboard.
    #[test]
    fn a_cached_stream_keeps_its_storyboard() {
        let mut cache = ResolvedStreamCache::default();
        let mut kept = stream(&googlevideo(NOW + 6 * 3600), None);
        let page = "https://youtu.be/Tai4Dh1suDY";
        let reply = serde_json::json!({ "storyboards": { "playerStoryboardSpecRenderer": {
            "spec": "https://i.ytimg.com/sb/Tai4Dh1suDY/storyboard3_L$L/$N.jpg?sqp=x|160#90#25#5#5#2000#M$M#rs$s"
        } } });
        kept.storyboard_timeline =
            crate::youtube_storyboard_timeline::StoryboardTimeline::from_player_reply(
                page,
                &reply,
                Some(50.0),
            )
            .map(std::sync::Arc::new);
        assert!(kept.storyboard_timeline.is_some());
        cache.insert(page, "best", kept.clone(), NOW);
        let again = cache
            .get(
                "https://www.youtube.com/watch?v=Tai4Dh1suDY",
                "best",
                NOW + 1,
            )
            .unwrap();
        assert_eq!(again.storyboard_timeline, kept.storyboard_timeline);
    }

    #[test]
    fn every_url_shape_of_one_youtube_video_shares_an_entry() {
        let mut cache = ResolvedStreamCache::default();
        let kept = stream(
            &googlevideo(NOW + 6 * 3600),
            Some(&googlevideo(NOW + 6 * 3600)),
        );
        cache.insert(
            "https://www.youtube.com/watch?v=Tai4Dh1suDY",
            "bestvideo+bestaudio/best",
            kept.clone(),
            NOW,
        );
        for shape in [
            "https://www.youtube.com/watch?v=Tai4Dh1suDY&pp=ygUFaGVsbG8%3D",
            "https://youtu.be/Tai4Dh1suDY?si=abc",
            "https://m.youtube.com/watch?v=Tai4Dh1suDY",
        ] {
            let hit = cache
                .get(shape, "bestvideo+bestaudio/best", NOW + 60)
                .unwrap_or_else(|| panic!("{shape} misses"));
            assert_eq!(hit.media_url, kept.media_url);
            assert_eq!(hit.original_url, shape, "the hit names the URL opened");
        }
        assert!(
            cache
                .get(
                    "https://www.youtube.com/watch?v=Tai4Dh1suDY",
                    "best",
                    NOW + 60
                )
                .is_none(),
            "another format selector is another entry"
        );
        assert!(
            cache
                .get(
                    "https://www.youtube.com/watch?v=aaaaaaaaaaa",
                    "bestvideo+bestaudio/best",
                    NOW + 60
                )
                .is_none()
        );
    }

    #[test]
    fn an_entry_ends_before_its_earliest_stream_address_expires() {
        let mut cache = ResolvedStreamCache::default();
        let url = "https://youtu.be/Tai4Dh1suDY";
        // The audio address expires first: the entry follows it.
        let early = NOW + 2 * 3600;
        cache.insert(
            url,
            "f",
            stream(&googlevideo(NOW + 6 * 3600), Some(&googlevideo(early))),
            NOW,
        );
        let last_usable = early - EXPIRY_MARGIN.as_secs() - 1;
        assert!(cache.get(url, "f", last_usable).is_some());
        assert!(cache.get(url, "f", last_usable + 1).is_none());
        assert!(cache.is_empty(), "the expired entry is dropped");
    }

    #[test]
    fn an_entry_never_outlives_the_ceiling_or_the_undated_lifetime() {
        let mut cache = ResolvedStreamCache::default();
        let url = "https://youtu.be/Tai4Dh1suDY";
        cache.insert(url, "f", stream(&googlevideo(NOW + 48 * 3600), None), NOW);
        let ceiling = NOW + MAX_ENTRY_LIFETIME.as_secs();
        assert!(cache.get(url, "f", ceiling - 1).is_some());
        assert!(cache.get(url, "f", ceiling).is_none());

        let page = "https://videos.example/watch/42";
        cache.insert(page, "f", stream("https://cdn.example/42.mp4", None), NOW);
        let undated = NOW + UNDATED_ENTRY_LIFETIME.as_secs();
        assert!(cache.get(page, "f", undated - 1).is_some());
        assert!(cache.get(page, "f", undated).is_none());
    }

    #[test]
    fn live_and_nearly_expired_streams_are_not_kept() {
        let mut cache = ResolvedStreamCache::default();
        let url = "https://youtu.be/Tai4Dh1suDY";
        let mut live = stream(&googlevideo(NOW + 6 * 3600), None);
        live.is_live = true;
        cache.insert(url, "f", live, NOW);
        assert!(cache.get(url, "f", NOW).is_none());

        cache.insert(url, "f", stream(&googlevideo(NOW + 60), None), NOW);
        assert!(cache.get(url, "f", NOW).is_none());
    }

    #[test]
    fn the_entry_used_longest_ago_goes_first_past_the_limit() {
        let mut cache = ResolvedStreamCache::default();
        let url = |index: usize| format!("https://videos.example/watch/{index}");
        // One second apart, so every entry has its own age.
        for index in 0..MAX_ENTRIES {
            cache.insert(
                &url(index),
                "f",
                stream("https://cdn.example/a.mp4", None),
                NOW + index as u64,
            );
        }
        let later = NOW + 100;
        // Touch the first so the second is now the oldest.
        assert!(cache.get(&url(0), "f", later).is_some());
        cache.insert(
            &url(MAX_ENTRIES),
            "f",
            stream("https://cdn.example/a.mp4", None),
            later + 1,
        );
        assert_eq!(cache.len(), MAX_ENTRIES);
        assert!(cache.get(&url(1), "f", later + 2).is_none());
        assert!(cache.get(&url(0), "f", later + 2).is_some());
        assert!(cache.get(&url(2), "f", later + 2).is_some());
    }

    #[test]
    fn a_manifest_address_expiry_in_the_path_is_read() {
        let manifest = stream(
            &format!(
                "https://manifest.googlevideo.example/api/manifest/hls_playlist/expire/{}/id/x/file/index.m3u8",
                NOW + 3600
            ),
            None,
        );
        assert_eq!(stream_expiry(&manifest), Some(NOW + 3600));
    }
}
