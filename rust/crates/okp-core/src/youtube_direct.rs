//! A bounded guest player request for immediately usable YouTube VOD streams.
//! The extractor remains the source of complete metadata and the fallback.

use std::io::Read;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::url_resolver::{ResolveControl, ResolvedUrlStream};
use crate::youtube_access::youtube_video_id;
use crate::youtube_open::host_matches_domain;

const ORIGIN: &str = "https://www.youtube.com";
const PLAYER: &str = "https://www.youtube.com/youtubei/v1/player?prettyPrint=false";
const VISION_VERSION: &str = "1.02";
const VISION_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";
const WEB_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const MAX_BODY: usize = 4 * 1024 * 1024;
const VISITOR_AGE: Duration = Duration::from_secs(30 * 60);

/// A session's ephemeral guest identity and HTTPS connection pool.
pub struct GuestPlayer {
    agent: ureq::Agent,
    visitor: Mutex<Option<(String, Instant)>>,
}

impl Default for GuestPlayer {
    fn default() -> Self {
        Self {
            agent: ureq::Agent::new_with_config(
                ureq::Agent::config_builder()
                    .timeout_global(Some(Duration::from_millis(1_200)))
                    .timeout_connect(Some(Duration::from_millis(800)))
                    .max_redirects(0)
                    .build(),
            ),
            visitor: Mutex::new(None),
        }
    }
}

impl GuestPlayer {
    /// Return a direct audio/video pair, or leave the open to the extractor.
    pub fn resolve(&self, url: &str, control: &ResolveControl) -> Option<ResolvedUrlStream> {
        let id = youtube_video_id(url)?;
        if control.is_cancelled() {
            return None;
        }
        let start = Instant::now();
        let visitor = self.visitor(&id)?;
        if control.is_cancelled() {
            return None;
        }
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
            .post(PLAYER)
            .header("Origin", ORIGIN)
            .header("User-Agent", VISION_AGENT)
            .header("Content-Type", "application/json")
            .header("X-YouTube-Client-Name", "101")
            .header("X-YouTube-Client-Version", VISION_VERSION)
            .header("X-Goog-Visitor-Id", &visitor)
            .send(body.to_string().as_bytes())
            .ok()?;
        let reply: Value = serde_json::from_slice(&read_body(response.into_body())?).ok()?;
        if control.is_cancelled() || start.elapsed() > Duration::from_secs(2) {
            return None;
        }
        if reply.pointer("/playabilityStatus/status")?.as_str()? == "LOGIN_REQUIRED" {
            let mut cached = self.visitor.lock().ok()?;
            if cached.as_ref().is_some_and(|(value, _)| value == &visitor) {
                *cached = None;
            }
            return None;
        }
        parse_player_reply(&reply, &id, url)
    }

    fn visitor(&self, id: &str) -> Option<String> {
        if let Some((value, _)) = self
            .visitor
            .lock()
            .ok()?
            .as_ref()
            .filter(|(_, time)| time.elapsed() < VISITOR_AGE)
        {
            return Some(value.clone());
        }
        let response = self
            .agent
            .get(format!(
                "{ORIGIN}/watch?v={id}&bpctr=9999999999&has_verified=1"
            ))
            .header("User-Agent", WEB_AGENT)
            .header("Accept-Language", "en-us,en;q=0.5")
            .header("Cookie", "PREF=hl=en&tz=UTC; SOCS=CAI")
            .call()
            .ok()?;
        let page = read_body(response.into_body())?;
        let value = visitor_data(std::str::from_utf8(&page).ok()?)?;
        *self.visitor.lock().ok()? = Some((value.clone(), Instant::now()));
        Some(value)
    }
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
                (!visitor.is_empty()
                    && visitor.len() < 1024
                    && visitor.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'%' | b'=')
                    }))
                .then_some(visitor)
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
    let (_, _, video) = candidates
        .clone()
        .filter(|(format, mime, _)| {
            matches!(mime.split(';').next(), Some("video/mp4" | "video/webm"))
                && matches!(format.get("height").and_then(Value::as_u64), Some(1..=1080))
        })
        .max_by_key(|(format, _, _)| {
            (
                format["height"].as_u64(),
                format["fps"].as_u64(),
                matches!(format["itag"].as_u64(), Some(137 | 248 | 399)),
                format["bitrate"].as_u64(),
            )
        })?;
    let (_, _, audio) = candidates
        .filter(|(_, mime, _)| matches!(mime.split(';').next(), Some("audio/mp4" | "audio/webm")))
        .max_by_key(|(format, _, _)| {
            (
                format
                    .pointer("/audioTrack/audioIsDefault")
                    .and_then(Value::as_bool)
                    != Some(false),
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
    Some(ResolvedUrlStream {
        original_url: original.to_owned(),
        media_url: video.to_owned(),
        audio_url: Some(audio.to_owned()),
        title: details
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_owned),
        duration: details
            .get("lengthSeconds")
            .and_then(Value::as_str)
            .and_then(|value| value.parse().ok()),
        is_live: false,
        user_agent: Some(VISION_AGENT.to_owned()),
        referrer: None,
        chapters: Vec::new(),
        thumbnail_url,
    })
}

fn direct_url<'a>(url: &'a str, domain: &str) -> Option<&'a str> {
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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn guest_reply_requires_a_matching_vod_with_plain_https_video_and_audio() {
        let id = "fixture0001";
        let url = "https://www.youtube.com/watch?v=fixture0001";
        let video = "https://v1.googlevideo.com/videoplayback?itag=399";
        let audio = "https://v2.googlevideo.com/videoplayback?itag=251";
        let mut response = json!({
            "playabilityStatus": { "status": "OK" },
            "videoDetails": { "videoId": id, "title": "Fixture", "lengthSeconds": "60" },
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
        assert!(parse_player_reply(&response, "wrong", url).is_none());
        response["streamingData"]["adaptiveFormats"][3]["drmFamilies"] = json!(["DRM"]);
        assert!(parse_player_reply(&response, id, url).is_none());
    }
}
