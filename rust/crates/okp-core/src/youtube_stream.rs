//! Bounded-range HTTP transport, persistent TLS pooling, progressive streaming,
//! and in-memory chunk/warm-head caching for YouTube VOD playback.
//!
//! Direct `googlevideo.com/videoplayback` streams are heavily rate-limited by
//! YouTube CDN when requested with an unbounded `Range: bytes=X-` header (~0.4
//! MiB/s), whereas RFC 9110 bounded `Range: bytes=X-Y` chunks (up to 4 MiB)
//! over a keep-alive TLS connection deliver full CDN bandwidth (20-100+ MiB/s)
//! with minimal TTFB. This reader serves libmpv's `okpyt://` custom stream
//! callbacks using bounded ranges, zero-wait TTFB streaming, worker-isolated I/O
//! for instant cancellation, transient chunk/empty-body recovery, pinned head/tail
//! container metadata, LRU chunk caching, predictive readahead, and strict
//! per-scope non-Private warm caching.

use std::collections::HashMap;
use std::fmt;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU16, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, PoisonError, Weak};
use std::thread;
use std::time::{Duration, Instant};

use uuid::Uuid;

use crate::replay_handoff::{FileRevision, file_revision_from_metadata, open_regular_nofollow};
use crate::youtube_open::host_matches_domain;

/// Ignore the normal tail and the stale position a seek to the end
/// can expose. The caller also checks the current, playing VOD identity.
#[must_use]
pub fn premature_vod_end(
    position: Option<f64>,
    duration: Option<f64>,
    last_seek: Option<Instant>,
) -> bool {
    last_seek.is_none_or(|at| at.elapsed() >= Duration::from_secs(2))
        && position
            .zip(duration)
            .is_some_and(|(at, duration)| at > 1.0 && duration.is_finite() && at + 5.0 < duration)
}

/// A speculative public guest is held before audio can start. Check for
/// refusal before each transition and release only the file-local pause.
#[derive(Clone, Copy)]
pub enum GuestStart {
    Loading,
    Checking(Instant),
    Releasing(Instant),
}

impl GuestStart {
    pub fn loaded(&mut self, now: Instant) {
        if matches!(self, Self::Loading) {
            crate::open_trace::mark("youtube guest checking");
            *self = Self::Checking(now + Duration::from_millis(100));
        }
    }

    /// True once playback can be published to the queue and History.
    pub fn ready(&mut self, now: Instant, paused: bool, release: impl FnOnce() -> bool) -> bool {
        match *self {
            Self::Checking(at) if now >= at => {
                if !release() {
                    return true;
                }
                crate::open_trace::mark("youtube guest released");
                *self = Self::Releasing(now + Duration::from_secs(1));
                false
            }
            Self::Releasing(at) => !paused || now >= at,
            _ => false,
        }
    }
}

const PREFIX: &str = "okpyt://";
const HANDOFF_LIFETIME: Duration = Duration::from_secs(60);
const OPEN_PREWARM_WAIT: Duration = Duration::from_millis(250);
const READAHEAD_POLL_WAIT: Duration = Duration::from_millis(50);
const WAIT_SLICE: Duration = Duration::from_millis(25);
const FG_JOIN_WINDOW: u64 = 256 * 1024;

const VIDEO_INITIAL_CHUNK: u64 = 512 * 1024;
const VIDEO_SEEK_CHUNK: u64 = 2 * 1024 * 1024;
const VIDEO_MID_CHUNK: u64 = 2 * 1024 * 1024;
const VIDEO_MAX_CHUNK: u64 = 4 * 1024 * 1024;

const AUDIO_INITIAL_CHUNK: u64 = 256 * 1024;
const AUDIO_MAX_CHUNK: u64 = 512 * 1024;

const UNBOUNDED_VIDEO_AHEAD: u64 = 2 * 1024 * 1024;
const UNBOUNDED_AUDIO_AHEAD: u64 = 768 * 1024;

const STREAM_SLICE_BYTES: usize = 64 * 1024;
const VIDEO_CACHE_BYTES: usize = 48 * 1024 * 1024;
const AUDIO_CACHE_BYTES: usize = 8 * 1024 * 1024;
const TAIL_PIN_BYTES: u64 = 256 * 1024;
const TAIL_PREFETCH_BYTES: u64 = 128 * 1024;
const READAHEAD_CHUNKS: usize = 2;
const TERMINAL_REFUSALS_MAX_ENTRIES: usize = 64;

const WARM_HEAD_MAX_BYTES: usize = 2 * 1024 * 1024;
const WARM_RECENT_MAX_BYTES: usize = 4 * 1024 * 1024;
const WARM_RECENT_SEEK_MAX_BYTES: usize = 2 * 1024 * 1024;
const WARM_RECENT_FALLBACK_MAX_BYTES: usize = 1024 * 1024;
const WARM_CACHE_MAX_ENTRIES: usize = 8;
const WARM_CACHE_MAX_BYTES: usize = 48 * 1024 * 1024;
const WARM_CACHE_TTL: Duration = Duration::from_secs(10 * 60);

pub(crate) const MAX_REDIRECTS: usize = 5;
pub(crate) const PROBE_TOTAL_TIMEOUT: Duration = Duration::from_secs(3);
const PROBE_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const PROBE_PREWARM_RECV_BODY_TIMEOUT: Duration = Duration::from_secs(10);
const PROBED_HANDOFF_MAX_AGE: Duration = Duration::from_secs(5);
const PREWARM_TRANSIENT_RETRIES: usize = 2;
const FG_MAX_ZERO_PROGRESS_RETRIES: usize = 4;
const FG_MAX_TOTAL_ATTEMPTS: usize = 8;
const READAHEAD_MAX_ZERO_PROGRESS_RETRIES: usize = 2;

fn initial_chunk_len_for(is_audio: bool) -> u64 {
    if is_audio {
        AUDIO_INITIAL_CHUNK
    } else {
        VIDEO_INITIAL_CHUNK
    }
}

fn initial_request_end(is_audio: bool, content_length: Option<u64>) -> u64 {
    let chunk = initial_chunk_len_for(is_audio);
    content_length
        .filter(|&len| len > 0)
        .map_or(chunk - 1, |t| t.saturating_sub(1).min(chunk - 1))
}

/// Validated open HTTP response (`bytes=0-N`) handed off once from the pre-open
/// VOD probe directly into `run_prewarm` without waiting to download the whole
/// chunk before `loadfile` and without touching any global cache.
///
/// An isolated handoff (`isolated_agent = Some(...)`) owns its own per-stream
/// [`ureq::Agent`] and can only be adopted by a Private/unscoped [`StreamSpec`].
pub struct ProbedInitialRange {
    url: String,
    user_agent: Option<String>,
    referrer: Option<String>,
    is_audio: bool,
    requested_end: u64,
    response: Box<OpenedResponse>,
    isolated_agent: Option<ureq::Agent>,
    created: Instant,
}

impl std::fmt::Debug for ProbedInitialRange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProbedInitialRange")
            .field("is_audio", &self.is_audio)
            .field("requested_end", &self.requested_end)
            .field("total_size", &self.total_size())
            .finish()
    }
}

impl ProbedInitialRange {
    fn total_size(&self) -> Option<u64> {
        match self.response.as_ref() {
            OpenedResponse::Bounded { total, .. } | OpenedResponse::Unbounded { total, .. } => {
                *total
            }
            OpenedResponse::Eof(total) => Some(*total),
        }
    }

    /// True when this probe holds its own isolated HTTP agent rather than
    /// the shared public connection pool.
    #[must_use]
    pub fn is_isolated(&self) -> bool {
        self.isolated_agent.is_some()
    }

    fn matches(&self, spec: &StreamSpec, expected_end: u64) -> bool {
        let expect_isolated = spec.private || spec.cache_scope.is_none();
        self.created.elapsed() < PROBED_HANDOFF_MAX_AGE
            && self.isolated_agent.is_some() == expect_isolated
            && self.is_audio == spec.is_audio
            && self.requested_end == expected_end
            && self.url == spec.url
            && self.user_agent == spec.user_agent
            && self.referrer == spec.referrer
    }

    #[cfg(test)]
    #[must_use]
    pub fn total_size_for_test(&self) -> Option<u64> {
        self.total_size()
    }
}

/// Move-only validated HTTP stream handoffs for a single public, non-Private
/// YouTube VOD open; never stored in metadata or persistent caches.
#[derive(Debug, Default)]
pub struct ProbedVodTracks {
    pub video: Option<ProbedInitialRange>,
    pub audio: Option<ProbedInitialRange>,
}

impl ProbedVodTracks {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.video.is_none() && self.audio.is_none()
    }

    /// True when at least one track is captured and every present track holds
    /// an isolated per-stream HTTP agent.
    #[must_use]
    pub fn is_isolated(&self) -> bool {
        !self.is_empty()
            && self
                .video
                .as_ref()
                .is_none_or(ProbedInitialRange::is_isolated)
            && self
                .audio
                .as_ref()
                .is_none_or(ProbedInitialRange::is_isolated)
    }
}

pub(crate) enum ProbeTrackOutcome {
    Served(Option<ProbedInitialRange>),
    Refused(u16),
    Cancelled,
}

/// Open and validate HTTP headers for the initial bounded byte range of a
/// single public, cookie-free YouTube VOD track over [`shared_http_agent`].
/// Returns immediately once headers and bounds are validated (streaming body
/// reads proceed in `run_prewarm`), fails fast on `403`/`410`/`429` or
/// disallowed redirect hosts, and rejects malformed/overflow/playlist headers.
#[cfg(test)]
pub(crate) fn probe_public_vod_track(
    original_url: String,
    user_agent: Option<String>,
    referrer: Option<String>,
    content_length: Option<u64>,
    is_audio: bool,
    cancel: &AtomicBool,
    allow_test_loopback: bool,
) -> ProbeTrackOutcome {
    probe_public_vod_track_with_budget(
        original_url,
        user_agent,
        referrer,
        content_length,
        is_audio,
        cancel,
        allow_test_loopback,
        PROBE_TOTAL_TIMEOUT,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn probe_public_vod_track_with_budget(
    original_url: String,
    user_agent: Option<String>,
    referrer: Option<String>,
    content_length: Option<u64>,
    is_audio: bool,
    cancel: &AtomicBool,
    allow_test_loopback: bool,
    budget: Duration,
) -> ProbeTrackOutcome {
    probe_vod_track_with_budget(
        original_url,
        user_agent,
        referrer,
        content_length,
        is_audio,
        cancel,
        allow_test_loopback,
        budget,
        false,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn probe_isolated_vod_track_with_budget(
    original_url: String,
    user_agent: Option<String>,
    referrer: Option<String>,
    content_length: Option<u64>,
    is_audio: bool,
    cancel: &AtomicBool,
    allow_test_loopback: bool,
    budget: Duration,
) -> ProbeTrackOutcome {
    probe_vod_track_with_budget(
        original_url,
        user_agent,
        referrer,
        content_length,
        is_audio,
        cancel,
        allow_test_loopback,
        budget,
        true,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn probe_isolated_vod_track_with_agent_and_budget(
    original_url: String,
    user_agent: Option<String>,
    referrer: Option<String>,
    content_length: Option<u64>,
    is_audio: bool,
    cancel: &AtomicBool,
    allow_test_loopback: bool,
    budget: Duration,
    agent: ureq::Agent,
) -> ProbeTrackOutcome {
    probe_vod_track_with_budget(
        original_url,
        user_agent,
        referrer,
        content_length,
        is_audio,
        cancel,
        allow_test_loopback,
        budget,
        true,
        Some(agent),
    )
}

#[allow(clippy::too_many_arguments)]
fn probe_vod_track_with_budget(
    original_url: String,
    user_agent: Option<String>,
    referrer: Option<String>,
    content_length: Option<u64>,
    is_audio: bool,
    cancel: &AtomicBool,
    allow_test_loopback: bool,
    budget: Duration,
    isolated: bool,
    custom_agent: Option<ureq::Agent>,
) -> ProbeTrackOutcome {
    let agent = if isolated {
        custom_agent.unwrap_or_else(private_stream_agent)
    } else {
        shared_http_agent()
    };
    let initial_chunk = initial_chunk_len_for(is_audio);
    let requested_end = initial_request_end(is_audio, content_length);
    let deadline = Instant::now() + budget;
    let target_ok = |u: &str| {
        is_eligible_stream_url(u) || (allow_test_loopback && is_test_loopback_stream_url(u))
    };

    let mut current_url = original_url.clone();
    for _ in 0..=MAX_REDIRECTS {
        if cancel.load(Ordering::Acquire) {
            return ProbeTrackOutcome::Cancelled;
        }
        if !target_ok(&current_url) {
            return ProbeTrackOutcome::Refused(403);
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return ProbeTrackOutcome::Served(None);
        };
        let mut req = agent
            .get(&current_url)
            .header("Accept-Encoding", "identity")
            .header("Range", format!("bytes=0-{requested_end}"));
        if let Some(ua) = user_agent.as_deref() {
            req = req.header("User-Agent", ua);
        }
        if let Some(referer) = referrer.as_deref() {
            req = req.header("Referer", referer);
        }
        // Cap header wait strictly to `remaining` (<= 3 s) because ureq 3.3
        // measures `recv_response` from `SendRequest` completion, while
        // `timeout_global(None)` lets `run_prewarm` stream the body using
        // `timeout_recv_body`. If a slow body ever hits `remaining`,
        // `run_prewarm` resumes cleanly from `drain.end_offset`.
        trace_range(is_audio, Flight::Prewarm, "probe", 0);
        let Ok(resp) = req
            .config()
            .max_redirects(0)
            .timeout_global(None)
            .timeout_per_call(None)
            .timeout_resolve(Some(remaining.min(PROBE_CONNECT_TIMEOUT)))
            .timeout_connect(Some(remaining.min(PROBE_CONNECT_TIMEOUT)))
            .timeout_send_request(Some(remaining))
            .timeout_recv_response(Some(remaining))
            .timeout_recv_body(Some(PROBE_PREWARM_RECV_BODY_TIMEOUT))
            .build()
            .call()
        else {
            return if cancel.load(Ordering::Acquire) {
                ProbeTrackOutcome::Cancelled
            } else {
                ProbeTrackOutcome::Served(None)
            };
        };

        let status = resp.status().as_u16();
        trace_range(is_audio, Flight::Prewarm, "headers", status);
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let Some(location) = resp
                .headers()
                .get("Location")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
            else {
                return ProbeTrackOutcome::Refused(403);
            };
            current_url = location.to_owned();
            continue;
        }
        if matches!(status, 403 | 410 | 429) {
            return ProbeTrackOutcome::Refused(status);
        }
        if !matches!(status, 200 | 206) {
            return ProbeTrackOutcome::Served(None);
        }

        let headers = resp.headers();
        let content_type = headers.get("Content-Type").and_then(|v| v.to_str().ok());
        if validate_media_content_type(content_type).is_err()
            || headers.contains_key("Content-Encoding")
            || headers.contains_key("Transfer-Encoding")
        {
            return ProbeTrackOutcome::Served(None);
        }

        let header_cl = headers
            .get("Content-Length")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok());

        let response = if status == 206 {
            let Some((0, actual_end, total)) = headers
                .get("Content-Range")
                .and_then(|v| v.to_str().ok())
                .and_then(parse_content_range)
            else {
                return ProbeTrackOutcome::Served(None);
            };
            if actual_end > requested_end {
                return ProbeTrackOutcome::Served(None);
            }
            let Some(len) = actual_end.checked_add(1) else {
                return ProbeTrackOutcome::Served(None);
            };
            // ureq removes both Content-Encoding and Content-Length when
            // decompressing. Adopt only an exact, untransformed byte count.
            if len > initial_chunk || header_cl != Some(len) {
                return ProbeTrackOutcome::Served(None);
            }
            OpenedResponse::Bounded {
                actual_end,
                total,
                body: resp.into_body().into_reader(),
            }
        } else {
            let Some(len) = header_cl.filter(|&cl| cl > 0) else {
                return ProbeTrackOutcome::Served(None);
            };
            let Some(actual_end) = len.checked_sub(1) else {
                return ProbeTrackOutcome::Served(None);
            };
            if actual_end > requested_end || len > initial_chunk {
                return ProbeTrackOutcome::Served(None);
            }
            let range_supported = !headers
                .get("Accept-Ranges")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("none"));
            let body = resp.into_body().into_reader();
            if range_supported {
                OpenedResponse::Bounded {
                    actual_end,
                    total: Some(len),
                    body,
                }
            } else {
                OpenedResponse::Unbounded {
                    actual_end: Some(actual_end),
                    total: Some(len),
                    range_supported: false,
                    body,
                }
            }
        };

        if cancel.load(Ordering::Acquire) {
            return ProbeTrackOutcome::Cancelled;
        }
        return ProbeTrackOutcome::Served(Some(ProbedInitialRange {
            url: original_url,
            user_agent,
            referrer,
            is_audio,
            requested_end,
            response: Box::new(response),
            isolated_agent: isolated.then_some(agent),
            created: Instant::now(),
        }));
    }
    ProbeTrackOutcome::Refused(403)
}

static SHARED_HTTP_AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| build_http_agent(8, 3));

fn build_http_agent(max_idle: usize, max_idle_per_host: usize) -> ureq::Agent {
    ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(3)))
            // Keep RecvResponse >= RecvBody to avoid ureq's cumulative RecvBody clamping.
            .timeout_recv_response(Some(Duration::from_secs(15)))
            .timeout_recv_body(Some(Duration::from_secs(10)))
            .max_redirects(0)
            .http_status_as_error(false)
            .max_idle_connections(max_idle)
            .max_idle_connections_per_host(max_idle_per_host)
            .max_idle_age(Duration::from_secs(60))
            .no_delay(true)
            .build(),
    )
}

/// Shared keep-alive HTTP/1.1 + rustls agent for non-Private media probes and
/// YouTube VOD playback, allowing pre-open checks and playback streams to reuse
/// warm TLS sessions.
#[must_use]
pub fn shared_http_agent() -> ureq::Agent {
    SHARED_HTTP_AGENT.clone()
}

/// Isolated per-stream HTTP agent with keep-alive inside one Private stream and no cross-session sharing.
pub(crate) fn private_stream_agent() -> ureq::Agent {
    build_http_agent(4, 2)
}

/// Fresh HTTP agent with no pooled idle sockets for fallback retries.
fn isolated_http_agent() -> ureq::Agent {
    build_http_agent(0, 0)
}

fn parse_http_url(url: &str) -> Option<(&str, String, &str)> {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| b <= 0x20 || b == 0x7f || b == b'\\')
    {
        return None;
    }
    let (scheme, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        ("https", r)
    } else {
        ("http", trimmed.strip_prefix("http://")?)
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let path_query = &rest[authority_end..];
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let host_part = if let Some(after_bracket) = authority.strip_prefix('[') {
        let close = after_bracket.find(']')?;
        let trailing = &after_bracket[close + 1..];
        if let Some(port) = trailing.strip_prefix(':') {
            if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
        } else if !trailing.is_empty() {
            return None;
        }
        &authority[..=close + 1]
    } else {
        match authority.split_once(':') {
            Some((h, port)) => {
                if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                h
            }
            None => authority,
        }
    };
    let clean = host_part.trim_end_matches('.').to_ascii_lowercase();
    if clean.is_empty() {
        return None;
    }
    Some((scheme, clean, path_query))
}

fn is_non_manifest_path(path_query: &str) -> bool {
    let without_fragment = path_query.split('#').next().unwrap_or(path_query);
    let path = without_fragment
        .split('?')
        .next()
        .unwrap_or(without_fragment);
    let lower = path.to_ascii_lowercase();
    !(lower.contains("/api/manifest/")
        || lower.contains("hls_playlist")
        || lower.ends_with(".m3u8")
        || lower.ends_with(".m3u")
        || lower.ends_with(".mpd")
        || lower.ends_with(".pls")
        || lower.ends_with(".ism")
        || lower.ends_with(".isml")
        || lower.ends_with(".f4m"))
}

/// True when `url` names an HLS, DASH or similar playlist rather than one media file.
#[must_use]
pub fn is_manifest_url(url: &str) -> bool {
    parse_http_url(url).is_some_and(|(_, _, path_query)| !is_non_manifest_path(path_query))
}

/// True for YouTube's HLS playlist of one chosen quality, not its list of qualities.
#[must_use]
pub fn is_youtube_variant_playlist(url: &str) -> bool {
    parse_http_url(url).is_some_and(|(scheme, host, path_query)| {
        scheme == "https"
            && host_matches_domain(&host, "googlevideo.com")
            && path_query.contains("/hls_playlist/")
    })
}

/// True when `url` is a direct HTTPS `*.googlevideo.com` media stream suited for
/// bounded-range `okpyt://` transport (excludes manifests and arbitrary hosts).
#[must_use]
pub fn is_eligible_stream_url(url: &str) -> bool {
    let Some((scheme, host, path_query)) = parse_http_url(url) else {
        return false;
    };
    scheme == "https"
        && host_matches_domain(&host, "googlevideo.com")
        && is_non_manifest_path(path_query)
}

/// True when `url` targets a test-only loopback HTTP server (`127.0.0.1` or `[::1]`).
#[must_use]
pub fn is_test_loopback_stream_url(url: &str) -> bool {
    let Some((scheme, host, path_query)) = parse_http_url(url) else {
        return false;
    };
    scheme == "http" && (host == "127.0.0.1" || host == "[::1]") && is_non_manifest_path(path_query)
}

/// Parameters describing one resolved media stream handed to `okpyt://`.
#[derive(Debug, Clone)]
pub struct StreamSpec {
    pub url: String,
    pub user_agent: Option<String>,
    pub referrer: Option<String>,
    pub content_length: Option<u64>,
    pub is_audio: bool,
    pub private: bool,
    pub ext_hint: Option<String>,
    /// Profile/cache directory scope isolating `WARM_CACHE` entries across profiles.
    pub cache_scope: Option<String>,
    /// Target resume position fraction `(0.0 ..= 0.995)` when opening a History entry.
    pub resume_fraction: Option<f64>,
    #[doc(hidden)]
    pub allow_test_loopback: bool,
}

impl StreamSpec {
    fn is_allowed_target(&self, url: &str) -> bool {
        is_eligible_stream_url(url)
            || (self.allow_test_loopback && is_test_loopback_stream_url(url))
    }

    fn seek_chunk_len(&self) -> u64 {
        if self.is_audio {
            AUDIO_INITIAL_CHUNK
        } else {
            VIDEO_SEEK_CHUNK
        }
    }

    fn max_chunk_len(&self) -> u64 {
        if self.is_audio {
            AUDIO_MAX_CHUNK
        } else {
            VIDEO_MAX_CHUNK
        }
    }

    fn cache_budget(&self) -> usize {
        if self.is_audio {
            AUDIO_CACHE_BYTES
        } else {
            VIDEO_CACHE_BYTES
        }
    }

    fn unbounded_ahead_cap(&self) -> u64 {
        if self.is_audio {
            UNBOUNDED_AUDIO_AHEAD
        } else {
            UNBOUNDED_VIDEO_AHEAD
        }
    }

    fn sanitized_ext(&self) -> &str {
        if let Some(ext) = self.ext_hint.as_deref()
            && !ext.is_empty()
            && ext.len() <= 8
            && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        {
            return ext;
        }
        if let Some(path) = self
            .url
            .split('#')
            .next()
            .and_then(|s| s.split('?').next())
            .and_then(|p| p.rsplit('/').next())
            && let Some((_, ext)) = path.rsplit_once('.')
            && !ext.is_empty()
            && ext.len() <= 8
            && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        {
            return ext;
        }
        if self.is_audio { "m4a" } else { "mp4" }
    }
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct WarmKey {
    scope: String,
    url: String,
    user_agent: Option<String>,
}

#[derive(Clone)]
struct WarmBlock {
    base: u64,
    data: Vec<u8>,
}

struct WarmEntry {
    blocks: Vec<WarmBlock>,
    total_size: Option<u64>,
    last_used: u64,
    expires_at: Instant,
}

impl WarmEntry {
    fn byte_len(&self) -> usize {
        self.blocks.iter().map(|b| b.data.len()).sum()
    }
}

#[derive(Default)]
struct WarmMediaCache {
    entries: HashMap<WarmKey, WarmEntry>,
    total_bytes: usize,
    clock: u64,
}

impl WarmMediaCache {
    fn prune_expired(&mut self, now: Instant) {
        let expired: Vec<WarmKey> = self
            .entries
            .iter()
            .filter(|(_, e)| now >= e.expires_at)
            .map(|(k, _)| k.clone())
            .collect();
        for key in expired {
            if let Some(removed) = self.entries.remove(&key) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.byte_len());
            }
        }
    }

    fn get(&mut self, key: &WarmKey) -> Option<(Vec<WarmBlock>, Option<u64>)> {
        let now = Instant::now();
        self.prune_expired(now);
        self.clock = self.clock.wrapping_add(1);
        let clock = self.clock;
        let entry = self.entries.get_mut(key)?;
        entry.last_used = clock;
        Some((entry.blocks.clone(), entry.total_size))
    }

    fn insert(&mut self, key: WarmKey, blocks: Vec<WarmBlock>, total_size: Option<u64>) {
        let now = Instant::now();
        self.prune_expired(now);
        let bytes: usize = blocks.iter().map(|b| b.data.len()).sum();
        if bytes == 0 || bytes > WARM_CACHE_MAX_BYTES {
            return;
        }
        if let Some(prev) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.byte_len());
        }
        self.clock = self.clock.wrapping_add(1);
        let clock = self.clock;
        self.entries.insert(
            key,
            WarmEntry {
                blocks,
                total_size,
                last_used: clock,
                expires_at: now + WARM_CACHE_TTL,
            },
        );
        self.total_bytes += bytes;
        while self.entries.len() > WARM_CACHE_MAX_ENTRIES || self.total_bytes > WARM_CACHE_MAX_BYTES
        {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.byte_len());
            }
        }
    }

    fn remove(&mut self, key: &WarmKey) {
        if let Some(removed) = self.entries.remove(key) {
            self.total_bytes = self.total_bytes.saturating_sub(removed.byte_len());
        }
    }

    #[cfg(test)]
    fn clear(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

static WARM_CACHE: LazyLock<Mutex<WarmMediaCache>> = LazyLock::new(Mutex::default);
static TERMINAL_REFUSALS: LazyLock<Mutex<HashMap<String, (u16, Instant)>>> =
    LazyLock::new(Mutex::default);
static HAS_TERMINAL_REFUSALS: AtomicBool = AtomicBool::new(false);

fn prune_terminal_refusals(map: &mut HashMap<String, (u16, Instant)>) {
    map.retain(|_, (_, ts)| ts.elapsed() < HANDOFF_LIFETIME);
}

fn record_terminal_refusal(core: &StreamCore, status: u16) {
    if core.is_cancelled() {
        return;
    }
    let _ =
        core.terminal_http_status
            .compare_exchange(0, status, Ordering::AcqRel, Ordering::Acquire);
    let mut map = TERMINAL_REFUSALS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if core.is_cancelled() {
        return;
    }
    prune_terminal_refusals(&mut map);
    if !map.contains_key(&core.uri)
        && map.len() >= TERMINAL_REFUSALS_MAX_ENTRIES
        && let Some(oldest) = map
            .iter()
            .min_by_key(|(_, (_, ts))| *ts)
            .map(|(k, _)| k.clone())
    {
        map.remove(&oldest);
    }
    map.entry(core.uri.clone())
        .or_insert((status, Instant::now()));
    HAS_TERMINAL_REFUSALS.store(!map.is_empty(), Ordering::Release);
}

fn clear_terminal_refusals(uris: &[String]) {
    if uris.is_empty() || !HAS_TERMINAL_REFUSALS.load(Ordering::Acquire) {
        return;
    }
    let mut map = TERMINAL_REFUSALS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    for uri in uris {
        map.remove(uri);
    }
    prune_terminal_refusals(&mut map);
    HAS_TERMINAL_REFUSALS.store(!map.is_empty(), Ordering::Release);
}

/// Non-blocking check returning a terminal HTTP status (such as `403`, `410`,
/// `415`, or `429`) when any handoff URI in `uris` received a terminal refusal on
/// its current seek generation.
///
/// Uses a lock-free fast path when no refusals exist, never locks `StreamState`,
/// and stays recorded across `YoutubeStream` drop until [`cancel_handoffs`]
/// clears `uris` or `HANDOFF_LIFETIME` expires.
#[must_use]
pub fn handoff_refusal(uris: &[String]) -> Option<u16> {
    if uris.is_empty() || !HAS_TERMINAL_REFUSALS.load(Ordering::Acquire) {
        return None;
    }
    let mut map = TERMINAL_REFUSALS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    prune_terminal_refusals(&mut map);
    HAS_TERMINAL_REFUSALS.store(!map.is_empty(), Ordering::Release);
    uris.iter()
        .find_map(|uri| map.get(uri).map(|(status, _)| *status))
}

/// Snapshot of active stream count and foreground fetch demand for a set of
/// `okpyt://` handoff URIs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StreamActivity {
    pub active_streams: usize,
    pub foreground_in_flight: bool,
}

/// Inspect active stream count and foreground fetch pressure for `uris` without
/// blocking on network I/O.
#[must_use]
pub fn handoff_activity(uris: &[String]) -> StreamActivity {
    if uris.is_empty() {
        return StreamActivity::default();
    }
    let mut cores: Vec<Arc<StreamCore>> = Vec::new();
    {
        let pending = PENDING_HANDOFFS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for uri in uris {
            if let Some(item) = pending.get(uri)
                && !cores.iter().any(|c| Arc::ptr_eq(c, &item.core))
            {
                cores.push(Arc::clone(&item.core));
            }
        }
    }
    {
        let active = ACTIVE_STREAMS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for uri in uris {
            if let Some(weak) = active.get(uri)
                && let Some(core) = weak.upgrade()
                && !cores.iter().any(|c| Arc::ptr_eq(c, &core))
            {
                cores.push(core);
            }
        }
    }
    let mut activity = StreamActivity::default();
    for core in cores {
        if core.is_cancelled() {
            continue;
        }
        let state = core.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.closed {
            continue;
        }
        activity.active_streams += 1;
        if !activity.foreground_in_flight
            && state.in_flight.iter().any(|flight| {
                !matches!(flight.flight, Flight::Readahead(_))
                    && flight.flight.current(state.seek_gen)
            })
        {
            activity.foreground_in_flight = true;
        }
    }
    activity
}

/// Handle for cancelling a `YoutubeStream` without blocking on active I/O.
#[derive(Clone)]
pub struct CancelHandle {
    cancelled: Arc<AtomicBool>,
    condvar: Arc<Condvar>,
}

impl CancelHandle {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.condvar.notify_all();
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
}

#[derive(Clone, Debug)]
enum FetchFailure {
    TerminalHttp(u16),
    Io(String),
    Cancelled,
}

impl FetchFailure {
    fn into_io_error(self) -> io::Error {
        match self {
            Self::TerminalHttp(code) => io::Error::other(format!("HTTP {code}")),
            Self::Io(msg) => io::Error::other(msg),
            Self::Cancelled => io::Error::new(io::ErrorKind::Interrupted, "cancelled"),
        }
    }
}

struct CacheBlock {
    base: u64,
    data: Vec<u8>,
    pinned: bool,
    last_used: u64,
}

impl CacheBlock {
    fn end(&self) -> u64 {
        self.base + self.data.len() as u64
    }
}

// Only the initial media header fetch survives seeks. Both ordinary readers
// can start at byte zero and both begin in seek generation zero.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Flight {
    Prewarm,
    TailPrewarm,
    Foreground(u64),
    Readahead(u64),
}

impl Flight {
    fn current(self, seek_gen: u64) -> bool {
        match self {
            Self::Prewarm => true,
            Self::TailPrewarm => seek_gen == 0,
            Self::Foreground(generation) | Self::Readahead(generation) => generation == seek_gen,
        }
    }
}

// Keep an opt-in timing trace free of URLs, media offsets and HTTP bodies.
fn trace_range(audio: bool, flight: Flight, phase: &'static str, status: u16) {
    if !crate::open_trace::enabled() {
        return;
    }
    let (role, generation) = match flight {
        Flight::Prewarm => ("head", 0),
        Flight::TailPrewarm => ("tail", 0),
        Flight::Foreground(g) => ("read", g),
        Flight::Readahead(g) => ("ahead", g),
    };
    crate::open_trace::mark(&format!(
        "range {phase} {role} audio={} gen={generation} status={status}",
        u8::from(audio),
    ));
}

struct InFlightChunk {
    start: u64,
    requested_end: u64,
    frontier: u64,
    flight: Flight,
}

struct StreamState {
    total_size: Option<u64>,
    bounded_supported: Option<bool>,
    range_supported: Option<bool>,
    header_validated: bool,
    prewarm_headers_done: bool,
    terminal_error: Option<(u64, FetchFailure)>,
    confirmed_eof_at: Option<u64>,
    fg_exhausted: Option<(u64, u64, FetchFailure)>,
    warm_snapshot_saved: bool,
    closed: bool,
    blocks: Vec<CacheBlock>,
    cached_bytes: usize,
    clock: u64,
    in_flight: Vec<InFlightChunk>,
    last_read_offset: u64,
    last_seek_offset: u64,
    seek_gen: u64,
    readahead_cursor: Option<u64>,
    readahead_spawned: bool,
    failed_readahead: Option<(u64, u64)>,
    tail_prewarm_aborted: bool,
}

impl StreamState {
    fn record_terminal_error(&mut self, offset: u64, err: FetchFailure) {
        let replace = self
            .terminal_error
            .as_ref()
            .is_none_or(|(existing, _)| offset < *existing);
        if replace {
            self.terminal_error = Some((offset, err));
        }
    }

    fn find_block_index(&self, offset: u64) -> Option<usize> {
        self.blocks
            .iter()
            .position(|b| offset >= b.base && offset < b.end())
    }

    fn copy_from_cache(&mut self, offset: u64, out: &mut [u8]) -> usize {
        let Some(index) = self.find_block_index(offset) else {
            return 0;
        };
        self.clock = self.clock.wrapping_add(1);
        let clock = self.clock;
        let block = &mut self.blocks[index];
        block.last_used = clock;
        let inner = (offset - block.base) as usize;
        let avail = &block.data[inner..];
        let take = out.len().min(avail.len());
        out[..take].copy_from_slice(&avail[..take]);
        take
    }

    fn add_slice(&mut self, offset: u64, slice: &[u8], pinned: bool, budget: usize) {
        if slice.is_empty() {
            return;
        }
        self.clock = self.clock.wrapping_add(1);
        let clock = self.clock;
        let slice_end = offset + slice.len() as u64;

        if let Some(existing) = self.blocks.iter_mut().find(|b| b.end() == offset)
            && existing.data.len() + slice.len() <= VIDEO_MAX_CHUNK as usize
        {
            existing.data.extend_from_slice(slice);
            existing.pinned |= pinned;
            existing.last_used = clock;
            let keep_base = existing.base;
            self.cached_bytes += slice.len();
            self.evict_if_needed(budget, Some(keep_base));
            return;
        }

        if self
            .blocks
            .iter()
            .any(|b| offset >= b.base && slice_end <= b.end())
        {
            return;
        }

        self.cached_bytes += slice.len();
        self.blocks.push(CacheBlock {
            base: offset,
            data: slice.to_vec(),
            pinned,
            last_used: clock,
        });
        self.evict_if_needed(budget, Some(offset));
    }

    fn evict_if_needed(&mut self, budget: usize, keep_base: Option<u64>) {
        while self.cached_bytes > budget {
            let candidate = self
                .blocks
                .iter()
                .enumerate()
                .filter(|(_, b)| {
                    !(b.pinned
                        || keep_base.is_some_and(|kb| b.base == kb)
                        || (self.last_read_offset >= b.base && self.last_read_offset < b.end())
                        || self
                            .in_flight
                            .iter()
                            .any(|f| b.end() > f.start && b.base <= f.requested_end))
                })
                .min_by_key(|(_, b)| b.last_used)
                .map(|(idx, _)| idx);
            let Some(idx) = candidate else {
                break;
            };
            let removed = self.blocks.swap_remove(idx);
            self.cached_bytes = self.cached_bytes.saturating_sub(removed.data.len());
        }
    }

    fn pin_rule(&self, offset: u64) -> bool {
        if offset < WARM_HEAD_MAX_BYTES as u64 {
            return true;
        }
        self.total_size
            .is_some_and(|total| offset.saturating_add(TAIL_PIN_BYTES) >= total)
    }

    fn contiguous_head_end(&self) -> u64 {
        let mut cursor = 0u64;
        while let Some(block) = self
            .blocks
            .iter()
            .find(|b| cursor >= b.base && cursor < b.end())
        {
            cursor = block.end();
        }
        cursor
    }
}

struct LocalStreamBacking {
    file: File,
    expected_len: u64,
}

fn read_backing_slice(file: &mut File, offset: u64, out: &mut [u8]) -> io::Result<usize> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        loop {
            match file.read_at(out, offset) {
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                other => return other,
            }
        }
    }
    #[cfg(not(unix))]
    {
        use std::io::{Seek, SeekFrom};
        file.seek(SeekFrom::Start(offset))?;
        loop {
            match file.read(out) {
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                other => return other,
            }
        }
    }
}

fn read_exact_backing_at(file: &mut File, mut offset: u64, mut out: &mut [u8]) -> io::Result<()> {
    while !out.is_empty() {
        let n = read_backing_slice(file, offset, out)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "unexpected EOF reading local stream backing",
            ));
        }
        offset = offset
            .checked_add(n as u64)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "backing offset overflow"))?;
        out = &mut out[n..];
    }
    Ok(())
}

struct StreamCore {
    uri: String,
    spec: StreamSpec,
    agent: ureq::Agent,
    cancelled: Arc<AtomicBool>,
    condvar: Arc<Condvar>,
    atomic_size: Arc<AtomicI64>,
    terminal_http_status: AtomicU16,
    warm_fraction_snapshotted: AtomicBool,
    has_local_backing: AtomicBool,
    local_backing: Mutex<Option<LocalStreamBacking>>,
    state: Mutex<StreamState>,
}

impl StreamCore {
    // I/O can finish after a seek. Check the generation under the same
    // lock used to publish the result, including HTTP errors and EOF.
    fn state_for(&self, flight: Flight) -> Option<std::sync::MutexGuard<'_, StreamState>> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        (!state.closed
            && !self.is_cancelled()
            && !self.has_local_backing.load(Ordering::Acquire)
            && flight.current(state.seek_gen))
        .then_some(state)
    }

    fn evict_warm_snapshot(&self) {
        if self.spec.private {
            return;
        }
        let Some(scope) = self.spec.cache_scope.clone() else {
            return;
        };
        let key = WarmKey {
            scope,
            url: self.spec.url.clone(),
            user_agent: self.spec.user_agent.clone(),
        };
        WARM_CACHE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&key);
    }

    fn set_total_size(&self, total: u64) {
        self.atomic_size
            .store(i64::try_from(total).unwrap_or(-1), Ordering::Release);
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    fn wait_cancellable(&self, dur: Duration) -> bool {
        if self.is_cancelled() || self.has_local_backing.load(Ordering::Acquire) {
            return false;
        }
        let deadline = Instant::now() + dur;
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        while !self.is_cancelled()
            && !self.has_local_backing.load(Ordering::Acquire)
            && !state.closed
        {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return true;
            }
            let (guard, _) = self
                .condvar
                .wait_timeout(state, rem)
                .unwrap_or_else(PoisonError::into_inner);
            state = guard;
        }
        false
    }

    fn save_warm_snapshot(
        &self,
        recent_cursor: Option<u64>,
        playback_fraction: Option<f64>,
        finalize: bool,
    ) {
        if self.spec.private {
            return;
        }
        let Some(scope) = self.spec.cache_scope.clone() else {
            return;
        };
        let (blocks, total_size) = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if state.warm_snapshot_saved
                || !state.header_validated
                || state.terminal_error.is_some()
                || state.bounded_supported != Some(true)
            {
                return;
            }
            let mut out: Vec<WarmBlock> = Vec::new();
            let head_end = save_warm_region(
                &state.blocks,
                state.total_size,
                &mut out,
                0,
                WARM_HEAD_MAX_BYTES,
            );
            if out.is_empty() {
                return;
            }
            // Include pinned tail metadata (`moov`/`Cues` at EOF) if present.
            if let Some(total) = state.total_size {
                let tail_start = total.saturating_sub(TAIL_PIN_BYTES);
                for block in state
                    .blocks
                    .iter()
                    .filter(|b| b.end() > tail_start && b.end() > head_end)
                {
                    let overlap_start = tail_start.max(head_end).max(block.base);
                    if overlap_start < block.end() {
                        let slice_start = (overlap_start - block.base) as usize;
                        push_warm_slice(&mut out, overlap_start, &block.data[slice_start..]);
                    }
                }
            }
            if let Some(frac) = playback_fraction.filter(|f| f.is_finite() && *f > 0.0)
                && let Some(total) = state.total_size.filter(|&t| t > 0)
            {
                let anchor = ((total as f64) * frac.clamp(0.0, 0.995)) as u64;
                if let Some(start) = warm_window_start(&state.blocks, anchor) {
                    save_warm_region(
                        &state.blocks,
                        state.total_size,
                        &mut out,
                        start,
                        WARM_RECENT_MAX_BYTES,
                    );
                }
            }
            // A time-based estimate and the actual demuxer seek can be close
            // in bytes but separated by an uncached gap. Keep both if needed.
            if state.last_seek_offset > 0
                && !warm_contains(&out, state.last_seek_offset)
                && let Some(start) = warm_window_start(&state.blocks, state.last_seek_offset)
            {
                save_warm_region(
                    &state.blocks,
                    state.total_size,
                    &mut out,
                    start,
                    WARM_RECENT_SEEK_MAX_BYTES,
                );
            }
            // Close finalizes before libmpv drops the reader. Preserve its
            // fallback cursor here because Drop cannot amend a final snapshot.
            if let Some(rc) = recent_cursor.or(finalize.then_some(state.last_read_offset))
                && rc > 0
                && !warm_contains(&out, rc)
            {
                save_warm_region(
                    &state.blocks,
                    state.total_size,
                    &mut out,
                    rc,
                    WARM_RECENT_FALLBACK_MAX_BYTES,
                );
            }
            if finalize {
                state.warm_snapshot_saved = true;
            }
            (out, state.total_size)
        };
        let key = WarmKey {
            scope,
            url: self.spec.url.clone(),
            user_agent: self.spec.user_agent.clone(),
        };
        // A refusal may race the copy above. Never reinsert an evicted URL.
        let mut cache = WARM_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        if self.terminal_http_status.load(Ordering::Acquire) == 0 {
            cache.insert(key, blocks, total_size);
            if !finalize && playback_fraction.is_some() {
                self.warm_fraction_snapshotted
                    .store(true, Ordering::Release);
            }
        }
    }
}

fn warm_contains(blocks: &[WarmBlock], offset: u64) -> bool {
    blocks
        .iter()
        .any(|b| offset >= b.base && offset < b.base + b.data.len() as u64)
}

/// libmpv probes and seeks can leave sparse ranges. Save contiguous preroll
/// leading to the anchor, never an earlier disconnected probe in its place.
fn warm_window_start(blocks: &[CacheBlock], anchor: u64) -> Option<u64> {
    let floor = anchor.saturating_sub(512 * 1024);
    let ceiling = anchor.saturating_add(512 * 1024);
    let mut start = blocks
        .iter()
        .filter(|b| b.end() > floor && b.base <= ceiling)
        .min_by_key(|b| b.base.saturating_sub(anchor) + anchor.saturating_sub(b.end() - 1))?
        .base;
    while start > floor
        && let Some(previous) = blocks.iter().find(|b| b.base < start && b.end() >= start)
    {
        start = previous.base;
    }
    Some(start.max(floor))
}

fn save_warm_region(
    blocks: &[CacheBlock],
    total_size: Option<u64>,
    out: &mut Vec<WarmBlock>,
    start_pos: u64,
    limit: usize,
) -> u64 {
    let mut cursor = start_pos;
    let mut saved = 0usize;
    while saved < limit {
        if total_size.is_some_and(|total| cursor >= total) {
            break;
        }
        if let Some(existing) = out
            .iter()
            .find(|w| cursor >= w.base && cursor < w.base + w.data.len() as u64)
        {
            cursor = existing.base + existing.data.len() as u64;
            continue;
        }
        let Some(block) = blocks.iter().find(|b| cursor >= b.base && cursor < b.end()) else {
            break;
        };
        let start = (cursor - block.base) as usize;
        let next_existing = out.iter().filter(|w| w.base > cursor).map(|w| w.base).min();
        let avail = match next_existing {
            Some(next_base) => (next_base - cursor).min((block.data.len() - start) as u64) as usize,
            None => block.data.len() - start,
        };
        let take = (limit - saved).min(avail);
        if take == 0 {
            break;
        }
        push_warm_slice(out, cursor, &block.data[start..start + take]);
        cursor += take as u64;
        saved += take;
    }
    cursor
}

fn push_warm_slice(out: &mut Vec<WarmBlock>, base: u64, slice: &[u8]) {
    if slice.is_empty() {
        return;
    }
    if let Some(last) = out.last_mut()
        && last.base + last.data.len() as u64 == base
        && last.data.len() + slice.len() <= VIDEO_MAX_CHUNK as usize
    {
        last.data.extend_from_slice(slice);
        return;
    }
    out.push(WarmBlock {
        base,
        data: slice.to_vec(),
    });
}

struct PendingHandoff {
    core: Arc<StreamCore>,
    created: Instant,
}

static PENDING_HANDOFFS: LazyLock<Mutex<HashMap<String, PendingHandoff>>> =
    LazyLock::new(Mutex::default);
static ACTIVE_STREAMS: LazyLock<Mutex<HashMap<String, Weak<StreamCore>>>> =
    LazyLock::new(Mutex::default);

/// Snapshot warm-cache heads and playback-anchored resume windows for active
/// `okpyt://` URIs and freeze idle readahead without cancelling or closing
/// active readers.
pub fn snapshot_warm_handoffs(uris: &[String], playback_fraction: Option<f64>) {
    if uris.is_empty() {
        return;
    }
    let mut cores: Vec<Arc<StreamCore>> = Vec::new();
    {
        let mut active = ACTIVE_STREAMS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        active.retain(|_, weak| weak.strong_count() > 0);
        for uri in uris {
            if let Some(weak) = active.get(uri)
                && let Some(core) = weak.upgrade()
                && !cores.iter().any(|c| Arc::ptr_eq(c, &core))
            {
                cores.push(core);
            }
        }
    }
    for core in cores {
        if core.is_cancelled() {
            continue;
        }
        {
            let mut state = core.state.lock().unwrap_or_else(PoisonError::into_inner);
            if state.closed {
                continue;
            }
            state.readahead_cursor = None;
        }
        core.condvar.notify_all();
        core.save_warm_snapshot(None, playback_fraction, false);
    }
}

/// Off-thread verified local backing descriptor ready for O(1) atomic commit
/// via [`commit_verified_local_backings`].
pub struct VerifiedLocalStreamBacking {
    uri: String,
    core: Arc<StreamCore>,
    file: File,
    expected_len: u64,
    expected_revision: FileRevision,
    verified_ranges: Vec<(u64, usize)>,
}

impl VerifiedLocalStreamBacking {
    #[must_use]
    pub fn uri(&self) -> &str {
        &self.uri
    }

    #[must_use]
    pub fn stream_url(&self) -> &str {
        &self.core.spec.url
    }

    #[must_use]
    pub fn expected_revision(&self) -> FileRevision {
        self.expected_revision
    }
}

impl fmt::Debug for VerifiedLocalStreamBacking {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VerifiedLocalStreamBacking")
            .field("uri", &self.uri)
            .field("stream_url", &self.core.spec.url)
            .field("expected_len", &self.expected_len)
            .field("expected_revision", &self.expected_revision)
            .field("verified_ranges_len", &self.verified_ranges.len())
            .finish()
    }
}

/// Outcome of [`commit_verified_local_backings`].
#[derive(Debug)]
pub enum CommitBackingsOutcome {
    Committed,
    NeedsReverify(Vec<VerifiedLocalStreamBacking>),
    Ineligible,
}

fn verify_file_handle_revision(file: &File, expected_revision: &FileRevision) -> bool {
    file.metadata().is_ok_and(|meta| {
        meta.file_type().is_file() && file_revision_from_metadata(&meta) == *expected_revision
    })
}

fn is_stream_eligible_for_local_backing(
    core: &StreamCore,
    state: &StreamState,
    expected_len: u64,
) -> bool {
    expected_len > 0
        && !core.is_cancelled()
        && !core.has_local_backing.load(Ordering::Acquire)
        && !state.closed
        && state.terminal_error.is_none()
        && state.total_size == Some(expected_len)
        && !state.blocks.is_empty()
        && state.blocks.iter().any(|b| b.base == 0)
}

fn verify_pending_blocks_against_file(
    core: &StreamCore,
    file: &mut File,
    expected_revision: &FileRevision,
    verified_ranges: &mut Vec<(u64, usize)>,
    cancelled: &AtomicBool,
    max_rounds: usize,
) -> bool {
    let expected_len = expected_revision.len;
    let mut scratch = Vec::new();
    for round in 0..max_rounds.max(1) {
        if cancelled.load(Ordering::Acquire) {
            return false;
        }
        let pending_blocks: Vec<(u64, Vec<u8>)> = {
            let state = core.state.lock().unwrap_or_else(PoisonError::into_inner);
            if !is_stream_eligible_for_local_backing(core, &state, expected_len) {
                return false;
            }
            state
                .blocks
                .iter()
                .filter(|b| !verified_ranges.contains(&(b.base, b.data.len())))
                .map(|b| (b.base, b.data.clone()))
                .collect()
        };

        if pending_blocks.is_empty() {
            return verify_file_handle_revision(file, expected_revision);
        }

        for (base, expected_bytes) in pending_blocks {
            if cancelled.load(Ordering::Acquire) {
                return false;
            }
            if base.saturating_add(expected_bytes.len() as u64) > expected_len {
                return false;
            }
            scratch.resize(expected_bytes.len(), 0);
            if read_exact_backing_at(file, base, &mut scratch).is_err() {
                return false;
            }
            if scratch.as_slice() != expected_bytes.as_slice() {
                return false;
            }
            verified_ranges.push((base, expected_bytes.len()));
        }

        if !verify_file_handle_revision(file, expected_revision) {
            return false;
        }
        if round + 1 == max_rounds {
            return true;
        }
    }
    false
}

/// Open and verify a local file off the session thread against all cached
/// blocks of active stream `uri` without mutating stream state.
///
/// Intended to run on a background worker thread (`okp-handoff-prep`).
pub fn verify_local_backing_for_uri(
    uri: &str,
    local_path: &Path,
    expected_revision: &FileRevision,
    stream_url: Option<&str>,
    cancelled: &AtomicBool,
) -> Option<VerifiedLocalStreamBacking> {
    if expected_revision.len == 0 || cancelled.load(Ordering::Acquire) {
        return None;
    }
    let core = {
        let mut active = ACTIVE_STREAMS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        active.retain(|_, weak| weak.strong_count() > 0);
        active.get(uri).and_then(Weak::upgrade)?
    };
    if core.is_cancelled() || core.has_local_backing.load(Ordering::Acquire) {
        return None;
    }
    if let Some(expected_url) = stream_url
        && core.spec.url != expected_url
    {
        return None;
    }

    let mut file = open_regular_nofollow(local_path).ok()?;
    if !verify_file_handle_revision(&file, expected_revision) {
        return None;
    }

    let mut verified_ranges = Vec::new();
    if !verify_pending_blocks_against_file(
        &core,
        &mut file,
        expected_revision,
        &mut verified_ranges,
        cancelled,
        4,
    ) {
        return None;
    }

    Some(VerifiedLocalStreamBacking {
        uri: uri.to_owned(),
        core,
        file,
        expected_len: expected_revision.len,
        expected_revision: *expected_revision,
        verified_ranges,
    })
}

/// Incrementally verify only newly arrived blocks on a background worker after
/// [`commit_verified_local_backings`] returns [`CommitBackingsOutcome::NeedsReverify`].
pub fn reverify_local_backings(
    mut backings: Vec<VerifiedLocalStreamBacking>,
    cancelled: &AtomicBool,
) -> Option<Vec<VerifiedLocalStreamBacking>> {
    if cancelled.load(Ordering::Acquire) {
        return None;
    }
    for backing in &mut backings {
        if !verify_pending_blocks_against_file(
            &backing.core,
            &mut backing.file,
            &backing.expected_revision,
            &mut backing.verified_ranges,
            cancelled,
            4,
        ) {
            return None;
        }
    }
    Some(backings)
}

/// Atomically install local `pread` backings across 1 or more active streams in
/// O(1) on the session thread (zero file read/seek I/O, zero sleeps).
pub fn commit_verified_local_backings(
    mut backings: Vec<VerifiedLocalStreamBacking>,
) -> CommitBackingsOutcome {
    if backings.is_empty() {
        return CommitBackingsOutcome::Ineligible;
    }
    backings.sort_by(|a, b| a.uri.cmp(&b.uri));
    if backings.windows(2).any(|w| w[0].uri == w[1].uri) {
        return CommitBackingsOutcome::Ineligible;
    }
    for i in 0..backings.len() {
        if backings[i + 1..]
            .iter()
            .any(|other| Arc::ptr_eq(&backings[i].core, &other.core))
        {
            return CommitBackingsOutcome::Ineligible;
        }
    }
    for b in &backings {
        if !verify_file_handle_revision(&b.file, &b.expected_revision) {
            return CommitBackingsOutcome::Ineligible;
        }
    }

    let cores: Vec<Arc<StreamCore>> = backings.iter().map(|b| Arc::clone(&b.core)).collect();
    let mut backing_guards = Vec::with_capacity(cores.len());
    let mut state_guards = Vec::with_capacity(cores.len());
    for core in &cores {
        backing_guards.push(
            core.local_backing
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        state_guards.push(core.state.lock().unwrap_or_else(PoisonError::into_inner));
    }

    let all_eligible = backings
        .iter()
        .zip(backing_guards.iter())
        .zip(state_guards.iter())
        .all(|((b, bg), st)| {
            bg.is_none() && is_stream_eligible_for_local_backing(&b.core, st, b.expected_len)
        });
    if !all_eligible {
        drop(state_guards);
        drop(backing_guards);
        return CommitBackingsOutcome::Ineligible;
    }

    let all_verified = backings.iter().zip(state_guards.iter()).all(|(b, st)| {
        st.blocks
            .iter()
            .all(|blk| b.verified_ranges.contains(&(blk.base, blk.data.len())))
    });
    if !all_verified {
        drop(state_guards);
        drop(backing_guards);
        return CommitBackingsOutcome::NeedsReverify(backings);
    }

    for ((b, bg), st) in backings
        .into_iter()
        .zip(backing_guards.iter_mut())
        .zip(state_guards.iter_mut())
    {
        **bg = Some(LocalStreamBacking {
            file: b.file,
            expected_len: b.expected_len,
        });
        st.readahead_cursor = None;
        st.fg_exhausted = None;
        b.core.has_local_backing.store(true, Ordering::Release);
    }
    drop(state_guards);
    drop(backing_guards);
    for core in &cores {
        core.condvar.notify_all();
    }
    CommitBackingsOutcome::Committed
}

/// Atomically attach verified local `pread` backing to a single active
/// [`YoutubeStream`] once `local_path` passes `open_regular_nofollow`,
/// [`FileRevision`] matching, full length matching, and byte-for-byte
/// verification against every cached block (including block 0). Returns
/// `false` without mutating the stream on any mismatch or ineligibility.
pub fn try_attach_local_backing(
    uri: &str,
    local_path: &Path,
    expected_revision: &FileRevision,
    stream_url: Option<&str>,
) -> bool {
    let cancelled = AtomicBool::new(false);
    let Some(initial) =
        verify_local_backing_for_uri(uri, local_path, expected_revision, stream_url, &cancelled)
    else {
        return false;
    };
    let mut backings = vec![initial];
    for _ in 0..8 {
        match commit_verified_local_backings(backings) {
            CommitBackingsOutcome::Committed => return true,
            CommitBackingsOutcome::Ineligible => return false,
            CommitBackingsOutcome::NeedsReverify(pending) => {
                let Some(reverified) = reverify_local_backings(pending, &cancelled) else {
                    return false;
                };
                backings = reverified;
            }
        }
    }
    false
}

/// Cancel and clear pending or active `okpyt://` handoffs immediately so a
/// blocking or slow upstream never delays `Command::Close` or track switching.
pub fn cancel_handoffs(uris: &[String]) {
    cancel_handoffs_with_position(uris, None);
}

/// Like [`cancel_handoffs`], additionally saving a warm-cache snapshot anchored
/// around `playback_fraction` (when known) before tearing down active streams.
pub fn cancel_handoffs_with_position(uris: &[String], playback_fraction: Option<f64>) {
    if uris.is_empty() {
        return;
    }
    let mut to_cancel = Vec::new();

    {
        let mut pending = PENDING_HANDOFFS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for uri in uris {
            if let Some(item) = pending.remove(uri) {
                to_cancel.push(item.core);
            }
        }
    }
    {
        let mut active = ACTIVE_STREAMS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        active.retain(|_, weak| weak.strong_count() > 0);
        for uri in uris {
            if let Some(weak) = active.remove(uri)
                && let Some(core) = weak.upgrade()
            {
                to_cancel.push(core);
            }
        }
    }
    if playback_fraction.is_some() {
        for core in &to_cancel {
            core.save_warm_snapshot(None, playback_fraction, true);
        }
    }
    for core in to_cancel {
        core.cancelled.store(true, Ordering::Release);
        {
            let mut state = core.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.closed = true;
        }
        core.condvar.notify_all();
    }
    clear_terminal_refusals(uris);
}

/// Register a resolved direct stream URL and immediately start pre-warming its
/// initial bytes in the background (or populate from [`WarmMediaCache`] when
/// not Private and scoped), returning an `okpyt://` handoff URI for `libmpv`.
#[must_use]
pub fn register_handoff(spec: StreamSpec) -> String {
    register_handoff_with_probe(spec, None)
}

/// Variant of [`register_handoff`] that consumes a one-shot [`ProbedInitialRange`]
/// (open validated HTTP response) into `run_prewarm` so `YoutubeStream` skips a
/// duplicate byte-0 request without waiting for the entire initial range before
/// `loadfile`. Rejected when `spec.private`, `spec.cache_scope.is_none()`, a warm
/// snapshot hit applies, or metadata/bounds do not match `spec`.
#[must_use]
pub fn register_handoff_with_probe(spec: StreamSpec, probed: Option<ProbedInitialRange>) -> String {
    let uri = format!(
        "{PREFIX}{}/{}.{}",
        Uuid::new_v4(),
        if spec.is_audio { "audio" } else { "video" },
        spec.sanitized_ext()
    );
    let warm_hit = if !spec.private {
        spec.cache_scope.as_ref().and_then(|scope| {
            let key = WarmKey {
                scope: scope.clone(),
                url: spec.url.clone(),
                user_agent: spec.user_agent.clone(),
            };
            WARM_CACHE
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&key)
        })
    } else {
        None
    };

    let target_allowed = spec.is_allowed_target(&spec.url);
    let probe_end = initial_request_end(spec.is_audio, spec.content_length);
    let adopted_probe = if warm_hit.is_none() && target_allowed {
        probed.filter(|p| p.matches(&spec, probe_end))
    } else {
        None
    };
    let initial_size = warm_hit
        .as_ref()
        .and_then(|(_, sz)| *sz)
        .or_else(|| {
            adopted_probe
                .as_ref()
                .and_then(ProbedInitialRange::total_size)
        })
        .or(spec.content_length);
    let (mut initial_response, agent) = match adopted_probe {
        Some(probe) => {
            let probe_response = *probe.response;
            match probe.isolated_agent {
                Some(iso) => (Some(probe_response), iso),
                None if spec.private => (None, private_stream_agent()),
                None => (Some(probe_response), shared_http_agent()),
            }
        }
        None => {
            let agent = if spec.private {
                private_stream_agent()
            } else {
                shared_http_agent()
            };
            (None, agent)
        }
    };
    let atomic_size = Arc::new(AtomicI64::new(
        initial_size
            .and_then(|n| i64::try_from(n).ok())
            .unwrap_or(-1),
    ));
    let resume_fraction = spec.resume_fraction;
    let prewarm_end = initial_request_end(spec.is_audio, initial_size);
    let should_prewarm = target_allowed && warm_hit.is_none();
    let mut initial_state = StreamState {
        total_size: initial_size,
        bounded_supported: if warm_hit.is_some() { Some(true) } else { None },
        range_supported: if warm_hit.is_some() { Some(true) } else { None },
        header_validated: warm_hit.is_some(),
        prewarm_headers_done: !target_allowed || warm_hit.is_some(),
        terminal_error: (!target_allowed).then_some((0, FetchFailure::TerminalHttp(403))),
        confirmed_eof_at: None,
        fg_exhausted: None,
        warm_snapshot_saved: false,
        closed: false,
        blocks: Vec::new(),
        cached_bytes: 0,
        clock: 0,
        in_flight: if should_prewarm {
            vec![InFlightChunk {
                start: 0,
                requested_end: prewarm_end,
                frontier: 0,
                flight: Flight::Prewarm,
            }]
        } else {
            Vec::new()
        },
        last_read_offset: 0,
        last_seek_offset: 0,
        seek_gen: 0,
        readahead_cursor: None,
        readahead_spawned: false,
        failed_readahead: None,
        tail_prewarm_aborted: false,
    };
    let mut spawn_warm_readahead = false;
    if let Some((blocks, _)) = warm_hit {
        for block in blocks {
            let pinned = initial_state.pin_rule(block.base);
            initial_state.cached_bytes += block.data.len();
            initial_state.blocks.push(CacheBlock {
                base: block.base,
                data: block.data,
                pinned,
                last_used: 1,
            });
        }
        let mut resume_readahead = None;
        if let Some(frac) = resume_fraction.filter(|f| f.is_finite() && *f > 0.0)
            && let Some(total) = initial_state.total_size.filter(|&t| t > 0)
        {
            let resume_pos = ((total as f64) * frac.clamp(0.0, 0.995)) as u64;
            if initial_state.find_block_index(resume_pos).is_some() {
                let mut cursor = resume_pos;
                while let Some(b) = initial_state
                    .blocks
                    .iter()
                    .find(|b| cursor >= b.base && cursor < b.end())
                {
                    cursor = b.end();
                }
                if cursor < total {
                    resume_readahead = Some(cursor);
                }
            }
        }
        let has_resume_block = initial_state
            .blocks
            .iter()
            .any(|b| b.base >= WARM_HEAD_MAX_BYTES as u64 && !initial_state.pin_rule(b.base));
        let head_end = initial_state.contiguous_head_end();
        if let Some(ra_cursor) = resume_readahead {
            initial_state.readahead_cursor = Some(ra_cursor);
            initial_state.readahead_spawned = true;
            spawn_warm_readahead = true;
        } else if !has_resume_block
            && initial_state
                .total_size
                .is_some_and(|total| head_end < total)
        {
            initial_state.readahead_cursor = Some(head_end);
            initial_state.readahead_spawned = true;
            spawn_warm_readahead = true;
        }
    }

    let core = Arc::new(StreamCore {
        uri: uri.clone(),
        spec,
        agent,
        cancelled: Arc::new(AtomicBool::new(false)),
        condvar: Arc::new(Condvar::new()),
        atomic_size,
        terminal_http_status: AtomicU16::new(if target_allowed { 0 } else { 403 }),
        warm_fraction_snapshotted: AtomicBool::new(false),
        has_local_backing: AtomicBool::new(false),
        local_backing: Mutex::new(None),
        state: Mutex::new(initial_state),
    });
    if !target_allowed {
        record_terminal_refusal(&core, 403);
    }

    {
        let mut pending = PENDING_HANDOFFS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        pending.retain(|_, item| {
            let alive = item.created.elapsed() < HANDOFF_LIFETIME;
            if !alive {
                item.core.cancelled.store(true, Ordering::Release);
                item.core.condvar.notify_all();
            }
            alive
        });
        pending.insert(
            uri.clone(),
            PendingHandoff {
                core: Arc::clone(&core),
                created: Instant::now(),
            },
        );
    }
    {
        let mut active = ACTIVE_STREAMS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        active.retain(|_, weak| weak.strong_count() > 0);
        active.insert(uri.clone(), Arc::downgrade(&core));
    }

    if should_prewarm {
        let prewarm_core = Arc::clone(&core);
        let handed_response = initial_response.take();
        if thread::Builder::new()
            .name("okpyt-prewarm".to_owned())
            .spawn(move || run_prewarm(prewarm_core, prewarm_end, handed_response))
            .is_err()
        {
            let mut state = core.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.in_flight.retain(|f| f.flight != Flight::Prewarm);
            state.prewarm_headers_done = true;
            core.condvar.notify_all();
        }
    } else if spawn_warm_readahead {
        let ra_core = Arc::clone(&core);
        if thread::Builder::new()
            .name("okpyt-readahead".to_owned())
            .spawn(move || run_readahead(ra_core))
            .is_err()
        {
            let mut state = core.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.readahead_spawned = false;
        }
    }

    uri
}

enum OpenedResponse {
    Bounded {
        actual_end: u64,
        total: Option<u64>,
        body: ureq::BodyReader<'static>,
    },
    Unbounded {
        actual_end: Option<u64>,
        total: Option<u64>,
        range_supported: bool,
        body: ureq::BodyReader<'static>,
    },
    Eof(u64),
}

pub(crate) fn parse_content_range(header: &str) -> Option<(u64, u64, Option<u64>)> {
    let rest = header.trim().strip_prefix("bytes ")?;
    let (range, total_part) = rest.split_once('/')?;
    let (start_s, end_s) = range.split_once('-')?;
    let start: u64 = start_s.trim().parse().ok()?;
    let end: u64 = end_s.trim().parse().ok()?;
    if end < start {
        return None;
    }
    let total = if total_part.trim() == "*" {
        None
    } else {
        Some(total_part.trim().parse::<u64>().ok()?)
    };
    // Cache frontiers are exclusive. Both the probe and the normal reader
    // must be able to advance past the final byte without wrapping.
    if end.checked_add(1).is_none() || total.is_some_and(|size| end >= size) {
        return None;
    }
    Some((start, end, total))
}

fn parse_unsatisfiable_total(header: &str) -> Option<u64> {
    let rest = header.trim().strip_prefix("bytes ")?;
    let (range, total_part) = rest.split_once('/')?;
    if range.trim() != "*" {
        return None;
    }
    total_part.trim().parse::<u64>().ok()
}

fn is_allowed_media_content_type(header: &str) -> bool {
    let ty = header
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if ty.is_empty()
        || [
            "mpegurl",
            "m3u",
            "pls",
            "scpls",
            "playlist",
            "edl",
            "xml",
            "html",
            "dash",
            "smil",
            "asx",
            "vnd.apple",
            "realaudio",
        ]
        .iter()
        .any(|blocked| ty.contains(blocked))
    {
        return false;
    }
    ty.starts_with("video/") || ty.starts_with("audio/") || ty == "application/octet-stream"
}

fn validate_media_content_type(header: Option<&str>) -> Result<(), FetchFailure> {
    if let Some(ct) = header
        && !is_allowed_media_content_type(ct)
    {
        return Err(FetchFailure::TerminalHttp(415));
    }
    Ok(())
}

fn is_allowed_media_header(head: &[u8]) -> bool {
    if head.len() < 12 {
        return false;
    }
    let bmff_box = matches!(
        &head[4..8],
        b"ftyp" | b"styp" | b"moov" | b"mdat" | b"free" | b"wide"
    ) && {
        let sz = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
        sz == 0 || sz == 1 || sz >= 8
    };
    let ebml = head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]);
    let ogg = head.starts_with(b"OggS");
    let flv = head.starts_with(b"FLV\x01");
    let riff_wave = &head[0..4] == b"RIFF" && &head[8..12] == b"WAVE";
    let y4m = head.starts_with(b"YUV4MPEG2 ");
    let audio_frame = head.starts_with(b"ID3")
        || head.starts_with(b"fLaC")
        || (head[0] == 0xFF && (head[1] & 0xE0) == 0xE0);
    let mpeg_ts = head.len() >= 189 && head[0] == 0x47 && head[188] == 0x47;
    bmff_box || ebml || ogg || flv || riff_wave || y4m || audio_frame || mpeg_ts
}

fn open_range_request(
    core: &StreamCore,
    start: u64,
    mut requested_end: u64,
    use_fresh_agent: bool,
    flight: Flight,
) -> Result<OpenedResponse, FetchFailure> {
    let agent = if use_fresh_agent {
        isolated_http_agent()
    } else {
        core.agent.clone()
    };
    let mut current_url = core.spec.url.clone();
    let mut redirects = 0usize;
    let mut clamped_416 = false;

    loop {
        if core.is_cancelled() || core.has_local_backing.load(Ordering::Acquire) {
            return Err(FetchFailure::Cancelled);
        }
        if !core.spec.is_allowed_target(&current_url) {
            return Err(FetchFailure::TerminalHttp(403));
        }
        let mut req = agent
            .get(&current_url)
            .header("Accept-Encoding", "identity")
            .header("Range", format!("bytes={start}-{requested_end}"));
        if let Some(ua) = &core.spec.user_agent {
            req = req.header("User-Agent", ua);
        }
        if let Some(referer) = &core.spec.referrer {
            req = req.header("Referer", referer);
        }
        if !core.spec.private {
            trace_range(core.spec.is_audio, flight, "request", 0);
        }
        match req.call() {
            Ok(resp) => {
                if !core.spec.private {
                    trace_range(
                        core.spec.is_audio,
                        flight,
                        "headers",
                        resp.status().as_u16(),
                    );
                }
                let mut state = core.state_for(flight).ok_or(FetchFailure::Cancelled)?;
                let status = resp.status().as_u16();
                if matches!(status, 301 | 302 | 303 | 307 | 308) {
                    if redirects >= MAX_REDIRECTS {
                        return Err(FetchFailure::TerminalHttp(403));
                    }
                    let Some(location) = resp
                        .headers()
                        .get("Location")
                        .and_then(|v| v.to_str().ok())
                        .map(str::trim)
                    else {
                        return Err(FetchFailure::TerminalHttp(403));
                    };
                    if !core.spec.is_allowed_target(location) {
                        return Err(FetchFailure::TerminalHttp(403));
                    }
                    current_url = location.to_owned();
                    redirects += 1;
                    continue;
                }
                if matches!(status, 403 | 410 | 429) {
                    return Err(FetchFailure::TerminalHttp(status));
                }
                if status == 416 {
                    let cr_total = resp
                        .headers()
                        .get("Content-Range")
                        .and_then(|v| v.to_str().ok())
                        .and_then(parse_unsatisfiable_total);
                    if let Some(total) = cr_total {
                        core.set_total_size(total);
                        if start >= total {
                            return Ok(OpenedResponse::Eof(total));
                        }
                        if !clamped_416 && requested_end >= total {
                            requested_end = total - 1;
                            clamped_416 = true;
                            continue;
                        }
                    }
                    return Err(FetchFailure::Io("HTTP 416".to_owned()));
                }
                if status == 408 || status >= 500 {
                    return Err(FetchFailure::Io(format!("HTTP {status}")));
                }
                if status == 206 {
                    validate_media_content_type(
                        resp.headers()
                            .get("Content-Type")
                            .and_then(|v| v.to_str().ok()),
                    )?;
                    let cl = resp
                        .headers()
                        .get("Content-Length")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| s.parse::<u64>().ok());
                    if cl == Some(0) {
                        return Err(FetchFailure::Io("empty HTTP 206 body".to_owned()));
                    }
                    let cr = resp
                        .headers()
                        .get("Content-Range")
                        .and_then(|v| v.to_str().ok())
                        .and_then(parse_content_range);
                    let Some((cr_start, actual_end, total)) = cr else {
                        return Err(FetchFailure::Io("invalid Content-Range".to_owned()));
                    };
                    if cr_start != start {
                        return Err(FetchFailure::Io(
                            "mismatched Content-Range start".to_owned(),
                        ));
                    }
                    if let Some(total_len) = total {
                        core.set_total_size(total_len);
                    }
                    let body = resp.into_body().into_reader();
                    if actual_end <= requested_end {
                        return Ok(OpenedResponse::Bounded {
                            actual_end,
                            total,
                            body,
                        });
                    }
                    return Ok(OpenedResponse::Unbounded {
                        actual_end: Some(actual_end),
                        total,
                        range_supported: true,
                        body,
                    });
                }
                if status == 200 {
                    validate_media_content_type(
                        resp.headers()
                            .get("Content-Type")
                            .and_then(|v| v.to_str().ok()),
                    )?;
                    let accept_ranges_none = resp
                        .headers()
                        .get("Accept-Ranges")
                        .and_then(|v| v.to_str().ok())
                        .is_some_and(|v| v.trim().eq_ignore_ascii_case("none"));
                    let range_supported = !accept_ranges_none;
                    if start != 0 {
                        if !matches!(flight, Flight::TailPrewarm) {
                            state.range_supported = Some(false);
                            state.bounded_supported = Some(false);
                        }
                        return Err(FetchFailure::Io("server ignored Range header".to_owned()));
                    }
                    let cl = resp
                        .headers()
                        .get("Content-Length")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| s.parse::<u64>().ok());
                    if cl == Some(0) {
                        return Err(FetchFailure::Io("empty HTTP 200 body".to_owned()));
                    }
                    if let Some(total_len) = cl {
                        core.set_total_size(total_len);
                    }
                    let body = resp.into_body().into_reader();
                    if let Some(len) = cl
                        && len > 0
                        && len - 1 <= requested_end
                        && range_supported
                    {
                        return Ok(OpenedResponse::Bounded {
                            actual_end: len - 1,
                            total: cl,
                            body,
                        });
                    }
                    return Ok(OpenedResponse::Unbounded {
                        actual_end: cl.and_then(|len| len.checked_sub(1)),
                        total: cl,
                        range_supported,
                        body,
                    });
                }
                return Err(FetchFailure::Io(format!("unexpected HTTP {status}")));
            }
            Err(err) => {
                if core.is_cancelled() {
                    return Err(FetchFailure::Cancelled);
                }
                return Err(FetchFailure::Io(err.to_string()));
            }
        }
    }
}

fn read_at_least(reader: &mut impl Read, buf: &mut [u8], min_filled: usize) -> io::Result<usize> {
    let target = min_filled.min(buf.len());
    let mut filled = 0;
    while filled < target {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                if filled > 0 {
                    return Ok(filled);
                }
                return Err(e);
            }
        }
    }
    Ok(filled)
}

struct DrainOutcome {
    end_offset: u64,
    err: Option<FetchFailure>,
}

fn update_in_flight_frontier(
    state: &mut StreamState,
    flight_key: (u64, Flight),
    frontier: u64,
    actual_end: Option<u64>,
) {
    if let Some(entry) = state
        .in_flight
        .iter_mut()
        .find(|f| (f.start, f.flight) == flight_key)
    {
        entry.frontier = frontier;
        if let Some(end) = actual_end {
            entry.requested_end = end;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn drain_response_into_cache(
    core: &StreamCore,
    mut offset: u64,
    expected_end: Option<u64>,
    flight_key: (u64, Flight),
    mut body: ureq::BodyReader<'static>,
    unbounded_cap: Option<u64>,
    need_header_check: bool,
    budget: usize,
) -> DrainOutcome {
    let (_, flight) = flight_key;
    let initial_offset = offset;
    let cancelled = |end_offset| DrainOutcome {
        end_offset,
        err: Some(FetchFailure::Cancelled),
    };
    let mut scratch = vec![0u8; STREAM_SLICE_BYTES];

    if need_header_check {
        let max_want = expected_end
            .map_or(scratch.len(), |e| {
                ((e.saturating_sub(offset)) as usize).min(scratch.len())
            })
            .max(1);
        let min_want = max_want.min(256);
        let first_read = read_at_least(&mut body, &mut scratch[..max_want], min_want);
        match first_read {
            Ok(0) => {
                return DrainOutcome {
                    end_offset: offset,
                    err: Some(FetchFailure::Io("empty offset-0 body".to_owned())),
                };
            }
            Ok(n) => {
                if !is_allowed_media_header(&scratch[..n]) {
                    return DrainOutcome {
                        end_offset: offset,
                        err: Some(FetchFailure::TerminalHttp(415)),
                    };
                }
                let Some(mut state) = core.state_for(flight) else {
                    return cancelled(offset);
                };
                if !core.spec.private {
                    trace_range(core.spec.is_audio, flight, "bytes", 0);
                }
                state.header_validated = true;
                state.prewarm_headers_done = true;
                let pinned = state.pin_rule(offset);
                state.add_slice(offset, &scratch[..n], pinned, budget);
                offset += n as u64;
                update_in_flight_frontier(
                    &mut state,
                    flight_key,
                    offset,
                    expected_end.map(|e| e.saturating_sub(1)),
                );
                core.condvar.notify_all();
            }
            Err(e) => {
                return DrainOutcome {
                    end_offset: offset,
                    err: Some(FetchFailure::Io(e.to_string())),
                };
            }
        }
    }

    while expected_end.is_none_or(|e| offset < e) {
        if core.has_local_backing.load(Ordering::Acquire) {
            return cancelled(offset);
        }
        {
            let Some(mut state) = core.state_for(flight) else {
                return cancelled(offset);
            };
            if let Some(cap) = unbounded_cap {
                while offset > state.last_read_offset.saturating_add(cap) {
                    if core.is_cancelled()
                        || state.closed
                        || !flight.current(state.seek_gen)
                        || core.has_local_backing.load(Ordering::Acquire)
                    {
                        return cancelled(offset);
                    }
                    let (guard, _) = core
                        .condvar
                        .wait_timeout(state, WAIT_SLICE)
                        .unwrap_or_else(PoisonError::into_inner);
                    state = guard;
                }
            }
        }
        let want = expected_end.map_or(scratch.len(), |e| {
            ((e.saturating_sub(offset)) as usize).min(scratch.len())
        });
        if want == 0 {
            break;
        }
        match body.read(&mut scratch[..want]) {
            Ok(0) => {
                if let Some(exp) = expected_end
                    && offset < exp
                {
                    return DrainOutcome {
                        end_offset: offset,
                        err: Some(FetchFailure::Io("truncated HTTP range".to_owned())),
                    };
                }
                if expected_end.is_none() {
                    let Some(mut state) = core.state_for(flight) else {
                        return cancelled(offset);
                    };
                    core.set_total_size(offset);
                    state.total_size = Some(offset);
                    state.confirmed_eof_at = Some(offset);
                    core.condvar.notify_all();
                }
                return DrainOutcome {
                    end_offset: offset,
                    err: None,
                };
            }
            Ok(n) => {
                if offset == initial_offset && !core.spec.private {
                    trace_range(core.spec.is_audio, flight, "bytes", 0);
                }
                let Some(mut state) = core.state_for(flight) else {
                    return cancelled(offset);
                };
                let pinned = state.pin_rule(offset);
                state.add_slice(offset, &scratch[..n], pinned, budget);
                offset += n as u64;
                update_in_flight_frontier(&mut state, flight_key, offset, None);
                core.condvar.notify_all();
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                return DrainOutcome {
                    end_offset: offset,
                    err: Some(FetchFailure::Io(e.to_string())),
                };
            }
        }
    }

    if expected_end.is_some() {
        let mut eof_probe = [0u8; 1];
        let _ = body.read(&mut eof_probe);
    }
    DrainOutcome {
        end_offset: offset,
        err: None,
    }
}

fn should_prefetch_tail(spec: &StreamSpec, total: u64, head_end: u64) -> bool {
    let is_ebml_container = spec.ext_hint.as_deref().is_some_and(|ext| {
        ext.eq_ignore_ascii_case("webm")
            || ext.eq_ignore_ascii_case("mkv")
            || ext.eq_ignore_ascii_case("matroska")
    });
    if !is_ebml_container {
        return false;
    }
    let Some(tail_start) = total.checked_sub(TAIL_PREFETCH_BYTES) else {
        return false;
    };
    tail_start > head_end
}

fn run_tail_prewarm(core: Arc<StreamCore>, tail_start: u64, tail_end: u64) {
    let budget = core.spec.cache_budget();
    let mut succeeded = false;
    let should_run = !core.is_cancelled() && {
        let state = core.state.lock().unwrap_or_else(PoisonError::into_inner);
        !state.closed
            && state.seek_gen == 0
            && state.terminal_error.is_none()
            && !state.tail_prewarm_aborted
    };
    if should_run
        && let Ok(OpenedResponse::Bounded {
            actual_end, body, ..
        }) = open_range_request(&core, tail_start, tail_end, false, Flight::TailPrewarm)
    {
        let still_gen0 = if let Some(mut state) = core.state_for(Flight::TailPrewarm) {
            update_in_flight_frontier(
                &mut state,
                (tail_start, Flight::TailPrewarm),
                tail_start,
                Some(actual_end),
            );
            true
        } else {
            false
        };
        if still_gen0 {
            let drain = drain_response_into_cache(
                &core,
                tail_start,
                Some(actual_end + 1),
                (tail_start, Flight::TailPrewarm),
                body,
                None,
                false,
                budget,
            );
            if drain.err.is_none() && drain.end_offset == actual_end + 1 {
                let can_save = {
                    let state = core.state.lock().unwrap_or_else(PoisonError::into_inner);
                    !state.closed && state.seek_gen == 0 && state.terminal_error.is_none()
                };
                if can_save {
                    core.save_warm_snapshot(None, None, false);
                }
                succeeded = true;
            }
        }
    }
    // Speculative tail failures (403/410/429/transient/short read) are strictly
    // local and non-retryable: never poison terminal_error or TERMINAL_REFUSALS.
    let mut state = core.state.lock().unwrap_or_else(PoisonError::into_inner);
    if !succeeded {
        state.tail_prewarm_aborted = true;
    }
    state.in_flight.retain(|f| f.flight != Flight::TailPrewarm);
    core.condvar.notify_all();
}

fn run_prewarm(
    core: Arc<StreamCore>,
    requested_end: u64,
    mut initial_response: Option<OpenedResponse>,
) {
    let budget = core.spec.cache_budget();
    let mut cursor = 0u64;
    let mut attempts = 0usize;
    let mut tail_candidate: Option<(u64, u64)> = None;

    loop {
        if core.is_cancelled() || core.has_local_backing.load(Ordering::Acquire) {
            break;
        }
        {
            let state = core.state.lock().unwrap_or_else(PoisonError::into_inner);
            if state.closed {
                break;
            }
        }
        let next = if cursor == 0 {
            if let Some(response) = initial_response.take() {
                Ok(response)
            } else {
                open_range_request(&core, cursor, requested_end, attempts >= 2, Flight::Prewarm)
            }
        } else {
            open_range_request(&core, cursor, requested_end, attempts >= 2, Flight::Prewarm)
        };
        match next {
            Ok(OpenedResponse::Bounded {
                actual_end,
                total,
                body,
                ..
            }) => {
                {
                    let mut state = core.state.lock().unwrap_or_else(PoisonError::into_inner);
                    if let Some(t) = total {
                        state.total_size = Some(t);
                    }
                    state.bounded_supported = Some(true);
                    state.range_supported = Some(true);
                    update_in_flight_frontier(
                        &mut state,
                        (0, Flight::Prewarm),
                        cursor,
                        Some(actual_end),
                    );
                }
                let need_header = cursor == 0;
                let drain = drain_response_into_cache(
                    &core,
                    cursor,
                    Some(actual_end + 1),
                    (0, Flight::Prewarm),
                    body,
                    None,
                    need_header,
                    budget,
                );
                cursor = drain.end_offset;
                match drain.err {
                    None => {
                        core.save_warm_snapshot(None, None, false);
                        if let Some(total_len) = total
                            && should_prefetch_tail(&core.spec, total_len, cursor)
                        {
                            tail_candidate = Some((total_len - TAIL_PREFETCH_BYTES, total_len - 1));
                        }
                        break;
                    }
                    Some(FetchFailure::TerminalHttp(status)) => {
                        tail_candidate = None;
                        record_terminal_http_for_flight(&core, Flight::Prewarm, cursor, status);
                        break;
                    }
                    Some(FetchFailure::Cancelled) => {
                        tail_candidate = None;
                        break;
                    }
                    Some(FetchFailure::Io(_)) => {
                        tail_candidate = None;
                        attempts += 1;
                        if attempts > PREWARM_TRANSIENT_RETRIES {
                            break;
                        }
                        if !core.wait_cancellable(Duration::from_millis(50 * attempts as u64)) {
                            break;
                        }
                    }
                }
            }
            Ok(OpenedResponse::Unbounded {
                actual_end,
                total,
                range_supported,
                body,
                ..
            }) => {
                {
                    let mut state = core.state.lock().unwrap_or_else(PoisonError::into_inner);
                    if let Some(t) = total {
                        state.total_size = Some(t);
                    }
                    state.bounded_supported = Some(false);
                    state.range_supported = Some(range_supported);
                }
                let expected = actual_end.map(|e| e + 1);
                let drain = drain_response_into_cache(
                    &core,
                    cursor,
                    expected,
                    (0, Flight::Prewarm),
                    body,
                    Some(core.spec.unbounded_ahead_cap()),
                    cursor == 0,
                    budget,
                );
                if let Some(FetchFailure::TerminalHttp(status)) = drain.err {
                    record_terminal_http_for_flight(
                        &core,
                        Flight::Prewarm,
                        drain.end_offset,
                        status,
                    );
                }
                break;
            }
            Ok(OpenedResponse::Eof(total)) => {
                let mut state = core.state.lock().unwrap_or_else(PoisonError::into_inner);
                state.total_size = Some(total);
                state.confirmed_eof_at = Some(total);
                break;
            }
            Err(FetchFailure::TerminalHttp(status)) => {
                record_terminal_http_for_flight(&core, Flight::Prewarm, cursor, status);
                break;
            }
            Err(FetchFailure::Cancelled) => break,
            Err(FetchFailure::Io(_)) => {
                attempts += 1;
                if attempts > PREWARM_TRANSIENT_RETRIES {
                    break;
                }
                if !core.wait_cancellable(Duration::from_millis(50 * attempts as u64)) {
                    break;
                }
            }
        }
    }

    let spawn_tail = {
        let mut state = core.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.in_flight.retain(|f| f.flight != Flight::Prewarm);
        state.prewarm_headers_done = true;
        let selected = tail_candidate.filter(|&(tail_start, _)| {
            !state.closed
                && state.seek_gen == 0
                && state.terminal_error.is_none()
                && !state.tail_prewarm_aborted
                && !core.is_cancelled()
                && state.bounded_supported == Some(true)
                && !state
                    .in_flight
                    .iter()
                    .any(|f| f.flight == Flight::TailPrewarm)
                && state.find_block_index(tail_start).is_none()
        });
        if let Some((tail_start, tail_end)) = selected {
            state.in_flight.push(InFlightChunk {
                start: tail_start,
                requested_end: tail_end,
                frontier: tail_start,
                flight: Flight::TailPrewarm,
            });
        }
        core.condvar.notify_all();
        selected
    };
    if let Some((tail_start, tail_end)) = spawn_tail {
        let tail_core = Arc::clone(&core);
        if thread::Builder::new()
            .name("okpyt-tail-prewarm".to_owned())
            .spawn(move || run_tail_prewarm(tail_core, tail_start, tail_end))
            .is_err()
        {
            let mut state = core.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.tail_prewarm_aborted = true;
            state.in_flight.retain(|f| f.flight != Flight::TailPrewarm);
            core.condvar.notify_all();
        }
    }
}

fn record_terminal_http_for_flight(
    core: &StreamCore,
    flight: Flight,
    failed_offset: u64,
    status: u16,
) {
    if core.has_local_backing.load(Ordering::Acquire) {
        return;
    }
    {
        let Some(mut state) = core.state_for(flight) else {
            return;
        };
        state.record_terminal_error(failed_offset, FetchFailure::TerminalHttp(status));
        record_terminal_refusal(core, status);
    }
    core.evict_warm_snapshot();
    core.condvar.notify_all();
}

fn run_foreground_fetch(core: Arc<StreamCore>, fg_start: u64, requested_end: u64, fg_gen: u64) {
    let flight = Flight::Foreground(fg_gen);
    let budget = core.spec.cache_budget();
    let mut cursor = fg_start;
    let mut zero_progress_retries = 0usize;
    let mut total_attempts = 0usize;
    let mut last_io_err: Option<FetchFailure> = None;

    while cursor <= requested_end {
        if core.is_cancelled() || core.has_local_backing.load(Ordering::Acquire) {
            break;
        }
        {
            let state = core.state.lock().unwrap_or_else(PoisonError::into_inner);
            if state.closed || state.seek_gen != fg_gen || state.terminal_error.is_some() {
                break;
            }
        }
        total_attempts += 1;
        if total_attempts > FG_MAX_TOTAL_ATTEMPTS {
            let Some(mut state) = core.state_for(flight) else {
                break;
            };
            state.fg_exhausted = Some((
                fg_gen,
                cursor,
                last_io_err.unwrap_or_else(|| FetchFailure::Io("range retries exhausted".into())),
            ));
            break;
        }

        let start_cursor = cursor;
        match open_range_request(&core, cursor, requested_end, total_attempts >= 2, flight) {
            Ok(OpenedResponse::Eof(total)) => {
                let Some(mut state) = core.state_for(flight) else {
                    break;
                };
                state.total_size = Some(total);
                state.confirmed_eof_at = Some(total);
                break;
            }
            Ok(OpenedResponse::Bounded {
                actual_end,
                total,
                body,
                ..
            }) => {
                {
                    let Some(mut state) = core.state_for(flight) else {
                        break;
                    };
                    if let Some(t) = total {
                        state.total_size = Some(t);
                    }
                    state.bounded_supported = Some(true);
                    state.range_supported = Some(true);
                    update_in_flight_frontier(
                        &mut state,
                        (fg_start, flight),
                        cursor,
                        Some(actual_end),
                    );
                }
                let expected = total.map_or(actual_end + 1, |t| (actual_end + 1).min(t));
                let drain = drain_response_into_cache(
                    &core,
                    cursor,
                    Some(expected),
                    (fg_start, flight),
                    body,
                    None,
                    cursor == 0,
                    budget,
                );
                cursor = drain.end_offset;
                match drain.err {
                    None => {
                        if cursor >= expected {
                            break;
                        }
                        if cursor > start_cursor {
                            zero_progress_retries = 0;
                        }
                    }
                    Some(FetchFailure::TerminalHttp(status)) => {
                        record_terminal_http_for_flight(&core, flight, cursor, status);
                        break;
                    }
                    Some(FetchFailure::Cancelled) => break,
                    Some(err @ FetchFailure::Io(_)) => {
                        last_io_err = Some(err.clone());
                        if cursor > start_cursor {
                            zero_progress_retries = 0;
                        } else {
                            zero_progress_retries += 1;
                            if zero_progress_retries > FG_MAX_ZERO_PROGRESS_RETRIES {
                                let Some(mut state) = core.state_for(flight) else {
                                    break;
                                };
                                state.fg_exhausted = Some((fg_gen, cursor, err));
                                break;
                            }
                            let delay = Duration::from_millis(50 << zero_progress_retries.min(3));
                            if !core.wait_cancellable(delay) {
                                break;
                            }
                        }
                    }
                }
            }
            Ok(OpenedResponse::Unbounded {
                actual_end,
                total,
                range_supported,
                body,
                ..
            }) => {
                {
                    let Some(mut state) = core.state_for(flight) else {
                        break;
                    };
                    if let Some(t) = total {
                        state.total_size = Some(t);
                    }
                    state.bounded_supported = Some(false);
                    state.range_supported = Some(range_supported);
                }
                let expected = actual_end.map(|e| e + 1).or(total);
                let drain = drain_response_into_cache(
                    &core,
                    cursor,
                    expected,
                    (fg_start, flight),
                    body,
                    Some(core.spec.unbounded_ahead_cap()),
                    cursor == 0,
                    budget,
                );
                cursor = drain.end_offset;
                match drain.err {
                    None => break,
                    Some(FetchFailure::TerminalHttp(status)) => {
                        record_terminal_http_for_flight(&core, flight, cursor, status);
                        break;
                    }
                    Some(FetchFailure::Cancelled) => break,
                    Some(err @ FetchFailure::Io(_)) => {
                        last_io_err = Some(err.clone());
                        if cursor > start_cursor {
                            zero_progress_retries = 0;
                        } else {
                            zero_progress_retries += 1;
                            if zero_progress_retries > FG_MAX_ZERO_PROGRESS_RETRIES {
                                let Some(mut state) = core.state_for(flight) else {
                                    break;
                                };
                                state.fg_exhausted = Some((fg_gen, cursor, err));
                                break;
                            }
                            let delay = Duration::from_millis(50 << zero_progress_retries.min(3));
                            if !core.wait_cancellable(delay) {
                                break;
                            }
                        }
                    }
                }
            }
            Err(FetchFailure::TerminalHttp(status)) => {
                record_terminal_http_for_flight(&core, flight, cursor, status);
                break;
            }
            Err(FetchFailure::Cancelled) => break,
            Err(err @ FetchFailure::Io(_)) => {
                last_io_err = Some(err.clone());
                zero_progress_retries += 1;
                if zero_progress_retries > FG_MAX_ZERO_PROGRESS_RETRIES {
                    let Some(mut state) = core.state_for(flight) else {
                        break;
                    };
                    state.fg_exhausted = Some((fg_gen, cursor, err));
                    break;
                }
                let delay = Duration::from_millis(50 << zero_progress_retries.min(3));
                if !core.wait_cancellable(delay) {
                    break;
                }
            }
        }
    }

    let mut state = core.state.lock().unwrap_or_else(PoisonError::into_inner);
    state
        .in_flight
        .retain(|f| f.start != fg_start || f.flight != flight);
    core.condvar.notify_all();
}

fn run_readahead(core: Arc<StreamCore>) {
    let budget = core.spec.cache_budget();
    let mut active_chunk_size = core.spec.seek_chunk_len();
    let mut last_seek_gen = u64::MAX;
    let mut zero_progress_failures = 0usize;

    loop {
        let (target_start, target_end, generation) = {
            let mut state = core.state.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if core.is_cancelled()
                    || state.closed
                    || state.bounded_supported != Some(true)
                    || state.terminal_error.is_some()
                    || core.has_local_backing.load(Ordering::Acquire)
                {
                    return;
                }
                if state.seek_gen != last_seek_gen {
                    active_chunk_size = core.spec.seek_chunk_len();
                    last_seek_gen = state.seek_gen;
                    zero_progress_failures = 0;
                    state.failed_readahead = None;
                }
                let Some(total) = state.total_size else {
                    let (guard, _) = core
                        .condvar
                        .wait_timeout(state, READAHEAD_POLL_WAIT)
                        .unwrap_or_else(PoisonError::into_inner);
                    state = guard;
                    continue;
                };
                if let Some(cursor) = state.readahead_cursor
                    && cursor < total
                {
                    let mut start = cursor;
                    let mut steps = 0usize;
                    while start < total && steps < READAHEAD_CHUNKS {
                        if let Some(idx) = state.find_block_index(start) {
                            start = state.blocks[idx].end();
                            continue;
                        }
                        if let Some(f_end) = state
                            .in_flight
                            .iter()
                            .filter(|f| f.flight.current(state.seek_gen))
                            .find(|f| start >= f.start && start <= f.requested_end)
                            .map(|f| f.requested_end)
                        {
                            start = f_end.saturating_add(1);
                            steps += 1;
                            continue;
                        }
                        break;
                    }
                    let max_ahead =
                        (active_chunk_size * READAHEAD_CHUNKS as u64).min(8 * 1024 * 1024);
                    let suppressed = state
                        .failed_readahead
                        .is_some_and(|(fs, fg)| fs == start && fg == state.seek_gen);
                    if start < total
                        && !suppressed
                        && start < cursor.saturating_add(max_ahead)
                        && steps < READAHEAD_CHUNKS
                    {
                        let end = total.saturating_sub(1).min(start + active_chunk_size - 1);
                        let generation = state.seek_gen;
                        state.in_flight.push(InFlightChunk {
                            start,
                            requested_end: end,
                            frontier: start,
                            flight: Flight::Readahead(generation),
                        });
                        break (start, end, generation);
                    }
                }
                let (guard, _) = core
                    .condvar
                    .wait_timeout(state, READAHEAD_POLL_WAIT)
                    .unwrap_or_else(PoisonError::into_inner);
                state = guard;
            }
        };

        let flight = Flight::Readahead(generation);
        let result = open_range_request(
            &core,
            target_start,
            target_end,
            zero_progress_failures >= 1,
            flight,
        );
        let outcome = match result {
            Ok(OpenedResponse::Bounded {
                actual_end, body, ..
            }) => {
                {
                    let mut state = core.state.lock().unwrap_or_else(PoisonError::into_inner);
                    update_in_flight_frontier(
                        &mut state,
                        (target_start, flight),
                        target_start,
                        Some(actual_end),
                    );
                }
                let drain = drain_response_into_cache(
                    &core,
                    target_start,
                    Some(actual_end + 1),
                    (target_start, flight),
                    body,
                    None,
                    target_start == 0,
                    budget,
                );
                match drain.err {
                    None => Ok(drain.end_offset > target_start),
                    Some(err) => Err((err, drain.end_offset > target_start)),
                }
            }
            Ok(OpenedResponse::Unbounded {
                range_supported, ..
            }) => {
                let mut state = core.state.lock().unwrap_or_else(PoisonError::into_inner);
                state
                    .in_flight
                    .retain(|f| f.start != target_start || f.flight != flight);
                core.condvar.notify_all();
                if !flight.current(state.seek_gen) {
                    continue;
                }
                state.bounded_supported = Some(false);
                state.range_supported = Some(range_supported);
                return;
            }
            Ok(OpenedResponse::Eof(total)) => {
                if let Some(mut state) = core.state_for(flight) {
                    state.total_size = Some(total);
                    state.confirmed_eof_at = Some(total);
                }
                Ok(false)
            }
            Err(err) => Err((err, false)),
        };

        let sleep_dur = {
            let mut state = core.state.lock().unwrap_or_else(PoisonError::into_inner);
            state
                .in_flight
                .retain(|f| f.start != target_start || f.flight != flight);
            if !flight.current(state.seek_gen) {
                core.condvar.notify_all();
                continue;
            }
            match outcome {
                Ok(_) => {
                    zero_progress_failures = 0;
                    state.failed_readahead = None;
                    active_chunk_size = (active_chunk_size * 2).min(core.spec.max_chunk_len());
                    core.condvar.notify_all();
                    None
                }
                Err((FetchFailure::Cancelled, _)) => {
                    core.condvar.notify_all();
                    None
                }
                Err((err @ FetchFailure::TerminalHttp(status), _)) => {
                    let active = !state.closed
                        && !core.is_cancelled()
                        && !core.has_local_backing.load(Ordering::Acquire);
                    if active {
                        state.record_terminal_error(target_start, err);
                        record_terminal_refusal(&core, status);
                    }
                    drop(state);
                    if active {
                        core.evict_warm_snapshot();
                    }
                    core.condvar.notify_all();
                    return;
                }
                Err((FetchFailure::Io(_), made_progress)) => {
                    if made_progress {
                        zero_progress_failures = 0;
                        core.condvar.notify_all();
                        Some(Duration::from_millis(25))
                    } else {
                        zero_progress_failures += 1;
                        if zero_progress_failures > READAHEAD_MAX_ZERO_PROGRESS_RETRIES {
                            state.failed_readahead = Some((target_start, generation));
                            core.condvar.notify_all();
                            None
                        } else {
                            core.condvar.notify_all();
                            Some(Duration::from_millis(100 << (zero_progress_failures - 1)))
                        }
                    }
                }
            }
        };
        if let Some(delay) = sleep_dur
            && !core.wait_cancellable(delay)
        {
            return;
        }
    }
}

/// Seekable HTTP(S) range stream bound to libmpv `okpyt://` callbacks.
pub struct YoutubeStream {
    core: Arc<StreamCore>,
    offset: u64,
    streak: u32,
}

impl YoutubeStream {
    /// Claim a registered one-shot handoff URI and attach to its pre-warm state.
    pub fn open(uri: &str) -> Option<Self> {
        if !uri.starts_with(PREFIX) {
            return None;
        }
        let handoff = PENDING_HANDOFFS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(uri)?;
        if handoff.created.elapsed() >= HANDOFF_LIFETIME {
            handoff.core.cancelled.store(true, Ordering::Release);
            handoff.core.condvar.notify_all();
            return None;
        }
        let core = handoff.core;

        let mut state = core.state.lock().unwrap_or_else(PoisonError::into_inner);
        if core.is_cancelled() || state.closed {
            return None;
        }
        if !state.prewarm_headers_done {
            let deadline = Instant::now() + OPEN_PREWARM_WAIT;
            while !state.prewarm_headers_done && !core.is_cancelled() && !state.closed {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    break;
                }
                let (guard, _) = core
                    .condvar
                    .wait_timeout(state, rem)
                    .unwrap_or_else(PoisonError::into_inner);
                state = guard;
            }
        }
        if core.is_cancelled() || state.closed || state.terminal_error.is_some() {
            return None;
        }
        drop(state);

        Some(Self {
            core,
            offset: 0,
            streak: 0,
        })
    }

    /// Lock-free handle allowing `cancel_fn` to abort blocking I/O immediately.
    #[must_use]
    pub fn cancel_handle(&self) -> CancelHandle {
        CancelHandle {
            cancelled: Arc::clone(&self.core.cancelled),
            condvar: Arc::clone(&self.core.condvar),
        }
    }

    /// Shared atomic byte size (`-1` while unknown, non-negative once known).
    #[must_use]
    pub fn atomic_size_handle(&self) -> Arc<AtomicI64> {
        Arc::clone(&self.core.atomic_size)
    }

    /// Known total byte size, or `None` if not yet discovered.
    #[must_use]
    pub fn size(&self) -> Option<u64> {
        let raw = self.core.atomic_size.load(Ordering::Acquire);
        (raw >= 0).then_some(raw as u64)
    }

    /// Update logical stream cursor for the next `read_into`.
    pub fn seek_to(&mut self, offset: u64) -> bool {
        if self.core.is_cancelled() {
            return false;
        }
        if let Some(total) = self.size()
            && offset > total
        {
            return false;
        }
        if offset == self.offset {
            return true;
        }
        let mut state = self
            .core
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if state.closed {
            return false;
        }
        if self.core.has_local_backing.load(Ordering::Acquire) {
            self.offset = offset;
            state.last_read_offset = offset;
            return true;
        }
        if state.range_supported == Some(false) && offset > 0 && offset != self.offset {
            return false;
        }
        self.offset = offset;
        state.last_read_offset = offset;
        if offset > 0
            && (state.find_block_index(offset).is_none() || offset >= WARM_HEAD_MAX_BYTES as u64)
        {
            state.last_seek_offset = offset;
        }
        if state.find_block_index(offset).is_some() {
            return true;
        }
        let in_flight = state.in_flight.iter().any(|f| {
            f.flight.current(state.seek_gen)
                && offset >= f.start
                && offset <= f.requested_end
                && offset <= f.frontier.saturating_add(FG_JOIN_WINDOW)
        });
        if !in_flight {
            self.streak = 0;
            state.seek_gen = state.seek_gen.wrapping_add(1);
            state.fg_exhausted = None;
            state.failed_readahead = None;
            // Clear cursor until foreground claims this seek target so readahead
            // prefetches *behind* the seek rather than racing on the seek offset.
            state.readahead_cursor = None;
            self.core.condvar.notify_all();
        }
        true
    }

    /// Read up to `out.len()` bytes starting at the current cursor, waking
    /// immediately at TTFB on network slices and returning `Ok(0)` only on true EOF.
    pub fn read_into(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.core.is_cancelled() {
            return Err(FetchFailure::Cancelled.into_io_error());
        }
        if out.is_empty() {
            return Ok(0);
        }

        loop {
            if self.core.is_cancelled() {
                return Err(FetchFailure::Cancelled.into_io_error());
            }
            if self.core.has_local_backing.load(Ordering::Acquire) {
                let is_closed = self
                    .core
                    .state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .closed;
                if is_closed {
                    return Err(FetchFailure::Cancelled.into_io_error());
                }
                let read_res = {
                    let mut guard = self
                        .core
                        .local_backing
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    guard.as_mut().map(|backing| {
                        if self.offset >= backing.expected_len {
                            Ok(0)
                        } else {
                            let remaining = (backing.expected_len - self.offset) as usize;
                            let want = out.len().min(remaining);
                            read_backing_slice(&mut backing.file, self.offset, &mut out[..want])
                                .and_then(|n| {
                                    if n == 0 && self.offset < backing.expected_len {
                                        Err(io::Error::new(
                                            io::ErrorKind::UnexpectedEof,
                                            "local backing file ended before expected length",
                                        ))
                                    } else {
                                        Ok(n)
                                    }
                                })
                        }
                    })
                };
                if let Some(res) = read_res {
                    let n = res?;
                    self.offset += n as u64;
                    let mut state = self
                        .core
                        .state
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    state.last_read_offset = self.offset;
                    return Ok(n);
                }
            }
            let mut state = self
                .core
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if state.closed {
                return Err(FetchFailure::Cancelled.into_io_error());
            }
            state.last_read_offset = self.offset;

            if let Some(total) = state.total_size
                && self.offset >= total
            {
                return Ok(0);
            }
            if state.confirmed_eof_at.is_some_and(|eof| self.offset >= eof) {
                return Ok(0);
            }

            // 1. RAM cache hit.
            let n = state.copy_from_cache(self.offset, out);
            if n > 0 {
                self.offset += n as u64;
                state.last_read_offset = self.offset;
                self.streak = self.streak.saturating_add(1);
                if state.bounded_supported == Some(true) && state.terminal_error.is_none() {
                    state.readahead_cursor = Some(self.offset);
                    self.ensure_readahead_locked(&mut state);
                }
                return Ok(n);
            }

            // 2. Terminal error (only 403/410/415/429 or blocked redirect).
            // Drain an already-open earlier 206 prewarm/foreground chunk cleanly
            // without mid-frame truncation, while never issuing new HTTP requests.
            if let Some((failed_offset, err)) = state.terminal_error.clone() {
                if self.offset < failed_offset
                    && state.in_flight.iter().any(|flight| {
                        !matches!(flight.flight, Flight::Readahead(_))
                            && flight.flight.current(state.seek_gen)
                            && self.offset >= flight.start
                            && self.offset <= flight.requested_end
                    })
                {
                    let (guard, _) = self
                        .core
                        .condvar
                        .wait_timeout(state, WAIT_SLICE)
                        .unwrap_or_else(PoisonError::into_inner);
                    drop(guard);
                    continue;
                }
                return Err(err.into_io_error());
            }

            // 3. Foreground worker exhausted all transient retries at this offset.
            if let Some((err_gen, off, err)) = &state.fg_exhausted
                && *err_gen == state.seek_gen
                && *off == self.offset
            {
                let err = err.clone();
                state.fg_exhausted = None;
                return Err(err.into_io_error());
            }

            // 4. Wait on matching-generation active in-flight chunk near its frontier.
            let waiting_relevant = state.in_flight.iter().any(|f| {
                f.flight.current(state.seek_gen)
                    && self.offset >= f.start
                    && self.offset <= f.requested_end
                    && self.offset <= f.frontier.saturating_add(FG_JOIN_WINDOW)
            });
            if waiting_relevant {
                let (guard, _) = self
                    .core
                    .condvar
                    .wait_timeout(state, WAIT_SLICE)
                    .unwrap_or_else(PoisonError::into_inner);
                drop(guard);
                continue;
            }

            // 5. Spawn non-blocking foreground worker for [self.offset .. requested_end].
            let fg_start = self.offset;
            let chunk_len = self.next_foreground_chunk_len();
            let requested_end = match state.total_size {
                Some(total) if fg_start >= total => return Ok(0),
                Some(total) => total.saturating_sub(1).min(fg_start + chunk_len - 1),
                None => fg_start + chunk_len - 1,
            };
            let fg_gen = state.seek_gen;
            state.in_flight.push(InFlightChunk {
                start: fg_start,
                requested_end,
                frontier: fg_start,
                flight: Flight::Foreground(fg_gen),
            });
            // Let the missing range use the idle connection first. The cache
            // hit path resumes readahead as soon as we consume the first bytes.
            state.readahead_cursor = None;
            drop(state);

            let fg_core = Arc::clone(&self.core);
            if thread::Builder::new()
                .name("okpyt-fg".to_owned())
                .spawn(move || run_foreground_fetch(fg_core, fg_start, requested_end, fg_gen))
                .is_err()
            {
                let mut state = self
                    .core
                    .state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                state
                    .in_flight
                    .retain(|f| f.start != fg_start || f.flight != Flight::Foreground(fg_gen));
                return Err(io::Error::other("failed to spawn foreground fetch"));
            }
            // Recheck the predicate before sleeping. A hot connection can
            // deliver and notify before this thread reacquires the lock.
        }
    }

    fn next_foreground_chunk_len(&self) -> u64 {
        if self.core.spec.is_audio {
            if self.streak == 0 {
                AUDIO_INITIAL_CHUNK
            } else {
                AUDIO_MAX_CHUNK
            }
        } else {
            match self.streak {
                0 => VIDEO_SEEK_CHUNK,
                1 => VIDEO_MID_CHUNK,
                _ => VIDEO_MAX_CHUNK,
            }
        }
    }

    fn ensure_readahead_locked(&self, state: &mut StreamState) {
        if self.core.has_local_backing.load(Ordering::Acquire)
            || state.readahead_spawned
            || state.closed
            || state.bounded_supported != Some(true)
            || state.total_size.is_none()
            || state.terminal_error.is_some()
        {
            self.core.condvar.notify_all();
            return;
        }
        state.readahead_spawned = true;
        let ra_core = Arc::clone(&self.core);
        let _ = thread::Builder::new()
            .name("okpyt-readahead".to_owned())
            .spawn(move || run_readahead(ra_core));
        self.core.condvar.notify_all();
    }
}

impl Drop for YoutubeStream {
    fn drop(&mut self) {
        if !self.core.warm_fraction_snapshotted.load(Ordering::Acquire) {
            self.core.save_warm_snapshot(Some(self.offset), None, true);
        }
        self.core.has_local_backing.store(false, Ordering::Release);
        *self
            .core
            .local_backing
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        self.core.cancelled.store(true, Ordering::Release);
        {
            let mut state = self
                .core
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            state.closed = true;
        }
        self.core.condvar.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;

    static WARM_TEST: Mutex<()> = Mutex::new(());

    #[test]
    fn content_range_requires_a_representable_end_and_a_consistent_total() {
        assert!(parse_content_range("bytes 0-18446744073709551615/*").is_none());
        assert!(parse_content_range("bytes 10-20/20").is_none());
        assert_eq!(
            parse_content_range("bytes 10-20/21"),
            Some((10, 20, Some(21)))
        );
        assert_eq!(parse_content_range("bytes 10-20/*"), Some((10, 20, None)));
    }

    #[test]
    fn warm_reopen_preserves_seek_bytes_beyond_a_disconnected_demuxer_probe() {
        let block = |base, byte| CacheBlock {
            base,
            data: vec![byte; 64],
            pinned: false,
            last_used: 0,
        };
        let anchor = 8 * 1024 * 1024;
        let blocks = [
            block(anchor - 4096, 1),
            block(anchor, 3),
            block(anchor - 64, 2),
        ];
        let start = warm_window_start(&blocks, anchor).unwrap();
        let mut saved = Vec::new();
        save_warm_region(&blocks, None, &mut saved, start, 128);
        assert!(warm_contains(&saved, anchor));
        assert_eq!(saved[0].base, anchor - 64);
        assert_eq!(saved[0].data, [vec![2; 64], vec![3; 64]].concat());
        assert!(!warm_contains(&saved, anchor - 4096));
    }

    fn make_payload(len: usize) -> Vec<u8> {
        let mut out: Vec<u8> = (0..len).map(|i| ((i * 31 + 7) % 251) as u8).collect();
        const MP4_HEAD: &[u8; 16] = b"\x00\x00\x00\x10ftypisom\x00\x00\x00\x00";
        let n = out.len().min(MP4_HEAD.len());
        out[..n].copy_from_slice(&MP4_HEAD[..n]);
        out
    }

    fn read_all(stream: &mut YoutubeStream) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut buf = [0u8; 32 * 1024];
        loop {
            let n = stream.read_into(&mut buf)?;
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        Ok(out)
    }

    fn test_spec(url: String, is_audio: bool, private: bool) -> StreamSpec {
        StreamSpec {
            url,
            user_agent: Some("OKP-Test".into()),
            referrer: None,
            content_length: None,
            is_audio,
            private,
            ext_hint: Some(if is_audio { "m4a" } else { "mp4" }.into()),
            cache_scope: None,
            resume_fraction: None,
            allow_test_loopback: true,
        }
    }

    type RangeServer = (
        String,
        Arc<AtomicUsize>,
        Arc<AtomicUsize>,
        Arc<Mutex<Vec<(u64, Option<u64>)>>>,
        Arc<AtomicBool>,
    );

    fn spawn_range_server(
        payload: Arc<Vec<u8>>,
        honor_end: bool,
        status_override: Arc<AtomicUsize>,
        drop_once_at: Option<u64>,
    ) -> RangeServer {
        spawn_range_server_with_hook(payload, honor_end, status_override, drop_once_at, |_| None)
    }

    fn spawn_range_server_with_hook(
        payload: Arc<Vec<u8>>,
        honor_end: bool,
        status_override: Arc<AtomicUsize>,
        drop_once_at: Option<u64>,
        before_response: impl Fn(u64) -> Option<&'static str> + Send + Sync + 'static,
    ) -> RangeServer {
        let before_response = Arc::new(before_response);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let accepts = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(AtomicUsize::new(0));
        let seen_ranges = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let dropped = Arc::new(AtomicBool::new(false));

        let accepts_w = Arc::clone(&accepts);
        let requests_w = Arc::clone(&requests);
        let ranges_w = Arc::clone(&seen_ranges);
        let stop_w = Arc::clone(&stop);
        let status_w = Arc::clone(&status_override);

        thread::spawn(move || {
            while !stop_w.load(Ordering::Acquire) {
                let Ok((mut conn, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                };
                accepts_w.fetch_add(1, Ordering::AcqRel);
                // Only the listener is polled. Darwin inherits O_NONBLOCK on accept.
                conn.set_nonblocking(false).unwrap();
                conn.set_write_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                // Leave idle keep-alives available while a test thread is descheduled.
                conn.set_read_timeout(Some(Duration::from_secs(60)))
                    .unwrap();
                let payload_c = Arc::clone(&payload);
                let reqs_c = Arc::clone(&requests_w);
                let ranges_c = Arc::clone(&ranges_w);
                let stop_c = Arc::clone(&stop_w);
                let status_c = Arc::clone(&status_w);
                let dropped_c = Arc::clone(&dropped);
                let before_response = Arc::clone(&before_response);

                thread::spawn(move || {
                    let mut reader = BufReader::new(conn.try_clone().unwrap());
                    while !stop_c.load(Ordering::Acquire) {
                        let mut first_line = String::new();
                        match reader.read_line(&mut first_line) {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {}
                        }
                        let mut range_header = None;
                        let mut close_conn = false;
                        loop {
                            let mut line = String::new();
                            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                                break;
                            }
                            let trimmed = line.trim();
                            if trimmed.is_empty() {
                                break;
                            }
                            if let Some((name, value)) = trimmed.split_once(':') {
                                if name.trim().eq_ignore_ascii_case("Range") {
                                    range_header =
                                        value.trim().strip_prefix("bytes=").map(str::to_owned);
                                } else if name.trim().eq_ignore_ascii_case("Connection")
                                    && value.trim().eq_ignore_ascii_case("close")
                                {
                                    close_conn = true;
                                }
                            }
                        }
                        reqs_c.fetch_add(1, Ordering::AcqRel);
                        let forced = status_c.load(Ordering::Acquire);
                        if forced != 0 {
                            let _ = write!(
                                conn,
                                "HTTP/1.1 {forced} Status\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            );
                            break;
                        }
                        let (start, req_end) = range_header
                            .as_deref()
                            .and_then(|v| v.split_once('-'))
                            .map(|(s, e)| (s.parse::<u64>().unwrap(), e.parse::<u64>().ok()))
                            .unwrap_or((0, None));
                        ranges_c.lock().unwrap().push((start, req_end));
                        if let Some(response) = before_response(start) {
                            let _ = conn.write_all(response.as_bytes());
                            break;
                        }

                        let total = payload_c.len() as u64;
                        if start >= total {
                            let _ = write!(
                                conn,
                                "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total}\r\nContent-Length: 0\r\n\r\n"
                            );
                            if close_conn {
                                break;
                            }
                            continue;
                        }
                        let end = if honor_end {
                            req_end.unwrap_or(total - 1).min(total - 1)
                        } else {
                            total - 1
                        };
                        let body = &payload_c[start as usize..=end as usize];
                        let header = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{total}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\n\r\n",
                            body.len()
                        );
                        if conn.write_all(header.as_bytes()).is_err() {
                            break;
                        }
                        if drop_once_at.is_some_and(|off| start == off)
                            && !dropped_c.swap(true, Ordering::AcqRel)
                        {
                            let split = body.len().min(4096);
                            let _ = conn.write_all(&body[..split]);
                            break;
                        }
                        if conn.write_all(body).is_err() {
                            break;
                        }
                        if close_conn {
                            break;
                        }
                    }
                });
            }
        });

        (
            format!("http://{addr}/video.mp4"),
            accepts,
            requests,
            seen_ranges,
            stop,
        )
    }

    #[test]
    fn seek_prioritizes_the_missing_range_and_then_resumes_readahead() {
        use std::sync::mpsc;

        let target = 1024 * 1024;
        let next = target + VIDEO_SEEK_CHUNK;
        let payload = Arc::new(make_payload(next as usize + 16384));
        let (started, waiting) = mpsc::channel();
        let (release, held) = mpsc::channel();
        let held = Mutex::new(held);
        let (ahead, requested) = mpsc::channel();
        let (url, _, _, _, stop) = spawn_range_server_with_hook(
            Arc::clone(&payload),
            true,
            Arc::new(AtomicUsize::new(0)),
            None,
            move |start| {
                if start == target {
                    let _ = started.send(());
                    let _ = held.lock().unwrap().recv_timeout(Duration::from_secs(5));
                } else if start == next {
                    let _ = ahead.send(());
                }
                None
            },
        );
        let mut spec = test_spec(url, false, true);
        spec.content_length = Some(payload.len() as u64);
        let mut stream = YoutubeStream::open(&register_handoff(spec)).unwrap();
        // Start with a validated, idle HTTP connection and no speculative
        // reads at the old position.
        {
            let core = &stream.core;
            let (state, _) = core
                .condvar
                .wait_timeout_while(core.state.lock().unwrap(), Duration::from_secs(3), |s| {
                    !s.in_flight.is_empty()
                })
                .unwrap();
            assert!(state.in_flight.is_empty() && state.header_validated);
        }
        assert!(stream.seek_to(target));
        let reader = thread::spawn(move || {
            let mut bytes = [0; 4096];
            read_exact_or_eof_stream(&mut stream, &mut bytes).unwrap();
            (bytes, stream)
        });
        waiting.recv_timeout(Duration::from_secs(3)).unwrap();
        let premature = requested.recv_timeout(Duration::from_millis(250)).is_ok();
        release.send(()).unwrap();
        let (bytes, _stream) = reader.join().unwrap();
        let resumed = premature || requested.recv_timeout(Duration::from_secs(3)).is_ok();
        stop.store(true, Ordering::Release);
        assert_eq!(bytes, payload[target as usize..][..bytes.len()]);
        assert!(!premature, "speculative range raced the missing seek bytes");
        assert!(resumed, "readahead did not resume after the first read");
    }

    #[test]
    fn seek_back_reads_before_obsolete_generation_zero_readahead_replies() {
        use std::sync::mpsc;

        let payload = Arc::new(make_payload(3 * 1024 * 1024));
        let target = VIDEO_INITIAL_CHUNK;
        let (started, waiting) = mpsc::channel();
        let (release, held) = mpsc::channel();
        let held = Mutex::new(Some(held));
        let (url, _, _, ranges, stop) = spawn_range_server_with_hook(
            Arc::clone(&payload),
            true,
            Arc::new(AtomicUsize::new(0)),
            None,
            move |start| {
                if start == target {
                    // Take the receiver out of the lock before blocking so a
                    // new request for exactly the same range can run freely.
                    let first = held.lock().unwrap().take();
                    if let Some(first) = first {
                        let _ = started.send(());
                        let _ = first.recv_timeout(Duration::from_secs(10));
                    }
                }
                None
            },
        );
        let mut spec = test_spec(url, false, true);
        spec.content_length = Some(payload.len() as u64);
        let mut stream = YoutubeStream::open(&register_handoff(spec)).unwrap();
        let mut buf = [0; 4096];
        let read = |stream: &mut YoutubeStream, buf: &mut [u8]| {
            assert_eq!(read_exact_or_eof_stream(stream, buf).unwrap(), buf.len());
        };
        read(&mut stream, &mut buf);
        assert_eq!(buf, payload[..buf.len()]);
        waiting.recv_timeout(Duration::from_secs(3)).unwrap();

        // Jump beyond the held range, then return to its first missing byte.
        let far = payload.len() - buf.len();
        assert!(stream.seek_to(far as u64));
        read(&mut stream, &mut buf);
        assert_eq!(buf, payload[far..]);
        assert!(stream.seek_to(target));
        let cancel = stream.cancel_handle();
        let (finished, result) = mpsc::channel();
        let worker = thread::spawn(move || {
            let n = read_exact_or_eof_stream(&mut stream, &mut buf);
            let _ = finished.send((n, buf));
        });
        let fresh = result.recv_timeout(Duration::from_secs(3));
        cancel.cancel();
        let _ = release.send(());
        stop.store(true, Ordering::Release);
        worker.join().unwrap();
        let (n, bytes) = fresh.expect("seek waited for a superseded range request");
        assert_eq!(n.unwrap(), bytes.len());
        let start = target as usize;
        assert_eq!(bytes, payload[start..start + bytes.len()]);
        let seen = ranges.lock().unwrap();
        assert_eq!(seen.iter().filter(|(s, _)| *s == target).count(), 2);
    }

    #[test]
    fn late_http_failures_after_seek_do_not_poison_the_new_range() {
        use std::sync::mpsc;

        let payload = Arc::new(make_payload(3 * 1024 * 1024));
        for foreground in [false, true] {
            for response in [
                "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                "HTTP/1.1 200 OK\r\nContent-Length: 1\r\nConnection: close\r\n\r\nx",
            ] {
                // In the foreground case a truncated reply delivers 4096 bytes
                // to the player. Hold the retry while the reader seeks away.
                let tail = payload.len() as u64 - 128 * 1024;
                let blocked = if foreground {
                    tail + 4096
                } else {
                    VIDEO_INITIAL_CHUNK
                };
                let (started, waiting) = mpsc::channel();
                let (release, held) = mpsc::channel();
                let held = Mutex::new(Some(held));
                let (url, _, _, _, stop) = spawn_range_server_with_hook(
                    Arc::clone(&payload),
                    true,
                    Arc::new(AtomicUsize::new(0)),
                    foreground.then_some(tail),
                    move |offset| {
                        if offset == blocked {
                            let first = held.lock().unwrap().take();
                            if let Some(first) = first {
                                let _ = started.send(());
                                let _ = first.recv();
                                return Some(response);
                            }
                        }
                        None
                    },
                );
                let mut spec = test_spec(url, false, true);
                spec.content_length = Some(payload.len() as u64);
                let mut stream = YoutubeStream::open(&register_handoff(spec)).unwrap();
                if foreground {
                    assert!(stream.seek_to(tail));
                }
                let mut bytes = [0; 4096];
                assert_eq!(
                    read_exact_or_eof_stream(&mut stream, &mut bytes).unwrap(),
                    bytes.len()
                );
                waiting.recv_timeout(Duration::from_secs(3)).unwrap();
                let fresh = if foreground {
                    VIDEO_INITIAL_CHUNK
                } else {
                    tail
                };
                assert!(stream.seek_to(fresh));
                release.send(()).unwrap();

                // Observe completion of the superseded request before asking
                // for any new bytes. No scheduling or sleep assumptions.
                let core = &stream.core;
                let (state, wait) = core
                    .condvar
                    .wait_timeout_while(
                        core.state.lock().unwrap(),
                        Duration::from_secs(3),
                        |state| {
                            state
                                .in_flight
                                .iter()
                                .any(|f| !f.flight.current(state.seek_gen))
                        },
                    )
                    .unwrap();
                drop(state);
                let size = stream.size();
                let can_seek = stream.seek_to(fresh + 1);
                let read = read_exact_or_eof_stream(&mut stream, &mut bytes);
                stop.store(true, Ordering::Release);
                assert!(!wait.timed_out());
                assert_eq!(size, Some(payload.len() as u64));
                assert!(can_seek);
                assert_eq!(read.unwrap(), bytes.len());
                let start = fresh as usize + 1;
                assert_eq!(bytes, payload[start..start + bytes.len()]);
            }
        }
    }

    #[test]
    fn private_ranges_reuse_connections_only_within_one_handoff() {
        let payload = Arc::new(make_payload(8192));
        let (url, accepts, requests, _, stop) = spawn_range_server(
            Arc::clone(&payload),
            true,
            Arc::new(AtomicUsize::new(0)),
            None,
        );

        // Keep all three streams alive so dropping a pool cannot mask sharing.
        let mut streams = Vec::new();
        for private in [true, true, false] {
            let mut spec = test_spec(url.clone(), false, private);
            spec.content_length = Some(payload.len() as u64);
            let stream = YoutubeStream::open(&register_handoff(spec)).expect("open");
            let core = &stream.core;
            // Wait until prewarm has drained the body and returned its socket.
            // No reader is running, so there is no concurrent readahead.
            let (state, _) = core
                .condvar
                .wait_timeout_while(core.state.lock().unwrap(), Duration::from_secs(30), |s| {
                    !s.in_flight.is_empty()
                })
                .unwrap();
            assert!(state.in_flight.is_empty(), "prewarm did not finish");
            drop(state);
            let expected = streams.len() + 1;
            assert_eq!(
                accepts.load(Ordering::Acquire),
                expected,
                "shared socket across handoffs"
            );

            // Bypass cached bytes to force a second HTTP range on this handoff.
            let Ok(OpenedResponse::Bounded { mut body, .. }) =
                open_range_request(core, 4096, 8191, false, Flight::Prewarm)
            else {
                panic!("expected bounded range");
            };
            let mut bytes = Vec::new();
            body.read_to_end(&mut bytes).unwrap();
            assert_eq!(bytes, payload[4096..]);
            assert_eq!(requests.load(Ordering::Acquire), 2 * expected);
            assert_eq!(
                accepts.load(Ordering::Acquire),
                expected,
                "lost keep-alive within a handoff"
            );
            streams.push(stream);
        }
        stop.store(true, Ordering::Release);
    }

    #[test]
    fn public_probe_and_playback_share_one_connection_only_for_vod() {
        use crate::youtube_access::{StreamCheck, probe_public_vod_for_open};

        for (duration, expected_accepts) in [(Some(12.0), 1), (None, 2)] {
            let payload = Arc::new(make_payload(8192));
            let (url, accepts, requests, ranges, stop) = spawn_range_server(
                Arc::clone(&payload),
                true,
                Arc::new(AtomicUsize::new(0)),
                None,
            );
            let mut item = crate::url_resolver::parse_yt_dlp_json(
                r#"{"url":"https://r1.googlevideo.com/videoplayback","vcodec":"avc1","acodec":"mp4a"}"#,
                "https://www.youtube.com/watch?v=fixture0001",
            ).unwrap();
            item.media_url = url.clone();
            item.duration = duration;
            assert_eq!(probe_public_vod_for_open(&item), StreamCheck::Served);
            let mut spec = test_spec(url, false, false);
            spec.content_length = Some(payload.len() as u64);
            let mut stream = YoutubeStream::open(&register_handoff(spec)).expect("open");
            assert_eq!(read_all(&mut stream).unwrap(), *payload);
            stop.store(true, Ordering::Release);
            assert_eq!(requests.load(Ordering::Acquire), 2);
            assert_eq!(*ranges.lock().unwrap(), [(0, Some(1023)), (0, Some(8191))]);
            assert_eq!(accepts.load(Ordering::Acquire), expected_accepts);
        }
    }

    #[test]
    fn bounded_ranges_reuse_keep_alive_and_pin_head_across_seeks() {
        let payload = Arc::new(make_payload(3 * 1024 * 1024));
        let status = Arc::new(AtomicUsize::new(0));
        let (url, accepts, requests, seen_ranges, stop) =
            spawn_range_server(Arc::clone(&payload), true, status, None);

        let mut spec = test_spec(url, false, true);
        spec.content_length = Some(payload.len() as u64);
        let uri = register_handoff(spec);
        let mut stream = YoutubeStream::open(&uri).expect("open");
        assert_eq!(stream.size(), Some(payload.len() as u64));

        let mut buf = [0u8; 4096];
        assert_eq!(
            read_exact_or_eof_stream(&mut stream, &mut buf).unwrap(),
            4096
        );
        assert_eq!(&buf[..], &payload[..4096]);

        assert!(stream.seek_to(2 * 1024 * 1024));
        assert_eq!(
            read_exact_or_eof_stream(&mut stream, &mut buf).unwrap(),
            4096
        );
        assert_eq!(&buf[..], &payload[2 * 1024 * 1024..2 * 1024 * 1024 + 4096]);

        let reqs_before_head_seek = requests.load(Ordering::Acquire);
        assert!(stream.seek_to(0));
        assert_eq!(
            read_exact_or_eof_stream(&mut stream, &mut buf).unwrap(),
            4096
        );
        assert_eq!(&buf[..], &payload[..4096]);
        thread::sleep(Duration::from_millis(30));
        let ranges_snapshot = seen_ranges.lock().unwrap().clone();
        assert_eq!(
            ranges_snapshot.iter().filter(|(s, _)| *s == 0).count(),
            1,
            "head block must stay pinned in RAM across seeks: seen={ranges_snapshot:?}"
        );
        assert!(reqs_before_head_seek >= 2);
        assert!(
            accepts.load(Ordering::Acquire) <= 3,
            "expected persistent socket reuse, got {} accepts",
            accepts.load(Ordering::Acquire)
        );
        assert!(
            seen_ranges
                .lock()
                .unwrap()
                .iter()
                .all(|(_, end)| end.is_some()),
            "all Range requests must be bounded"
        );

        assert!(stream.seek_to(0));
        let full = read_all(&mut stream).unwrap();
        assert_eq!(full, *payload);
        stop.store(true, Ordering::Release);
    }

    #[test]
    fn warm_cache_hits_by_scope_saves_recent_seek_and_stays_isolated() {
        let _guard = WARM_TEST.lock().unwrap_or_else(PoisonError::into_inner);
        WARM_CACHE.lock().unwrap().clear();
        let payload = Arc::new(make_payload(600 * 1024));
        let status = Arc::new(AtomicUsize::new(0));
        let (url, _, requests, _, stop) =
            spawn_range_server(Arc::clone(&payload), true, status, None);

        // 1. Public scoped open reads full stream and seeks near end before Drop.
        let mut s1_spec = test_spec(url.clone(), false, false);
        s1_spec.content_length = Some(payload.len() as u64);
        s1_spec.cache_scope = Some("scope-a".into());
        let uri1 = register_handoff(s1_spec);
        let mut s1 = YoutubeStream::open(&uri1).unwrap();
        let full1 = read_all(&mut s1).unwrap();
        assert_eq!(full1, *payload);
        assert!(s1.seek_to(512 * 1024));
        let mut b = [0u8; 4096];
        assert_eq!(read_exact_or_eof_stream(&mut s1, &mut b).unwrap(), 4096);
        drop(s1);
        assert_eq!(WARM_CACHE.lock().unwrap().len(), 1);

        // 2. Private open bypasses cache and never writes to WARM_CACHE.
        let reqs_priv = requests.load(Ordering::Acquire);
        let mut priv_spec = test_spec(url.clone(), false, true);
        priv_spec.content_length = Some(payload.len() as u64);
        priv_spec.cache_scope = Some("scope-a".into());
        let mut s_priv = YoutubeStream::open(&register_handoff(priv_spec)).unwrap();
        assert_eq!(read_all(&mut s_priv).unwrap(), *payload);
        assert!(requests.load(Ordering::Acquire) > reqs_priv);
        drop(s_priv);

        // 3. Different cache_scope ("scope-b") must NOT share scope-a's cached bytes.
        let reqs_other_scope = requests.load(Ordering::Acquire);
        let mut other_spec = test_spec(url.clone(), false, false);
        other_spec.content_length = Some(payload.len() as u64);
        other_spec.cache_scope = Some("scope-b".into());
        let mut s_other = YoutubeStream::open(&register_handoff(other_spec)).unwrap();
        // Consume each cold stream to EOF before measuring the warm open on
        // this same URL. Its readahead then has no outstanding range to start.
        assert_eq!(read_all(&mut s_other).unwrap(), *payload);
        assert!(requests.load(Ordering::Acquire) > reqs_other_scope);
        drop(s_other);

        // 4. Same scope reopens head + saved seek block with ZERO network requests.
        let reqs_before_warm = requests.load(Ordering::Acquire);
        let mut warm_spec = test_spec(url.clone(), false, false);
        warm_spec.content_length = Some(payload.len() as u64);
        warm_spec.cache_scope = Some("scope-a".into());
        warm_spec.resume_fraction = Some(512.0 / 600.0);
        let mut s2 = YoutubeStream::open(&register_handoff(warm_spec)).unwrap();
        let mut head2 = vec![0u8; 512 * 1024];
        assert_eq!(
            read_exact_or_eof_stream(&mut s2, &mut head2).unwrap(),
            512 * 1024
        );
        assert_eq!(&head2[..], &payload[..512 * 1024]);
        assert!(s2.seek_to(512 * 1024));
        assert_eq!(read_exact_or_eof_stream(&mut s2, &mut b).unwrap(), 4096);
        assert_eq!(&b[..], &payload[512 * 1024..512 * 1024 + 4096]);
        assert_eq!(
            requests.load(Ordering::Acquire),
            reqs_before_warm,
            "warm snapshot must serve both head and recent seek range from RAM"
        );
        drop(s2);

        // 5. Fraction-based warm save via cancel_handoffs_with_position preserves mid-stream window even if stream reached EOF.
        let frac_payload = Arc::new(make_payload(6 * 1024 * 1024));
        let frac_status = Arc::new(AtomicUsize::new(0));
        let (frac_url, _, frac_reqs, _, frac_stop) =
            spawn_range_server(Arc::clone(&frac_payload), true, frac_status, None);
        let mut frac_spec1 = test_spec(frac_url.clone(), false, false);
        frac_spec1.content_length = Some(frac_payload.len() as u64);
        frac_spec1.cache_scope = Some("scope-frac".into());
        let frac_uri1 = register_handoff(frac_spec1);
        let mut s_frac1 = YoutubeStream::open(&frac_uri1).unwrap();
        let full_frac = read_all(&mut s_frac1).unwrap();
        assert_eq!(full_frac.len(), frac_payload.len());
        cancel_handoffs_with_position(&[frac_uri1], Some(0.6));
        drop(s_frac1);
        thread::sleep(Duration::from_millis(30));

        let reqs_frac_before = frac_reqs.load(Ordering::Acquire);
        let mut frac_spec2 = test_spec(frac_url, false, false);
        frac_spec2.content_length = Some(frac_payload.len() as u64);
        frac_spec2.cache_scope = Some("scope-frac".into());
        frac_spec2.resume_fraction = Some(0.6);
        let mut s_frac2 = YoutubeStream::open(&register_handoff(frac_spec2)).unwrap();
        let mid_off = ((frac_payload.len() as f64) * 0.6) as u64;
        assert!(s_frac2.seek_to(mid_off));
        assert_eq!(
            read_exact_or_eof_stream(&mut s_frac2, &mut b).unwrap(),
            4096
        );
        assert_eq!(
            &b[..],
            &frac_payload[mid_off as usize..mid_off as usize + 4096]
        );
        assert_eq!(
            frac_reqs.load(Ordering::Acquire),
            reqs_frac_before,
            "60% playback_fraction warm snapshot must serve mid-stream resume from RAM"
        );
        drop(s_frac2);
        frac_stop.store(true, Ordering::Release);

        // 6. Expired entry must miss cache and re-fetch cleanly.
        {
            let mut cache = WARM_CACHE.lock().unwrap();
            for entry in cache.entries.values_mut() {
                entry.expires_at = Instant::now() - Duration::from_secs(1);
            }
        }
        let reqs_before_exp = requests.load(Ordering::Acquire);
        let mut exp_spec = test_spec(url, false, false);
        exp_spec.content_length = Some(payload.len() as u64);
        exp_spec.cache_scope = Some("scope-a".into());
        let mut s_exp = YoutubeStream::open(&register_handoff(exp_spec)).unwrap();
        assert_eq!(read_exact_or_eof_stream(&mut s_exp, &mut b).unwrap(), 4096);
        assert!(requests.load(Ordering::Acquire) > reqs_before_exp);
        stop.store(true, Ordering::Release);
    }

    /// The requests a server may still see from `stream` after its local backing
    /// was committed: `counter` minus what it showed right after the commit.
    ///
    /// A worker picks its range under the state lock and sends the request after
    /// releasing it, so one picked just before the commit can arrive after it.
    /// Only those are allowed. A worker that picks another range has not noticed
    /// the local backing.
    struct AfterCommit<'a> {
        counter: &'a AtomicUsize,
        on_their_way: usize,
        seen: usize,
    }

    impl<'a> AfterCommit<'a> {
        fn start(stream: &YoutubeStream, counter: &'a AtomicUsize) -> Self {
            // In this order: a request that arrives in between is in both.
            let on_their_way = stream.core.state.lock().unwrap().in_flight.len();
            Self {
                counter,
                on_their_way,
                seen: counter.load(Ordering::Acquire),
            }
        }

        fn assert_no_new_request(&self, stream: &YoutubeStream) {
            let deadline = Instant::now() + Duration::from_secs(60);
            while !stream.core.state.lock().unwrap().in_flight.is_empty() {
                assert!(Instant::now() < deadline, "a range request never finished");
                thread::sleep(Duration::from_millis(2));
            }
            let late = self.counter.load(Ordering::Acquire) - self.seen;
            assert!(
                late <= self.on_their_way,
                "{late} requests after the commit, {} were on their way",
                self.on_their_way
            );
        }
    }

    fn read_exact_or_eof_stream(stream: &mut YoutubeStream, out: &mut [u8]) -> io::Result<usize> {
        let mut pos = 0;
        while pos < out.len() {
            let n = stream.read_into(&mut out[pos..])?;
            if n == 0 {
                break;
            }
            pos += n;
        }
        Ok(pos)
    }

    /// The stream gives nothing. That is known at once or, when the server answers later than
    /// `open` waits, at the first read.
    fn is_refused(uri: &str) -> bool {
        YoutubeStream::open(uri).is_none_or(|mut stream| {
            stream
                .read_into(&mut [0; 16])
                .is_err_and(|error| error.to_string() == "HTTP 403")
        })
    }

    #[test]
    fn unbounded_server_and_socket_drop_recover_cleanly_while_403_fails_fast() {
        let payload = Arc::new(make_payload(512 * 1024));
        let status = Arc::new(AtomicUsize::new(0));
        let (url, _, _, _, stop) = spawn_range_server(
            Arc::clone(&payload),
            false,
            Arc::clone(&status),
            Some(131072),
        );

        let uri = register_handoff(test_spec(url.clone(), true, true));
        let mut stream = YoutubeStream::open(&uri).unwrap();
        assert_eq!(stream.size(), Some(payload.len() as u64));

        // Unbounded HTTP 206 servers remain seekable even though bounded_supported is false.
        let got = read_all(&mut stream).unwrap();
        assert_eq!(got, *payload);
        assert!(stream.seek_to(131072));
        let tail = read_all(&mut stream).unwrap();
        assert_eq!(tail, payload[131072..]);
        drop(stream);

        status.store(403, Ordering::Release);
        let uri_403 = register_handoff(test_spec(url, true, true));
        assert!(is_refused(&uri_403));
        stop.store(true, Ordering::Release);
    }

    #[test]
    fn url_allowlist_and_redirect_validation_reject_non_googlevideo_hosts() {
        assert!(is_eligible_stream_url(
            "https://rr1---sn-abc.googlevideo.com/videoplayback?expire=123&itag=299"
        ));
        assert!(!is_eligible_stream_url(
            "http://rr1---sn-abc.googlevideo.com/videoplayback?itag=299"
        ));
        assert!(!is_eligible_stream_url(
            "https://manifest.googlevideo.com/api/manifest/hls_playlist/index.m3u8"
        ));
        assert!(!is_eligible_stream_url(
            "https://evil.example/.googlevideo.com/videoplayback?itag=299"
        ));
        assert!(!is_eligible_stream_url(
            "https://googlevideo.com.evil.example/videoplayback?itag=299"
        ));
        assert!(!is_eligible_stream_url(
            "https://user@rr1.googlevideo.com/videoplayback?itag=299"
        ));
        assert!(is_test_loopback_stream_url("http://127.0.0.1:8080/v.mp4"));
        assert!(!is_test_loopback_stream_url(
            "http://198.51.100.1:8080/v.mp4"
        ));

        // Redirect to disallowed domain must fail immediately without following.
        let target_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let target_addr = target_listener.local_addr().unwrap();
        let hit_disallowed = Arc::new(AtomicBool::new(false));
        let hit_w = Arc::clone(&hit_disallowed);
        thread::spawn(move || {
            let _ = target_listener.set_nonblocking(true);
            for _ in 0..20 {
                if target_listener.accept().is_ok() {
                    hit_w.store(true, Ordering::Release);
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
        });

        let redir_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let redir_addr = redir_listener.local_addr().unwrap();
        let answer_after = Arc::new(AtomicUsize::new(0));
        let answer_after_srv = Arc::clone(&answer_after);
        thread::spawn(move || {
            for _ in 0..8 {
                let Ok((mut conn, _)) = redir_listener.accept() else {
                    break;
                };
                thread::sleep(Duration::from_millis(
                    answer_after_srv.load(Ordering::Acquire) as u64,
                ));
                let mut r = BufReader::new(conn.try_clone().unwrap());
                let mut line = String::new();
                while r.read_line(&mut line).unwrap_or(0) > 0 && !line.trim().is_empty() {
                    line.clear();
                }
                // Redirect to evil external host
                let _ = write!(
                    conn,
                    "HTTP/1.1 302 Found\r\nLocation: https://evil.example/payload.mp4\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
            }
        });
        for delay in [Duration::ZERO, OPEN_PREWARM_WAIT * 2] {
            answer_after.store(delay.as_millis() as usize, Ordering::Release);
            let uri_bad =
                register_handoff(test_spec(format!("http://{redir_addr}/v.mp4"), false, true));
            assert!(is_refused(&uri_bad), "answered after {delay:?}");
        }
        let _ = target_addr;
        assert!(!hit_disallowed.load(Ordering::Acquire));
    }

    #[test]
    fn empty_and_truncated_206_bodies_recover_cleanly_without_false_eof() {
        let payload = Arc::new(make_payload(600 * 1024));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let attempt = Arc::new(AtomicUsize::new(0));
        let attempt_srv = Arc::clone(&attempt);
        let payload_srv = Arc::clone(&payload);

        thread::spawn(move || {
            for _ in 0..8 {
                let Ok((mut conn, _)) = listener.accept() else {
                    break;
                };
                let n = attempt_srv.fetch_add(1, Ordering::AcqRel);
                let payload_c = Arc::clone(&payload_srv);
                let mut reader = BufReader::new(conn.try_clone().unwrap());
                let mut range = None;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':')
                        && k.trim().eq_ignore_ascii_case("Range")
                    {
                        range = v.trim().strip_prefix("bytes=").map(str::to_owned);
                    }
                }
                let (start, end) = range
                    .as_deref()
                    .and_then(|v| v.split_once('-'))
                    .map(|(s, e)| (s.parse::<usize>().unwrap(), e.parse::<usize>().unwrap()))
                    .unwrap_or((0, payload_c.len() - 1));
                let end = end.min(payload_c.len() - 1);
                let total = payload_c.len();
                if n == 1 {
                    // Empty 0-byte 206 right after seek -> must retry, NOT return EOF!
                    let _ = write!(
                        conn,
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{total}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                } else if n == 2 {
                    // Truncated mid-chunk body -> must resume from start + 8192 cleanly!
                    let full_len = end - start + 1;
                    let _ = write!(
                        conn,
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{total}\r\nContent-Length: {full_len}\r\nConnection: close\r\n\r\n"
                    );
                    let _ = conn.write_all(&payload_c[start..start + 8192.min(full_len)]);
                } else {
                    let body = &payload_c[start..=end];
                    let _ = write!(
                        conn,
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = conn.write_all(body);
                }
            }
        });

        let mut spec = test_spec(format!("http://{addr}/v.mp4"), true, true);
        spec.content_length = Some(payload.len() as u64);
        let uri = register_handoff(spec);
        let mut s = YoutubeStream::open(&uri).unwrap();
        let all = read_all(&mut s).unwrap();
        assert_eq!(all, *payload);
        assert!(attempt.load(Ordering::Acquire) >= 3);
    }

    #[test]
    fn readahead_does_not_spin_while_paused_after_403_or_persistent_500() {
        let payload = Arc::new(make_payload(2 * 1024 * 1024));
        let status = Arc::new(AtomicUsize::new(0));
        let (url, _, requests, _, stop) =
            spawn_range_server(Arc::clone(&payload), true, Arc::clone(&status), None);

        // Prewarm head succeeds, then fail subsequent chunks with 500.
        let mut spec = test_spec(url.clone(), false, true);
        spec.content_length = Some(payload.len() as u64);
        let uri = register_handoff(spec);
        let mut stream = YoutubeStream::open(&uri).unwrap();
        let mut buf = [0u8; 4096];
        assert_eq!(
            read_exact_or_eof_stream(&mut stream, &mut buf).unwrap(),
            4096
        );
        status.store(500, Ordering::Release);
        // Trigger readahead and keep paused for 450ms: must cap retries instead of spinning!
        let reqs_start = requests.load(Ordering::Acquire);
        thread::sleep(Duration::from_millis(450));
        let reqs_500 = requests.load(Ordering::Acquire) - reqs_start;
        assert!(
            reqs_500 <= 5,
            "readahead must stop hammering 500 while paused, got {reqs_500} requests"
        );
        drop(stream);

        // 403 exits readahead immediately on first refusal.
        status.store(0, Ordering::Release);
        let mut spec2 = test_spec(url, false, true);
        spec2.content_length = Some(payload.len() as u64);
        let mut stream2 = YoutubeStream::open(&register_handoff(spec2)).unwrap();
        assert_eq!(
            read_exact_or_eof_stream(&mut stream2, &mut buf).unwrap(),
            4096
        );
        status.store(403, Ordering::Release);
        let reqs_start2 = requests.load(Ordering::Acquire);
        thread::sleep(Duration::from_millis(300));
        let reqs_403 = requests.load(Ordering::Acquire) - reqs_start2;
        assert!(
            reqs_403 <= 2,
            "readahead must stop immediately on HTTP 403, got {reqs_403} requests"
        );
        stop.store(true, Ordering::Release);
    }

    #[test]
    fn cancel_handoffs_unblocks_hung_open_and_hung_read_immediately() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_w = Arc::clone(&stop);
        thread::spawn(move || {
            let mut held = Vec::new();
            listener.set_nonblocking(true).unwrap();
            while !stop_w.load(Ordering::Acquire) {
                if let Ok((conn, _)) = listener.accept() {
                    // Hold socket open forever without sending headers/body.
                    held.push(conn);
                } else {
                    thread::sleep(Duration::from_millis(10));
                }
            }
        });

        // 1. cancel_handoffs ends a hung open before its own wait does. A busy machine can cancel
        // too late, or see it too late, now and then. An open that sleeps through the cancel is
        // never back before its wait is over. The cancel waits until the open has the handoff: one
        // that comes before it proves nothing.
        let mut attempts = Vec::new();
        let cancelled = (0..5).any(|_| {
            let uri = register_handoff(test_spec(format!("http://{addr}/hung.mp4"), false, true));
            let uri_c = uri.clone();
            let cancel = thread::spawn(move || {
                let waits = |uri: &String| PENDING_HANDOFFS.lock().unwrap().contains_key(uri);
                while waits(&uri_c) {
                    thread::sleep(Duration::from_millis(1));
                }
                thread::sleep(Duration::from_millis(40));
                cancel_handoffs(&[uri_c]);
            });
            let t0 = Instant::now();
            let refused = YoutubeStream::open(&uri).is_none();
            let elapsed = t0.elapsed();
            cancel.join().unwrap();
            attempts.push((refused, elapsed));
            refused && elapsed < OPEN_PREWARM_WAIT
        });
        assert!(cancelled, "(refused, took): {attempts:?}");

        // 2. Expired handoff cannot be claimed.
        let uri_exp = register_handoff(test_spec(format!("http://{addr}/exp.mp4"), false, true));
        {
            let mut pending = PENDING_HANDOFFS.lock().unwrap();
            if let Some(item) = pending.get_mut(&uri_exp) {
                item.created = Instant::now() - HANDOFF_LIFETIME - Duration::from_secs(1);
            }
        }
        assert!(YoutubeStream::open(&uri_exp).is_none());
        stop.store(true, Ordering::Release);
    }

    #[test]
    fn rejects_playlist_payloads_and_disallowed_content_types_before_mpv() {
        fn spawn_fixed_response(content_type: &'static str, body: Vec<u8>) -> String {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            thread::spawn(move || {
                for _ in 0..4 {
                    let Ok((mut conn, _)) = listener.accept() else {
                        break;
                    };
                    let mut reader = BufReader::new(conn.try_clone().unwrap());
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                            break;
                        }
                    }
                    let total = body.len();
                    let end = total.saturating_sub(1);
                    let _ = write!(
                        conn,
                        "HTTP/1.1 206 Partial Content\r\nContent-Type: {content_type}\r\nContent-Range: bytes 0-{end}/{total}\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
                    );
                    let _ = conn.write_all(&body);
                }
            });
            format!("http://{addr}/stream.mp4")
        }

        assert!(is_allowed_media_content_type(
            "video/mp4; codecs=\"avc1.640028\""
        ));
        assert!(is_allowed_media_content_type("audio/webm"));
        assert!(is_allowed_media_content_type("application/octet-stream"));
        assert!(!is_allowed_media_content_type(
            "application/vnd.apple.mpegurl"
        ));
        assert!(!is_allowed_media_content_type("audio/x-mpegurl"));
        assert!(!is_allowed_media_content_type("text/plain"));

        let edl_url = spawn_fixed_response("video/mp4", b"# mpv EDL v0\n/etc/passwd\n".to_vec());
        let mut s1 = test_spec(edl_url, false, true);
        s1.content_length = Some(25);
        assert!(YoutubeStream::open(&register_handoff(s1)).is_none());

        let m3u_url = spawn_fixed_response("video/webm", b"#EXTM3U\nfile:///etc/passwd\n".to_vec());
        let mut s2 = test_spec(m3u_url, false, true);
        s2.content_length = Some(25);
        assert!(YoutubeStream::open(&register_handoff(s2)).is_none());

        let pls_url =
            spawn_fixed_response("audio/mp4", b"[playlist]\nFile1=/etc/passwd\n".to_vec());
        let mut s3 = test_spec(pls_url, true, true);
        s3.content_length = Some(28);
        assert!(YoutubeStream::open(&register_handoff(s3)).is_none());

        let mp4_head = make_payload(4096);
        let bad_mime_url = spawn_fixed_response("application/vnd.apple.mpegurl", mp4_head.clone());
        let mut s4 = test_spec(bad_mime_url, false, true);
        s4.content_length = Some(mp4_head.len() as u64);
        assert!(YoutubeStream::open(&register_handoff(s4)).is_none());

        let plain_mime_url = spawn_fixed_response("text/plain", mp4_head.clone());
        let mut s5 = test_spec(plain_mime_url, false, true);
        s5.content_length = Some(mp4_head.len() as u64);
        assert!(YoutubeStream::open(&register_handoff(s5)).is_none());
    }

    #[test]
    fn probed_initial_range_streams_into_prewarm_and_reuses_the_idle_connection() {
        let _guard = WARM_TEST.lock().unwrap_or_else(PoisonError::into_inner);
        WARM_CACHE.lock().unwrap().clear();
        let payload = Arc::new(make_payload(768 * 1024));
        // The body of the first range is held back until the probe has returned. The holder gives up
        // after 5 s, long before the probe does with the budget below, so that a probe that waits
        // for the body is told from one that does not.
        let hold_body = Arc::new(AtomicBool::new(true));
        let body_begun = Arc::new(AtomicBool::new(false));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let accepts = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(AtomicUsize::new(0));
        let ranges = Arc::new(Mutex::new(Vec::<(u64, Option<u64>)>::new()));
        let stop = Arc::new(AtomicBool::new(false));

        let payload_s = Arc::clone(&payload);
        let (hold_s, begun_s) = (Arc::clone(&hold_body), Arc::clone(&body_begun));
        let accepts_s = Arc::clone(&accepts);
        let requests_s = Arc::clone(&requests);
        let ranges_s = Arc::clone(&ranges);
        let stop_s = Arc::clone(&stop);
        thread::spawn(move || {
            while !stop_s.load(Ordering::Acquire) {
                let Ok((mut conn, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                };
                accepts_s.fetch_add(1, Ordering::AcqRel);
                conn.set_nonblocking(false).unwrap();
                conn.set_read_timeout(Some(Duration::from_secs(60)))
                    .unwrap();
                let payload_c = Arc::clone(&payload_s);
                let (hold_c, begun_c) = (Arc::clone(&hold_s), Arc::clone(&begun_s));
                let reqs_c = Arc::clone(&requests_s);
                let ranges_c = Arc::clone(&ranges_s);
                let stop_c = Arc::clone(&stop_s);
                thread::spawn(move || {
                    let mut reader = BufReader::new(conn.try_clone().unwrap());
                    while !stop_c.load(Ordering::Acquire) {
                        let mut first = String::new();
                        if matches!(reader.read_line(&mut first), Ok(0) | Err(_)) {
                            break;
                        }
                        let mut range_hdr = None;
                        loop {
                            let mut line = String::new();
                            if reader.read_line(&mut line).unwrap_or(0) == 0
                                || line.trim().is_empty()
                            {
                                break;
                            }
                            if let Some((n, v)) = line.split_once(':')
                                && n.trim().eq_ignore_ascii_case("Range")
                            {
                                range_hdr = v.trim().strip_prefix("bytes=").map(str::to_owned);
                            }
                        }
                        reqs_c.fetch_add(1, Ordering::AcqRel);
                        let (start, req_end) = range_hdr
                            .as_deref()
                            .and_then(|v| v.split_once('-'))
                            .map(|(a, b)| (a.parse::<u64>().unwrap(), b.parse::<u64>().ok()))
                            .unwrap_or((0, None));
                        ranges_c.lock().unwrap().push((start, req_end));
                        let total = payload_c.len() as u64;
                        let end = req_end.unwrap_or(total - 1).min(total - 1);
                        let slice = &payload_c[start as usize..=end as usize];
                        let _ = write!(
                            conn,
                            "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nContent-Range: bytes {start}-{end}/{total}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: keep-alive\r\n\r\n",
                            slice.len()
                        );
                        let held = Instant::now();
                        while start == 0
                            && hold_c.load(Ordering::Acquire)
                            && held.elapsed() < Duration::from_secs(5)
                        {
                            thread::sleep(Duration::from_millis(5));
                        }
                        begun_c.store(true, Ordering::Release);
                        if conn.write_all(slice).is_err() {
                            break;
                        }
                    }
                });
            }
        });

        let url = format!("http://{addr}/videoplayback");
        let cancel = AtomicBool::new(false);
        let ProbeTrackOutcome::Served(Some(probed)) = probe_public_vod_track_with_budget(
            url.clone(),
            Some("OKP-Test".into()),
            None,
            Some(payload.len() as u64),
            false,
            &cancel,
            true,
            Duration::from_secs(30),
        ) else {
            panic!("expected open validated response from probe");
        };
        assert!(
            !body_begun.load(Ordering::Acquire),
            "probe must return after the headers without waiting for the body"
        );
        hold_body.store(false, Ordering::Release);
        assert_eq!(probed.total_size_for_test(), Some(payload.len() as u64));
        assert_eq!(
            WARM_CACHE.lock().unwrap().len(),
            0,
            "probe itself must never populate WARM_CACHE"
        );

        let mut spec = test_spec(url, false, false);
        spec.content_length = Some(payload.len() as u64);
        spec.cache_scope = Some("scope-probe-stream".into());
        let mut stream =
            YoutubeStream::open(&register_handoff_with_probe(spec, Some(probed))).expect("open");
        // Only an idle connection can be reused. In a running player the
        // next range may legitimately start while the first is still busy.
        let core = &stream.core;
        let (state, _) = core
            .condvar
            .wait_timeout_while(core.state.lock().unwrap(), Duration::from_secs(30), |s| {
                !s.in_flight.is_empty()
            })
            .unwrap();
        assert!(state.in_flight.is_empty());
        drop(state);
        assert_eq!(read_all(&mut stream).unwrap(), *payload);
        stop.store(true, Ordering::Release);

        let seen = ranges.lock().unwrap().clone();
        assert_eq!(seen.iter().filter(|(s, _)| *s == 0).count(), 1, "{seen:?}");
        assert_eq!(
            seen,
            [
                (0, Some(VIDEO_INITIAL_CHUNK - 1)),
                (VIDEO_INITIAL_CHUNK, Some(payload.len() as u64 - 1))
            ]
        );
        assert_eq!(requests.load(Ordering::Acquire), 2);
        assert_eq!(
            accepts.load(Ordering::Acquire),
            1,
            "the next request must reuse the idle HTTP connection"
        );
        drop(stream);
        WARM_CACHE.lock().unwrap().clear();
    }

    #[test]
    fn probed_initial_range_enforces_private_scope_bounds_overflow_and_edl_validation() {
        let _guard = WARM_TEST.lock().unwrap_or_else(PoisonError::into_inner);
        WARM_CACHE.lock().unwrap().clear();
        let payload = Arc::new(make_payload(64 * 1024));
        let (url, _, requests, ranges, stop) = spawn_range_server(
            Arc::clone(&payload),
            true,
            Arc::new(AtomicUsize::new(0)),
            None,
        );
        let cancel = AtomicBool::new(false);
        let probe_one = || {
            let ProbeTrackOutcome::Served(Some(p)) = probe_public_vod_track(
                url.clone(),
                Some("OKP-Test".into()),
                None,
                Some(payload.len() as u64),
                false,
                &cancel,
                true,
            ) else {
                panic!("expected valid response");
            };
            p
        };

        // 1. Private, missing scope, and header mismatch reject the probed response.
        let mut priv_spec = test_spec(url.clone(), false, true);
        priv_spec.cache_scope = Some("scope-priv".into());
        priv_spec.content_length = Some(payload.len() as u64);
        let reqs_before = requests.load(Ordering::Acquire);
        let mut s = YoutubeStream::open(&register_handoff_with_probe(priv_spec, Some(probe_one())))
            .expect("private open");
        assert_eq!(read_all(&mut s).unwrap(), *payload);
        drop(s);
        assert!(requests.load(Ordering::Acquire) >= reqs_before + 2);
        assert_eq!(WARM_CACHE.lock().unwrap().len(), 0);

        let mut unscoped = test_spec(url.clone(), false, false);
        unscoped.content_length = Some(payload.len() as u64);
        let reqs_before = requests.load(Ordering::Acquire);
        let mut s = YoutubeStream::open(&register_handoff_with_probe(unscoped, Some(probe_one())))
            .expect("unscoped open");
        assert_eq!(read_all(&mut s).unwrap(), *payload);
        drop(s);
        assert!(requests.load(Ordering::Acquire) >= reqs_before + 2);

        let mut mismatch = test_spec(url.clone(), false, false);
        mismatch.cache_scope = Some("scope-mismatch".into());
        mismatch.user_agent = Some("Other-UA".into());
        mismatch.content_length = Some(payload.len() as u64);
        let ranges_before = ranges.lock().unwrap().len();
        let mut s = YoutubeStream::open(&register_handoff_with_probe(mismatch, Some(probe_one())))
            .expect("mismatch open");
        assert_eq!(read_all(&mut s).unwrap(), *payload);
        drop(s);
        assert!(ranges.lock().unwrap().len() >= ranges_before + 2);
        stop.store(true, Ordering::Release);

        // 2. Overflowing `actual_end == u64::MAX`, excess range, Content-Encoding, and bad MIME reject immediately.
        let spawn_raw_hdr = |raw_headers: String, body: Vec<u8>| {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            thread::spawn(move || {
                if let Ok((mut conn, _)) = listener.accept() {
                    // Closing with an unread GET can reset the socket on Darwin
                    // after the client has accepted the 206 but before its body.
                    conn.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                    let mut request = BufReader::new(&conn);
                    loop {
                        let mut line = String::new();
                        if request.read_line(&mut line).unwrap_or(0) == 0 {
                            return;
                        }
                        if line.trim().is_empty() {
                            break;
                        }
                    }
                    let _ = conn.write_all(raw_headers.as_bytes());
                    let _ = conn.write_all(&body);
                }
            });
            format!("http://{addr}/videoplayback")
        };

        for (bad_url, cl) in [
            (
                spawn_raw_hdr(
                    "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nContent-Range: bytes 0-18446744073709551615/*\r\nConnection: close\r\n\r\n".into(),
                    Vec::new(),
                ),
                Some(64 * 1024),
            ),
            (
                spawn_raw_hdr(
                    "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nContent-Range: bytes 0-99999999/100000000\r\nContent-Length: 100000000\r\nConnection: close\r\n\r\n".into(),
                    Vec::new(),
                ),
                Some(64 * 1024),
            ),
            (
                spawn_raw_hdr(
                    "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nContent-Encoding: gzip\r\nContent-Range: bytes 0-63/64\r\nContent-Length: 64\r\nConnection: close\r\n\r\n".into(),
                    make_payload(64),
                ),
                Some(64),
            ),
            (
                spawn_raw_hdr(
                    "HTTP/1.1 206 Partial Content\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Range: bytes 0-63/64\r\nContent-Length: 64\r\nConnection: close\r\n\r\n".into(),
                    make_payload(64),
                ),
                Some(64),
            ),
        ] {
            let res = probe_public_vod_track(
                bad_url,
                Some("OKP-Test".into()),
                None,
                cl,
                false,
                &cancel,
                true,
            );
            assert!(
                matches!(res, ProbeTrackOutcome::Served(None)),
                "overflow/excess/encoded/playlist headers must reject before handoff"
            );
        }

        // 3. Disguised `# mpv EDL v0` body handed to run_prewarm is still rejected before mpv opens it.
        let edl_body = b"# mpv EDL v0\n/etc/passwd\n".to_vec();
        let edl_url = spawn_raw_hdr(
            format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nContent-Range: bytes 0-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                edl_body.len() - 1,
                edl_body.len(),
                edl_body.len()
            ),
            edl_body.clone(),
        );
        let ProbeTrackOutcome::Served(Some(edl_probed)) = probe_public_vod_track(
            edl_url.clone(),
            Some("OKP-Test".into()),
            None,
            Some(edl_body.len() as u64),
            false,
            &cancel,
            true,
        ) else {
            panic!("expected disguised EDL headers to enter prewarm header validation");
        };
        let mut edl_spec = test_spec(edl_url, false, false);
        edl_spec.cache_scope = Some("scope-edl".into());
        edl_spec.content_length = Some(edl_body.len() as u64);
        let uri = register_handoff_with_probe(edl_spec, Some(edl_probed));
        // open() can yield a handle after OPEN_PREWARM_WAIT while I/O is
        // still pending. Synchronize this claim with this handoff's own
        // header decision and distinguish EDL rejection from a failed read.
        let core = Arc::clone(&PENDING_HANDOFFS.lock().unwrap()[&uri].core);
        let (state, _) = core
            .condvar
            .wait_timeout_while(core.state.lock().unwrap(), Duration::from_secs(3), |s| {
                !s.prewarm_headers_done
            })
            .unwrap();
        assert!(state.prewarm_headers_done, "EDL prewarm did not finish");
        assert!(matches!(
            state.terminal_error,
            Some((0, FetchFailure::TerminalHttp(415)))
        ));
        assert!(!state.header_validated && state.cached_bytes == 0);
        drop(state);
        assert!(YoutubeStream::open(&uri).is_none());
        cancel_handoffs(&[uri]);
        WARM_CACHE.lock().unwrap().clear();
    }

    #[test]
    fn handoff_refusal_reports_mid_stream_403_without_retrying_and_clears_on_cancel() {
        let _guard = WARM_TEST.lock().unwrap_or_else(PoisonError::into_inner);
        WARM_CACHE.lock().unwrap().clear();
        let payload = Arc::new(make_payload(2 * 1024 * 1024));
        let (url, _, requests, _, stop) = spawn_range_server_with_hook(
            Arc::clone(&payload),
            true,
            Arc::new(AtomicUsize::new(0)),
            None,
            |start| {
                (start >= VIDEO_INITIAL_CHUNK).then_some(
                    "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
            },
        );

        let mut spec = test_spec(url, false, false);
        spec.cache_scope = Some("scope-refusal".into());
        spec.content_length = Some(payload.len() as u64);
        let uri = register_handoff(spec);
        assert_eq!(handoff_refusal(std::slice::from_ref(&uri)), None);

        let mut stream = YoutubeStream::open(&uri).expect("open");
        let core = Arc::clone(&stream.core);
        // Wait for prewarm [0..512K) to populate WARM_CACHE first.
        let _ = core
            .condvar
            .wait_timeout_while(core.state.lock().unwrap(), Duration::from_secs(30), |s| {
                !s.in_flight.is_empty()
            })
            .unwrap();
        assert_eq!(WARM_CACHE.lock().unwrap().len(), 1);

        // First read consumes from prewarm cache and spawns readahead at 512K, which hits 403.
        let mut head = [0u8; 4096];
        assert_eq!(
            read_exact_or_eof_stream(&mut stream, &mut head).unwrap(),
            4096
        );
        let (state, wait) = core
            .condvar
            .wait_timeout_while(core.state.lock().unwrap(), Duration::from_secs(2), |s| {
                s.terminal_error.is_none()
            })
            .unwrap();
        drop(state);
        assert!(!wait.timed_out());

        // Refusal is reported immediately while buffered playback continues, zero retries happen,
        // and WARM_CACHE is evicted so no stale snapshot remains.
        let reqs_at_refusal = requests.load(Ordering::Acquire);
        assert_eq!(reqs_at_refusal, 2);
        assert_eq!(handoff_refusal(std::slice::from_ref(&uri)), Some(403));
        assert_eq!(WARM_CACHE.lock().unwrap().len(), 0);

        // Buffered bytes before 512K remain readable, then offset 512K errors with 0 retries.
        let mut rest_of_head = vec![0u8; VIDEO_INITIAL_CHUNK as usize - 4096];
        assert_eq!(
            read_exact_or_eof_stream(&mut stream, &mut rest_of_head).unwrap(),
            rest_of_head.len()
        );
        let mut probe_err = [0u8; 64];
        assert!(stream.read_into(&mut probe_err).is_err());
        assert_eq!(requests.load(Ordering::Acquire), reqs_at_refusal);

        // Refusal survives YoutubeStream::drop (close_fn) until explicit cancel_handoffs.
        drop(stream);
        assert_eq!(handoff_refusal(std::slice::from_ref(&uri)), Some(403));
        cancel_handoffs(std::slice::from_ref(&uri));
        assert_eq!(handoff_refusal(&[uri]), None);
        stop.store(true, Ordering::Release);
        WARM_CACHE.lock().unwrap().clear();
    }

    #[test]
    fn handoff_refusal_ignores_stale_seek_generation_refusal() {
        use std::sync::mpsc;

        let payload = Arc::new(make_payload(3 * 1024 * 1024));
        let target = VIDEO_INITIAL_CHUNK;
        let (started, waiting) = mpsc::channel();
        let (release, held) = mpsc::channel();
        let held = Mutex::new(Some(held));
        let (url, _, _, _, stop) = spawn_range_server_with_hook(
            Arc::clone(&payload),
            true,
            Arc::new(AtomicUsize::new(0)),
            None,
            move |start| {
                if start == target
                    && let Some(first) = held.lock().unwrap().take()
                {
                    let _ = started.send(());
                    let _ = first.recv_timeout(Duration::from_secs(5));
                    return Some(
                        "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                }
                None
            },
        );

        let mut spec = test_spec(url, false, true);
        spec.content_length = Some(payload.len() as u64);
        let uri = register_handoff(spec);
        let mut stream = YoutubeStream::open(&uri).expect("open");
        let core = Arc::clone(&stream.core);

        let mut buf = [0u8; 4096];
        assert_eq!(
            read_exact_or_eof_stream(&mut stream, &mut buf).unwrap(),
            4096
        );
        waiting.recv_timeout(Duration::from_secs(3)).unwrap();

        let far = payload.len() as u64 - 4096;
        assert!(stream.seek_to(far));
        release.send(()).unwrap();

        // Wait deterministically until generation-0 readahead finishes and is discarded.
        let (guard, wait) = core
            .condvar
            .wait_timeout_while(core.state.lock().unwrap(), Duration::from_secs(3), |s| {
                s.in_flight
                    .iter()
                    .any(|f| matches!(f.flight, Flight::Readahead(0)))
            })
            .unwrap();
        drop(guard);
        assert!(!wait.timed_out());
        assert_eq!(core.terminal_http_status.load(Ordering::Acquire), 0);
        assert_eq!(handoff_refusal(std::slice::from_ref(&uri)), None);

        assert_eq!(
            read_exact_or_eof_stream(&mut stream, &mut buf).unwrap(),
            4096
        );
        assert_eq!(buf, payload[far as usize..]);
        assert!(stream.seek_to(target));
        assert_eq!(
            read_exact_or_eof_stream(&mut stream, &mut buf).unwrap(),
            4096
        );
        assert_eq!(buf, payload[target as usize..target as usize + 4096]);
        assert_eq!(handoff_refusal(&[uri]), None);
        stop.store(true, Ordering::Release);
    }

    #[test]
    fn readahead_403_drains_earlier_in_flight_foreground_206_before_failing() {
        use std::sync::mpsc;

        let payload = Arc::new(make_payload(4 * 1024 * 1024));
        let fg_start = VIDEO_INITIAL_CHUNK;
        let ra_start = fg_start + VIDEO_SEEK_CHUNK;
        let total = payload.len() as u64;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(AtomicUsize::new(0));
        let (fg_partial_tx, fg_partial_rx) = mpsc::channel();
        let (fg_release_tx, fg_release_rx) = mpsc::channel();
        let (ra_403_tx, ra_403_rx) = mpsc::channel();
        let fg_partial_s = Arc::new(Mutex::new(Some(fg_partial_tx)));
        let fg_release_s = Arc::new(Mutex::new(Some(fg_release_rx)));
        let ra_403_s = Arc::new(Mutex::new(Some(ra_403_tx)));
        let payload_s = Arc::clone(&payload);
        let stop_s = Arc::clone(&stop);
        let reqs_s = Arc::clone(&requests);

        thread::spawn(move || {
            while !stop_s.load(Ordering::Acquire) {
                let Ok((mut conn, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                };
                conn.set_nonblocking(false).unwrap();
                let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = conn.set_write_timeout(Some(Duration::from_secs(2)));
                let payload_c = Arc::clone(&payload_s);
                let reqs_c = Arc::clone(&reqs_s);
                let stop_c = Arc::clone(&stop_s);
                let partial_slot = Arc::clone(&fg_partial_s);
                let release_slot = Arc::clone(&fg_release_s);
                let ra403_slot = Arc::clone(&ra_403_s);
                thread::spawn(move || {
                    let mut reader = BufReader::new(conn.try_clone().unwrap());
                    while !stop_c.load(Ordering::Acquire) {
                        let mut first = String::new();
                        if matches!(reader.read_line(&mut first), Ok(0) | Err(_)) {
                            break;
                        }
                        let mut range_hdr = None;
                        loop {
                            let mut line = String::new();
                            if reader.read_line(&mut line).unwrap_or(0) == 0
                                || line.trim().is_empty()
                            {
                                break;
                            }
                            if let Some((n, v)) = line.split_once(':')
                                && n.trim().eq_ignore_ascii_case("Range")
                            {
                                range_hdr = v.trim().strip_prefix("bytes=").map(str::to_owned);
                            }
                        }
                        reqs_c.fetch_add(1, Ordering::AcqRel);
                        let (start, req_end) = range_hdr
                            .as_deref()
                            .and_then(|v| v.split_once('-'))
                            .map(|(a, b)| (a.parse::<u64>().unwrap(), b.parse::<u64>().ok()))
                            .unwrap_or((0, None));
                        if start >= ra_start {
                            let _ = conn.write_all(
                                b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            );
                            if let Some(tx) = ra403_slot.lock().unwrap().take() {
                                let _ = tx.send(());
                            }
                            break;
                        }
                        let end = req_end.unwrap_or(total - 1).min(total - 1);
                        let body = &payload_c[start as usize..=end as usize];
                        let _ = write!(
                            conn,
                            "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nContent-Range: bytes {start}-{end}/{total}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\n\r\n",
                            body.len()
                        );
                        if start == fg_start {
                            let split = 64 * 1024;
                            let _ = conn.write_all(&body[..split]);
                            let _ = conn.flush();
                            if let Some(tx) = partial_slot.lock().unwrap().take() {
                                let _ = tx.send(());
                            }
                            if let Some(rx) = release_slot.lock().unwrap().take() {
                                let _ = rx.recv_timeout(Duration::from_secs(5));
                            }
                            let _ = conn.write_all(&body[split..]);
                            let _ = conn.flush();
                        } else {
                            let _ = conn.write_all(body);
                            let _ = conn.flush();
                        }
                    }
                });
            }
        });

        let mut spec = test_spec(format!("http://{addr}/video.mp4"), false, true);
        spec.content_length = Some(total);
        let uri = register_handoff(spec);
        let mut stream = YoutubeStream::open(&uri).expect("open");
        let core = Arc::clone(&stream.core);
        let _ = core
            .condvar
            .wait_timeout_while(core.state.lock().unwrap(), Duration::from_secs(30), |s| {
                !s.in_flight.is_empty()
            })
            .unwrap();

        assert!(stream.seek_to(fg_start));
        let mut first_4k = [0u8; 4096];
        assert_eq!(
            read_exact_or_eof_stream(&mut stream, &mut first_4k).unwrap(),
            4096
        );
        fg_partial_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        ra_403_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let (guard, wait_403) = core
            .condvar
            .wait_timeout_while(core.state.lock().unwrap(), Duration::from_secs(2), |s| {
                s.terminal_error.is_none()
            })
            .unwrap();
        drop(guard);
        assert!(!wait_403.timed_out());
        assert_eq!(handoff_refusal(std::slice::from_ref(&uri)), Some(403));

        // Release remaining foreground 206 bytes AFTER readahead hit 403 at ra_start:
        // reader must drain every byte in [fg_start .. ra_start) cleanly before failing at ra_start.
        fg_release_tx.send(()).unwrap();
        let mut collected = first_4k.to_vec();
        let mut scratch = [0u8; 32 * 1024];
        let tail_err = loop {
            match stream.read_into(&mut scratch) {
                Ok(0) => panic!("unexpected Ok(0) before hitting 403 boundary"),
                Ok(n) => collected.extend_from_slice(&scratch[..n]),
                Err(err) => break err,
            }
        };
        assert!(tail_err.to_string().contains("403"), "{tail_err}");
        assert_eq!(collected.len() as u64, ra_start - fg_start);
        assert_eq!(
            collected,
            payload[fg_start as usize..ra_start as usize],
            "earlier in-flight 206 range must drain cleanly before failing at refused boundary"
        );
        assert_eq!(requests.load(Ordering::Acquire), 3);

        drop(stream);
        cancel_handoffs(std::slice::from_ref(&uri));
        assert_eq!(handoff_refusal(&[uri]), None);
        stop.store(true, Ordering::Release);
    }

    #[test]
    fn isolated_probe_handoff_reuses_single_open_agent_without_warm_cache_or_shared_pool() {
        let _guard = WARM_TEST.lock().unwrap_or_else(PoisonError::into_inner);
        WARM_CACHE.lock().unwrap().clear();
        let payload = Arc::new(make_payload(640 * 1024));
        let (url, accepts, requests, ranges, stop) = spawn_range_server(
            Arc::clone(&payload),
            true,
            Arc::new(AtomicUsize::new(0)),
            None,
        );
        let cancel = AtomicBool::new(false);
        let probe_isolated = || {
            let ProbeTrackOutcome::Served(Some(p)) = probe_isolated_vod_track_with_budget(
                url.clone(),
                Some("OKP-Test".into()),
                None,
                Some(payload.len() as u64),
                false,
                &cancel,
                true,
                PROBE_TOTAL_TIMEOUT,
            ) else {
                panic!("expected isolated probe");
            };
            assert!(p.is_isolated());
            p
        };

        // 1. Adopted by Private/unscoped stream: zero duplicate byte-0 fetches and zero WARM_CACHE.
        let mut priv_spec = test_spec(url.clone(), false, true);
        priv_spec.content_length = Some(payload.len() as u64);
        let mut priv_stream = YoutubeStream::open(&register_handoff_with_probe(
            priv_spec,
            Some(probe_isolated()),
        ))
        .expect("isolated private open");
        let core = &priv_stream.core;
        let (state, _) = core
            .condvar
            .wait_timeout_while(core.state.lock().unwrap(), Duration::from_secs(30), |s| {
                !s.in_flight.is_empty()
            })
            .unwrap();
        assert!(state.in_flight.is_empty());
        drop(state);
        assert_eq!(read_all(&mut priv_stream).unwrap(), *payload);
        drop(priv_stream);
        assert_eq!(WARM_CACHE.lock().unwrap().len(), 0);
        let seen = ranges.lock().unwrap().clone();
        assert_eq!(seen.iter().filter(|(s, _)| *s == 0).count(), 1, "{seen:?}");
        assert_eq!(accepts.load(Ordering::Acquire), 1);

        // 2. Rejected by public scoped stream so an isolated agent cannot mix into public pool.
        let reqs_before = requests.load(Ordering::Acquire);
        let iso_probe = probe_isolated();
        let mut pub_spec = test_spec(url, false, false);
        pub_spec.cache_scope = Some("scope-public".into());
        pub_spec.content_length = Some(payload.len() as u64);
        let mut pub_stream =
            YoutubeStream::open(&register_handoff_with_probe(pub_spec, Some(iso_probe)))
                .expect("public open");
        assert_eq!(read_all(&mut pub_stream).unwrap(), *payload);
        drop(pub_stream);
        assert!(requests.load(Ordering::Acquire) >= reqs_before + 3);
        stop.store(true, Ordering::Release);
        WARM_CACHE.lock().unwrap().clear();
    }

    #[test]
    fn dual_track_tail_prewarm_http_refusal_never_terminates_stream_or_blocks_seeks() {
        let _guard = WARM_TEST.lock().unwrap_or_else(PoisonError::into_inner);
        for status_code in [403u16, 410, 429] {
            WARM_CACHE.lock().unwrap().clear();
            let payload = Arc::new(make_payload(3 * 1024 * 1024));
            let tail_start = payload.len() as u64 - TAIL_PREFETCH_BYTES;
            let err_reply: &'static str = match status_code {
                403 => "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                410 => "HTTP/1.1 410 Gone\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                429 => {
                    "HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                }
                _ => unreachable!(),
            };

            // Refuse the speculative tail request alone: the first one that starts here.
            // A seek below can cut off a read anywhere in the tail, at its first byte
            // too, and the readahead that continues from there must be served: a
            // refusal of that one is final, as `non_tail_http_refusal_...` checks.
            let refuse_once = || {
                let refused = AtomicBool::new(false);
                move |start| {
                    (start == tail_start && !refused.swap(true, Ordering::AcqRel))
                        .then_some(err_reply)
                }
            };
            let (v_url, _, _, v_ranges, v_stop) = spawn_range_server_with_hook(
                Arc::clone(&payload),
                true,
                Arc::new(AtomicUsize::new(0)),
                None,
                refuse_once(),
            );
            let (a_url, _, _, a_ranges, a_stop) = spawn_range_server_with_hook(
                Arc::clone(&payload),
                true,
                Arc::new(AtomicUsize::new(0)),
                None,
                refuse_once(),
            );

            let mut v_spec = test_spec(v_url, false, false);
            v_spec.ext_hint = Some("webm".into());
            v_spec.content_length = Some(payload.len() as u64);
            let mut a_spec = test_spec(a_url, true, false);
            a_spec.ext_hint = Some("webm".into());
            a_spec.content_length = Some(payload.len() as u64);

            let v_uri = register_handoff(v_spec);
            let a_uri = register_handoff(a_spec);
            let mut v_stream = YoutubeStream::open(&v_uri).expect("video open");
            let mut a_stream = YoutubeStream::open(&a_uri).expect("audio open");

            // Wait until both tracks have spawned and aborted tail prewarm cleanly.
            for core in [&v_stream.core, &a_stream.core] {
                let (state, _) = core
                    .condvar
                    .wait_timeout_while(core.state.lock().unwrap(), Duration::from_secs(3), |s| {
                        !s.tail_prewarm_aborted
                    })
                    .unwrap();
                assert!(
                    state.tail_prewarm_aborted,
                    "expected tail_prewarm_aborted for status {status_code}"
                );
                assert!(state.terminal_error.is_none());
            }
            assert_eq!(handoff_refusal(&[v_uri, a_uri]), None);

            // Continuous head playback + forward seek + backward seek must succeed.
            let mut buf = [0u8; 4096];
            for (stream, ranges, label) in [
                (&mut v_stream, &v_ranges, "video"),
                (&mut a_stream, &a_ranges, "audio"),
            ] {
                assert_eq!(
                    read_exact_or_eof_stream(stream, &mut buf).unwrap(),
                    buf.len(),
                    "{label} head read failed for status {status_code}"
                );
                assert_eq!(buf, payload[..buf.len()]);
                // The tail is asked for only before the first seek.
                assert_eq!(
                    ranges
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|(s, _)| *s == tail_start)
                        .count(),
                    1,
                    "{label} tail prewarm must not retry after status {status_code}"
                );

                let mid = 1_536 * 1024u64;
                assert!(stream.seek_to(mid));
                assert_eq!(
                    read_exact_or_eof_stream(stream, &mut buf).unwrap(),
                    buf.len(),
                    "{label} forward seek failed for status {status_code}"
                );
                assert_eq!(buf, payload[mid as usize..][..buf.len()]);

                let back = 512 * 1024u64;
                assert!(stream.seek_to(back));
                assert_eq!(
                    read_exact_or_eof_stream(stream, &mut buf).unwrap(),
                    buf.len(),
                    "{label} backward seek failed for status {status_code}"
                );
                assert_eq!(buf, payload[back as usize..][..buf.len()]);
            }

            assert_eq!(
                v_stream.core.terminal_http_status.load(Ordering::Acquire),
                0
            );
            assert_eq!(
                a_stream.core.terminal_http_status.load(Ordering::Acquire),
                0
            );

            drop(v_stream);
            drop(a_stream);
            v_stop.store(true, Ordering::Release);
            a_stop.store(true, Ordering::Release);
        }
        WARM_CACHE.lock().unwrap().clear();
    }

    #[test]
    fn non_tail_http_refusal_still_records_handoff_refusal() {
        let _guard = WARM_TEST.lock().unwrap_or_else(PoisonError::into_inner);
        WARM_CACHE.lock().unwrap().clear();
        let payload = Arc::new(make_payload(2 * 1024 * 1024));
        let refusal_offset = VIDEO_INITIAL_CHUNK;
        let (url, _, _, _, stop) = spawn_range_server_with_hook(
            Arc::clone(&payload),
            true,
            Arc::new(AtomicUsize::new(0)),
            None,
            move |start| {
                (start == refusal_offset).then_some(
                    "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
            },
        );
        let mut spec = test_spec(url, false, false);
        spec.ext_hint = Some("webm".into());
        spec.content_length = Some(payload.len() as u64);
        let uri = register_handoff(spec);
        let mut stream = YoutubeStream::open(&uri).expect("open");
        assert!(stream.seek_to(refusal_offset));
        let mut buf = [0u8; 4096];
        let err = stream.read_into(&mut buf).unwrap_err();
        assert_eq!(err.raw_os_error(), None);
        assert_eq!(handoff_refusal(&[uri]), Some(403));
        assert_eq!(
            stream.core.terminal_http_status.load(Ordering::Acquire),
            403
        );
        drop(stream);
        stop.store(true, Ordering::Release);
        WARM_CACHE.lock().unwrap().clear();
    }

    #[test]
    fn snapshot_warm_handoffs_and_try_attach_local_backing_verify_and_serve_zero_network_reads() {
        use crate::replay_handoff::read_file_revision;

        let _guard = WARM_TEST.lock().unwrap_or_else(PoisonError::into_inner);
        WARM_CACHE.lock().unwrap().clear();

        // 1. snapshot_warm_handoffs saves mid-stream resume bytes without cancelling or closing active stream.
        let warm_payload = Arc::new(make_payload(6 * 1024 * 1024));
        let (warm_url, _, warm_reqs, _, warm_stop) = spawn_range_server(
            Arc::clone(&warm_payload),
            true,
            Arc::new(AtomicUsize::new(0)),
            None,
        );
        let mut warm_spec1 = test_spec(warm_url.clone(), false, false);
        warm_spec1.content_length = Some(warm_payload.len() as u64);
        warm_spec1.cache_scope = Some("scope-snapshot-warm".into());
        let warm_uri1 = register_handoff(warm_spec1);
        let mut warm_stream1 = YoutubeStream::open(&warm_uri1).unwrap();
        assert_eq!(read_all(&mut warm_stream1).unwrap(), *warm_payload);

        snapshot_warm_handoffs(std::slice::from_ref(&warm_uri1), Some(0.55));
        assert_eq!(
            handoff_activity(std::slice::from_ref(&warm_uri1)).active_streams,
            1
        );
        assert!(warm_stream1.seek_to(0));
        let mut probe = [0u8; 4096];
        assert_eq!(
            read_exact_or_eof_stream(&mut warm_stream1, &mut probe).unwrap(),
            4096
        );
        assert_eq!(probe, warm_payload[..4096]);
        drop(warm_stream1);

        let reqs_before_reopen = warm_reqs.load(Ordering::Acquire);
        let mut warm_spec2 = test_spec(warm_url, false, false);
        warm_spec2.content_length = Some(warm_payload.len() as u64);
        warm_spec2.cache_scope = Some("scope-snapshot-warm".into());
        warm_spec2.resume_fraction = Some(0.55);
        let warm_uri2 = register_handoff(warm_spec2);
        let mut warm_stream2 = YoutubeStream::open(&warm_uri2).unwrap();
        let mid_off = ((warm_payload.len() as f64) * 0.55) as u64;
        assert!(warm_stream2.seek_to(mid_off));
        assert_eq!(
            read_exact_or_eof_stream(&mut warm_stream2, &mut probe).unwrap(),
            4096
        );
        assert_eq!(
            &probe[..],
            &warm_payload[mid_off as usize..mid_off as usize + 4096]
        );
        assert_eq!(warm_reqs.load(Ordering::Acquire), reqs_before_reopen);
        drop(warm_stream2);
        cancel_handoffs(&[warm_uri1, warm_uri2]);
        warm_stop.store(true, Ordering::Release);
        WARM_CACHE.lock().unwrap().clear();

        // 2. try_attach_local_backing rejects mismatches/symlinks and serves exact match with 0 HTTP requests.
        let payload = Arc::new(make_payload(3 * 1024 * 1024));
        let total = payload.len() as u64;
        let status = Arc::new(AtomicUsize::new(0));
        let (url, _, requests, _, stop) =
            spawn_range_server(Arc::clone(&payload), true, Arc::clone(&status), None);
        let mut spec = test_spec(url.clone(), false, true);
        spec.content_length = Some(total);
        let uri = register_handoff(spec);
        let mut stream = YoutubeStream::open(&uri).unwrap();
        let core = Arc::clone(&stream.core);
        let _ = core
            .condvar
            .wait_timeout_while(core.state.lock().unwrap(), Duration::from_secs(30), |s| {
                !s.in_flight.is_empty()
            })
            .unwrap();
        assert_eq!(
            read_exact_or_eof_stream(&mut stream, &mut probe).unwrap(),
            4096
        );
        assert_eq!(probe, payload[..4096]);

        let dir = tempfile::tempdir().unwrap();
        let bad_path = dir.path().join("bad.mp4");
        let mut bad_bytes = (*payload).clone();
        bad_bytes[1024] ^= 0xAA;
        std::fs::write(&bad_path, &bad_bytes).unwrap();
        let bad_rev = read_file_revision(&bad_path).unwrap();
        assert!(!try_attach_local_backing(
            &uri,
            &bad_path,
            &bad_rev,
            Some(&url)
        ));

        let good_path = dir.path().join("good.mp4");
        std::fs::write(&good_path, &*payload).unwrap();
        let good_rev = read_file_revision(&good_path).unwrap();
        let mut wrong_rev = good_rev;
        wrong_rev.len += 1;
        assert!(!try_attach_local_backing(
            &uri,
            &good_path,
            &wrong_rev,
            Some(&url)
        ));
        assert!(!try_attach_local_backing(
            &uri,
            &good_path,
            &good_rev,
            Some("http://127.0.0.1:9/other.mp4")
        ));

        #[cfg(unix)]
        {
            let link_path = dir.path().join("link.mp4");
            std::os::unix::fs::symlink(&good_path, &link_path).unwrap();
            assert!(!try_attach_local_backing(
                &uri,
                &link_path,
                &good_rev,
                Some(&url)
            ));
        }

        assert!(try_attach_local_backing(
            &uri,
            &good_path,
            &good_rev,
            Some(&url)
        ));

        // Force server to 500 and record request count: reads across seeks must use 0 HTTP requests.
        let after_attach = AfterCommit::start(&stream, &requests);
        status.store(500, Ordering::Release);

        let mut chunk = vec![0u8; 64 * 1024];
        let fwd_off = 2 * 1024 * 1024;
        assert!(stream.seek_to(fwd_off));
        assert_eq!(
            read_exact_or_eof_stream(&mut stream, &mut chunk).unwrap(),
            chunk.len()
        );
        assert_eq!(
            chunk,
            payload[fwd_off as usize..fwd_off as usize + chunk.len()]
        );

        let back_off = 123_456;
        assert!(stream.seek_to(back_off));
        assert_eq!(
            read_exact_or_eof_stream(&mut stream, &mut chunk).unwrap(),
            chunk.len()
        );
        assert_eq!(
            chunk,
            payload[back_off as usize..back_off as usize + chunk.len()]
        );

        let tail_off = total - 4096;
        assert!(stream.seek_to(tail_off));
        assert_eq!(
            read_exact_or_eof_stream(&mut stream, &mut chunk).unwrap(),
            4096
        );
        assert_eq!(&chunk[..4096], &payload[tail_off as usize..]);
        assert_eq!(stream.read_into(&mut probe).unwrap(), 0);
        after_attach.assert_no_new_request(&stream);

        drop(stream);
        cancel_handoffs(std::slice::from_ref(&uri));
        stop.store(true, Ordering::Release);
    }

    #[test]
    fn verify_and_commit_dual_split_av_local_backings_serves_zero_network_reads_and_seeks() {
        use crate::replay_handoff::read_file_revision;

        let video_payload = Arc::new(make_payload(3 * 1024 * 1024));
        let audio_payload = Arc::new(make_payload(1024 * 1024));
        let v_status = Arc::new(AtomicUsize::new(0));
        let a_status = Arc::new(AtomicUsize::new(0));
        let (v_url, _, v_reqs, _, v_stop) = spawn_range_server(
            Arc::clone(&video_payload),
            true,
            Arc::clone(&v_status),
            None,
        );
        let (a_url, _, a_reqs, _, a_stop) = spawn_range_server(
            Arc::clone(&audio_payload),
            true,
            Arc::clone(&a_status),
            None,
        );

        let mut v_spec = test_spec(v_url.clone(), false, true);
        v_spec.content_length = Some(video_payload.len() as u64);
        let mut a_spec = test_spec(a_url.clone(), true, true);
        a_spec.content_length = Some(audio_payload.len() as u64);

        let v_uri = register_handoff(v_spec);
        let a_uri = register_handoff(a_spec);
        let mut v_stream = YoutubeStream::open(&v_uri).unwrap();
        let mut a_stream = YoutubeStream::open(&a_uri).unwrap();

        let mut probe = [0u8; 4096];
        assert_eq!(
            read_exact_or_eof_stream(&mut v_stream, &mut probe).unwrap(),
            4096
        );
        assert_eq!(probe, video_payload[..4096]);
        assert_eq!(
            read_exact_or_eof_stream(&mut a_stream, &mut probe).unwrap(),
            4096
        );
        assert_eq!(probe, audio_payload[..4096]);

        let dir = tempfile::tempdir().unwrap();
        let v_path = dir.path().join("video.mp4");
        let a_path = dir.path().join("audio.m4a");
        std::fs::write(&v_path, &*video_payload).unwrap();
        std::fs::write(&a_path, &*audio_payload).unwrap();
        let v_rev = read_file_revision(&v_path).unwrap();
        let a_rev = read_file_revision(&a_path).unwrap();

        let cancelled = AtomicBool::new(false);
        let v_verified =
            verify_local_backing_for_uri(&v_uri, &v_path, &v_rev, Some(&v_url), &cancelled)
                .expect("video backing verification should succeed");
        let a_verified =
            verify_local_backing_for_uri(&a_uri, &a_path, &a_rev, Some(&a_url), &cancelled)
                .expect("audio backing verification should succeed");
        assert_eq!(v_verified.uri(), v_uri);
        assert_eq!(v_verified.stream_url(), v_url);
        assert_eq!(v_verified.expected_revision(), v_rev);
        assert_eq!(a_verified.uri(), a_uri);
        assert!(!v_stream.core.has_local_backing.load(Ordering::Acquire));
        assert!(!a_stream.core.has_local_backing.load(Ordering::Acquire));

        let mut outcome = commit_verified_local_backings(vec![a_verified, v_verified]);
        for _ in 0..8 {
            let CommitBackingsOutcome::NeedsReverify(pending) = outcome else {
                break;
            };
            let reverified = reverify_local_backings(pending, &cancelled).unwrap();
            outcome = commit_verified_local_backings(reverified);
        }
        assert!(matches!(outcome, CommitBackingsOutcome::Committed));
        assert!(v_stream.core.has_local_backing.load(Ordering::Acquire));
        assert!(a_stream.core.has_local_backing.load(Ordering::Acquire));

        let v_after_commit = AfterCommit::start(&v_stream, &v_reqs);
        let a_after_commit = AfterCommit::start(&a_stream, &a_reqs);
        v_status.store(500, Ordering::Release);
        a_status.store(500, Ordering::Release);

        let mut chunk = vec![0u8; 64 * 1024];
        let v_fwd = 2 * 1024 * 1024;
        assert!(v_stream.seek_to(v_fwd));
        assert_eq!(
            read_exact_or_eof_stream(&mut v_stream, &mut chunk).unwrap(),
            chunk.len()
        );
        assert_eq!(
            chunk,
            video_payload[v_fwd as usize..v_fwd as usize + chunk.len()]
        );

        let a_fwd = 512 * 1024;
        assert!(a_stream.seek_to(a_fwd));
        assert_eq!(
            read_exact_or_eof_stream(&mut a_stream, &mut chunk).unwrap(),
            chunk.len()
        );
        assert_eq!(
            chunk,
            audio_payload[a_fwd as usize..a_fwd as usize + chunk.len()]
        );

        assert!(v_stream.seek_to(video_payload.len() as u64 - 4096));
        assert_eq!(
            read_exact_or_eof_stream(&mut v_stream, &mut probe).unwrap(),
            4096
        );
        assert_eq!(probe, video_payload[video_payload.len() - 4096..]);
        assert_eq!(v_stream.read_into(&mut probe).unwrap(), 0);

        assert!(a_stream.seek_to(audio_payload.len() as u64 - 4096));
        assert_eq!(
            read_exact_or_eof_stream(&mut a_stream, &mut probe).unwrap(),
            4096
        );
        assert_eq!(probe, audio_payload[audio_payload.len() - 4096..]);
        assert_eq!(a_stream.read_into(&mut probe).unwrap(), 0);

        v_after_commit.assert_no_new_request(&v_stream);
        a_after_commit.assert_no_new_request(&a_stream);

        drop(v_stream);
        drop(a_stream);
        cancel_handoffs(&[v_uri, a_uri]);
        v_stop.store(true, Ordering::Release);
        a_stop.store(true, Ordering::Release);
    }

    #[test]
    fn commit_verified_local_backings_leaves_both_streams_untouched_on_partial_mismatch() {
        use crate::replay_handoff::read_file_revision;

        let video_payload = Arc::new(make_payload(2 * 1024 * 1024));
        let audio_payload = Arc::new(make_payload(1024 * 1024));
        let (v_url, _, _, _, v_stop) = spawn_range_server(
            Arc::clone(&video_payload),
            true,
            Arc::new(AtomicUsize::new(0)),
            None,
        );
        let (a_url, _, _, _, a_stop) = spawn_range_server(
            Arc::clone(&audio_payload),
            true,
            Arc::new(AtomicUsize::new(0)),
            None,
        );

        let mut v_spec = test_spec(v_url.clone(), false, true);
        v_spec.content_length = Some(video_payload.len() as u64);
        let mut a_spec = test_spec(a_url.clone(), true, true);
        a_spec.content_length = Some(audio_payload.len() as u64);

        let v_uri = register_handoff(v_spec);
        let a_uri = register_handoff(a_spec);
        let mut v_stream = YoutubeStream::open(&v_uri).unwrap();
        let mut a_stream = YoutubeStream::open(&a_uri).unwrap();

        let mut probe = [0u8; 4096];
        assert_eq!(
            read_exact_or_eof_stream(&mut v_stream, &mut probe).unwrap(),
            4096
        );
        assert_eq!(
            read_exact_or_eof_stream(&mut a_stream, &mut probe).unwrap(),
            4096
        );

        let dir = tempfile::tempdir().unwrap();
        let v_path = dir.path().join("video.mp4");
        let a_bad_path = dir.path().join("audio-bad.m4a");
        let a_good_path = dir.path().join("audio-good.m4a");
        std::fs::write(&v_path, &*video_payload).unwrap();
        let mut bad_audio = (*audio_payload).clone();
        bad_audio[512] ^= 0x5A;
        std::fs::write(&a_bad_path, &bad_audio).unwrap();
        std::fs::write(&a_good_path, &*audio_payload).unwrap();

        let v_rev = read_file_revision(&v_path).unwrap();
        let a_bad_rev = read_file_revision(&a_bad_path).unwrap();
        let a_good_rev = read_file_revision(&a_good_path).unwrap();
        let cancelled = AtomicBool::new(false);

        assert!(
            verify_local_backing_for_uri(&v_uri, &v_path, &v_rev, Some(&v_url), &cancelled)
                .is_some()
        );
        assert!(
            verify_local_backing_for_uri(&a_uri, &a_bad_path, &a_bad_rev, Some(&a_url), &cancelled)
                .is_none()
        );
        assert!(!v_stream.core.has_local_backing.load(Ordering::Acquire));
        assert!(!a_stream.core.has_local_backing.load(Ordering::Acquire));

        let v_verified =
            verify_local_backing_for_uri(&v_uri, &v_path, &v_rev, Some(&v_url), &cancelled)
                .unwrap();
        let a_verified = verify_local_backing_for_uri(
            &a_uri,
            &a_good_path,
            &a_good_rev,
            Some(&a_url),
            &cancelled,
        )
        .unwrap();

        // Replace audio file on disk so fstat length mismatches expected_revision at commit time.
        let mut truncated = (*audio_payload).clone();
        truncated.truncate(audio_payload.len() - 16);
        std::fs::write(&a_good_path, &truncated).unwrap();

        let outcome = commit_verified_local_backings(vec![v_verified, a_verified]);
        assert!(matches!(outcome, CommitBackingsOutcome::Ineligible));
        assert!(!v_stream.core.has_local_backing.load(Ordering::Acquire));
        assert!(!a_stream.core.has_local_backing.load(Ordering::Acquire));
        assert!(v_stream.core.local_backing.lock().unwrap().is_none());
        assert!(a_stream.core.local_backing.lock().unwrap().is_none());

        drop(v_stream);
        drop(a_stream);
        cancel_handoffs(&[v_uri, a_uri]);
        v_stop.store(true, Ordering::Release);
        a_stop.store(true, Ordering::Release);
    }

    #[test]
    fn commit_verified_local_backings_returns_needs_reverify_on_concurrent_block_and_commits_after_reverify()
     {
        use crate::replay_handoff::read_file_revision;

        let video_payload = Arc::new(make_payload(2 * 1024 * 1024));
        let audio_payload = Arc::new(make_payload(2 * 1024 * 1024));
        let v_status = Arc::new(AtomicUsize::new(0));
        let a_status = Arc::new(AtomicUsize::new(0));
        let (v_url, _, v_reqs, _, v_stop) = spawn_range_server(
            Arc::clone(&video_payload),
            true,
            Arc::clone(&v_status),
            None,
        );
        let (a_url, _, a_reqs, _, a_stop) = spawn_range_server_with_hook(
            Arc::clone(&audio_payload),
            true,
            Arc::clone(&a_status),
            None,
            |start| {
                if start >= 512 * 1024 {
                    Some("HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n")
                } else {
                    None
                }
            },
        );

        let mut v_spec = test_spec(v_url.clone(), false, true);
        v_spec.content_length = Some(video_payload.len() as u64);
        let mut a_spec = test_spec(a_url.clone(), true, true);
        a_spec.content_length = Some(audio_payload.len() as u64);

        let v_uri = register_handoff(v_spec);
        let a_uri = register_handoff(a_spec);
        let mut v_stream = YoutubeStream::open(&v_uri).unwrap();
        let mut a_stream = YoutubeStream::open(&a_uri).unwrap();

        let mut probe = [0u8; 4096];
        assert_eq!(
            read_exact_or_eof_stream(&mut v_stream, &mut probe).unwrap(),
            4096
        );
        assert_eq!(
            read_exact_or_eof_stream(&mut a_stream, &mut probe).unwrap(),
            4096
        );

        let dir = tempfile::tempdir().unwrap();
        let v_path = dir.path().join("video.mp4");
        let a_path = dir.path().join("audio.m4a");
        std::fs::write(&v_path, &*video_payload).unwrap();
        std::fs::write(&a_path, &*audio_payload).unwrap();
        let v_rev = read_file_revision(&v_path).unwrap();
        let a_rev = read_file_revision(&a_path).unwrap();
        let cancelled = AtomicBool::new(false);

        let v_verified =
            verify_local_backing_for_uri(&v_uri, &v_path, &v_rev, Some(&v_url), &cancelled)
                .unwrap();
        let a_verified =
            verify_local_backing_for_uri(&a_uri, &a_path, &a_rev, Some(&a_url), &cancelled)
                .unwrap();

        // Simulate a newly arriving unverified block in the audio stream before session commit.
        let tail_off = audio_payload.len() as u64 - 4096;
        {
            let mut state = a_stream.core.state.lock().unwrap();
            state.add_slice(
                tail_off,
                &audio_payload[tail_off as usize..],
                false,
                8 * 1024 * 1024,
            );
        }

        let pending = match commit_verified_local_backings(vec![v_verified, a_verified]) {
            CommitBackingsOutcome::NeedsReverify(pending) => pending,
            other => panic!("expected NeedsReverify, got {other:?}"),
        };
        assert!(!v_stream.core.has_local_backing.load(Ordering::Acquire));
        assert!(!a_stream.core.has_local_backing.load(Ordering::Acquire));
        assert!(v_stream.core.local_backing.lock().unwrap().is_none());
        assert!(a_stream.core.local_backing.lock().unwrap().is_none());

        let reverified = reverify_local_backings(pending, &cancelled).unwrap();
        let mut outcome = commit_verified_local_backings(reverified);
        for _ in 0..4 {
            match outcome {
                CommitBackingsOutcome::NeedsReverify(more) => {
                    let next = reverify_local_backings(more, &cancelled).unwrap();
                    outcome = commit_verified_local_backings(next);
                }
                _ => break,
            }
        }
        assert!(matches!(outcome, CommitBackingsOutcome::Committed));
        assert!(v_stream.core.has_local_backing.load(Ordering::Acquire));
        assert!(a_stream.core.has_local_backing.load(Ordering::Acquire));

        let v_after_commit = AfterCommit::start(&v_stream, &v_reqs);
        let a_after_commit = AfterCommit::start(&a_stream, &a_reqs);
        v_status.store(500, Ordering::Release);
        a_status.store(500, Ordering::Release);

        assert!(a_stream.seek_to(tail_off));
        assert_eq!(
            read_exact_or_eof_stream(&mut a_stream, &mut probe).unwrap(),
            4096
        );
        assert_eq!(probe, audio_payload[tail_off as usize..]);
        assert!(v_stream.seek_to(1024 * 1024));
        assert_eq!(
            read_exact_or_eof_stream(&mut v_stream, &mut probe).unwrap(),
            4096
        );
        assert_eq!(probe, video_payload[1024 * 1024..1024 * 1024 + 4096]);
        v_after_commit.assert_no_new_request(&v_stream);
        a_after_commit.assert_no_new_request(&a_stream);

        drop(v_stream);
        drop(a_stream);
        cancel_handoffs(&[v_uri, a_uri]);
        v_stop.store(true, Ordering::Release);
        a_stop.store(true, Ordering::Release);
    }
}
