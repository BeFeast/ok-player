//! Bounded direct YouTube Innertube player for connected-account VOD opens.
//!
//! Uses only the session's active YouTube web-view cookies (strictly scoped to
//! `youtube.com` on `/youtubei/v1/player`, never sent to `/iframe_api`,
//! `base.js`, or media CDN hosts), solves `n`/`sig` challenges in-process via
//! [`EjsBroker::solve_direct_by_key`], validates isolated initial media ranges
//! with [`youtube_access::probe_isolated_vod_for_open_with_control`], and leaves
//! explicit `LOGIN_REQUIRED` refusals terminal without guest fallback.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::page_facts::{self, PageFacts};
use crate::url_resolver::{ResolveControl, ResolvedChapter, ResolvedUrlStream};
use crate::youtube_access::{self, WebCookie, youtube_video_id};
use crate::youtube_direct::{
    direct_url, is_hdr_format, mime_container_ext, parse_content_length, video_codec_tier,
};
use crate::youtube_ejs::{EjsBroker, EjsDirectRequest, WorkerPriority};
use crate::youtube_signing::{
    build_sapisidhash, filter_youtube_cookies, format_cookie_header, read_bounded,
};
use crate::youtube_stream::{self, ProbedVodTracks};

const ORIGIN: &str = "https://www.youtube.com";
const PLAYER_PATH: &str = "/youtubei/v1/player?prettyPrint=false";
const NEXT_PATH: &str = "/youtubei/v1/next?prettyPrint=false";
const IFRAME_API_PATH: &str = "/iframe_api";

const TV_DOWNGRADED_CLIENT_NAME: &str = "TVHTML5";
const TV_DOWNGRADED_CLIENT_VERSION: &str = "5.20260707";
const TV_DOWNGRADED_CLIENT_ID: &str = "7";
const TV_DOWNGRADED_UA: &str = "Mozilla/5.0 (ChromiumStylePlatform) Cobalt/Version";

const NEXT_CLIENT_NAME: &str = "WEB";
const NEXT_CLIENT_VERSION: &str = "2.20260114.00.00";
const MAX_NEXT_DEPTH: usize = 32;
const MAX_NEXT_NODES: usize = 25_000;
const MAX_NEXT_CHAPTERS: usize = 200;

const MAX_IFRAME_API_BYTES: usize = 256 * 1024;
const MAX_PLAYER_JS_BYTES: usize = 10 * 1024 * 1024;
const MAX_PLAYER_REPLY_BYTES: usize = 4 * 1024 * 1024;
const PLAYER_CACHE_TTL_SECS: u64 = 6 * 60 * 60;
const SIGNED_PLAYER_FILE: &str = "signed-player.json";
const MAX_CHALLENGES_PER_KIND: usize = 8;
/// How long a video's public `/next` title and chapters are reused.
const NEXT_METADATA_TTL: Duration = Duration::from_secs(6 * 60 * 60);
const MAX_NEXT_METADATA_ENTRIES: usize = 64;
/// How long the background title and chapter request can run.
const NEXT_METADATA_TIMEOUT: Duration = Duration::from_secs(3);
/// How long an open Media Information window waits for the video's page.
const WATCH_PAGE_WAIT: Duration = Duration::from_secs(10);

/// Public player metadata cache (`player_id` and `sts` only; no secrets).
#[derive(Default)]
pub struct SignedPlayerCache {
    mem: Mutex<Option<CachedPlayerMeta>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct CachedPlayerMeta {
    player_id: String,
    sts: u64,
    fetched_unix: u64,
}

impl SignedPlayerCache {
    /// Load cached `(player_id, sts)` if within the 6h TTL, checking RAM first
    /// and falling back to `cache_dir/signed-player.json` when permitted.
    #[must_use]
    pub fn load(&self, cache_dir: Option<&Path>, now_unix: u64) -> Option<(String, u64)> {
        {
            let guard = self.mem.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(meta) = guard.as_ref().filter(|m| is_fresh_meta(m, now_unix)) {
                return Some((meta.player_id.clone(), meta.sts));
            }
        }
        let dir = cache_dir.filter(|d| !d.as_os_str().is_empty())?;
        let path = dir.join(SIGNED_PLAYER_FILE);
        let bytes = fs::read(path).ok()?;
        let meta: CachedPlayerMeta = serde_json::from_slice(&bytes).ok()?;
        if !is_fresh_meta(&meta, now_unix) {
            return None;
        }
        let pair = (meta.player_id.clone(), meta.sts);
        let mut guard = self.mem.lock().unwrap_or_else(PoisonError::into_inner);
        *guard = Some(meta);
        Some(pair)
    }

    /// Persist validated `(player_id, sts)` in RAM and optionally on disk (`0600`).
    pub fn store(&self, cache_dir: Option<&Path>, player_id: &str, sts: u64, now_unix: u64) {
        if !is_valid_player_id(player_id) || sts == 0 {
            return;
        }
        let meta = CachedPlayerMeta {
            player_id: player_id.to_owned(),
            sts,
            fetched_unix: now_unix,
        };
        {
            let mut guard = self.mem.lock().unwrap_or_else(PoisonError::into_inner);
            *guard = Some(meta.clone());
        }
        let Some(dir) = cache_dir.filter(|d| !d.as_os_str().is_empty()) else {
            return;
        };
        if fs::create_dir_all(dir).is_err() {
            return;
        }
        let Ok(body) = serde_json::to_vec(&meta) else {
            return;
        };
        let Ok(mut tmp) = tempfile::Builder::new()
            .prefix(".signed-player-tmp-")
            .tempfile_in(dir)
        else {
            return;
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = tmp
                .as_file()
                .set_permissions(fs::Permissions::from_mode(0o600));
        }
        if std::io::Write::write_all(tmp.as_file_mut(), &body).is_err() {
            return;
        }
        let _ = tmp.persist(dir.join(SIGNED_PLAYER_FILE));
    }

    /// Wipe both RAM metadata and `cache_dir/signed-player.json`.
    pub fn clear(&self, cache_dir: Option<&Path>) {
        {
            let mut guard = self.mem.lock().unwrap_or_else(PoisonError::into_inner);
            *guard = None;
        }
        if let Some(dir) = cache_dir.filter(|d| !d.as_os_str().is_empty()) {
            let _ = fs::remove_file(dir.join(SIGNED_PLAYER_FILE));
        }
    }
}

fn is_fresh_meta(meta: &CachedPlayerMeta, now_unix: u64) -> bool {
    is_valid_player_id(&meta.player_id)
        && meta.sts > 0
        && now_unix >= meta.fetched_unix
        && now_unix - meta.fetched_unix < PLAYER_CACHE_TTL_SECS
}

/// Parse HTTP `Set-Cookie` headers from a YouTube player response into account cookies
/// so rotated session cookies (such as `*PSIDTS`) can be persisted back to disk.
fn parse_set_cookie_headers<'a>(
    headers: impl IntoIterator<Item = &'a str>,
    now_unix: u64,
) -> Vec<WebCookie> {
    let mut out = Vec::new();
    for raw in headers {
        let mut parts = raw.split(';');
        let Some(pair) = parts.next() else {
            continue;
        };
        let Some((name, value)) = pair.split_once('=') else {
            continue;
        };
        let name = name.trim();
        let value = value.trim();
        if name.is_empty()
            || value.is_empty()
            || name.contains(['\t', '\n', '\r'])
            || value.contains(['\t', '\n', '\r'])
        {
            continue;
        }
        let mut domain = ".youtube.com".to_owned();
        let mut path = "/".to_owned();
        let mut secure = false;
        let mut http_only = false;
        let mut expires: Option<i64> = None;
        let mut saw_max_age = false;
        for attr in parts {
            let attr = attr.trim();
            if attr.eq_ignore_ascii_case("secure") {
                secure = true;
            } else if attr.eq_ignore_ascii_case("httponly") {
                http_only = true;
            } else if let Some((k, v)) = attr.split_once('=') {
                let k = k.trim();
                let v = v.trim();
                if k.eq_ignore_ascii_case("domain") && !v.is_empty() {
                    domain = if v.starts_with('.') {
                        v.to_owned()
                    } else {
                        format!(".{v}")
                    };
                } else if k.eq_ignore_ascii_case("path") && !v.is_empty() {
                    path = v.to_owned();
                } else if k.eq_ignore_ascii_case("max-age") {
                    if let Ok(secs) = v.parse::<i64>() {
                        saw_max_age = true;
                        expires = if secs <= 0 {
                            Some(1)
                        } else {
                            Some(now_unix.saturating_add(secs as u64) as i64)
                        };
                    }
                } else if k.eq_ignore_ascii_case("expires")
                    && !saw_max_age
                    && let Some(ts) = parse_http_date(v)
                {
                    expires = Some(ts);
                }
            }
        }
        if !youtube_access::is_account_cookie_domain(&domain) {
            continue;
        }
        out.push(WebCookie {
            name: name.to_owned(),
            value: value.to_owned(),
            domain,
            path,
            secure,
            http_only,
            expires,
        });
    }
    out
}

/// Minimal RFC 7231 / cookie-date parser (`DD Mon YYYY HH:MM:SS GMT` or `DD-Mon-YYYY ...`).
fn parse_http_date(raw: &str) -> Option<i64> {
    let trimmed = raw.split_once(',').map_or(raw, |(_, rest)| rest).trim();
    let tokens: Vec<&str> = trimmed
        .split(|c: char| c.is_ascii_whitespace() || c == '-')
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.len() < 4 {
        return None;
    }
    let day: i64 = tokens[0].parse().ok()?;
    let month: i64 = match tokens[1].to_ascii_lowercase().as_str() {
        "jan" => 1,
        "feb" => 2,
        "mar" => 3,
        "apr" => 4,
        "may" => 5,
        "jun" => 6,
        "jul" => 7,
        "aug" => 8,
        "sep" => 9,
        "oct" => 10,
        "nov" => 11,
        "dec" => 12,
        _ => return None,
    };
    let mut year: i64 = tokens[2].parse().ok()?;
    if year < 100 {
        year += if year >= 70 { 1900 } else { 2000 };
    }
    let time_parts: Vec<&str> = tokens[3].split(':').collect();
    if time_parts.len() != 3 {
        return None;
    }
    let hour: i64 = time_parts[0].parse().ok()?;
    let min: i64 = time_parts[1].parse().ok()?;
    let sec: i64 = time_parts[2].parse().ok()?;
    if !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&min)
        || !(0..=60).contains(&sec)
    {
        return None;
    }
    // Howard Hinnant's days_from_civil algorithm.
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hour * 3_600 + min * 60 + sec)
}

fn is_valid_player_id(id: &str) -> bool {
    id.len() == 8 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Result of attempting a direct connected-account VOD open before falling
/// back to `yt-dlp SignedIn`.
#[derive(Debug)]
pub enum DirectSignedOutcome {
    Resolved {
        stream: Box<ResolvedUrlStream>,
        probed_tracks: Option<Box<ProbedVodTracks>>,
        rotated_cookies: Vec<WebCookie>,
        pending_metadata: Option<Box<PendingSignedMetadata>>,
    },
    /// YouTube explicitly refused access (`LOGIN_REQUIRED`). Never fall back to guest.
    LoginRequired(String),
    /// Non-terminal limitation or refusal where `yt-dlp SignedIn` may succeed.
    FallbackToYtDlp(&'static str),
    Cancelled,
}

enum PlayerMaterialErr {
    Fallback(&'static str),
    Cancelled,
}

impl From<PlayerMaterialErr> for DirectSignedOutcome {
    fn from(err: PlayerMaterialErr) -> Self {
        match err {
            PlayerMaterialErr::Fallback(reason) => Self::FallbackToYtDlp(reason),
            PlayerMaterialErr::Cancelled => Self::Cancelled,
        }
    }
}

/// A video's public watch-page title, chapters and page facts from `/youtubei/v1/next`.
/// They are fetched without cookies and hold no account data.
#[derive(Clone)]
struct NextMetadata {
    title: Option<String>,
    chapters: Vec<ResolvedChapter>,
    page: Option<youtube_access::YoutubeVideo>,
}

/// Public `/next` metadata per video id, so reopening a video does not wait
/// for the same title and chapters again (#1316). Only successful replies are
/// kept; the signed player reply and its stream URLs are never cached here.
#[derive(Default)]
struct NextMetadataCache {
    entries: Mutex<HashMap<String, (Instant, NextMetadata)>>,
}

impl NextMetadataCache {
    fn get(&self, video_id: &str) -> Option<NextMetadata> {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        match entries.get(video_id) {
            Some((stored, metadata)) if stored.elapsed() < NEXT_METADATA_TTL => {
                Some(metadata.clone())
            }
            Some(_) => {
                entries.remove(video_id);
                None
            }
            None => None,
        }
    }

    fn store(&self, video_id: &str, metadata: NextMetadata) {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries.retain(|_, (stored, _)| stored.elapsed() < NEXT_METADATA_TTL);
        if entries.len() >= MAX_NEXT_METADATA_ENTRIES
            && !entries.contains_key(video_id)
            && let Some(oldest) = entries
                .iter()
                .min_by_key(|(_, (stored, _))| *stored)
                .map(|(id, _)| id.clone())
        {
            entries.remove(&oldest);
        }
        entries.insert(video_id.to_owned(), (Instant::now(), metadata));
    }
}

/// Direct connected-account `tv_downgraded` VOD player resolver.
pub struct DirectSignedPlayer {
    origin: String,
    allow_loopback_urls: bool,
    next_metadata: Arc<NextMetadataCache>,
    metadata_notify: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Default for DirectSignedPlayer {
    fn default() -> Self {
        Self {
            origin: ORIGIN.to_owned(),
            allow_loopback_urls: false,
            next_metadata: Arc::default(),
            metadata_notify: None,
        }
    }
}

impl DirectSignedPlayer {
    /// Construct a loopback-enabled player for deterministic offline tests.
    #[cfg(any(test, feature = "loopback-fixtures"))]
    #[must_use]
    pub fn for_loopback_test(origin: String) -> Self {
        Self {
            origin,
            allow_loopback_urls: true,
            next_metadata: Arc::default(),
            metadata_notify: None,
        }
    }

    /// Wake the consumer when the background metadata request completes.
    #[must_use]
    pub fn with_metadata_notify(mut self, notify: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.metadata_notify = Some(notify);
        self
    }

    /// Resolve a standard connected-account YouTube VOD directly via
    /// `tv_downgraded` + `EjsBroker::solve_direct_by_key` + isolated probe.
    pub fn resolve_vod(
        &self,
        original_url: &str,
        cookies: &[WebCookie],
        broker: &EjsBroker,
        cache: &SignedPlayerCache,
        cache_dir: Option<&Path>,
        control: &ResolveControl,
    ) -> DirectSignedOutcome {
        if control.is_cancelled() {
            return DirectSignedOutcome::Cancelled;
        }
        let Some(video_id) = youtube_video_id(original_url) else {
            return DirectSignedOutcome::FallbackToYtDlp("not_youtube_video");
        };
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let active_cookies = filter_youtube_cookies(cookies, now_unix);
        if active_cookies.is_empty() {
            return DirectSignedOutcome::FallbackToYtDlp("no_youtube_cookies");
        }
        let Some(auth_header) = build_sapisidhash(&active_cookies, now_unix) else {
            return DirectSignedOutcome::FallbackToYtDlp("no_sapisid");
        };
        let cookie_header = format_cookie_header(&active_cookies);
        if cookie_header.is_empty() {
            return DirectSignedOutcome::FallbackToYtDlp("empty_cookie_header");
        }

        let (player_id, sts, player_js, used_cached_meta) =
            match self.load_player_material(broker, cache, cache_dir, now_unix, control) {
                Ok(material) => material,
                Err(err) => return err.into(),
            };
        crate::open_trace::mark(&format!(
            "direct signed player material cached={used_cached_meta}"
        ));
        if control.is_cancelled() {
            return DirectSignedOutcome::Cancelled;
        }

        let (reply, rotated_cookies) =
            match self.fetch_player_reply(&video_id, sts, &auth_header, &cookie_header, now_unix) {
                Ok(pair) => pair,
                Err(reason) => {
                    if used_cached_meta {
                        cache.clear(cache_dir);
                    }
                    return DirectSignedOutcome::FallbackToYtDlp(reason);
                }
            };
        crate::open_trace::mark("direct signed player reply");
        if control.is_cancelled() {
            return DirectSignedOutcome::Cancelled;
        }

        let status = reply
            .pointer("/playabilityStatus/status")
            .and_then(Value::as_str)
            .unwrap_or("");
        if status == "LOGIN_REQUIRED" {
            let reason = reply
                .pointer("/playabilityStatus/reason")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Sign in to confirm your age or access")
                .to_owned();
            return DirectSignedOutcome::LoginRequired(reason);
        }
        if status != "OK" {
            if used_cached_meta {
                cache.clear(cache_dir);
            }
            let reason = match status {
                "UNPLAYABLE" => "playability_unplayable",
                "ERROR" => "playability_error",
                "CONTENT_CHECK_REQUIRED" => "playability_content_check",
                "AGE_CHECK_REQUIRED" => "playability_age_check",
                "LIVE_STREAM_OFFLINE" => "playability_live_offline",
                _ => "playability_not_ok",
            };
            return DirectSignedOutcome::FallbackToYtDlp(reason);
        }

        let parsed = match parse_signed_player_reply(&reply, &video_id, self.allow_loopback_urls) {
            Ok(parsed) => parsed,
            Err(reason) => return DirectSignedOutcome::FallbackToYtDlp(reason),
        };

        // TVHTML5 player replies often omit videoDetails.title and chapters;
        // the public `/next` endpoint supplies them. A reopened video reuses
        // them (#1316); otherwise the cookie-free fetch runs beside the
        // challenge solve and the probe. The reply omits the description, the
        // channel and the counts too (#1407); those never hold the start back.
        let needs_next = parsed.title.is_none()
            || parsed.chapters.is_empty()
            || parsed.description.is_none()
            || crate::youtube_direct::page_details_from_player_reply(&reply)
                .channel
                .is_none();
        let next = if needs_next {
            NextFetch::start(
                &self.origin,
                &video_id,
                &self.next_metadata,
                self.metadata_notify.clone(),
            )
        } else {
            NextFetch::Unavailable
        };

        let broker_key = format!("tvd-{player_id}");
        let mut reqs = Vec::new();
        if !parsed.n_challenges.is_empty() {
            reqs.push(EjsDirectRequest {
                kind: "n".to_owned(),
                challenges: parsed.n_challenges.clone(),
            });
        }
        if !parsed.sig_challenges.is_empty() {
            reqs.push(EjsDirectRequest {
                kind: "sig".to_owned(),
                challenges: parsed.sig_challenges.clone(),
            });
        }

        let solved = if reqs.is_empty() {
            crate::youtube_ejs::EjsDirectResult::default()
        } else {
            match broker.solve_direct_by_key(
                &broker_key,
                player_js.as_deref(),
                &reqs,
                cache_dir.is_some(),
                WorkerPriority::Foreground,
            ) {
                Ok(res) => res,
                Err(_) => {
                    if used_cached_meta {
                        cache.clear(cache_dir);
                    }
                    return DirectSignedOutcome::FallbackToYtDlp("ejs_solve_failed");
                }
            }
        };
        crate::open_trace::mark("direct signed challenges solved");
        if control.is_cancelled() {
            return DirectSignedOutcome::Cancelled;
        }

        let Some(video_url) = parsed.video.finalize(&solved, self.allow_loopback_urls) else {
            return DirectSignedOutcome::FallbackToYtDlp("video_url_rewrite_failed");
        };
        let Some(audio_url) = parsed.audio.finalize(&solved, self.allow_loopback_urls) else {
            return DirectSignedOutcome::FallbackToYtDlp("audio_url_rewrite_failed");
        };

        if player_js.is_some() {
            cache.store(cache_dir, &player_id, sts, now_unix);
        }

        let av1 = parsed.av1.as_ref().and_then(|track| {
            Some(crate::url_resolver::Av1Video {
                media_url: track.finalize(&solved, self.allow_loopback_urls)?,
                content_length: track.content_length,
                ext: track.ext.clone(),
            })
        });
        let mut stream = build_resolved_stream(
            original_url,
            &video_id,
            &reply,
            parsed,
            video_url,
            audio_url,
        );
        stream.av1 = av1;
        let (check, probed_tracks) = self.probe_isolated_pair(&stream, control);
        crate::open_trace::mark("direct signed probe done");
        if control.is_cancelled() {
            return DirectSignedOutcome::Cancelled;
        }
        match check {
            youtube_access::StreamCheck::Served => {
                let pending = match next {
                    NextFetch::Cached(metadata) => {
                        apply_next_metadata(&mut stream, *metadata);
                        None
                    }
                    NextFetch::Pending(receiver) => match receiver.try_recv() {
                        Ok(metadata) => {
                            apply_next_metadata(&mut stream, metadata);
                            None
                        }
                        Err(mpsc::TryRecvError::Empty) => Some(receiver),
                        Err(mpsc::TryRecvError::Disconnected) => None,
                    },
                    NextFetch::Unavailable => None,
                };
                fill_chapter_storyboard(&mut stream, &reply);
                let pending_metadata = pending.map(|receiver| {
                    Box::new(PendingSignedMetadata {
                        receiver,
                        stream: Some(Box::new(stream.clone())),
                        reply,
                    })
                });
                DirectSignedOutcome::Resolved {
                    stream: Box::new(stream),
                    probed_tracks: probed_tracks.map(Box::new),
                    rotated_cookies,
                    pending_metadata,
                }
            }
            youtube_access::StreamCheck::Refused(_) => {
                cache.clear(cache_dir);
                DirectSignedOutcome::FallbackToYtDlp("probe_refused")
            }
        }
    }

    fn load_player_material(
        &self,
        broker: &EjsBroker,
        cache: &SignedPlayerCache,
        cache_dir: Option<&Path>,
        now_unix: u64,
        control: &ResolveControl,
    ) -> Result<(String, u64, Option<String>, bool), PlayerMaterialErr> {
        let cached = cache.load(cache_dir, now_unix);
        if let Some((pid, sts)) = cached.as_ref()
            && broker.has_cached_player(&format!("tvd-{pid}"))
        {
            return Ok((pid.clone(), *sts, None, true));
        }

        // Public endpoints only: fresh cookie-free agent, zero Cookie/Authorization.
        let agent = cookie_free_agent(Duration::from_secs(4));
        let iframe_resp = agent
            .get(format!("{}{IFRAME_API_PATH}", self.origin))
            .header("User-Agent", TV_DOWNGRADED_UA)
            .call()
            .map_err(|_| PlayerMaterialErr::Fallback("iframe_api_http_failed"))?;
        if !(200..300).contains(&iframe_resp.status().as_u16()) {
            return Err(PlayerMaterialErr::Fallback("iframe_api_status_failed"));
        }
        let iframe_bytes = read_bounded(iframe_resp.into_body(), MAX_IFRAME_API_BYTES)
            .ok_or(PlayerMaterialErr::Fallback("iframe_api_too_large"))?;
        let iframe_text = std::str::from_utf8(&iframe_bytes)
            .map_err(|_| PlayerMaterialErr::Fallback("iframe_api_utf8"))?;
        let player_id = parse_iframe_api_player_id(iframe_text)
            .ok_or(PlayerMaterialErr::Fallback("iframe_api_no_player_id"))?;
        if control.is_cancelled() {
            return Err(PlayerMaterialErr::Cancelled);
        }

        if let Some((cached_pid, cached_sts)) = cached
            && cached_pid == player_id
            && broker.has_cached_player(&format!("tvd-{player_id}"))
        {
            return Ok((player_id, cached_sts, None, true));
        }

        let js = fetch_player_js(&agent, &self.origin, &player_id)
            .ok_or(PlayerMaterialErr::Fallback("player_js_failed"))?;
        if control.is_cancelled() {
            return Err(PlayerMaterialErr::Cancelled);
        }
        let sts =
            extract_signature_timestamp(&js).ok_or(PlayerMaterialErr::Fallback("sts_missing"))?;
        Ok((player_id, sts, Some(js), false))
    }

    fn fetch_player_reply(
        &self,
        video_id: &str,
        sts: u64,
        auth_header: &str,
        cookie_header: &str,
        now_unix: u64,
    ) -> Result<(Value, Vec<WebCookie>), &'static str> {
        let payload = json!({
            "videoId": video_id,
            "context": {
                "client": {
                    "clientName": TV_DOWNGRADED_CLIENT_NAME,
                    "clientVersion": TV_DOWNGRADED_CLIENT_VERSION,
                    "userAgent": TV_DOWNGRADED_UA,
                    "hl": "en",
                }
            },
            "playbackContext": {
                "contentPlaybackContext": {
                    "signatureTimestamp": sts,
                }
            },
            "contentCheckOk": true,
            "racyCheckOk": true,
        });
        let agent = ureq::Agent::new_with_config(
            ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(5)))
                .timeout_connect(Some(Duration::from_secs(2)))
                .max_redirects(0)
                .http_status_as_error(false)
                .build(),
        );
        let resp = agent
            .post(format!("{}{PLAYER_PATH}", self.origin))
            .header("User-Agent", TV_DOWNGRADED_UA)
            .header("Content-Type", "application/json")
            .header("Origin", ORIGIN)
            .header("X-Origin", ORIGIN)
            .header("X-YouTube-Client-Name", TV_DOWNGRADED_CLIENT_ID)
            .header("X-YouTube-Client-Version", TV_DOWNGRADED_CLIENT_VERSION)
            .header("Authorization", auth_header)
            .header("Cookie", cookie_header)
            .send(payload.to_string().as_bytes())
            .map_err(|_| "player_request_failed")?;
        let status = resp.status().as_u16();
        let rotated_cookies = parse_set_cookie_headers(
            resp.headers()
                .get_all("set-cookie")
                .iter()
                .filter_map(|value| value.to_str().ok()),
            now_unix,
        );
        let bytes = read_bounded(resp.into_body(), MAX_PLAYER_REPLY_BYTES)
            .ok_or("player_reply_too_large")?;
        let value: Value = serde_json::from_slice(&bytes).map_err(|_| {
            if (200..300).contains(&status) {
                "player_reply_invalid_json"
            } else {
                "player_http_error"
            }
        })?;
        // Preserve LOGIN_REQUIRED even on 401/403 JSON responses so callers halt immediately.
        let playability = value
            .pointer("/playabilityStatus/status")
            .and_then(Value::as_str);
        if !(200..300).contains(&status) && playability != Some("LOGIN_REQUIRED") {
            return Err("player_http_error");
        }
        Ok((value, rotated_cookies))
    }

    fn probe_isolated_pair(
        &self,
        stream: &ResolvedUrlStream,
        control: &ResolveControl,
    ) -> (youtube_access::StreamCheck, Option<ProbedVodTracks>) {
        #[cfg(feature = "loopback-fixtures")]
        if self.allow_loopback_urls {
            return youtube_access::probe_loopback_isolated_vod_fixture(stream, control);
        }
        let _ = self.allow_loopback_urls;
        youtube_access::probe_isolated_vod_for_open_with_control(stream, control)
    }
}

fn cookie_free_agent(timeout_global: Duration) -> ureq::Agent {
    ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(timeout_global))
            .timeout_connect(Some(timeout_global.min(Duration::from_secs(2))))
            .max_redirects(0)
            .http_status_as_error(false)
            .build(),
    )
}

fn fetch_player_js(agent: &ureq::Agent, origin: &str, player_id: &str) -> Option<String> {
    if !is_valid_player_id(player_id) {
        return None;
    }
    let paths = [
        format!("/s/player/{player_id}/player_ias_tcl.vflset/en_US/base.js"),
        format!("/s/player/{player_id}/player_ias.vflset/en_US/base.js"),
    ];
    for path in paths {
        let Ok(resp) = agent
            .get(format!("{origin}{path}"))
            .header("User-Agent", TV_DOWNGRADED_UA)
            .call()
        else {
            continue;
        };
        if resp.status().as_u16() != 200 {
            continue;
        }
        let Some(bytes) = read_bounded(resp.into_body(), MAX_PLAYER_JS_BYTES) else {
            continue;
        };
        if let Ok(text) = String::from_utf8(bytes)
            && !text.is_empty()
        {
            return Some(text);
        }
    }
    None
}

fn parse_iframe_api_player_id(text: &str) -> Option<String> {
    let mut search_from = 0;
    while let Some(rel) = text[search_from..].find("player") {
        let after_prefix = search_from + rel + "player".len();
        let rest = &text[after_prefix..];
        let after_sep = rest
            .strip_prefix("\\/")
            .or_else(|| rest.strip_prefix('/'))
            .unwrap_or("");
        if after_sep.len() > 8 {
            let candidate = &after_sep[..8];
            let tail = &after_sep[8..];
            if is_valid_player_id(candidate) && (tail.starts_with('/') || tail.starts_with("\\/")) {
                return Some(candidate.to_owned());
            }
        }
        search_from = after_prefix;
    }
    None
}

fn extract_signature_timestamp(js: &str) -> Option<u64> {
    for key in ["signatureTimestamp", "sts"] {
        let mut from = 0;
        while let Some(rel) = js[from..].find(key) {
            let idx = from + rel;
            let boundary_ok = idx == 0
                || !matches!(
                    js.as_bytes()[idx - 1],
                    b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'$'
                );
            let mut cursor = idx + key.len();
            if boundary_ok {
                let bytes = js.as_bytes();
                if matches!(bytes.get(cursor), Some(b'"' | b'\'')) {
                    cursor += 1;
                }
                while bytes.get(cursor).is_some_and(u8::is_ascii_whitespace) {
                    cursor += 1;
                }
                if bytes.get(cursor) == Some(&b':') {
                    cursor += 1;
                    while bytes.get(cursor).is_some_and(u8::is_ascii_whitespace) {
                        cursor += 1;
                    }
                    let start = cursor;
                    while bytes.get(cursor).is_some_and(u8::is_ascii_digit) {
                        cursor += 1;
                    }
                    let len = cursor - start;
                    let trailing_ok = matches!(len, 4..=8)
                        && !bytes
                            .get(cursor)
                            .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$'));
                    if trailing_ok
                        && let Ok(sts) = js[start..cursor].parse::<u64>()
                        && sts > 0
                    {
                        return Some(sts);
                    }
                }
            }
            from = idx + key.len();
        }
    }
    None
}

struct TrackCandidate {
    raw_url: String,
    n_challenge: Option<String>,
    sig_challenge: Option<String>,
    sig_param: String,
    content_length: Option<u64>,
    ext: Option<String>,
    height: Option<u64>,
}

impl TrackCandidate {
    fn finalize(
        &self,
        solved: &crate::youtube_ejs::EjsDirectResult,
        allow_loopback: bool,
    ) -> Option<String> {
        let solved_n = match &self.n_challenge {
            Some(ch) => Some(solved.n.get(ch)?.as_str()),
            None => None,
        };
        let solved_sig = match &self.sig_challenge {
            Some(ch) => Some(solved.sig.get(ch)?.as_str()),
            None => None,
        };
        let rewritten = rewrite_stream_url(
            &self.raw_url,
            solved_n,
            solved_sig.map(|sig| (self.sig_param.as_str(), sig)),
        )?;
        is_allowed_media_url(&rewritten, allow_loopback).then_some(rewritten)
    }
}

struct ParsedSignedReply {
    video: TrackCandidate,
    audio: TrackCandidate,
    av1: Option<TrackCandidate>,
    n_challenges: Vec<String>,
    sig_challenges: Vec<String>,
    duration: f64,
    title: Option<String>,
    description: Option<String>,
    thumbnail_url: Option<String>,
    chapters: Vec<ResolvedChapter>,
}

fn is_allowed_media_url(url: &str, allow_loopback: bool) -> bool {
    youtube_stream::is_eligible_stream_url(url)
        || (allow_loopback && youtube_stream::is_test_loopback_stream_url(url))
}

fn parse_signed_player_reply(
    reply: &Value,
    video_id: &str,
    allow_loopback: bool,
) -> Result<ParsedSignedReply, &'static str> {
    let details = reply.get("videoDetails").ok_or("missing_video_details")?;
    if details.get("videoId").and_then(Value::as_str) != Some(video_id) {
        return Err("video_id_mismatch");
    }
    if details.get("isLive").and_then(Value::as_bool) == Some(true)
        || details.get("isLiveContent").and_then(Value::as_bool) == Some(true)
        || details
            .get("isLowLatencyLiveStream")
            .and_then(Value::as_bool)
            == Some(true)
    {
        return Err("live_stream_needs_yt_dlp");
    }
    let duration = details
        .get("lengthSeconds")
        .and_then(|v| {
            v.as_str()
                .and_then(|s| s.parse::<f64>().ok())
                .or_else(|| v.as_f64())
        })
        .filter(|d| d.is_finite() && *d > 0.0)
        .ok_or("missing_duration")?;

    let adaptive = reply
        .pointer("/streamingData/adaptiveFormats")
        .and_then(Value::as_array)
        .ok_or("missing_adaptive_formats")?;

    let mut max_reported_capped_non_hdr_height: Option<u64> = None;
    let mut max_reported_capped_any_height: Option<u64> = None;
    let mut has_blocked_high_drm = false;

    let mut video_candidates: Vec<(u64, u64, bool, bool, u8, u64, TrackCandidate)> = Vec::new();
    let mut audio_candidates: Vec<(bool, bool, bool, u64, TrackCandidate)> = Vec::new();

    for format in adaptive {
        let Some(mime) = format.get("mimeType").and_then(Value::as_str) else {
            continue;
        };
        let major_mime = mime.split(';').next().unwrap_or("").trim();
        let is_video = matches!(major_mime, "video/mp4" | "video/webm");
        let is_audio = matches!(major_mime, "audio/mp4" | "audio/webm");
        let height = format
            .get("height")
            .and_then(Value::as_u64)
            .filter(|h| *h > 0);
        let capped_height = height.filter(|h| *h <= 1080);

        if is_video && let Some(h) = capped_height {
            if !is_hdr_format(format) {
                max_reported_capped_non_hdr_height =
                    Some(max_reported_capped_non_hdr_height.map_or(h, |m| m.max(h)));
            }
            max_reported_capped_any_height =
                Some(max_reported_capped_any_height.map_or(h, |m| m.max(h)));
        }

        if format.get("drmFamilies").is_some() || format.get("targetDurationSec").is_some() {
            if is_video && capped_height.is_some() {
                has_blocked_high_drm = true;
            }
            continue;
        }
        let Some(candidate) = extract_track_candidate(format, mime, allow_loopback) else {
            if is_video && capped_height.is_some() {
                has_blocked_high_drm = true;
            }
            continue;
        };

        if is_video {
            let Some(h) = capped_height else {
                continue;
            };
            let fps = format.get("fps").and_then(Value::as_u64).unwrap_or(0);
            let non_hdr = !is_hdr_format(format);
            let preferred_itag = matches!(
                format.get("itag").and_then(Value::as_u64),
                Some(137 | 248 | 299 | 303 | 399)
            );
            let codec_tier = video_codec_tier(format, mime);
            let bitrate = format.get("bitrate").and_then(Value::as_u64).unwrap_or(0);
            video_candidates.push((
                h,
                fps,
                non_hdr,
                preferred_itag,
                codec_tier,
                bitrate,
                candidate,
            ));
        } else if is_audio {
            let is_default_audio = format
                .pointer("/audioTrack/audioIsDefault")
                .and_then(Value::as_bool)
                != Some(false);
            let is_original = format
                .pointer("/audioTrack/id")
                .and_then(Value::as_str)
                .is_none_or(|id| !id.contains("descriptive"));
            let preferred_itag =
                matches!(format.get("itag").and_then(Value::as_u64), Some(140 | 251));
            let bitrate = format.get("bitrate").and_then(Value::as_u64).unwrap_or(0);
            audio_candidates.push((
                is_default_audio,
                is_original,
                preferred_itag,
                bitrate,
                candidate,
            ));
        }
    }

    let best = video_candidates
        .iter()
        .enumerate()
        .max_by_key(|(_, (h, fps, non_hdr, pref, tier, br, _))| {
            (*h, *fps, *non_hdr, *pref, *tier, *br)
        })
        .map(|(index, _)| index)
        .ok_or("missing_video_track")?;
    let (height, fps, non_hdr, _, tier, _, video) = video_candidates.swap_remove(best);
    // The same picture in AV1 (tier 1) beside H.264 (tier 3), for the viewer to choose.
    let mut av1 = video_candidates
        .into_iter()
        .filter(|(h, f, sdr, _, other, _, _)| {
            tier == 3 && *other == 1 && (*h, *f, *sdr) == (height, fps, non_hdr)
        })
        .max_by_key(|(_, _, _, _, _, bitrate, _)| *bitrate)
        .map(|(_, _, _, _, _, _, candidate)| candidate);
    let chosen_height = video.height.unwrap_or(0);

    // Refuse silent quality downgrade if a higher <=1080p format existed without a playable URL,
    // or if manifests exist alongside sub-1080p selection.
    let expected_ceiling = max_reported_capped_non_hdr_height
        .or(max_reported_capped_any_height)
        .unwrap_or(chosen_height);
    if expected_ceiling > chosen_height {
        return Err("possible_quality_downgrade");
    }
    if chosen_height < 1080
        && (has_blocked_high_drm
            || reply.pointer("/streamingData/hlsManifestUrl").is_some()
            || reply.pointer("/streamingData/dashManifestUrl").is_some())
    {
        return Err("manifest_or_drm_possible_downgrade");
    }

    let audio = audio_candidates
        .into_iter()
        .max_by_key(|(def, orig, pref, br, _)| (*def, *orig, *pref, *br))
        .map(|(_, _, _, _, c)| c)
        .ok_or("missing_audio_track")?;

    let mut n_set = HashSet::new();
    let mut n_challenges = Vec::new();
    let mut sig_set = HashSet::new();
    let mut sig_challenges = Vec::new();
    // At most one more signature to solve. Playback never depends on it.
    av1 = av1.filter(|track| {
        [&video, &audio]
            .iter()
            .any(|needed| needed.n_challenge == track.n_challenge)
    });
    for track in [&video, &audio].into_iter().chain(av1.as_ref()) {
        if let Some(n) = &track.n_challenge
            && n_set.insert(n.clone())
        {
            n_challenges.push(n.clone());
        }
        if let Some(sig) = &track.sig_challenge
            && sig_set.insert(sig.clone())
        {
            sig_challenges.push(sig.clone());
        }
    }
    if n_challenges.len() > MAX_CHALLENGES_PER_KIND
        || sig_challenges.len() > MAX_CHALLENGES_PER_KIND
    {
        return Err("too_many_challenges");
    }

    let description = details
        .get("shortDescription")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let chapters = description
        .as_deref()
        .map(parse_description_chapters)
        .unwrap_or_default();
    let thumbnail_url = details
        .pointer("/thumbnail/thumbnails")
        .and_then(Value::as_array)
        .and_then(|thumbs| {
            thumbs.iter().rev().find_map(|image| {
                direct_url(image.get("url")?.as_str()?, "ytimg.com").map(str::to_owned)
            })
        });

    Ok(ParsedSignedReply {
        video,
        audio,
        av1,
        n_challenges,
        sig_challenges,
        duration,
        title: details
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_owned),
        description,
        thumbnail_url,
        chapters,
    })
}

fn extract_track_candidate(
    format: &Value,
    mime: &str,
    allow_loopback: bool,
) -> Option<TrackCandidate> {
    let (raw_url, sig_challenge, sig_param) =
        if let Some(u) = format.get("url").and_then(Value::as_str) {
            (u.to_owned(), None, String::new())
        } else {
            let cipher_raw = format
                .get("signatureCipher")
                .or_else(|| format.get("cipher"))
                .and_then(Value::as_str)?;
            parse_signature_cipher(cipher_raw)?
        };
    if !is_allowed_media_url(&raw_url, allow_loopback) {
        return None;
    }
    let n_challenge = extract_query_param(&raw_url, "n");
    Some(TrackCandidate {
        raw_url,
        n_challenge,
        sig_challenge,
        sig_param,
        content_length: parse_content_length(format),
        ext: mime_container_ext(mime),
        height: format
            .get("height")
            .and_then(Value::as_u64)
            .filter(|h| *h > 0),
    })
}

fn parse_signature_cipher(raw: &str) -> Option<(String, Option<String>, String)> {
    let mut url: Option<String> = None;
    let mut sig: Option<String> = None;
    let mut sp: Option<String> = None;
    for pair in raw.split('&') {
        let (k, v) = pair.split_once('=')?;
        match k {
            "url" => url = form_url_decode(v),
            "s" => sig = form_url_decode(v),
            "sp" => sp = form_url_decode(v),
            _ => {}
        }
    }
    let url = url.filter(|u| !u.is_empty())?;
    let sig = sig.filter(|s| !s.is_empty())?;
    let sp = sp
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
        .unwrap_or_else(|| "signature".to_owned());
    Some((url, Some(sig), sp))
}

fn extract_query_param(url: &str, key: &str) -> Option<String> {
    let (_, rest) = url.split_once('?')?;
    let query = rest.split('#').next().unwrap_or(rest);
    for pair in query.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        if k == key {
            let decoded = form_url_decode(v)?;
            if !decoded.is_empty() {
                return Some(decoded);
            }
        }
    }
    None
}

fn rewrite_stream_url(
    raw_url: &str,
    solved_n: Option<&str>,
    solved_sig: Option<(&str, &str)>,
) -> Option<String> {
    let (base, rest) = raw_url.split_once('?')?;
    let query = rest.split('#').next().unwrap_or(rest);
    let mut params: Vec<String> = Vec::new();
    let mut wrote_n = false;
    let mut wrote_sig = false;

    for pair in query.split('&').filter(|p| !p.is_empty()) {
        if let Some((k, _)) = pair.split_once('=') {
            if k == "n"
                && let Some(n) = solved_n
            {
                if !wrote_n {
                    params.push(format!("n={}", percent_encode(n)));
                    wrote_n = true;
                }
                continue;
            }
            if let Some((sp, sig)) = solved_sig
                && k == sp
            {
                if !wrote_sig {
                    params.push(format!("{sp}={}", percent_encode(sig)));
                    wrote_sig = true;
                }
                continue;
            }
        }
        params.push(pair.to_owned());
    }
    if let Some((sp, sig)) = solved_sig
        && !wrote_sig
    {
        params.push(format!("{sp}={}", percent_encode(sig)));
    }
    if let Some(n) = solved_n
        && !wrote_n
    {
        params.push(format!("n={}", percent_encode(n)));
    }
    Some(format!("{base}?{}", params.join("&")))
}

fn form_url_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                let hi = (*bytes.get(i + 1)? as char).to_digit(16)?;
                let lo = (*bytes.get(i + 2)? as char).to_digit(16)?;
                out.push(((hi << 4) | lo) as u8);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

fn percent_encode(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    out
}

fn parse_description_chapters(description: &str) -> Vec<ResolvedChapter> {
    let mut parsed: Vec<(f64, String)> = Vec::new();
    for line in description.lines().take(250) {
        let trimmed = line.trim();
        let Some((ts_token, rest)) = trimmed.split_once(char::is_whitespace) else {
            continue;
        };
        let Some(start) = parse_hms_timestamp(ts_token) else {
            continue;
        };
        let title = rest.trim().trim_start_matches(['-', '–', ':', '|']).trim();
        if title.is_empty() {
            continue;
        }
        parsed.push((start, title.chars().take(160).collect()));
    }
    if parsed.len() < 2 {
        return Vec::new();
    }
    parsed.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut chapters: Vec<ResolvedChapter> = parsed
        .into_iter()
        .map(|(start, title)| ResolvedChapter {
            start,
            title: Some(title),
        })
        .collect();
    chapters.dedup_by(|later, earlier| later.start == earlier.start);
    chapters
}

fn parse_hms_timestamp(token: &str) -> Option<f64> {
    let token = token.trim_matches(['[', ']', '(', ')']);
    let mut parts = token.split(':');
    let first = parts.next()?.parse::<u64>().ok()?;
    let second = parts.next()?.parse::<u64>().ok()?;
    let total = match parts.next() {
        None => {
            if second >= 60 {
                return None;
            }
            first * 60 + second
        }
        Some(third_str) => {
            if parts.next().is_some() {
                return None;
            }
            let third = third_str.parse::<u64>().ok()?;
            if second >= 60 || third >= 60 {
                return None;
            }
            first * 3600 + second * 60 + third
        }
    };
    Some(total as f64)
}

/// The `/next` title and chapters for one resolve: already known, or being
/// fetched on a detached thread, so cancellation or a fallback returns
/// without waiting for its timeout. A successful fetch fills the cache even
/// when this resolve no longer waits for it.
enum NextFetch {
    Cached(Box<NextMetadata>),
    Pending(mpsc::Receiver<NextMetadata>),
    Unavailable,
}

impl NextFetch {
    fn start(
        origin: &str,
        video_id: &str,
        cache: &Arc<NextMetadataCache>,
        notify: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Self {
        if let Some(metadata) = cache.get(video_id) {
            crate::open_trace::mark("direct signed metadata reused");
            return Self::Cached(Box::new(metadata));
        }
        let (tx, rx) = mpsc::sync_channel(1);
        let origin = origin.to_owned();
        let video_id = video_id.to_owned();
        let cache = Arc::clone(cache);
        let spawned = std::thread::Builder::new()
            .name("okp-yt-next".to_owned())
            .spawn(move || {
                if let Some(metadata) =
                    fetch_next_metadata(&origin, &video_id, NEXT_METADATA_TIMEOUT)
                {
                    cache.store(&video_id, metadata.clone());
                    let _ = tx.send(metadata);
                }
                drop(tx);
                if let Some(notify) = notify {
                    notify();
                }
            });
        if spawned.is_ok() {
            Self::Pending(rx)
        } else {
            Self::Unavailable
        }
    }
}

/// A cookie-free metadata enrichment for the one stream returned with this receiver.
#[derive(Debug)]
pub struct PendingSignedMetadata {
    receiver: mpsc::Receiver<NextMetadata>,
    stream: Option<Box<ResolvedUrlStream>>,
    reply: Value,
}

impl PendingSignedMetadata {
    /// Create a controllable signed open for tests of shells which drive libmpv directly.
    #[cfg(feature = "loopback-fixtures")]
    pub fn fixture(stream: ResolvedUrlStream, player_reply: Value) -> (Self, impl FnOnce(Value)) {
        let video_id = youtube_access::youtube_video_id(&stream.original_url).unwrap();
        let (sender, receiver) = mpsc::channel();
        let pending = Self {
            receiver,
            stream: Some(Box::new(stream)),
            reply: player_reply,
        };
        (pending, move |reply| {
            let _ = sender.send(parse_next_metadata(&video_id, &reply));
        })
    }

    /// Read the enriched stream once the background request has completed.
    pub fn try_complete(&mut self) -> Result<Box<ResolvedUrlStream>, mpsc::TryRecvError> {
        let metadata = self.receiver.try_recv()?;
        let mut stream = self.stream.take().ok_or(mpsc::TryRecvError::Disconnected)?;
        apply_next_metadata(&mut stream, metadata);
        fill_chapter_storyboard(&mut stream, &self.reply);
        Ok(stream)
    }
}

fn apply_next_metadata(stream: &mut ResolvedUrlStream, metadata: NextMetadata) {
    if let Some(mut page) = metadata.page {
        // The player's own facts win where it has them.
        if let Some(known) = stream.youtube.take() {
            page.update_details(known);
        }
        stream.youtube = Some(page);
    }
    if stream.title.is_none() {
        stream.title = metadata.title;
    }
    if stream.chapters.is_empty() {
        stream.chapters = metadata.chapters;
    }
}

fn fill_chapter_storyboard(stream: &mut ResolvedUrlStream, reply: &Value) {
    if stream.storyboard.is_none() && !stream.chapters.is_empty() {
        stream.storyboard = crate::youtube_storyboard::Storyboard::from_player_reply(
            &stream.original_url,
            reply,
            stream.duration,
            &stream.chapters,
        );
    }
}

/// `None` when the request or its reply failed, so a failure is never cached.
fn fetch_next_metadata(origin: &str, video_id: &str, timeout: Duration) -> Option<NextMetadata> {
    let payload = json!({
        "videoId": video_id,
        "context": {
            "client": {
                "clientName": NEXT_CLIENT_NAME,
                "clientVersion": NEXT_CLIENT_VERSION,
                "hl": "en",
            }
        }
    });
    let agent = cookie_free_agent(timeout);
    let resp = agent
        .post(format!("{origin}{NEXT_PATH}"))
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("User-Agent", "Mozilla/5.0")
        .send(payload.to_string().as_bytes())
        .ok()?;
    if !(200..300).contains(&resp.status().as_u16()) {
        return None;
    }
    let bytes = read_bounded(resp.into_body(), MAX_PLAYER_REPLY_BYTES)?;
    let value = serde_json::from_slice::<Value>(&bytes).ok()?;
    let metadata = parse_next_metadata(video_id, &value);
    if metadata.title.is_some() || metadata.page.is_some() {
        let facts = PageFacts::from_watch_page(
            metadata.title.clone(),
            &watch_page_chapters(&metadata.chapters, metadata.page.as_ref()),
            metadata.page.as_ref(),
        );
        page_facts::remember(&format!("{ORIGIN}/watch?v={video_id}"), facts);
    }
    Some(metadata)
}

fn parse_next_metadata(video_id: &str, value: &Value) -> NextMetadata {
    let (title, chapters) = extract_next_metadata(value);
    let page_url = format!("{ORIGIN}/watch?v={video_id}");
    let page = crate::youtube_watch_page::from_next_reply(&page_url, video_id, value);
    NextMetadata {
        title,
        chapters,
        page,
    }
}

/// The chapters of a watch page: its own list, or else the one in the description, which YouTube
/// makes chapters of when it begins at 0:00.
fn watch_page_chapters(
    listed: &[ResolvedChapter],
    page: Option<&youtube_access::YoutubeVideo>,
) -> Vec<ResolvedChapter> {
    if !listed.is_empty() {
        return listed.to_vec();
    }
    page.and_then(|page| page.description.as_deref())
        .map(parse_description_chapters)
        .filter(|chapters| chapters.first().is_some_and(|first| first.start == 0.0))
        .unwrap_or_default()
}

/// Read the public page of the YouTube video `url` into [`crate::page_facts`], without cookies.
/// Blocks for up to [`WATCH_PAGE_WAIT`].
pub(crate) fn fetch_page_facts(url: &str) -> Option<()> {
    let metadata = fetch_next_metadata(ORIGIN, &youtube_video_id(url)?, WATCH_PAGE_WAIT)?;
    (metadata.title.is_some() || metadata.page.is_some()).then_some(())
}

/// The public description, channel, date and counts of a YouTube page, read
/// without cookies. Blocks for up to [`WATCH_PAGE_WAIT`]; `None` when YouTube
/// did not answer with them.
#[must_use]
pub fn fetch_watch_page(page_url: &str) -> Option<youtube_access::YoutubeVideo> {
    let video_id = youtube_video_id(page_url)?;
    fetch_next_metadata(ORIGIN, &video_id, WATCH_PAGE_WAIT)?.page
}

fn renderer_text(value: &Value) -> Option<String> {
    if let Some(text) = value.get("simpleText").and_then(Value::as_str) {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    if let Some(runs) = value.get("runs").and_then(Value::as_array) {
        let joined: String = runs
            .iter()
            .filter_map(|run| run.get("text").and_then(Value::as_str))
            .collect();
        let trimmed = joined.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    None
}

fn extract_next_metadata(root: &Value) -> (Option<String>, Vec<ResolvedChapter>) {
    let mut title: Option<String> = None;
    let mut chapters: Vec<ResolvedChapter> = Vec::new();
    let mut visited = 0usize;

    fn walk(
        node: &Value,
        depth: usize,
        visited: &mut usize,
        title: &mut Option<String>,
        chapters: &mut Vec<ResolvedChapter>,
    ) {
        if depth > MAX_NEXT_DEPTH || *visited >= MAX_NEXT_NODES {
            return;
        }
        *visited += 1;
        match node {
            Value::Object(map) => {
                if title.is_none()
                    && let Some(primary) = map.get("videoPrimaryInfoRenderer")
                    && let Some(text) = primary.get("title").and_then(renderer_text)
                {
                    *title = Some(text);
                }
                if chapters.len() < MAX_NEXT_CHAPTERS
                    && let Some(ch) = map.get("chapterRenderer")
                    && let Some(ms) = ch.get("timeRangeStartMillis").and_then(|v| {
                        v.as_u64()
                            .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
                    })
                {
                    let start = (ms as f64) / 1000.0;
                    if start.is_finite() && start >= 0.0 {
                        chapters.push(ResolvedChapter {
                            start,
                            title: ch.get("title").and_then(renderer_text),
                        });
                    }
                }
                for child in map.values() {
                    walk(child, depth + 1, visited, title, chapters);
                }
            }
            Value::Array(items) => {
                for item in items {
                    walk(item, depth + 1, visited, title, chapters);
                }
            }
            _ => {}
        }
    }

    walk(root, 0, &mut visited, &mut title, &mut chapters);
    chapters.sort_by(|a, b| a.start.total_cmp(&b.start));
    chapters.dedup_by(|later, earlier| (later.start - earlier.start).abs() < 0.001);
    chapters.truncate(MAX_NEXT_CHAPTERS);
    (title, chapters)
}

fn build_resolved_stream(
    original_url: &str,
    video_id: &str,
    reply: &Value,
    parsed: ParsedSignedReply,
    video_url: String,
    audio_url: String,
) -> ResolvedUrlStream {
    let youtube = youtube_access::YoutubeVideo::from_page(
        original_url,
        Some(video_id),
        parsed.description.as_deref(),
    )
    .map(|video| video.with_details(crate::youtube_direct::page_details_from_player_reply(reply)));
    let storyboard_timeline =
        crate::youtube_storyboard_timeline::StoryboardTimeline::from_player_reply(
            original_url,
            reply,
            Some(parsed.duration),
        )
        .map(std::sync::Arc::new);
    let resolved = ResolvedUrlStream {
        original_url: original_url.to_owned(),
        media_url: video_url,
        audio_url: Some(audio_url),
        title: parsed.title,
        youtube,
        web_page: None,
        duration: Some(parsed.duration),
        is_live: false,
        user_agent: Some(TV_DOWNGRADED_UA.to_owned()),
        referrer: None,
        chapters: parsed.chapters,
        thumbnail_url: parsed.thumbnail_url,
        storyboard: None,
        storyboard_timeline,
        media_content_length: parsed.video.content_length,
        audio_content_length: parsed.audio.content_length,
        media_ext: parsed.video.ext,
        audio_ext: parsed.audio.ext,
        video_height: parsed.video.height,
        av1: None,
    };
    crate::youtube_captions::remember_player_reply(original_url, reply);
    // Often without the chapters, which the watch page then names.
    crate::page_facts::remember_stream(&resolved, false);
    resolved
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_watch_page_without_a_list_names_its_chapters_in_the_description() {
        let page = |text: &str| {
            youtube_access::YoutubeVideo::from_page(
                "https://youtu.be/aqz-KE-bpKQ",
                None,
                Some(text),
            )
        };
        let starts = |listed: &[ResolvedChapter], text: &str| -> Vec<f64> {
            watch_page_chapters(listed, page(text).as_ref())
                .iter()
                .map(|chapter| chapter.start)
                .collect()
        };
        let listed = [ResolvedChapter {
            start: 7.0,
            title: None,
        }];

        assert_eq!(starts(&[], "0:00 Intro\n1:30 Song"), [0.0, 90.0]);
        assert_eq!(starts(&listed, "0:00 Intro\n1:30 Song"), [7.0]);
        assert_eq!(starts(&[], "1:30 the best part\n4:00 the end"), [0.0; 0]);
        assert!(watch_page_chapters(&[], None).is_empty());
    }

    #[test]
    fn parse_helpers_handle_escaped_iframe_api_and_sts_boundaries() {
        let escaped = r#"scriptUrl = 'https:\/\/www.youtube.com\/s\/player\/1ba5f3ca\/www-widgetapi.vflset\/www-widgetapi.js';"#;
        assert_eq!(
            parse_iframe_api_player_id(escaped).as_deref(),
            Some("1ba5f3ca")
        );
        assert_eq!(
            extract_signature_timestamp("var a={posts:99999,sts:20438};"),
            Some(20438)
        );
        assert_eq!(
            extract_signature_timestamp(r#"{"signatureTimestamp":20512}"#),
            Some(20512)
        );
        assert_eq!(extract_signature_timestamp("var a={posts:99999};"), None);
    }

    /// #1357: the signed-in fast route carries the same validated hover
    /// storyboard as the guest route and the extractor's formats.
    #[test]
    fn signed_reply_keeps_the_validated_storyboard_for_hover_previews() {
        let id = "aqz-KE-bpKQ";
        let url = "https://www.youtube.com/watch?v=aqz-KE-bpKQ";
        let base = "https://i.ytimg.com/sb/aqz-KE-bpKQ/storyboard3_L$L/$N.jpg?sqp=fixture";
        let video_url = "https://v1.googlevideo.com/videoplayback?itag=137";
        let audio_url = "https://v2.googlevideo.com/videoplayback?itag=251";
        let mut reply = json!({
            "playabilityStatus": { "status": "OK" },
            "videoDetails": { "videoId": id, "title": "Fixture", "lengthSeconds": "60" },
            "streamingData": { "adaptiveFormats": [
                { "itag": 137, "mimeType": "video/mp4", "url": video_url, "height": 1080 },
                { "itag": 251, "mimeType": "audio/webm", "url": audio_url }
            ] },
            "storyboards": { "playerStoryboardSpecRenderer": {
                "spec": format!("{base}|48#27#100#10#10#0#default#rs$a0|160#90#30#5#5#2000#M$M#rs$a1")
            } }
        });
        let build = |reply: &Value| {
            let parsed = parse_signed_player_reply(reply, id, false).unwrap();
            build_resolved_stream(
                url,
                id,
                reply,
                parsed,
                video_url.to_owned(),
                audio_url.to_owned(),
            )
        };
        let stream = build(&reply);
        let timeline = stream
            .storyboard_timeline
            .expect("signed-in Innertube reply must carry hover storyboard");
        assert_eq!(timeline.cell_start(5.5), Some(4.0));

        // A spec on another host never reaches the worker; playback is unaffected.
        reply["storyboards"]["playerStoryboardSpecRenderer"]["spec"] =
            json!("https://evil.example/sb/aqz-KE-bpKQ/L$L/$N.jpg?x|160#90#30#5#5#2000#M$M#rs$x");
        let stream = build(&reply);
        assert!(stream.storyboard_timeline.is_none());
        assert_eq!(stream.duration, Some(60.0));
    }

    #[cfg(unix)]
    mod unix_loopback_tests {
        use super::*;
        use std::io::{BufRead, BufReader, ErrorKind, Write};
        use std::net::TcpListener;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::thread;

        fn setup_mock_broker(root: &Path, cache_dir: &Path) -> Arc<EjsBroker> {
            let yt_dlp = root.join("yt-dlp/current/yt-dlp");
            let solver = root.join("yt-dlp/current/_internal/yt_dlp_ejs/yt/solver");
            fs::create_dir_all(&solver).unwrap();
            okp_test_fixtures::write_executable(&yt_dlp, "#!/bin/sh\nexit 0\n");
            fs::write(solver.join("lib.min.js"), "const lib = 1;\n").unwrap();
            fs::write(solver.join("core.min.js"), "const core = 1;\n").unwrap();

            let worker_py = root.join("mock_worker.py");
            fs::write(
                &worker_py,
                r#"import json, re, sys
txt = open(sys.argv[1], encoding="utf-8").read()
nonce = re.search(r'const NONCE = "([^"]+)"', txt).group(1)
print(f"OKP_EJS_FRAME:{nonce}:0:" + json.dumps({"ok": True, "ready": True}), flush=True)
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    rid = req.get("id", 0)
    if req.get("op") == "load_preprocessed":
        print(f"OKP_EJS_FRAME:{nonce}:{rid}:" + json.dumps({"ok": True}), flush=True)
        continue
    resps = []
    for r in req.get("requests", []):
        kind = r["type"]
        resps.append({
            "type": "result",
            "data": {c: f"solved_{kind}_{c}" for c in r.get("challenges", [])},
        })
    out = {"type": "result", "responses": resps}
    if req.get("op") == "preprocess":
        out["preprocessed_player"] = "PP:" + req.get("player", "")
    print(f"OKP_EJS_FRAME:{nonce}:{rid}:" + json.dumps({"ok": True, "result": out}), flush=True)
"#,
            )
            .unwrap();

            let fake_deno = root.join("deno");
            let shim = format!(
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'deno 2.9.9'; exit 0; fi\nfor a in \"$@\"; do last=\"$a\"; done\nexec python3 '{}' \"$last\"\n",
                worker_py.display()
            );
            okp_test_fixtures::write_executable(&fake_deno, shim);

            let broker = EjsBroker::start(&yt_dlp, &fake_deno, Some(cache_dir)).unwrap();
            assert!(broker.wait_worker_ready_for_test());
            broker
        }

        fn auth_cookies() -> Vec<WebCookie> {
            vec![
                WebCookie {
                    name: "LOGIN_INFO".to_owned(),
                    value: "logged".to_owned(),
                    domain: ".youtube.com".to_owned(),
                    path: "/".to_owned(),
                    secure: true,
                    http_only: true,
                    expires: None,
                },
                WebCookie {
                    name: "SAPISID".to_owned(),
                    value: "secret_sap".to_owned(),
                    domain: ".youtube.com".to_owned(),
                    path: "/".to_owned(),
                    secure: true,
                    http_only: false,
                    expires: None,
                },
            ]
        }

        fn read_http_request(stream: &mut std::net::TcpStream) -> (String, String, String) {
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut first_line = String::new();
            assert_ne!(reader.read_line(&mut first_line).unwrap(), 0);
            let mut headers = String::new();
            let mut content_len = 0usize;
            loop {
                let mut line = String::new();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" || line == "\n" {
                    break;
                }
                if let Some((k, v)) = line.split_once(':')
                    && k.trim().eq_ignore_ascii_case("content-length")
                {
                    content_len = v.trim().parse().unwrap_or(0);
                }
                headers.push_str(&line);
            }
            let mut body_buf = vec![0u8; content_len];
            if content_len > 0 {
                std::io::Read::read_exact(&mut reader, &mut body_buf).unwrap();
            }
            let body = String::from_utf8_lossy(&body_buf).into_owned();
            (first_line, headers, body)
        }

        #[test]
        fn direct_signed_loopback_solves_cipher_n_isolates_cookies_and_caches_player_js() {
            let root = okp_test_fixtures::unique_temp_dir("okp-direct-signed-hit");
            let ejs_cache = root.path().join("yt-ejs-account");
            let broker = setup_mock_broker(root.path(), &ejs_cache);
            let player_cache = SignedPlayerCache::default();

            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let origin = format!("http://{}", listener.local_addr().unwrap());

            let iframe_hits = Arc::new(AtomicUsize::new(0));
            let base_js_hits = Arc::new(AtomicUsize::new(0));
            let player_hits = Arc::new(AtomicUsize::new(0));
            let stop_server = Arc::new(std::sync::atomic::AtomicBool::new(false));

            let origin_srv = origin.clone();
            let iframe_srv = Arc::clone(&iframe_hits);
            let js_srv = Arc::clone(&base_js_hits);
            let pl_srv = Arc::clone(&player_hits);
            let stop_srv = Arc::clone(&stop_server);

            let srv = thread::spawn(move || {
                let video_payload = vec![b'V'; 64 * 1024];
                let audio_payload = vec![b'A'; 32 * 1024];
                while !stop_srv.load(Ordering::Acquire) {
                    let (mut sock, _) = match listener.accept() {
                        Ok(pair) => pair,
                        Err(e) if e.kind() == ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(1));
                            continue;
                        }
                        Err(_) => break,
                    };
                    sock.set_nonblocking(false).unwrap();
                    let (first_line, headers, req_body) = read_http_request(&mut sock);
                    let target = first_line.split_whitespace().nth(1).unwrap_or("");
                    let lower_hdrs = headers.to_ascii_lowercase();

                    if target == "/iframe_api" {
                        iframe_srv.fetch_add(1, Ordering::AcqRel);
                        assert!(
                            !lower_hdrs.contains("\ncookie:") && !lower_hdrs.starts_with("cookie:"),
                            "cookie leaked to iframe_api: {headers}"
                        );
                        assert!(
                            !lower_hdrs.contains("authorization:"),
                            "auth leaked to iframe_api: {headers}"
                        );
                        let body = r#"var url='https:\/\/www.youtube.com\/s\/player\/1ba5f3ca\/www-widgetapi.js';"#;
                        let _ = write!(
                            sock,
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                    } else if target.starts_with("/s/player/1ba5f3ca/") {
                        js_srv.fetch_add(1, Ordering::AcqRel);
                        assert!(
                            !lower_hdrs.contains("cookie:"),
                            "cookie leaked to base.js: {headers}"
                        );
                        assert!(
                            !lower_hdrs.contains("authorization:"),
                            "auth leaked to base.js: {headers}"
                        );
                        let body = "var _yt_player={signatureTimestamp:20438};";
                        let _ = write!(
                            sock,
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                    } else if target.starts_with("/youtubei/v1/player") {
                        pl_srv.fetch_add(1, Ordering::AcqRel);
                        assert!(
                            lower_hdrs.contains("cookie:")
                                && headers.contains("SAPISID=secret_sap")
                        );
                        assert!(headers.contains("SAPISIDHASH "));
                        assert!(lower_hdrs.contains("x-youtube-client-name: 7"));
                        let req_json: Value = serde_json::from_str(&req_body).unwrap();
                        assert_eq!(
                            req_json["playbackContext"]["contentPlaybackContext"]["signatureTimestamp"],
                            20438
                        );
                        let vid = req_json["videoId"].as_str().unwrap();
                        let encoded_v_inner = percent_encode(&format!(
                            "{origin_srv}/videoplayback?id={vid}&n=NVID1&mime=video"
                        ));
                        let a_url =
                            format!("{origin_srv}/videoplayback?id={vid}&n=NAUD1&mime=audio");
                        let reply = json!({
                            "playabilityStatus": { "status": "OK" },
                            "videoDetails": {
                                "videoId": vid,
                                "title": format!("Title-{vid}"),
                                "lengthSeconds": "120",
                                "shortDescription": "0:00 Intro\n1:00 Middle",
                                "thumbnail": { "thumbnails": [{ "url": "https://i.ytimg.com/vi/test/hqdefault.jpg" }] }
                            },
                            "streamingData": {
                                "adaptiveFormats": [
                                    {
                                        "itag": 299,
                                        "mimeType": "video/mp4; codecs=\"avc1.64002a\"",
                                        "height": 1080,
                                        "fps": 60,
                                        "bitrate": 4000000,
                                        "contentLength": video_payload.len().to_string(),
                                        "signatureCipher": format!("s=ENC_SIG_1&sp=sig&url={encoded_v_inner}")
                                    },
                                    {
                                        "itag": 399,
                                        "mimeType": "video/mp4; codecs=\"av01.0.09M.08\"",
                                        "height": 1080,
                                        "fps": 60,
                                        "bitrate": 3000000,
                                        "url": format!("{origin_srv}/videoplayback?id={vid}&n=NAV1&mime=video")
                                    },
                                    {
                                        "itag": 251,
                                        "mimeType": "audio/webm; codecs=\"opus\"",
                                        "bitrate": 160000,
                                        "contentLength": audio_payload.len().to_string(),
                                        "audioTrack": { "audioIsDefault": true },
                                        "url": a_url
                                    }
                                ]
                            }
                        });
                        let body = reply.to_string();
                        let _ = write!(
                            sock,
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                    } else if target.starts_with("/videoplayback") {
                        assert!(
                            !lower_hdrs.contains("cookie:"),
                            "cookie leaked to media CDN: {headers}"
                        );
                        assert!(
                            !lower_hdrs.contains("authorization:"),
                            "auth leaked to media CDN: {headers}"
                        );
                        assert!(target.contains("n=solved_n_"));
                        let payload = if target.contains("mime=audio") {
                            assert!(
                                target.contains("id=aqz-KE-bpKQ")
                                    || target.contains("id=LXb3EKWsInQ")
                            );
                            &audio_payload
                        } else {
                            assert!(target.contains("sig=solved_sig_ENC_SIG_1"));
                            &video_payload
                        };
                        let total = payload.len();
                        let end = total.min(1024) - 1;
                        let hdr = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-{end}/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            end + 1
                        );
                        let _ = sock.write_all(hdr.as_bytes());
                        let _ = sock.write_all(&payload[..=end]);
                    }
                }
            });

            let direct = DirectSignedPlayer::for_loopback_test(origin);
            let control = ResolveControl::new();
            let cookies = auth_cookies();

            // 1st open (cold player cache): fetches iframe_api + base.js once, solves via EjsBroker.
            let out1 = direct.resolve_vod(
                "https://www.youtube.com/watch?v=aqz-KE-bpKQ",
                &cookies,
                &broker,
                &player_cache,
                Some(&ejs_cache),
                &control,
            );
            let DirectSignedOutcome::Resolved {
                stream: s1,
                probed_tracks: p1,
                ..
            } = out1
            else {
                panic!("expected Resolved on 1st open, got {out1:?}");
            };
            assert_eq!(s1.video_height, Some(1080));
            assert_eq!(s1.chapters.len(), 2);
            assert!(s1.media_url.contains("n=solved_n_NVID1"));
            assert!(s1.media_url.contains("sig=solved_sig_ENC_SIG_1"));
            assert_eq!(s1.user_agent.as_deref(), Some(TV_DOWNGRADED_UA));
            assert!(p1.as_deref().is_some_and(ProbedVodTracks::is_isolated));
            assert_eq!(iframe_hits.load(Ordering::Acquire), 1);
            assert_eq!(base_js_hits.load(Ordering::Acquire), 1);
            assert_eq!(player_hits.load(Ordering::Acquire), 1);

            // 2nd open on a brand-new video: skips both /iframe_api and /base.js!
            let out2 = direct.resolve_vod(
                "https://www.youtube.com/watch?v=LXb3EKWsInQ",
                &cookies,
                &broker,
                &player_cache,
                Some(&ejs_cache),
                &control,
            );
            let DirectSignedOutcome::Resolved {
                stream: s2,
                probed_tracks: p2,
                ..
            } = out2
            else {
                panic!("expected Resolved on 2nd open, got {out2:?}");
            };
            assert_eq!(s2.title.as_deref(), Some("Title-LXb3EKWsInQ"));
            assert!(p2.as_deref().is_some_and(ProbedVodTracks::is_isolated));
            assert_eq!(iframe_hits.load(Ordering::Acquire), 1);
            assert_eq!(base_js_hits.load(Ordering::Acquire), 1);
            assert_eq!(player_hits.load(Ordering::Acquire), 2);

            stop_server.store(true, Ordering::Release);
            srv.join().unwrap();
        }

        #[test]
        fn direct_signed_login_required_returns_login_required_without_fallback() {
            let root = okp_test_fixtures::unique_temp_dir("okp-direct-signed-login");
            let ejs_cache = root.path().join("yt-ejs-account");
            let broker = setup_mock_broker(root.path(), &ejs_cache);
            let player_cache = SignedPlayerCache::default();
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs();
            player_cache.store(Some(&ejs_cache), "1ba5f3ca", 20438, now);
            broker
                .solve_direct_by_key(
                    "tvd-1ba5f3ca",
                    Some("player"),
                    &[EjsDirectRequest {
                        kind: "n".to_owned(),
                        challenges: vec!["seed".to_owned()],
                    }],
                    true,
                    WorkerPriority::Foreground,
                )
                .unwrap();

            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let origin = format!("http://{}", listener.local_addr().unwrap());
            let srv = thread::spawn(move || {
                let (mut sock, _) = listener.accept().unwrap();
                let (first_line, _, _) = read_http_request(&mut sock);
                assert!(first_line.starts_with("POST /youtubei/v1/player"));
                let body = json!({
                    "playabilityStatus": {
                        "status": "LOGIN_REQUIRED",
                        "reason": "Sign in to confirm your age"
                    }
                })
                .to_string();
                let _ = write!(
                    sock,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });

            let direct = DirectSignedPlayer::for_loopback_test(origin);
            let cookies = auth_cookies();
            // Even when player_cache would be valid at current Unix time, LOGIN_REQUIRED returns LoginRequired.
            let out = direct.resolve_vod(
                "https://www.youtube.com/watch?v=aqz-KE-bpKQ",
                &cookies,
                &broker,
                &player_cache,
                None,
                &ResolveControl::new(),
            );
            srv.join().unwrap();
            assert!(matches!(
                out,
                DirectSignedOutcome::LoginRequired(ref reason)
                    if reason.contains("confirm your age")
            ));
        }

        #[test]
        fn direct_signed_live_drm_or_higher_unplayable_format_falls_back_to_yt_dlp() {
            let live_reply = json!({
                "playabilityStatus": { "status": "OK" },
                "videoDetails": { "videoId": "aqz-KE-bpKQ", "isLive": true, "lengthSeconds": "0" },
                "streamingData": { "adaptiveFormats": [] }
            });
            assert_eq!(
                parse_signed_player_reply(&live_reply, "aqz-KE-bpKQ", true).err(),
                Some("live_stream_needs_yt_dlp")
            );

            // 1080p is DRM-locked and only 360p has an HTTPS URL: refuse silent downgrade.
            let downgraded_reply = json!({
                "playabilityStatus": { "status": "OK" },
                "videoDetails": { "videoId": "aqz-KE-bpKQ", "lengthSeconds": "120" },
                "streamingData": {
                    "adaptiveFormats": [
                        {
                            "itag": 137,
                            "mimeType": "video/mp4",
                            "height": 1080,
                            "drmFamilies": ["WIDEVINE"],
                            "url": "http://127.0.0.1:9/videoplayback?n=abc"
                        },
                        {
                            "itag": 134,
                            "mimeType": "video/mp4",
                            "height": 360,
                            "url": "http://127.0.0.1:9/videoplayback?n=abc"
                        },
                        {
                            "itag": 251,
                            "mimeType": "audio/webm",
                            "url": "http://127.0.0.1:9/videoplayback?n=abc"
                        }
                    ]
                }
            });
            assert_eq!(
                parse_signed_player_reply(&downgraded_reply, "aqz-KE-bpKQ", true).err(),
                Some("possible_quality_downgrade")
            );
        }

        fn finish_next(outcome: DirectSignedOutcome) -> Box<ResolvedUrlStream> {
            let DirectSignedOutcome::Resolved {
                stream,
                pending_metadata,
                ..
            } = outcome
            else {
                panic!("expected Resolved, got {outcome:?}");
            };
            let Some(mut pending) = pending_metadata else {
                return stream;
            };
            let deadline = Instant::now() + NEXT_METADATA_TIMEOUT;
            loop {
                match pending.try_complete() {
                    Ok(stream) => return stream,
                    Err(mpsc::TryRecvError::Empty) if Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("metadata unavailable: {error}"),
                }
            }
        }

        #[test]
        fn direct_signed_fetches_title_and_chapters_from_next_without_cookies_once_per_video() {
            let root = okp_test_fixtures::unique_temp_dir("okp-direct-signed-next");
            let ejs_cache = root.path().join("yt-ejs-account");
            let broker = setup_mock_broker(root.path(), &ejs_cache);
            let player_cache = SignedPlayerCache::default();

            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let origin = format!("http://127.0.0.1:{port}");
            let origin_srv = origin.clone();
            let next_hits = Arc::new(AtomicUsize::new(0));
            let next_srv = Arc::clone(&next_hits);
            let stop_server = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let stop_srv = Arc::clone(&stop_server);

            let video_payload = vec![0x11u8; 4096];
            let audio_payload = vec![0x22u8; 4096];

            let srv = thread::spawn(move || {
                listener.set_nonblocking(true).unwrap();
                while !stop_srv.load(Ordering::Acquire) {
                    let (mut sock, _) = match listener.accept() {
                        Ok(pair) => pair,
                        Err(e) if e.kind() == ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(1));
                            continue;
                        }
                        Err(_) => break,
                    };
                    sock.set_nonblocking(false).unwrap();
                    let (first_line, headers, req_body) = read_http_request(&mut sock);
                    let target = first_line.split_whitespace().nth(1).unwrap_or("");
                    let lower_hdrs = headers.to_ascii_lowercase();

                    if target == "/iframe_api" {
                        let body = r#"var url='https:\/\/www.youtube.com\/s\/player\/1ba5f3ca\/www-widgetapi.js';"#;
                        let _ = write!(
                            sock,
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                    } else if target.starts_with("/s/player/1ba5f3ca/") {
                        let body = "var _yt_player={signatureTimestamp:20438};";
                        let _ = write!(
                            sock,
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                    } else if target.starts_with("/youtubei/v1/player") {
                        let req_json: Value = serde_json::from_str(&req_body).unwrap();
                        let vid = req_json["videoId"].as_str().unwrap();
                        let reply = json!({
                            "playabilityStatus": { "status": "OK" },
                            "videoDetails": {
                                "videoId": vid,
                                "lengthSeconds": "300"
                            },
                            "streamingData": {
                                "adaptiveFormats": [
                                    {
                                        "itag": 299,
                                        "mimeType": "video/mp4; codecs=\"avc1.64002a\"",
                                        "height": 1080,
                                        "fps": 60,
                                        "bitrate": 4000000,
                                        "contentLength": video_payload.len().to_string(),
                                        "url": format!("{origin_srv}/videoplayback?id={vid}&n=NV1&mime=video")
                                    },
                                    {
                                        "itag": 251,
                                        "mimeType": "audio/webm; codecs=\"opus\"",
                                        "bitrate": 160000,
                                        "contentLength": audio_payload.len().to_string(),
                                        "audioTrack": { "audioIsDefault": true },
                                        "url": format!("{origin_srv}/videoplayback?id={vid}&n=NA1&mime=audio")
                                    }
                                ]
                            }
                        });
                        let body = reply.to_string();
                        let _ = write!(
                            sock,
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                    } else if target.starts_with("/youtubei/v1/next") {
                        next_srv.fetch_add(1, Ordering::AcqRel);
                        assert!(
                            !lower_hdrs.contains("cookie:"),
                            "cookie leaked to /youtubei/v1/next: {headers}"
                        );
                        assert!(
                            !lower_hdrs.contains("authorization:"),
                            "auth leaked to /youtubei/v1/next: {headers}"
                        );
                        let body = json!({
                            "contents": {
                                "twoColumnWatchNextResults": {
                                    "results": {
                                        "results": {
                                            "contents": [
                                                {
                                                    "videoPrimaryInfoRenderer": {
                                                        "title": { "runs": [{ "text": "Real " }, { "text": "YouTube Title" }] },
                                                        "dateText": { "simpleText": "Oct 31, 2026" },
                                                        "viewCount": { "videoViewCountRenderer": {
                                                            "viewCount": { "simpleText": "2,323,066 views" }
                                                        } }
                                                    }
                                                },
                                                {
                                                    "videoSecondaryInfoRenderer": {
                                                        "owner": { "videoOwnerRenderer": {
                                                            "title": { "runs": [{ "text": "Fixture Channel" }] }
                                                        } },
                                                        "attributedDescription": { "content": "Fixture description" }
                                                    }
                                                }
                                            ]
                                        }
                                    }
                                }
                            },
                            "playerOverlays": {
                                "chapters": [
                                    { "chapterRenderer": { "timeRangeStartMillis": "0", "title": { "simpleText": "Opening" } } },
                                    { "chapterRenderer": { "timeRangeStartMillis": 95000, "title": { "runs": [{ "text": "Main Topic" }] } } }
                                ]
                            }
                        })
                        .to_string();
                        thread::spawn(move || {
                            thread::sleep(Duration::from_secs(2));
                            let _ = write!(
                                sock,
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                        });
                    } else if target.starts_with("/videoplayback") {
                        let payload = if target.contains("mime=audio") {
                            &audio_payload
                        } else {
                            &video_payload
                        };
                        let total = payload.len();
                        let end = total.min(1024) - 1;
                        let hdr = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-{end}/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            end + 1
                        );
                        let _ = sock.write_all(hdr.as_bytes());
                        let _ = sock.write_all(&payload[..=end]);
                    }
                }
            });

            let direct = DirectSignedPlayer::for_loopback_test(origin);
            let resolve = |id: &str| {
                direct.resolve_vod(
                    &format!("https://www.youtube.com/watch?v={id}"),
                    &auth_cookies(),
                    &broker,
                    &player_cache,
                    Some(&ejs_cache),
                    &ResolveControl::new(),
                )
            };
            let started = Instant::now();
            let out = resolve("aqz-KE-bpKQ");
            let startup = started.elapsed();
            eprintln!("signed direct loopback ready in {} ms", startup.as_millis());
            assert!(startup < Duration::from_millis(1500), "waited for /next");
            assert!(
                matches!(&out, DirectSignedOutcome::Resolved { stream, pending_metadata: Some(_), .. }
                if stream.title.is_none() && stream.chapters.is_empty())
            );
            let stream = finish_next(out);
            // Another signed stream for the same video reuses the public metadata (#1316).
            let reopened = resolve("aqz-KE-bpKQ");
            let next_after_reopen = next_hits.load(Ordering::Acquire);
            let other = finish_next(resolve("LXb3EKWsInQ"));
            stop_server.store(true, Ordering::Release);
            srv.join().unwrap();
            assert_eq!(stream.title.as_deref(), Some("Real YouTube Title"));
            assert_eq!(stream.chapters.len(), 2);
            assert_eq!(stream.chapters[0].start, 0.0);
            assert_eq!(stream.chapters[0].title.as_deref(), Some("Opening"));
            assert_eq!(stream.chapters[1].start, 95.0);
            assert_eq!(stream.chapters[1].title.as_deref(), Some("Main Topic"));
            let DirectSignedOutcome::Resolved {
                stream: reopened, ..
            } = reopened
            else {
                panic!("expected Resolved on reopen, got {reopened:?}");
            };
            assert_eq!(reopened.title.as_deref(), Some("Real YouTube Title"));
            // The signed player reply names none of these (#1407).
            for stream in [&stream, &reopened] {
                let page = stream.youtube.as_ref().unwrap();
                assert_eq!(page.description.as_deref(), Some("Fixture description"));
                assert_eq!(page.details.channel.as_deref(), Some("Fixture Channel"));
                assert_eq!(page.details.published.as_deref(), Some("2026-10-31"));
                assert_eq!(page.details.view_count, Some(2_323_066));
            }
            assert_eq!(reopened.chapters, stream.chapters);
            assert_eq!(next_after_reopen, 1, "a reopen must not fetch /next again");
            assert_eq!(other.title.as_deref(), Some("Real YouTube Title"));
            assert_eq!(next_hits.load(Ordering::Acquire), 2);
            assert!(
                stream.storyboard.is_none(),
                "negative control: no storyboard spec in player reply must yield None"
            );
        }

        #[test]
        fn direct_signed_extracts_storyboard_for_next_chapters() {
            let root = okp_test_fixtures::unique_temp_dir("okp-direct-signed-sb");
            let ejs_cache = root.path().join("yt-ejs-account");
            let broker = setup_mock_broker(root.path(), &ejs_cache);
            let player_cache = SignedPlayerCache::default();

            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let origin = format!("http://{}", listener.local_addr().unwrap());
            let stop_server = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let origin_srv = origin.clone();
            let stop_srv = Arc::clone(&stop_server);
            let video_payload = vec![0x11u8; 4096];
            let audio_payload = vec![0x22u8; 4096];

            let srv = thread::spawn(move || {
                listener.set_nonblocking(true).unwrap();
                while !stop_srv.load(Ordering::Acquire) {
                    let (mut sock, _) = match listener.accept() {
                        Ok(pair) => pair,
                        Err(e) if e.kind() == ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(1));
                            continue;
                        }
                        Err(_) => break,
                    };
                    sock.set_nonblocking(false).unwrap();
                    let (first_line, _headers, req_body) = read_http_request(&mut sock);
                    let target = first_line.split_whitespace().nth(1).unwrap_or("");

                    if target == "/iframe_api" {
                        let body = r#"var url='https:\/\/www.youtube.com\/s\/player\/1ba5f3ca\/www-widgetapi.js';"#;
                        let _ = write!(
                            sock,
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                    } else if target.starts_with("/s/player/1ba5f3ca/") {
                        let body = "var _yt_player={signatureTimestamp:20438};";
                        let _ = write!(
                            sock,
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                    } else if target.starts_with("/youtubei/v1/player") {
                        let req_json: Value = serde_json::from_str(&req_body).unwrap();
                        let vid = req_json["videoId"].as_str().unwrap();
                        let spec = format!(
                            "https://i.ytimg.com/sb/{vid}/storyboard3_L$L/$N.jpg?sqp=-oaymwENSDfyq4qpAwIriAEAkqAHAA==|48#27#100#10#10#0#default#rs$sig0|80#45#60#10#10#5000#M$M#rs$sig1|160#90#60#5#5#5000#M$M#rs$sig2"
                        );
                        let reply = json!({
                            "playabilityStatus": { "status": "OK" },
                            "videoDetails": {
                                "videoId": vid,
                                "lengthSeconds": "300"
                            },
                            "storyboards": {
                                "playerStoryboardSpecRenderer": {
                                    "spec": spec
                                }
                            },
                            "streamingData": {
                                "adaptiveFormats": [
                                    {
                                        "itag": 299,
                                        "mimeType": "video/mp4; codecs=\"avc1.64002a\"",
                                        "height": 1080,
                                        "fps": 60,
                                        "bitrate": 4000000,
                                        "contentLength": video_payload.len().to_string(),
                                        "url": format!("{origin_srv}/videoplayback?id={vid}&n=NV1&mime=video")
                                    },
                                    {
                                        "itag": 251,
                                        "mimeType": "audio/webm; codecs=\"opus\"",
                                        "bitrate": 160000,
                                        "contentLength": audio_payload.len().to_string(),
                                        "audioTrack": { "audioIsDefault": true },
                                        "url": format!("{origin_srv}/videoplayback?id={vid}&n=NA1&mime=audio")
                                    }
                                ]
                            }
                        });
                        let body = reply.to_string();
                        let _ = write!(
                            sock,
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                    } else if target.starts_with("/youtubei/v1/next") {
                        let body = json!({
                            "playerOverlays": {
                                "chapters": [
                                    { "chapterRenderer": { "timeRangeStartMillis": "0", "title": { "simpleText": "Intro" } } },
                                    { "chapterRenderer": { "timeRangeStartMillis": 95000, "title": { "simpleText": "Deep Dive" } } },
                                    { "chapterRenderer": { "timeRangeStartMillis": 210000, "title": { "simpleText": "Wrap Up" } } }
                                ]
                            }
                        })
                        .to_string();
                        let _ = write!(
                            sock,
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                    } else if target.starts_with("/videoplayback") {
                        let payload = if target.contains("mime=audio") {
                            &audio_payload
                        } else {
                            &video_payload
                        };
                        let total = payload.len();
                        let end = total.min(1024) - 1;
                        let hdr = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-{end}/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            end + 1
                        );
                        let _ = sock.write_all(hdr.as_bytes());
                        let _ = sock.write_all(&payload[..=end]);
                    }
                }
            });

            let direct = DirectSignedPlayer::for_loopback_test(origin);
            let out = direct.resolve_vod(
                "https://www.youtube.com/watch?v=aqz-KE-bpKQ",
                &auth_cookies(),
                &broker,
                &player_cache,
                Some(&ejs_cache),
                &ResolveControl::new(),
            );
            let stream = finish_next(out);
            stop_server.store(true, Ordering::Release);
            srv.join().unwrap();
            assert_eq!(stream.chapters.len(), 3);
            assert!(
                stream.storyboard.is_some(),
                "DirectSignedPlayer must extract storyboard when player reply includes storyboard spec and chapters exist"
            );
        }

        #[test]
        fn parse_set_cookie_headers_captures_rotated_account_cookies_and_filters_domains() {
            let now = 1_800_000_000;
            let parsed = parse_set_cookie_headers(
                [
                    "__Secure-1PSIDTS=rotated-val; Domain=.youtube.com; Path=/; Max-Age=3600; Secure; HttpOnly",
                    "__Secure-3PSIDTS=rotated-3; expires=Sat, 18-Dec-2027 20:00:00 GMT; path=/; domain=google.com; Secure; HttpOnly",
                    "OTHER=ignored; Domain=.example.com; Path=/; Max-Age=3600",
                    "EMPTY=; Domain=.youtube.com; Path=/",
                ],
                now,
            );
            assert_eq!(parsed.len(), 2);
            assert_eq!(parsed[0].name, "__Secure-1PSIDTS");
            assert_eq!(parsed[0].value, "rotated-val");
            assert_eq!(parsed[0].domain, ".youtube.com");
            assert_eq!(parsed[0].expires, Some((now + 3600) as i64));
            assert!(parsed[0].secure);
            assert!(parsed[0].http_only);
            assert_eq!(parsed[1].name, "__Secure-3PSIDTS");
            assert_eq!(parsed[1].domain, ".google.com");
            assert_eq!(parsed[1].expires, Some(1_829_160_000));
            assert!(parsed[1].secure);
            assert!(parsed[1].http_only);
        }

        #[test]
        fn build_resolved_stream_populates_youtube_watch_page_details() {
            let reply = json!({
                "videoDetails": {
                    "videoId": "aqz-KE-bpKQ",
                    "title": "Big Buck Bunny",
                    "author": "Blender Foundation",
                    "lengthSeconds": "596",
                    "viewCount": "1234567",
                    "keywords": ["animation", "blender"],
                    "shortDescription": "Open movie\nhttps://peach.blender.org"
                },
                "microformat": {
                    "playerMicroformatRenderer": {
                        "publishDate": "2026-12-20",
                        "category": "Film & Animation"
                    }
                },
                "streamingData": {
                    "adaptiveFormats": [
                        {
                            "itag": 137,
                            "url": "https://rr1---sn-test.googlevideo.com/videoplayback?itag=137&mime=video/mp4",
                            "mimeType": "video/mp4; codecs=\"avc1.640028\"",
                            "width": 1920,
                            "height": 1080,
                            "contentLength": "1000000"
                        },
                        {
                            "itag": 140,
                            "url": "https://rr1---sn-test.googlevideo.com/videoplayback?itag=140&mime=audio/mp4",
                            "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"",
                            "contentLength": "200000"
                        }
                    ]
                }
            });
            let parsed = parse_signed_player_reply(&reply, "aqz-KE-bpKQ", false)
                .expect("signed reply should parse");
            let stream = build_resolved_stream(
                "https://youtu.be/aqz-KE-bpKQ?si=tracker",
                "aqz-KE-bpKQ",
                &reply,
                parsed,
                "https://rr1---sn-test.googlevideo.com/videoplayback?itag=137".to_owned(),
                "https://rr1---sn-test.googlevideo.com/videoplayback?itag=140".to_owned(),
            );
            let yt = stream
                .youtube
                .expect("direct signed stream must carry YoutubeVideo");
            assert_eq!(yt.page_url, "https://www.youtube.com/watch?v=aqz-KE-bpKQ");
            assert_eq!(
                yt.description.as_deref(),
                Some("Open movie\nhttps://peach.blender.org")
            );
            assert_eq!(yt.details.channel.as_deref(), Some("Blender Foundation"));
            assert_eq!(yt.details.published.as_deref(), Some("2026-12-20"));
            assert_eq!(yt.details.view_count, Some(1_234_567));
            assert_eq!(yt.details.categories, vec!["Film & Animation"]);
            assert_eq!(yt.details.tags, vec!["animation", "blender"]);
        }
    }
}
