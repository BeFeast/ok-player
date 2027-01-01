//! A bounded guest player request for immediately usable YouTube VOD streams.
//! The extractor remains the source of complete metadata and the fallback.

use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::url_resolver::{ResolveControl, ResolvedUrlStream};
use crate::youtube_access::youtube_video_id;
use crate::youtube_open::host_matches_domain;

const ORIGIN: &str = "https://www.youtube.com";
const PLAYER_PATH: &str = "/youtubei/v1/player?prettyPrint=false";
const VISION_VERSION: &str = "1.02";
const VISION_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";
const WEB_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const MAX_BODY: usize = 4 * 1024 * 1024;
const VISITOR_AGE: Duration = Duration::from_secs(30 * 60);
/// Budget for the single guest request before leaving the open to the extractor.
const START_BUDGET: Duration = Duration::from_millis(2_500);

#[derive(Default)]
struct VisitorPool {
    visitor: Option<(String, Instant)>,
}

struct GuestInner {
    origin: String,
    agent: ureq::Agent,
    visitors: Mutex<VisitorPool>,
}

enum ProbeOutcome {
    Stream(Box<ResolvedUrlStream>),
    LoginRequired,
    Terminal,
    Transient,
}

/// A session's ephemeral guest identity pool and keep-alive HTTPS client.
pub struct GuestPlayer {
    inner: Arc<GuestInner>,
}

impl Default for GuestPlayer {
    fn default() -> Self {
        Self::with_origin(ORIGIN.to_owned())
    }
}

impl GuestPlayer {
    fn with_origin(origin: String) -> Self {
        Self {
            inner: Arc::new(GuestInner {
                origin,
                agent: ureq::Agent::new_with_config(
                    ureq::Agent::config_builder()
                        .timeout_global(Some(Duration::from_millis(1_200)))
                        .timeout_connect(Some(Duration::from_millis(800)))
                        .max_redirects(0)
                        .max_idle_connections(8)
                        .max_idle_connections_per_host(4)
                        .max_idle_age(Duration::from_secs(60))
                        .no_delay(true)
                        .build(),
                ),
                visitors: Mutex::default(),
            }),
        }
    }

    /// Return a direct audio/video pair with at most one guest identity check,
    /// or immediately leave the open to the standard extractor / sign-in path.
    /// Never rotates identities or continues after `LOGIN_REQUIRED`.
    pub fn resolve(&self, url: &str, control: &ResolveControl) -> Option<ResolvedUrlStream> {
        let visionos_replied = AtomicBool::new(false);
        self.resolve_recording_reply(url, control, &visionos_replied)
    }

    /// Like [`Self::resolve`], and sets `visionos_replied` to `true` only when
    /// the direct `visionos` endpoint returned a definitive `LOGIN_REQUIRED` for
    /// this request. A live or incomplete OK response still needs extraction.
    pub fn resolve_recording_reply(
        &self,
        url: &str,
        control: &ResolveControl,
        visionos_replied: &AtomicBool,
    ) -> Option<ResolvedUrlStream> {
        let id = youtube_video_id(url)?;
        let start = Instant::now();
        if control.is_cancelled() || start.elapsed() > START_BUDGET {
            return None;
        }
        let visitor = self.inner.single_visitor(&id, control)?;
        crate::open_trace::mark("guest identity ready");
        if control.is_cancelled() || start.elapsed() > START_BUDGET {
            return None;
        }
        match self.inner.probe_player(&id, &visitor, url, control) {
            ProbeOutcome::Stream(stream) => Some(*stream),
            ProbeOutcome::LoginRequired => {
                visionos_replied.store(true, Ordering::Release);
                self.inner.clear_visitor(&visitor);
                None
            }
            ProbeOutcome::Terminal | ProbeOutcome::Transient => None,
        }
    }

    /// Give Private and refusal recovery one fresh visitor and connection
    /// pool. A cancelled or refused request cannot modify the shared one.
    pub fn resolve_ephemeral(
        &self,
        url: &str,
        control: &ResolveControl,
        visionos_replied: &AtomicBool,
    ) -> Option<ResolvedUrlStream> {
        self.fresh()
            .resolve_recording_reply(url, control, visionos_replied)
    }

    /// The page of a video as a guest sees it. It comes too when the video itself is refused.
    pub(crate) fn watch_page(&self, id: &str) -> Option<String> {
        self.inner.watch_page(id, Duration::from_secs(15))
    }

    /// Without the guest and the connections of this one.
    pub(crate) fn fresh(&self) -> Self {
        Self::with_origin(self.inner.origin.clone())
    }

    /// The guest that YouTube made up for a page.
    pub(crate) fn guest_of(page: &str) -> Option<String> {
        visitor_data(page)
    }

    /// Another guest, from the small bootstrap.
    pub(crate) fn new_guest(&self) -> Option<String> {
        self.inner.service_worker_visitor()
    }

    /// The sound that playback would take, for one guest.
    pub(crate) fn sound(
        &self,
        id: &str,
        url: &str,
        guest: &str,
    ) -> Option<crate::youtube_audio::Sound> {
        let control = ResolveControl::new();
        let ProbeOutcome::Stream(stream) = self.inner.probe_player(id, guest, url, &control) else {
            return None;
        };
        Some(crate::youtube_audio::Sound {
            url: stream.audio_url?,
            length: stream.audio_content_length?,
            extension: stream.audio_ext?,
            agent: stream.user_agent?,
            trusts: |url| direct_url(url, "googlevideo.com").is_some(),
        })
    }

    /// Pre-fetch one guest identity and keep-alive HTTPS session ahead of the
    /// first open, so that open costs one player request instead of two.
    pub fn warm(&self) {
        let _ = self.inner.single_visitor("", &ResolveControl::new());
    }
}

impl GuestInner {
    fn clear_visitor(&self, visitor: &str) {
        let mut pool = self.visitors.lock().unwrap_or_else(PoisonError::into_inner);
        if pool
            .visitor
            .as_ref()
            .is_some_and(|(value, _)| value == visitor)
        {
            pool.visitor = None;
        }
    }

    fn store_visitor(&self, visitor: &str, control: &ResolveControl) -> bool {
        let mut pool = self.visitors.lock().unwrap_or_else(PoisonError::into_inner);
        if control.is_cancelled() {
            return false;
        }
        pool.visitor = Some((visitor.to_owned(), Instant::now()));
        true
    }

    fn single_visitor(&self, id: &str, control: &ResolveControl) -> Option<String> {
        {
            let mut pool = self.visitors.lock().unwrap_or_else(PoisonError::into_inner);
            if control.is_cancelled() {
                return None;
            }
            if let Some((visitor, ts)) = &pool.visitor {
                if ts.elapsed() < VISITOR_AGE {
                    return Some(visitor.clone());
                }
                pool.visitor = None;
            }
        }
        // A cancelled dialog may still have a bootstrap response in flight.
        // Recheck before sending the video id or retaining a late identity.
        let value = match self.service_worker_visitor() {
            Some(value) => value,
            None if !control.is_cancelled() => self.watch_page_visitor(id)?,
            None => return None,
        };
        self.store_visitor(&value, control).then_some(value)
    }

    fn probe_player(
        &self,
        id: &str,
        visitor: &str,
        original_url: &str,
        control: &ResolveControl,
    ) -> ProbeOutcome {
        if control.is_cancelled() {
            return ProbeOutcome::Transient;
        }
        let Some(reply) = self.player(id, visitor) else {
            return ProbeOutcome::Transient;
        };
        if control.is_cancelled() {
            return ProbeOutcome::Transient;
        }
        let status = reply
            .pointer("/playabilityStatus/status")
            .and_then(Value::as_str)
            .unwrap_or("?");
        crate::open_trace::mark(&format!("guest player reply {status}"));
        match status {
            "OK" => {
                if !self.store_visitor(visitor, control) {
                    return ProbeOutcome::Transient;
                }
                match parse_player_reply(&reply, id, original_url) {
                    Some(stream) => ProbeOutcome::Stream(Box::new(stream)),
                    None => ProbeOutcome::Terminal,
                }
            }
            "LOGIN_REQUIRED" => ProbeOutcome::LoginRequired,
            _ => ProbeOutcome::Terminal,
        }
    }

    fn player(&self, id: &str, visitor: &str) -> Option<Value> {
        let body = json!({
            "videoId": id,
            "context": { "client": {
                "clientName": "VISIONOS", "clientVersion": VISION_VERSION,
                "deviceMake": "Apple", "deviceModel": "RealityDevice17,1",
                "osName": "visionOS", "osVersion": "26.5.23O471",
                "userAgent": VISION_AGENT, "hl": "en", "timeZone": "UTC", "utcOffsetMinutes": 0
            } },
            "playbackContext": { "contentPlaybackContext": { "html5Preference": "HTML5_PREF_WANTS" } },
            "contentCheckOk": true, "racyCheckOk": true
        });
        let response = self
            .agent
            .post(format!("{}{PLAYER_PATH}", self.origin))
            .header("Origin", &self.origin)
            .header("User-Agent", VISION_AGENT)
            .header("Content-Type", "application/json")
            .header("X-YouTube-Client-Name", "101")
            .header("X-YouTube-Client-Version", VISION_VERSION)
            .header("X-Goog-Visitor-Id", visitor)
            .send(body.to_string().as_bytes())
            .ok()?;
        serde_json::from_slice(&read_body(response.into_body())?).ok()
    }

    /// The small service-worker bootstrap (about 3 KB) carries a fresh guest
    /// identity; the watch page carries the same one in about 1.5 MB.
    fn service_worker_visitor(&self) -> Option<String> {
        let response = self
            .agent
            .get(format!("{}/sw.js_data", self.origin))
            .header("User-Agent", WEB_AGENT)
            .call()
            .ok()?;
        sw_visitor_data(std::str::from_utf8(&read_body(response.into_body())?).ok()?)
    }

    fn watch_page_visitor(&self, id: &str) -> Option<String> {
        visitor_data(&self.watch_page(id, Duration::from_millis(1_200))?)
    }

    fn watch_page(&self, id: &str, limit: Duration) -> Option<String> {
        if !is_plain_id(id) {
            return None;
        }
        let response = self
            .agent
            .get(format!(
                "{}/watch?v={id}&bpctr=9999999999&has_verified=1",
                self.origin
            ))
            .header("User-Agent", WEB_AGENT)
            .header("Accept-Language", "en-us,en;q=0.5")
            .header("Cookie", "PREF=hl=en&tz=UTC; SOCS=CAI")
            .config()
            .timeout_global(Some(limit))
            .build()
            .call()
            .ok()?;
        String::from_utf8(read_body(response.into_body())?).ok()
    }
}

fn is_plain_id(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// The guest identity of `sw.js_data`: a `)]}'`-guarded JSON array whose
/// first record holds it at index 13.
fn sw_visitor_data(body: &str) -> Option<String> {
    let json = body.strip_prefix(")]}'").unwrap_or(body);
    let data: Value = serde_json::from_str(json.trim_start()).ok()?;
    let visitor = data.pointer("/0/2/0/0/13")?.as_str()?;
    is_header_safe(visitor).then(|| visitor.to_owned())
}

fn is_header_safe(visitor: &str) -> bool {
    !visitor.is_empty()
        && visitor.len() < 1024
        && visitor
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'%' | b'='))
}

fn read_body(body: ureq::Body) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    body.into_reader()
        .take((MAX_BODY + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() <= MAX_BODY).then_some(bytes)
}

fn visitor_data(page: &str) -> Option<String> {
    ["\"VISITOR_DATA\"", "\"visitorData\""]
        .into_iter()
        .find_map(|field| {
            page.split(field).skip(1).take(8).find_map(|tail| {
                let value = tail.trim_start().strip_prefix(':')?.trim_start();
                let visitor = serde_json::Deserializer::from_str(value)
                    .into_iter::<String>()
                    .next()?
                    .ok()?;
                is_header_safe(&visitor).then_some(visitor)
            })
        })
}

fn parse_player_reply(reply: &Value, id: &str, original: &str) -> Option<ResolvedUrlStream> {
    let details = reply.get("videoDetails")?;
    if reply.pointer("/playabilityStatus/status")?.as_str()? != "OK"
        || details.get("videoId")?.as_str()? != id
        || details.get("isLiveContent").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    let formats = reply
        .pointer("/streamingData/adaptiveFormats")?
        .as_array()?;
    let resolution = crate::youtube_access::player_video_resolution;
    let best_reported = formats
        .iter()
        .filter(|format| {
            format["mimeType"]
                .as_str()
                .is_some_and(|mime| mime.starts_with("video/"))
        })
        .filter_map(resolution)
        .filter(|tier| *tier <= 1080)
        .max()?;
    let candidates = formats.iter().filter_map(|format| {
        if format.get("drmFamilies").is_some() || format.get("targetDurationSec").is_some() {
            return None;
        }
        let mime = format.get("mimeType")?.as_str()?;
        let url = direct_url(format.get("url")?.as_str()?, "googlevideo.com")?;
        let (path, query) = url.split_once('?')?;
        if !path.ends_with("/videoplayback") || query.split('&').any(|arg| arg.starts_with("n=")) {
            return None;
        }
        Some((format, mime, url))
    });
    let (video_fmt, video_mime, video) = candidates
        .clone()
        .filter(|(format, mime, _)| {
            matches!(mime.split(';').next(), Some("video/mp4" | "video/webm"))
                && resolution(format) == Some(best_reported)
        })
        .max_by_key(|(format, mime, _)| {
            (
                resolution(format),
                format["fps"].as_u64(),
                is_hdr_format(format),
                matches!(format["itag"].as_u64(), Some(137 | 248 | 299 | 303 | 399)),
                video_codec_tier(format, mime),
                format["bitrate"].as_u64(),
            )
        })?;
    let av1 = candidates
        .clone()
        .filter(|(format, mime, _)| is_av1_beside((video_fmt, video_mime), (format, mime)))
        .max_by_key(|(format, _, _)| format["bitrate"].as_u64())
        .map(|(format, mime, url)| crate::url_resolver::Av1Video {
            media_url: url.to_owned(),
            content_length: parse_content_length(format),
            ext: mime_container_ext(mime),
        });
    let requires_original = crate::youtube_access::direct_audio_requires_original(formats);
    let (audio_fmt, audio_mime, audio) = candidates
        .filter(|(format, mime, _)| {
            matches!(mime.split(';').next(), Some("audio/mp4" | "audio/webm"))
                && crate::youtube_access::direct_audio_rank(format)
                    .is_some_and(|rank| rank == 1 || !requires_original)
        })
        .max_by_key(|(format, _, _)| {
            (
                crate::youtube_access::direct_audio_rank(format),
                matches!(format["itag"].as_u64(), Some(140 | 251)),
                format["bitrate"].as_u64(),
            )
        })?;
    let thumbnail_url = details
        .pointer("/thumbnail/thumbnails")
        .and_then(Value::as_array)
        .and_then(|thumbnails| {
            thumbnails.iter().rev().find_map(|image| {
                direct_url(image.get("url")?.as_str()?, "ytimg.com").map(str::to_owned)
            })
        });
    let resolved = ResolvedUrlStream {
        original_url: original.to_owned(),
        media_url: video.to_owned(),
        audio_url: Some(audio.to_owned()),
        title: details
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_owned),
        youtube: crate::youtube_access::YoutubeVideo::from_page(
            original,
            Some(id),
            details.get("shortDescription").and_then(Value::as_str),
        )
        .map(|video| video.with_details(page_details_from_player_reply(reply))),
        web_page: None,
        duration: details
            .get("lengthSeconds")
            .and_then(Value::as_str)
            .and_then(|value| value.parse().ok()),
        is_live: false,
        user_agent: Some(VISION_AGENT.to_owned()),
        referrer: None,
        chapters: Vec::new(),
        storyboard: None,
        storyboard_timeline:
            crate::youtube_storyboard_timeline::StoryboardTimeline::from_player_reply(
                original,
                reply,
                details
                    .get("lengthSeconds")
                    .and_then(Value::as_str)
                    .and_then(|value| value.parse().ok()),
            )
            .map(std::sync::Arc::new),
        thumbnail_url,
        media_content_length: parse_content_length(video_fmt),
        audio_content_length: parse_content_length(audio_fmt),
        media_ext: mime_container_ext(
            video_fmt
                .get("mimeType")
                .and_then(Value::as_str)
                .unwrap_or(""),
        ),
        audio_ext: mime_container_ext(audio_mime),
        video_height: video_fmt
            .get("height")
            .and_then(Value::as_u64)
            .filter(|height| *height > 0),
        video_width: video_fmt
            .get("width")
            .and_then(Value::as_u64)
            .filter(|width| *width > 0),
        av1,
    };
    crate::youtube_captions::remember_player_reply(original, reply);
    // This reply never names the chapters.
    crate::page_facts::remember_stream(&resolved, false);
    Some(resolved)
}

pub(crate) fn parse_content_length(format: &Value) -> Option<u64> {
    format
        .get("contentLength")
        .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
        .filter(|len| *len > 0)
}

pub(crate) fn mime_container_ext(mime: &str) -> Option<String> {
    match mime.split(';').next()?.trim() {
        "video/mp4" => Some("mp4".to_owned()),
        "video/webm" => Some("webm".to_owned()),
        "audio/mp4" => Some("m4a".to_owned()),
        "audio/webm" => Some("webm".to_owned()),
        _ => None,
    }
}

pub(crate) fn is_hdr_format(format: &Value) -> bool {
    format
        .pointer("/colorInfo/transferCharacteristics")
        .and_then(Value::as_str)
        .is_some_and(|t| {
            t.contains("SMPTE2084")
                || t.contains("ARIB_STD_B67")
                || t.contains("PQ")
                || t.contains("HLG")
        })
}

pub(crate) fn video_codec_tier(format: &Value, mime: &str) -> u8 {
    let codecs = mime
        .split(';')
        .find_map(|part| part.trim().strip_prefix("codecs="))
        .unwrap_or("")
        .trim_matches('"')
        .to_ascii_lowercase();
    if codecs.contains("avc1") {
        return 3;
    }
    if codecs.contains("vp9") || codecs.contains("vp09") {
        return 2;
    }
    if codecs.contains("av01") {
        return 1;
    }
    match format["itag"].as_u64() {
        Some(137 | 299 | 136 | 298 | 135 | 134 | 133 | 160) => 3,
        Some(248 | 303 | 247 | 302 | 244 | 243 | 242 | 278 | 308 | 315) => 2,
        Some(394..=401) => 1,
        _ => 0,
    }
}

/// Whether `other` shows the picture of the H.264 track `chosen` in AV1.
pub(crate) fn is_av1_beside(chosen: (&Value, &str), other: (&Value, &str)) -> bool {
    let picture = |format: &Value| {
        (
            format["height"].as_u64(),
            format["fps"].as_u64(),
            is_hdr_format(format),
        )
    };
    video_codec_tier(chosen.0, chosen.1) == 3
        && video_codec_tier(other.0, other.1) == 1
        && picture(chosen.0) == picture(other.0)
}

pub(crate) fn direct_url<'a>(url: &'a str, domain: &str) -> Option<&'a str> {
    let rest = url.strip_prefix("https://")?;
    let (host, _) = rest.split_once('/')?;
    (host_matches_domain(host, domain)
        && host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
        && url
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'\\' | b'#')))
    .then_some(url)
}

/// The player reply's `videoDetails` and optional `microformat` facts the watch
/// page shows (#1328, #1407). Like count is not part of the player reply; the
/// full extractor supplies it when it finishes.
pub(crate) fn page_details_from_player_reply(
    reply: &Value,
) -> crate::youtube_access::YoutubeVideoDetails {
    let details = reply.get("videoDetails");
    let microformat = reply.pointer("/microformat/playerMicroformatRenderer");
    let published = microformat
        .and_then(|mf| {
            mf.get("publishDate")
                .or_else(|| mf.get("uploadDate"))
                .and_then(Value::as_str)
        })
        .map(|raw| {
            let trimmed = raw.trim();
            trimmed
                .split_once('T')
                .map_or(trimmed, |(date, _)| date)
                .to_owned()
        });
    let categories = microformat
        .and_then(|mf| mf.get("category").and_then(Value::as_str))
        .map(|cat| vec![cat.to_owned()])
        .unwrap_or_default();
    crate::youtube_access::YoutubeVideoDetails {
        channel: details
            .and_then(|d| d.get("author"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        channel_url: details
            .and_then(|d| d.get("channelId"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        published,
        view_count: details.and_then(|d| d.get("viewCount")).and_then(|count| {
            count
                .as_u64()
                .or_else(|| count.as_str().and_then(|text| text.parse().ok()))
        }),
        like_count: None,
        categories,
        tags: details
            .and_then(|d| d.get("keywords"))
            .and_then(Value::as_array)
            .map(|words| {
                words
                    .iter()
                    .filter_map(|word| word.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    #[test]
    fn guest_identity_is_read_from_json_and_fits_an_http_header() {
        assert_eq!(
            visitor_data(r#"<script>ytcfg.set({"VISITOR_DATA":"CgtGuest%3D"})</script>"#)
                .as_deref(),
            Some("CgtGuest%3D"),
        );
        assert!(visitor_data(r#"{"visitorData":"invalid\nheader"}"#).is_none());
    }

    #[test]
    fn service_worker_bootstrap_yields_the_guest_identity() {
        let body = r#")]}'
[["yt.sw.adr",null,[[["en","IL",null,"203.0.113.1",null,null,null,null,null,null,null,"","","CgtGuest%3D"]]]]]"#;
        assert_eq!(sw_visitor_data(body).as_deref(), Some("CgtGuest%3D"));
        assert!(sw_visitor_data(r#")]}'
[["yt.sw.adr",null,[[["en","IL",null,null,null,null,null,null,null,null,null,"","","bad value"]]]]]"#).is_none());
        assert!(sw_visitor_data("not json").is_none());
    }

    #[test]
    fn cancelling_guest_identity_lookup_stops_fallback_and_discards_late_visitors() {
        use std::io::{BufRead, BufReader, ErrorKind, Write};
        use std::net::TcpListener;

        let valid = r#"[["yt.sw.adr",null,[[["en","IL",null,"203.0.113.1",null,null,null,null,null,null,null,"","","vis_late"]]]]]"#;
        assert_eq!(sw_visitor_data(valid).as_deref(), Some("vis_late"));
        // Cancel before releasing an empty bootstrap, a valid bootstrap, or
        // the watch page already requested after an empty bootstrap.
        for (bootstrap, cancel_on_watch) in [("[]", false), (valid, false), ("[]", true)] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let guest =
                GuestPlayer::with_origin(format!("http://{}", listener.local_addr().unwrap()));
            let control = ResolveControl::new();
            let mut requests = 0;
            thread::scope(|scope| {
                let lookup =
                    scope.spawn(|| guest.resolve("https://youtu.be/fixture0001", &control));
                while !lookup.is_finished() {
                    let (socket, _) = match listener.accept() {
                        Ok(connection) => connection,
                        Err(e) if e.kind() == ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(1));
                            continue;
                        }
                        Err(e) => panic!("loopback accept: {e}"),
                    };
                    socket.set_nonblocking(false).unwrap();
                    socket
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let mut reader = BufReader::new(socket);
                    let mut headers = String::new();
                    while !headers.ends_with("\r\n\r\n") {
                        assert_ne!(reader.read_line(&mut headers).unwrap(), 0);
                    }
                    requests += 1;
                    let body = if requests == 1 {
                        assert!(headers.starts_with("GET /sw.js_data "));
                        bootstrap
                    } else {
                        assert!(headers.starts_with("GET /watch?v=fixture0001&"));
                        r#"{"VISITOR_DATA":"vis_watch"}"#
                    };
                    if !cancel_on_watch || requests == 2 {
                        control.cancel();
                    }
                    write!(
                        reader.get_mut(),
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .unwrap();
                }
                assert!(lookup.join().unwrap().is_none());
            });
            assert!(control.is_cancelled());
            assert_eq!(requests, if cancel_on_watch { 2 } else { 1 });
            assert!(guest.inner.visitors.lock().unwrap().visitor.is_none());
        }
    }

    #[test]
    fn guest_reply_requires_a_matching_vod_with_plain_https_video_and_audio() {
        let id = "fixture0001";
        let url = "https://www.youtube.com/watch?v=fixture0001";
        let video = "https://v1.googlevideo.com/videoplayback?itag=399";
        let audio = "https://v2.googlevideo.com/videoplayback?itag=251";
        let mut response = json!({
            "playabilityStatus": { "status": "OK" },
            "videoDetails": { "videoId": id, "title": "Fixture", "lengthSeconds": "60",
                              "shortDescription": "Guest description", "author": "Fixture Channel",
                              "channelId": "UCaaaaaaaaaaaaaaaaaaaaaa",
                              "viewCount": "1234567", "keywords": ["first", "second"] },
            "streamingData": { "adaptiveFormats": [
                { "mimeType": "video/mp4", "url": video, "height": 1080, "itag": 399 },
                { "mimeType": "video/mp4", "url": "https://v1.googlevideo.com/videoplayback?n=challenge", "height": 1080, "fps": 60 },
                { "mimeType": "video/mp4", "url": "https://bad.example/videoplayback?itag=137", "height": 1080, "fps": 60 },
                { "mimeType": "audio/webm", "url": audio, "itag": 251 }
            ] }
        });
        let stream = parse_player_reply(&response, id, url).unwrap();
        assert_eq!(stream.media_url, video);
        assert_eq!(stream.audio_url.as_deref(), Some(audio));
        assert_eq!(stream.duration, Some(60.0));
        let page = stream.youtube.unwrap();
        assert_eq!(page.description.as_deref(), Some("Guest description"));
        assert_eq!(page.details.channel.as_deref(), Some("Fixture Channel"));
        assert_eq!(
            page.details.channel_url.as_deref(),
            Some("https://www.youtube.com/channel/UCaaaaaaaaaaaaaaaaaaaaaa")
        );
        assert_eq!(page.details.view_count, Some(1_234_567));
        assert_eq!(page.details.tags, ["first", "second"]);
        assert_eq!(page.details.published, None);
        assert!(parse_player_reply(&response, "wrong", url).is_none());
        response["streamingData"]["adaptiveFormats"][3]["drmFamilies"] = json!(["DRM"]);
        assert!(parse_player_reply(&response, id, url).is_none());
    }

    #[test]
    fn youtube_audio_policy_guest_prefers_original_to_localized_default_dub() {
        let id = "fixture0001";
        let page = "https://youtu.be/fixture0001";
        let original = "https://v1.googlevideo.com/videoplayback?itag=140";
        let dub = "https://v1.googlevideo.com/videoplayback?itag=251";
        let mut response = json!({
            "playabilityStatus": { "status": "OK" },
            "videoDetails": { "videoId": id, "lengthSeconds": "60" },
            "streamingData": { "adaptiveFormats": [
                { "mimeType": "video/mp4", "url": "https://v1.googlevideo.com/videoplayback?itag=135", "height": 480 },
                { "mimeType": "video/mp4", "url": "https://v1.googlevideo.com/videoplayback?itag=137", "height": 1080 },
                { "mimeType": "audio/mp4", "url": original, "itag": 140,
                  "audioTrack": { "id": "en.4", "audioIsDefault": false, "displayName": "English (Original)" } },
                { "mimeType": "audio/webm", "url": dub, "itag": 251,
                  "audioTrack": { "id": "ru.3", "audioIsDefault": true, "displayName": "Russian" } }
            ] }
        });

        let stream = parse_player_reply(&response, id, page).unwrap();
        assert_eq!(stream.video_height, Some(1080));
        assert_eq!(stream.audio_url.as_deref(), Some(original));
        response["streamingData"]["adaptiveFormats"][2]["url"] = Value::Null;
        assert!(parse_player_reply(&response, id, page).is_none());
        response["streamingData"]["adaptiveFormats"]
            .as_array_mut()
            .unwrap()
            .remove(2);
        assert!(parse_player_reply(&response, id, page).is_none());
    }

    #[test]
    fn youtube_fast_start_keeps_the_best_available_resolution() {
        let id = "fixture0001";
        let page = "https://youtu.be/fixture0001";
        let video = "https://v1.googlevideo.com/videoplayback?itag=136";
        for (width, height) in [(1280, 720), (1920, 804), (1080, 1920)] {
            let response = json!({
                "playabilityStatus": {"status": "OK"},
                "videoDetails": {"videoId": id, "lengthSeconds": "30"},
                "streamingData": {"adaptiveFormats": [
                    {"mimeType": "video/mp4", "url": video, "width": width, "height": height},
                    {"mimeType": "video/mp4", "url": "https://v1.googlevideo.com/videoplayback?itag=135",
                     "width": 854, "height": 480},
                    {"mimeType": "audio/mp4", "url": "https://v1.googlevideo.com/videoplayback?itag=140"}
                ]}
            });
            let stream = parse_player_reply(&response, id, page).unwrap();
            assert_eq!(stream.video_height, Some(height));
            assert_eq!(stream.media_url, video);
        }
    }

    /// #1357: a direct guest start carries the page's storyboard for timeline
    /// hover previews instead of leaving every YouTube stream time-only.
    #[test]
    fn guest_reply_keeps_the_validated_storyboard_for_hover_previews() {
        let id = "fixture0001";
        let url = "https://www.youtube.com/watch?v=fixture0001";
        let base = "https://i.ytimg.com/sb/fixture0001/storyboard3_L$L/$N.jpg?sqp=fixture";
        let mut response = json!({
            "playabilityStatus": { "status": "OK" },
            "videoDetails": { "videoId": id, "title": "Fixture", "lengthSeconds": "60" },
            "streamingData": { "adaptiveFormats": [
                { "mimeType": "video/mp4", "url": "https://v1.googlevideo.com/videoplayback?itag=137", "height": 1080 },
                { "mimeType": "audio/webm", "url": "https://v2.googlevideo.com/videoplayback?itag=251" }
            ] },
            "storyboards": { "playerStoryboardSpecRenderer": {
                "spec": format!("{base}|48#27#100#10#10#0#default#rs$a0|160#90#30#5#5#2000#M$M#rs$a1")
            } }
        });
        let stream = parse_player_reply(&response, id, url).unwrap();
        let timeline = stream.storyboard_timeline.expect("hover storyboard");
        assert_eq!(timeline.cell_size(), (160, 90));
        assert_eq!(timeline.cell_start(5.5), Some(4.0));
        assert!(
            stream.storyboard.is_none(),
            "no chapters, no chapter frames"
        );

        // A spec on another host never reaches the worker; playback is unaffected.
        response["storyboards"]["playerStoryboardSpecRenderer"]["spec"] =
            json!("https://evil.example/sb/fixture0001/L$L/$N.jpg?x|160#90#30#5#5#2000#M$M#rs$x");
        let stream = parse_player_reply(&response, id, url).unwrap();
        assert!(stream.storyboard_timeline.is_none());
        assert_eq!(stream.duration, Some(60.0));
    }

    #[test]
    fn guest_prefers_hardware_h264_over_av1_at_same_resolution_and_fps() {
        let id = "fixture0002";
        let url = "https://www.youtube.com/watch?v=fixture0002";
        let h264 = "https://v1.googlevideo.com/videoplayback?itag=299";
        let vp9 = "https://v1.googlevideo.com/videoplayback?itag=303";
        let av1 = "https://v1.googlevideo.com/videoplayback?itag=399";
        let audio = "https://v2.googlevideo.com/videoplayback?itag=251";
        let response = json!({
            "playabilityStatus": { "status": "OK" },
            "videoDetails": { "videoId": id, "title": "1080p60", "lengthSeconds": "634" },
            "streamingData": { "adaptiveFormats": [
                { "mimeType": "video/mp4; codecs=\"av01.0.09M.08\"", "url": av1, "height": 1080, "fps": 60, "itag": 399, "bitrate": 3356214, "contentLength": "135906768" },
                { "mimeType": "video/webm; codecs=\"vp9\"", "url": vp9, "height": 1080, "fps": 60, "itag": 303, "bitrate": 5117752, "contentLength": "260930709" },
                { "mimeType": "video/mp4; codecs=\"avc1.64002A\"", "url": h264, "height": 1080, "fps": 60, "itag": 299, "bitrate": 6731967, "contentLength": "282209171" },
                { "mimeType": "audio/webm; codecs=\"opus\"", "url": audio, "itag": 251, "bitrate": 144327, "contentLength": "10267329" }
            ] }
        });
        let stream = parse_player_reply(&response, id, url).unwrap();
        assert_eq!(stream.media_url, h264);
        assert_eq!(stream.media_content_length, Some(282_209_171));
        assert_eq!(stream.audio_content_length, Some(10_267_329));
        assert_eq!(stream.media_ext.as_deref(), Some("mp4"));
        assert_eq!(stream.audio_ext.as_deref(), Some("webm"));
        // The AV1 track of the same picture is there for the viewer to choose, with this sound.
        let mut chosen = stream.clone();
        assert!(chosen.choose_av1());
        assert_eq!(chosen.media_url, av1);
        assert_eq!(chosen.media_content_length, Some(135_906_768));
        assert_eq!(chosen.audio_url, stream.audio_url);
        assert!(!chosen.choose_av1());
        for (field, value) in [
            ("height", json!(720)),
            ("fps", json!(30)),
            (
                "colorInfo",
                json!({"transferCharacteristics": "COLOR_TRANSFER_CHARACTERISTICS_SMPTE2084"}),
            ),
        ] {
            let mut other = response.clone();
            other["streamingData"]["adaptiveFormats"][0][field] = value;
            let stream = parse_player_reply(&other, id, url).unwrap();
            assert_eq!(stream.av1, None, "another {field} is another picture");
        }

        // Never downgrade 1080p60 AV1 to 720p60 H.264!
        let h264_720 = "https://v1.googlevideo.com/videoplayback?itag=298";
        let no_downgrade = json!({
            "playabilityStatus": { "status": "OK" },
            "videoDetails": { "videoId": id, "title": "1080p60", "lengthSeconds": "634" },
            "streamingData": { "adaptiveFormats": [
                { "mimeType": "video/mp4; codecs=\"av01.0.09M.08\"", "url": av1, "height": 1080, "fps": 60, "itag": 399, "bitrate": 3356214 },
                { "mimeType": "video/mp4; codecs=\"avc1.4D4020\"", "url": h264_720, "height": 720, "fps": 60, "itag": 298, "bitrate": 3489032 },
                { "mimeType": "audio/webm; codecs=\"opus\"", "url": audio, "itag": 251, "bitrate": 144327 }
            ] }
        });
        let stream2 = parse_player_reply(&no_downgrade, id, url).unwrap();
        assert_eq!(stream2.media_url, av1);
        assert_eq!(stream2.av1, None, "it plays already");
    }

    #[test]
    fn guest_login_required_terminates_immediately_without_identity_rotation() {
        check_guest_refusal(false);
    }

    #[test]
    fn ephemeral_resolve_stops_on_login_required_without_rotating_or_touching_cache() {
        check_guest_refusal(true);
    }

    fn check_guest_refusal(ephemeral: bool) {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicBool, AtomicUsize};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let sw_calls = Arc::new(AtomicUsize::new(0));
        let player_calls = Arc::new(AtomicUsize::new(0));

        let stop_srv = Arc::clone(&stop);
        let sw_srv = Arc::clone(&sw_calls);
        let player_srv = Arc::clone(&player_calls);

        thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            while !stop_srv.load(Ordering::Acquire) {
                let Ok((mut conn, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let sw_c = Arc::clone(&sw_srv);
                let player_c = Arc::clone(&player_srv);
                thread::spawn(move || {
                    // Accepted sockets can inherit O_NONBLOCK on macOS. A request
                    // may arrive after accept, so wait for it with a finite limit.
                    conn.set_nonblocking(false).unwrap();
                    conn.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                    let mut reader = BufReader::new(conn.try_clone().unwrap());
                    let mut req_line = String::new();
                    if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
                        return;
                    }
                    let mut content_len = 0usize;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            break;
                        }
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            break;
                        }
                        if let Some((k, v)) = trimmed.split_once(':')
                            && k.eq_ignore_ascii_case("Content-Length")
                        {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                    if content_len > 0 {
                        let mut body = vec![0u8; content_len];
                        let _ = std::io::Read::read_exact(&mut reader, &mut body);
                    }
                    let resp_body = if req_line.starts_with("GET /sw.js_data") {
                        let n = sw_c.fetch_add(1, Ordering::AcqRel);
                        format!(
                            ")]}}'\n[[\"yt.sw.adr\",null,[[[\"en\",\"IL\",null,\"203.0.113.1\",null,null,null,null,null,null,null,\"\",\"\",\"vis_{n}\"]]]]]"
                        )
                    } else if req_line.starts_with("POST /youtubei/v1/player") {
                        player_c.fetch_add(1, Ordering::AcqRel);
                        r#"{"playabilityStatus":{"status":"LOGIN_REQUIRED"}}"#.to_owned()
                    } else {
                        String::new()
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        resp_body.len(),
                        resp_body
                    );
                    let _ = conn.write_all(resp.as_bytes());
                });
            }
        });

        let guest = GuestPlayer::with_origin(format!("http://{addr}"));
        guest.warm();
        assert_eq!(sw_calls.load(Ordering::Acquire), 1);

        let control = ResolveControl::new();
        let url = "https://www.youtube.com/watch?v=fixture0003";
        let visionos_replied = AtomicBool::new(false);
        let result = if ephemeral {
            guest.resolve_ephemeral(url, &control, &visionos_replied)
        } else {
            guest.resolve_recording_reply(url, &control, &visionos_replied)
        };
        assert!(
            result.is_none(),
            "LOGIN_REQUIRED must exit guest path without retrying"
        );
        assert!(
            visionos_replied.load(Ordering::Acquire),
            "completed LOGIN_REQUIRED reply must record executed visionos check"
        );
        assert_eq!(
            player_calls.load(Ordering::Acquire),
            1,
            "must never retry player with another identity after LOGIN_REQUIRED"
        );
        assert_eq!(
            sw_calls.load(Ordering::Acquire),
            if ephemeral { 2 } else { 1 },
            "must never fetch a replacement guest identity after LOGIN_REQUIRED"
        );
        if ephemeral {
            let pool = guest.inner.visitors.lock().unwrap();
            assert_eq!(pool.visitor.as_ref().unwrap().0, "vis_0");
        }

        let cancelled = ResolveControl::new();
        cancelled.cancel();
        let cancelled_replied = AtomicBool::new(false);
        assert!(
            guest
                .resolve_recording_reply(url, &cancelled, &cancelled_replied)
                .is_none()
        );
        assert!(
            !cancelled_replied.load(Ordering::Acquire),
            "cancelled probe must never claim visionos ran"
        );

        let broken_guest = GuestPlayer::with_origin("http://127.0.0.1:9".to_owned());
        let failed_replied = AtomicBool::new(false);
        assert!(
            broken_guest
                .resolve_recording_reply(url, &control, &failed_replied)
                .is_none()
        );
        assert!(
            !failed_replied.load(Ordering::Acquire),
            "unreachable host must never claim visionos ran"
        );

        stop.store(true, Ordering::Release);
    }

    #[test]
    fn guest_terminal_status_stops_immediately() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        use std::sync::atomic::AtomicUsize;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let player_calls = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let player_srv = Arc::clone(&player_calls);
        let stop_srv = Arc::clone(&stop);

        thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            while !stop_srv.load(Ordering::Acquire) {
                let Ok((mut conn, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let player_c = Arc::clone(&player_srv);
                thread::spawn(move || {
                    // Accepted sockets can inherit O_NONBLOCK on macOS. A request
                    // may arrive after accept, so wait for it with a finite limit.
                    conn.set_nonblocking(false).unwrap();
                    conn.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                    let mut reader = BufReader::new(conn.try_clone().unwrap());
                    let mut req_line = String::new();
                    if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
                        return;
                    }
                    let mut content_len = 0usize;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            break;
                        }
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            break;
                        }
                        if let Some((k, v)) = trimmed.split_once(':')
                            && k.eq_ignore_ascii_case("Content-Length")
                        {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                    if content_len > 0 {
                        let mut body = vec![0u8; content_len];
                        let _ = std::io::Read::read_exact(&mut reader, &mut body);
                    }
                    let body = if req_line.starts_with("GET /sw.js_data") {
                        r#")]}'
[["yt.sw.adr",null,[[["en","IL",null,"203.0.113.1",null,null,null,null,null,null,null,"","","vis_term"]]]]]"#
                    } else if req_line.starts_with("POST /youtubei/v1/player") {
                        player_c.fetch_add(1, Ordering::AcqRel);
                        r#"{"playabilityStatus":{"status":"UNPLAYABLE"}}"#
                    } else {
                        return;
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = conn.write_all(resp.as_bytes());
                });
            }
        });

        let guest = GuestPlayer::with_origin(format!("http://{addr}"));
        let control = ResolveControl::new();
        assert!(
            guest
                .resolve("https://www.youtube.com/watch?v=fixture0004", &control)
                .is_none()
        );
        assert_eq!(
            player_calls.load(Ordering::Acquire),
            1,
            "terminal UNPLAYABLE must stop after single request"
        );
        stop.store(true, Ordering::Release);
    }

    /// The guest of the video that plays stays its guest while its sound is fetched for Scribe.
    #[test]
    fn a_download_neither_uses_nor_replaces_the_guest_that_plays() {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let visitors = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&visitors);
        thread::spawn(move || {
            for conn in listener.incoming() {
                let mut conn = conn.unwrap();
                let mut reader = BufReader::new(conn.try_clone().unwrap());
                let (mut head, mut length) = (String::new(), 0);
                while !head.ends_with("\r\n\r\n") {
                    let from = head.len();
                    if reader.read_line(&mut head).unwrap_or(0) == 0 {
                        break;
                    }
                    if let Some((name, value)) = head[from..].split_once(':') {
                        match name.to_ascii_lowercase().as_str() {
                            "content-length" => length = value.trim().parse().unwrap(),
                            "x-goog-visitor-id" => {
                                seen.lock().unwrap().push(value.trim().to_owned());
                            }
                            _ => (),
                        }
                    }
                }
                let _ = reader.read_exact(&mut vec![0; length]);
                let body = if head.starts_with("GET /sw.js_data") {
                    r#")]}'
[["yt.sw.adr",null,[[["en","IL",null,"203.0.113.1",null,null,null,null,null,null,null,"","","vis_other"]]]]]"#
                } else if head.starts_with("POST ") {
                    // Playable, but without a stream. The guest is kept before that is known.
                    r#"{"playabilityStatus":{"status":"OK"}}"#
                } else {
                    r#"{"VISITOR_DATA":"vis_page"}{"videoPrimaryInfoRenderer":{"videoId":"fixture0005"}}"#
                };
                let _ = write!(
                    conn,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        let playing = GuestPlayer::with_origin(origin);
        assert!(
            playing
                .inner
                .store_visitor("vis_playing", &ResolveControl::new())
        );
        let folder = tempfile::tempdir().unwrap();
        let result = crate::youtube_audio::fetch_with(
            &playing,
            "https://www.youtube.com/watch?v=fixture0005",
            folder.path(),
            &AtomicBool::new(false),
        );
        assert_eq!(result, Err(crate::youtube_audio::NoAudio::Refused));
        assert_eq!(*visitors.lock().unwrap(), ["vis_page", "vis_other"]);
        let pool = playing.inner.visitors.lock().unwrap();
        assert_eq!(pool.visitor.as_ref().unwrap().0, "vis_playing");
    }
}
