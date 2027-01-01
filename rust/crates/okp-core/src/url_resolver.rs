//! Portable URL validation, `yt-dlp` discovery/invocation, format selection, and
//! error mapping shared across desktop shells.
//!
//! Direct media URLs (a known media or playlist extension, an HLS/DASH manifest,
//! or a non-web scheme such as `rtsp://` or `smb://`) play straight through
//! libmpv. Every other `http(s)` URL is treated as a web page and resolved via a
//! user-installed `yt-dlp` executable off the UI/event thread while preserving
//! the canonical original URL identity for history, playlist, status, retry, and
//! diagnostics. When `yt-dlp` reports a page as unsupported, playback falls back
//! to handing the URL to libmpv directly ([`falls_back_to_direct`]), so an
//! extension-less direct stream still plays.

pub mod youtube_playlist;

#[cfg(test)]
mod extractor_failure_tests;

use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::de::{Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::extractor_error::{self, ExtractorFailureClass};
use crate::media_formats;
use crate::network_media;
use crate::playback_failure::{PlaybackFailureDiagnostic, PlaybackFailureKind};
use crate::web_page::WebPage;
#[cfg(windows)]
use crate::windows_job::ToolJob;
use crate::youtube_access::{self, AccessStep, SignInOffer};
use crate::youtube_open::{self, YOUTUBE_RESOLVER};

/// Default `yt-dlp` format selector when neither the user nor a site-specific
/// policy overrides it. Capped at 1080p: an uncapped pick on YouTube is often
/// 2160p AV1, which delays the first frame by tens of seconds.
pub const DEFAULT_YTDL_FORMAT: &str =
    "bestvideo[height<=1080]+bestaudio/best[height<=1080]/bestvideo+bestaudio/best";

macro_rules! youtube_tagged_audio {
    ($video:expr, $muxed:expr) => {
        concat!(
            $video,
            "+bestaudio[language_preference>=10]/",
            $muxed,
            "[language_preference>=10]/",
            $video,
            "+bestaudio[format_note~='(?i)\\(original\\)']/",
            $muxed,
            "[format_note~='(?i)\\(original\\)']/",
            $video,
            "+bestaudio[language_preference>=5][format_note!~=?'(?i)dub|descriptive']/",
            $muxed,
            "[language_preference>=5][format_note!~=?'(?i)dub|descriptive']/",
            $video,
            "+bestaudio[format_note~='(?i)\\(default\\)'][format_note!~=?'(?i)dub|descriptive']/",
            $muxed,
            "[format_note~='(?i)\\(default\\)'][format_note!~=?'(?i)dub|descriptive']/",
        )
    };
}

macro_rules! youtube_audio_defaults {
    ($video:expr, $muxed:expr) => {
        concat!(
            youtube_tagged_audio!($video, $muxed),
            $video,
            "+bestaudio/",
            $muxed
        )
    };
}

// yt-dlp reports WIDTHxHEIGHT, HEIGHTp, or WIDTHx? in the resolution field.
macro_rules! capped_youtube_video {
    ($kind:literal) => {
        concat!(
            $kind,
            "[resolution~='^(?:(?:[1-9][0-9]{0,2}|10[0-7][0-9]|1080)x[0-9]+|[0-9]+x(?:[1-9][0-9]{0,2}|10[0-7][0-9]|1080)|(?:[1-9][0-9]{0,2}|10[0-7][0-9]|1080)p)$']"
        )
    };
}

/// Built-in selector used by saved copies before the short-side cap.
pub const LEGACY_YOUTUBE_VOD_FORMAT: &str = concat!(
    youtube_audio_defaults!("bestvideo[height<=1080]", "best[height<=1080]"),
    "/",
    youtube_audio_defaults!("bestvideo", "best")
);

/// Built-in YouTube VOD selector and cache identity.
pub const YOUTUBE_ORIGINAL_VOD_FORMAT: &str = concat!(
    youtube_audio_defaults!(
        capped_youtube_video!("bestvideo"),
        capped_youtube_video!("best")
    ),
    "/",
    youtube_audio_defaults!("bestvideo", "best")
);

/// Built-in cache identities used by earlier releases.
pub const LEGACY_REPLAY_SELECTORS: [Option<&str>; 4] = [
    None,
    Some(DEFAULT_YTDL_FORMAT),
    Some(LEGACY_YOUTUBE_VOD_FORMAT),
    Some(YOUTUBE_ORIGINAL_VOD_FORMAT),
];

/// Prefer the viewer's language for YouTube VOD, then use the built-in audio tiers.
pub fn youtube_vod_format(language: &str) -> String {
    let Some(tag) = crate::settings_store::audio_language(language).filter(|tag| !tag.is_empty())
    else {
        return YOUTUBE_ORIGINAL_VOD_FORMAT.to_owned();
    };
    let (primary, region) = tag.split_once('-').unwrap_or((&tag, ""));
    let language = crate::subtitle_sidecars::Language::of_code(primary);
    let codes = language.map_or_else(|| primary.to_owned(), |language| language.codes().join("|"));
    let primary_filter = format!("[language~='(?i)^(?:{codes})(?!.*-desc$)(?:-|$)']");
    let regional_filter = (!region.is_empty())
        .then(|| format!("[language~='(?i)^(?:{codes})(?!.*-desc$)-{region}(?:-|$)']"));
    let tiers = |video: &str, muxed: &str| {
        regional_filter
            .iter()
            .chain(std::iter::once(&primary_filter))
            .map(|filter| format!("{video}+bestaudio{filter}/{muxed}{filter}/"))
            .collect::<String>()
    };
    let video = capped_youtube_video!("bestvideo");
    let muxed = capped_youtube_video!("best");
    format!(
        "{}{}{}{video}+bestaudio/{muxed}/{}",
        tiers(video, muxed),
        youtube_tagged_audio!(
            capped_youtube_video!("bestvideo"),
            capped_youtube_video!("best")
        ),
        tiers("bestvideo", "best"),
        youtube_audio_defaults!("bestvideo", "best"),
    )
}

pub(crate) fn is_default_vod_format(format: &str) -> bool {
    format == DEFAULT_YTDL_FORMAT
        || format.contains(youtube_tagged_audio!(
            capped_youtube_video!("bestvideo"),
            capped_youtube_video!("best")
        )) && format.ends_with(youtube_audio_defaults!("bestvideo", "best"))
}

/// Default bounded timeout for resolving a page URL through `yt-dlp`.
pub const DEFAULT_RESOLVE_TIMEOUT_MS: u64 = 25_000;

/// Canonical validation notice when the user submits text that is not a playable URL.
pub const INVALID_URL_NOTICE: &str = "Enter a valid stream URL";

/// Canonical placeholder shown in the Open URL input surface.
pub const OPEN_URL_PLACEHOLDER: &str = "https://example.com/video.mkv";

/// The `-J` metadata of one long YouTube video with every format and every
/// automatic-caption language runs past 11 MiB with current yt-dlp; 8 MiB
/// rejected such videos as "more metadata than OK Player can safely inspect".
pub(crate) const MAX_STDOUT_BYTES: usize = 64 * 1024 * 1024;
const MAX_STDERR_BYTES: usize = 64 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(5);
#[cfg(unix)]
const TERM_GRACE: Duration = Duration::from_millis(300);
const STANDBY_MAX_AGE: Duration = Duration::from_secs(180);

/// How the session discovers or overrides `yt-dlp`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UrlResolverMode {
    /// Discover a user-installed `yt-dlp` on `PATH` and standard macOS locations.
    #[default]
    System,
    /// Report `yt-dlp` unavailable regardless of host state (deterministic testing).
    Missing,
    /// Invoke an explicit executable path (deterministic fake `yt-dlp` testing).
    Executable,
}

/// Active `yt-dlp` discovery and timeout configuration for a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlResolverConfig {
    pub mode: UrlResolverMode,
    pub executable: Option<PathBuf>,
    pub timeout_ms: u64,
    /// The player's own `yt-dlp` copy ([`crate::managed_yt_dlp`]), which
    /// [`UrlResolverMode::System`] prefers over `PATH` once it is installed.
    pub managed_executable: Option<PathBuf>,
}

impl Default for UrlResolverConfig {
    fn default() -> Self {
        Self {
            mode: UrlResolverMode::System,
            executable: None,
            timeout_ms: DEFAULT_RESOLVE_TIMEOUT_MS,
            managed_executable: None,
        }
    }
}

/// What the Open URL surface shows before submission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenUrlStateView {
    pub yt_dlp_available: bool,
    pub yt_dlp_hint: String,
    pub placeholder: String,
}

impl OpenUrlStateView {
    #[must_use]
    pub fn new(yt_dlp_available: bool) -> Self {
        Self {
            yt_dlp_available,
            yt_dlp_hint: youtube_open::youtube_support_hint(yt_dlp_available),
            placeholder: OPEN_URL_PLACEHOLDER.to_owned(),
        }
    }

    /// The player's own `yt-dlp` is being installed for the first time: page
    /// links are accepted and wait for it.
    #[must_use]
    pub fn preparing() -> Self {
        Self {
            yt_dlp_available: true,
            yt_dlp_hint: youtube_open::youtube_support_preparing_hint(),
            placeholder: OPEN_URL_PLACEHOLDER.to_owned(),
        }
    }
}

/// What opening user-supplied URL text does (from Open URL modal, paste, or drop).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum OpenUrlPlan {
    /// A direct stream URL played straight through libmpv.
    PlayDirect { url: String },
    /// A web page URL with `yt-dlp` available to resolve it.
    PlayResolved { url: String },
    /// A page URL of a site that only plays through `yt-dlp` (YouTube, X),
    /// which is not available on this host.
    ToolingMissing { url: String, message: String },
    /// Not a playable stream URL.
    Invalid { message: String },
}

/// Resolved playback target produced by `yt-dlp` for one canonical page URL.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedUrlStream {
    pub original_url: String,
    pub media_url: String,
    pub audio_url: Option<String>,
    pub title: Option<String>,
    /// Public metadata for the original YouTube video, kept in memory only.
    pub youtube: Option<youtube_access::YoutubeVideo>,
    /// The same for a Facebook or Instagram video.
    pub web_page: Option<WebPage>,
    pub duration: Option<f64>,
    pub is_live: bool,
    pub user_agent: Option<String>,
    pub referrer: Option<String>,
    /// The page's own chapters (YouTube's "In this video" sections), sorted by
    /// start. The resolved media URL carries none, so the engine hands these
    /// to libmpv alongside it.
    pub chapters: Vec<ResolvedChapter>,
    /// The page's poster image (`thumbnail`, else the best of `thumbnails`):
    /// an `http(s)` address the session may download for History.
    pub thumbnail_url: Option<String>,
    /// A bounded, in-memory plan for chapter previews. Never serialized.
    pub storyboard: Option<crate::youtube_storyboard::Storyboard>,
    /// The whole-timeline storyboard plan for seek hover previews, in memory only.
    pub storyboard_timeline:
        Option<std::sync::Arc<crate::youtube_storyboard_timeline::StoryboardTimeline>>,
    /// Exact byte length of `media_url` when reported by the resolver.
    pub media_content_length: Option<u64>,
    /// Exact byte length of `audio_url` when reported by the resolver.
    pub audio_content_length: Option<u64>,
    /// Sanitized container extension hint for `media_url`.
    pub media_ext: Option<String>,
    /// Sanitized container extension hint for `audio_url`.
    pub audio_ext: Option<String>,
    /// Pixel height of the selected video track when reported (`None` for audio-only or unknown).
    pub video_height: Option<u64>,
    /// Pixel width of the selected video track when reported.
    pub video_width: Option<u64>,
    /// The same picture in AV1, when `media_url` is H.264 and the page has both.
    pub av1: Option<Av1Video>,
}

impl ResolvedUrlStream {
    pub(crate) fn video_short_side(&self) -> Option<u64> {
        self.video_height.into_iter().chain(self.video_width).min()
    }
}

/// An AV1 track that can take the place of the H.264 one: as tall, as many frames, the same
/// dynamic range and the same client. The sound stays. YouTube's H.264 file of a video can have its
/// frames at the wrong time, while the others are right (#797).
#[derive(Debug, Clone, PartialEq)]
pub struct Av1Video {
    pub media_url: String,
    pub content_length: Option<u64>,
    pub ext: Option<String>,
}

/// One chapter the extractor reported for a page.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedChapter {
    pub start: f64,
    pub title: Option<String>,
}

impl ResolvedUrlStream {
    /// Both the guest player and yt-dlp keep the page URL even when the
    /// media comes from a CDN. Leave streams of unknown length alone.
    pub fn is_youtube_vod(&self) -> bool {
        !self.is_live
            && self.duration.is_some_and(|s| s.is_finite() && s > 0.0)
            && youtube_open::is_youtube_url(&self.original_url)
    }

    /// Play the AV1 track instead of the H.264 one. False, and nothing changes, without one.
    pub fn choose_av1(&mut self) -> bool {
        let Some(av1) = self.av1.take() else {
            return false;
        };
        self.media_url = av1.media_url;
        self.media_content_length = av1.content_length;
        self.media_ext = av1.ext;
        true
    }

    /// The chapters as an FFmpeg metadata document, the format libmpv's
    /// `chapters-file` option reads; `None` without representable chapters.
    pub fn chapters_ffmetadata(&self) -> Option<String> {
        chapters_to_ffmetadata(&self.chapters, self.duration)
    }
}

/// Smallest `f64` strictly above `i64::MAX` (`2^63`, exact in IEEE 754 `f64`).
/// FFmpeg parses FFmetadata `START`/`END` as signed 64-bit integers (`int64_t`),
/// and macOS `BookmarkThumbnails` keys thumbnails by `Int64` milliseconds.
const MAX_EXCLUSIVE_CHAPTER_MILLIS: f64 = 9_223_372_036_854_775_808.0;

/// Checked conversion from finite nonnegative seconds to milliseconds within
/// the signed 64-bit range shared by FFmetadata and macOS thumbnail cache keys.
fn checked_seconds_to_millis(seconds: f64) -> Option<u64> {
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    let millis = (seconds * 1000.0).round();
    if !(0.0..MAX_EXCLUSIVE_CHAPTER_MILLIS).contains(&millis) {
        return None;
    }
    Some(millis as u64)
}

/// Format chapters as an FFmpeg metadata document (`;FFMETADATA1`), skipping
/// chapters whose start timestamp is negative, non-finite, or outside the
/// representable millisecond range.
pub fn chapters_to_ffmetadata(
    chapters: &[ResolvedChapter],
    duration: Option<f64>,
) -> Option<String> {
    let valid: Vec<(u64, Option<&str>)> = chapters
        .iter()
        .filter_map(|chapter| {
            checked_seconds_to_millis(chapter.start).map(|start| (start, chapter.title.as_deref()))
        })
        .collect();
    if valid.is_empty() {
        return None;
    }
    let duration_ms = duration.and_then(checked_seconds_to_millis);
    let mut text = String::from(";FFMETADATA1\n");
    for (index, &(start, title)) in valid.iter().enumerate() {
        let end = valid
            .get(index + 1)
            .map(|&(next_start, _)| next_start)
            .or(duration_ms)
            .filter(|&end| end > start)
            .unwrap_or_else(|| start.saturating_add(1));
        text.push_str(&format!(
            "[CHAPTER]\nTIMEBASE=1/1000\nSTART={start}\nEND={end}\n"
        ));
        if let Some(title) = title {
            text.push_str("title=");
            text.push_str(&escape_ffmetadata(title));
            text.push('\n');
        }
    }
    Some(text)
}

/// Escape the characters FFmpeg's metadata format treats as syntax.
pub(crate) fn escape_ffmetadata(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '=' | ';' | '#' | '\\' | '\n' => {
                escaped.push('\\');
                escaped.push(character);
            }
            '\r' => {}
            other => escaped.push(other),
        }
    }
    escaped
}

/// Portable error categories produced during `yt-dlp` discovery or resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrlResolveError {
    ToolMissing,
    /// `yt-dlp` has no extractor for this URL ("Unsupported URL").
    Unsupported {
        detail: String,
    },
    OutdatedResolver {
        detail: String,
    },
    /// YouTube answered "Sign in to confirm you're not a bot" (#1117).
    /// `tried` lists the recovery steps that ran into it, and `sign_in` whether
    /// the card may offer the player's own YouTube sign-in
    /// ([`crate::youtube_access`]).
    BotWall {
        detail: String,
        tried: Vec<AccessStep>,
        sign_in: SignInOffer,
    },
    NotPlayableMedia {
        detail: String,
    },
    /// The site wants a signed-in account: a login, age or membership gate
    /// that is not YouTube's bot wall (#1251).
    SignInRequired {
        detail: String,
    },
    TimedOut,
    Cancelled,
    Failed {
        detail: String,
    },
}

impl UrlResolveError {
    /// The failure's class for the log and the card (#1251).
    #[must_use]
    pub fn failure_class(&self) -> ExtractorFailureClass {
        match self {
            Self::ToolMissing => ExtractorFailureClass::ToolMissing,
            Self::Unsupported { .. } => ExtractorFailureClass::Unsupported,
            Self::OutdatedResolver { .. } => ExtractorFailureClass::OutdatedExtractor,
            Self::BotWall { .. } => ExtractorFailureClass::BotCheck,
            Self::NotPlayableMedia { .. } => ExtractorFailureClass::Unavailable,
            Self::SignInRequired { .. } => ExtractorFailureClass::SignInRequired,
            Self::TimedOut => ExtractorFailureClass::TimedOut,
            Self::Cancelled => ExtractorFailureClass::Cancelled,
            Self::Failed { .. } => ExtractorFailureClass::ExtractorError,
        }
    }

    /// The sanitized reason `yt-dlp` (or the resolver) gave, if any.
    #[must_use]
    pub fn reason(&self) -> Option<String> {
        let detail = match self {
            Self::Unsupported { detail }
            | Self::OutdatedResolver { detail }
            | Self::BotWall { detail, .. }
            | Self::NotPlayableMedia { detail }
            | Self::SignInRequired { detail }
            | Self::Failed { detail } => detail,
            Self::ToolMissing => return Some(format!("{YOUTUBE_RESOLVER} is not installed.")),
            Self::TimedOut => {
                return Some("yt-dlp timed out while resolving the stream.".to_owned());
            }
            Self::Cancelled => return None,
        };
        let reason = extractor_error::sanitize_extractor_reason(detail);
        (!reason.is_empty()).then_some(reason)
    }

    /// One application-log line naming the class and the sanitized reason,
    /// never cookies, tokens, headers or private query parameters.
    #[must_use]
    pub fn log_line(&self) -> String {
        let class = self.failure_class().as_str();
        match self.reason() {
            Some(reason) => format!("yt-dlp resolve failed: class={class} reason=\"{reason}\""),
            None => format!("yt-dlp resolve failed: class={class}"),
        }
    }
}

/// Cancellation handle shared between the session and an in-flight `yt-dlp` worker.
#[derive(Default)]
pub struct ResolveControl {
    cancelled: AtomicBool,
    /// A private session began during this lookup ([`Self::withdraw_viewer_cookies`]).
    viewer_cookies_withdrawn: AtomicBool,
    #[cfg(unix)]
    process_group: Mutex<Option<libc::pid_t>>,
    /// The running `yt-dlp` with everything it started.
    #[cfg(windows)]
    job: Mutex<Option<ToolJob>>,
}

impl ResolveControl {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) -> bool {
        if self.cancelled.swap(true, Ordering::AcqRel) {
            return false;
        }
        #[cfg(unix)]
        self.signal_process_group(libc::SIGTERM);
        #[cfg(windows)]
        self.stop_job();
        true
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// From now on no `yt-dlp` of this lookup starts with the viewer's cookies, and one that
    /// runs with them is stopped. The lookup goes on without them. There is no way back: the
    /// cookies stay out of this lookup also when the private session ends before it does.
    pub fn withdraw_viewer_cookies(&self) {
        self.viewer_cookies_withdrawn.store(true, Ordering::Release);
    }

    #[must_use]
    pub fn viewer_cookies_withdrawn(&self) -> bool {
        self.viewer_cookies_withdrawn.load(Ordering::Acquire)
    }

    /// Whether a run with these arguments may not start, or go on.
    fn refuses(&self, args: &[String]) -> bool {
        self.viewer_cookies_withdrawn()
            && args
                .iter()
                .any(|arg| arg == "--cookies" || arg == "--cookies-from-browser")
    }

    #[cfg(unix)]
    fn register_pid(&self, pid: u32) -> io::Result<()> {
        let pid = libc::pid_t::try_from(pid)
            .map_err(|_| io::Error::other("child process id is outside pid_t range"))?;
        *self
            .process_group
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(pid);
        if self.is_cancelled() {
            self.signal_process_group(libc::SIGTERM);
        }
        Ok(())
    }

    #[cfg(unix)]
    fn clear_pid(&self, pid: u32) {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return;
        };
        let mut active = self
            .process_group
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *active == Some(pid) {
            *active = None;
        }
    }

    #[cfg(unix)]
    fn signal_process_group(&self, signal: libc::c_int) {
        let active = self
            .process_group
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(pid) = *active {
            // SAFETY: child calls setpgid(0, 0) in pre_exec, so -pid targets only
            // this child's process group while the lock guards against PID reuse.
            unsafe {
                libc::kill(-pid, signal);
            }
        }
    }

    #[cfg(windows)]
    fn job(&self) -> std::sync::MutexGuard<'_, Option<ToolJob>> {
        self.job
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[cfg(windows)]
    fn register_job(&self, job: ToolJob) {
        *self.job() = Some(job);
        if self.is_cancelled() {
            self.stop_job();
        }
    }

    #[cfg(windows)]
    fn stop_job(&self) {
        if let Some(job) = &*self.job() {
            job.stop();
        }
    }

    /// The run is over. Clearing up after it can take a moment, so the lock is not held
    /// meanwhile: `cancel` never waits.
    #[cfg(windows)]
    fn clear_job(&self) {
        let job = self.job().take();
        drop(job);
    }
}

/// How a playable URL reaches the engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlRoute {
    /// Direct media: a known media/playlist extension, an HLS/DASH manifest, or
    /// a non-web scheme (`rtsp`, `smb`, …). Handed to libmpv as is.
    Direct,
    /// A web page resolved through `yt-dlp` when it is available. Without it,
    /// or when `yt-dlp` reports the URL as unsupported, libmpv gets the URL.
    Page,
    /// A page of a site that only plays through `yt-dlp` (YouTube, X/Twitter).
    ExtractorOnly,
}

/// Path extensions of playlists, adaptive manifests, and raw video streams
/// libmpv opens directly without going through `yt-dlp`.
const DIRECT_STREAM_EXTENSIONS: &[&str] = &[
    "m3u8", "m3u", "mpd", "pls", "ism", "isml", "f4m", "y4m", "mjpg", "mjpeg",
];

/// Classify `url` into its [`UrlRoute`].
#[must_use]
pub fn url_route(url: &str) -> UrlRoute {
    let url = url.trim();
    if youtube_open::is_youtube_url(url) || network_media::is_x_twitter_url(url) {
        return UrlRoute::ExtractorOnly;
    }
    let is_web = url.split_once("://").is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
    });
    if !is_web || media_formats::is_direct_media_url(url) || has_direct_stream_extension(url) {
        return UrlRoute::Direct;
    }
    UrlRoute::Page
}

fn has_direct_stream_extension(url: &str) -> bool {
    let Some(segment) = media_formats::url_last_segment(url) else {
        return false;
    };
    let name = media_formats::percent_decode_lenient(segment);
    let Some(dot) = name.iter().rposition(|byte| *byte == b'.') else {
        return false;
    };
    let extension = &name[dot + 1..];
    DIRECT_STREAM_EXTENSIONS
        .iter()
        .any(|known| extension.eq_ignore_ascii_case(known.as_bytes()))
}

/// True when `url` resolves through `yt-dlp` (when available) rather than
/// streaming directly through libmpv: every web page URL.
#[must_use]
pub fn needs_yt_dlp(url: &str) -> bool {
    url_route(url) != UrlRoute::Direct
}

/// True when `url` cannot play without `yt-dlp` (YouTube, X/Twitter): a missing
/// tool is an error for it rather than a direct libmpv open.
#[must_use]
pub fn requires_yt_dlp(url: &str) -> bool {
    url_route(url) == UrlRoute::ExtractorOnly
}

/// True when a failed `yt-dlp` resolution of `url` should be retried as a
/// direct libmpv open: `yt-dlp` has no extractor for it and the site does not
/// need one, so the URL may be an extension-less direct stream.
#[must_use]
pub fn falls_back_to_direct(error: &UrlResolveError, url: &str) -> bool {
    matches!(error, UrlResolveError::Unsupported { .. }) && url_route(url) == UrlRoute::Page
}

/// Validate and classify user-supplied text for Open URL, paste, or drop.
#[must_use]
pub fn plan_open_url(raw: &str, resolver_available: bool) -> OpenUrlPlan {
    let trimmed = raw.trim();
    if !media_formats::is_playable_url(Some(trimmed)) {
        return OpenUrlPlan::Invalid {
            message: INVALID_URL_NOTICE.to_owned(),
        };
    }
    let url = trimmed.to_owned();
    match url_route(trimmed) {
        UrlRoute::Direct => OpenUrlPlan::PlayDirect { url },
        UrlRoute::Page | UrlRoute::ExtractorOnly if resolver_available => {
            OpenUrlPlan::PlayResolved { url }
        }
        UrlRoute::Page => OpenUrlPlan::PlayDirect { url },
        UrlRoute::ExtractorOnly => OpenUrlPlan::ToolingMissing {
            url,
            message: youtube_open::tooling_missing_notice(),
        },
    }
}

/// Select the `yt-dlp` format string for `url`, respecting explicit user
/// `ytdl-format` options first, then site policy, then the generic default.
#[must_use]
pub fn select_ytdl_format<'a>(
    url: &str,
    configured_options: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> String {
    network_media::url_load_options(url, configured_options)
        .ytdl_format()
        .unwrap_or_else(|| {
            if youtube_access::is_vod_watch_target(url) {
                YOUTUBE_ORIGINAL_VOD_FORMAT
            } else {
                DEFAULT_YTDL_FORMAT
            }
        })
        .to_owned()
}

/// Discover `yt-dlp` according to `config`.
#[must_use]
pub fn discover_yt_dlp(config: &UrlResolverConfig) -> Option<PathBuf> {
    let path_env = std::env::var_os("PATH");
    let extra_dirs = standard_user_tool_dirs();
    discover_yt_dlp_in(config, path_env.as_deref(), &extra_dirs)
}

/// Deterministic `yt-dlp` discovery over explicit `PATH` and fallback search directories.
#[must_use]
pub fn discover_yt_dlp_in(
    config: &UrlResolverConfig,
    path_env: Option<&OsStr>,
    extra_dirs: &[PathBuf],
) -> Option<PathBuf> {
    match config.mode {
        UrlResolverMode::Missing => None,
        UrlResolverMode::Executable => config
            .executable
            .as_ref()
            .filter(|path| is_executable_file(path))
            .cloned(),
        UrlResolverMode::System => {
            let name = format!("{YOUTUBE_RESOLVER}{}", std::env::consts::EXE_SUFFIX);
            if let Some(managed) = config
                .managed_executable
                .as_ref()
                .filter(|path| is_executable_file(path))
            {
                return Some(managed.clone());
            }
            if let Some(path_var) = path_env {
                for dir in std::env::split_paths(path_var) {
                    let candidate = dir.join(&name);
                    if is_executable_file(&candidate) {
                        return Some(candidate);
                    }
                }
            }
            for dir in extra_dirs {
                let candidate = dir.join(&name);
                if is_executable_file(&candidate) {
                    return Some(candidate);
                }
            }
            None
        }
    }
}

fn standard_user_tool_dirs() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        // GUI apps launched by Launch Services inherit a minimal PATH without
        // Homebrew, MacPorts, or user-local bin directories.
        let mut dirs = vec![
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
            PathBuf::from("/opt/local/bin"),
        ];
        if let Some(home) = std::env::var_os("HOME") {
            dirs.push(PathBuf::from(home).join(".local/bin"));
        }
        dirs
    }
    #[cfg(windows)]
    {
        // The installer puts a copy next to the player.
        std::env::current_exe()
            .ok()
            .and_then(|player| Some(player.parent()?.to_path_buf()))
            .into_iter()
            .collect()
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        Vec::new()
    }
}

/// True when `path` resolves (following symlinks) to a regular executable file.
#[must_use]
pub fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|meta| meta.is_file() && (meta.permissions().mode() & 0o111 != 0))
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        std::fs::metadata(path)
            .map(|meta| meta.is_file())
            .unwrap_or(false)
    }
}

/// Build the `yt-dlp` command-line arguments for resolving `url` with `format`.
/// The `extra` options (extractor arguments, a cookies file) are placed before
/// the `--` that ends the options.
#[must_use]
pub fn yt_dlp_resolve_args_with(url: &str, format: &str, extra: &[String]) -> Vec<String> {
    let mut args = yt_dlp_common_args(format, extra);
    args.push("--".to_owned());
    args.push(url.to_owned());
    args
}

/// Build the `yt-dlp` command-line arguments for a pre-warmed standby process
/// reading the URL from stdin (`--batch-file -`).
#[must_use]
pub fn yt_dlp_batch_args_with(format: &str, extra: &[String]) -> Vec<String> {
    let mut args = yt_dlp_common_args(format, extra);
    args.push("--batch-file".to_owned());
    args.push("-".to_owned());
    args
}

fn yt_dlp_common_args(format: &str, extra: &[String]) -> Vec<String> {
    let mut args = vec![
        "--no-playlist".to_owned(),
        "--no-warnings".to_owned(),
        "--skip-download".to_owned(),
        "--dump-single-json".to_owned(),
        "--socket-timeout".to_owned(),
        "15".to_owned(),
        "--format".to_owned(),
        format.to_owned(),
    ];
    args.extend(extra.iter().cloned());
    args
}

/// Exact spawn configuration identity for matching a pre-warmed [`StandbyYtDlp`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandbyKey {
    pub executable: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, OsString)>,
}

/// Shared holder for at most one pre-warmed idle `yt-dlp --batch-file -` worker.
pub type SharedStandby = Arc<Mutex<Option<StandbyYtDlp>>>;

type PipeResult = io::Result<(Vec<u8>, bool)>;

/// Pre-spawned idle `yt-dlp --batch-file -` process whose Python/ZipDir/plugin
/// bootstrap already finished before the user pressed Open.
pub struct StandbyYtDlp {
    key: StandbyKey,
    child: Child,
    stdin: Option<ChildStdin>,
    stdout_reader: Option<thread::JoinHandle<PipeResult>>,
    stderr_reader: Option<thread::JoinHandle<PipeResult>>,
    spawned_at: Instant,
    consumed: bool,
}

impl std::fmt::Debug for StandbyYtDlp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StandbyYtDlp")
            .field("consumed", &self.consumed)
            .field("age_ms", &self.spawned_at.elapsed().as_millis())
            .finish()
    }
}

impl StandbyYtDlp {
    /// True when `url` can be fed safely as a single line to `--batch-file -`.
    #[must_use]
    pub fn is_valid_batch_url(url: &str) -> bool {
        let trimmed = url.trim();
        !trimmed.is_empty()
            && !trimmed.starts_with(['#', ';', ']', '-'])
            && !url.contains(['\n', '\r', '\0'])
    }

    /// Spawn a standby `yt-dlp --batch-file -` worker waiting on stdin for one URL.
    #[must_use]
    pub fn spawn(key: StandbyKey) -> Option<Self> {
        let mut command = Command::new(&key.executable);
        command
            .args(&key.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (name, value) in &key.env {
            command.env(name, value);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: setpgid(0, 0) is async-signal-safe and isolates the standby
            // child in its own process group so Drop/cancellation cleans up yt-dlp
            // and any child helpers.
            unsafe {
                command.pre_exec(|| {
                    if libc::setpgid(0, 0) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        let mut child = crate::process_spawn::spawn(&mut command).ok()?;
        let stdin = child.stdin.take()?;
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let stdout_reader = thread::spawn(move || read_bounded(stdout_pipe, MAX_STDOUT_BYTES));
        let stderr_reader = thread::spawn(move || read_bounded(stderr_pipe, MAX_STDERR_BYTES));
        Some(Self {
            key,
            child,
            stdin: Some(stdin),
            stdout_reader: Some(stdout_reader),
            stderr_reader: Some(stderr_reader),
            spawned_at: Instant::now(),
            consumed: false,
        })
    }

    /// True if this standby expired or exited on its own and should be reaped.
    pub fn is_expired_or_dead(&mut self) -> bool {
        self.spawned_at.elapsed() >= STANDBY_MAX_AGE || !matches!(self.child.try_wait(), Ok(None))
    }

    /// True if this standby matches `expected`, is fresh, and is still waiting on stdin.
    pub fn matches_and_alive(&mut self, expected: &StandbyKey) -> bool {
        self.key == *expected && !self.is_expired_or_dead()
    }

    /// Consume the standby worker by feeding `url` + EOF and parsing its JSON output.
    pub fn resolve_url(
        mut self,
        url: &str,
        format: &str,
        timeout: Duration,
        control: &ResolveControl,
    ) -> Result<ResolvedUrlStream, UrlResolveError> {
        if control.is_cancelled() {
            return Err(UrlResolveError::Cancelled);
        }
        let pid = self.child.id();
        #[cfg(unix)]
        if let Err(error) = control.register_pid(pid) {
            kill_and_wait_standby(&mut self.child);
            self.consumed = true;
            return Err(UrlResolveError::Failed {
                detail: format!("Could not track yt-dlp process: {error}"),
            });
        }
        let Some(mut stdin) = self.stdin.take() else {
            #[cfg(unix)]
            control.clear_pid(pid);
            kill_and_wait_standby(&mut self.child);
            self.consumed = true;
            return Err(UrlResolveError::Failed {
                detail: "yt-dlp standby pipe already closed.".to_owned(),
            });
        };
        if let Err(error) = stdin
            .write_all(url.as_bytes())
            .and_then(|()| stdin.write_all(b"\n"))
            .and_then(|()| stdin.flush())
        {
            drop(stdin);
            #[cfg(unix)]
            control.clear_pid(pid);
            kill_and_wait_standby(&mut self.child);
            self.consumed = true;
            if control.is_cancelled() {
                return Err(UrlResolveError::Cancelled);
            }
            return Err(UrlResolveError::Failed {
                detail: format!("yt-dlp standby write failed: {error}"),
            });
        }
        drop(stdin);
        self.consumed = true;
        let stdout_reader = self
            .stdout_reader
            .take()
            .expect("stdout_reader present until resolve_url");
        let stderr_reader = self
            .stderr_reader
            .take()
            .expect("stderr_reader present until resolve_url");
        let stdout = await_yt_dlp_child(
            &mut self.child,
            &[],
            pid,
            stdout_reader,
            stderr_reader,
            timeout,
            control,
        )?;
        parse_yt_dlp_json_with_format_policy(&stdout, url, is_default_vod_format(format))
    }
}

impl Drop for StandbyYtDlp {
    fn drop(&mut self) {
        drop(self.stdin.take());
        if !self.consumed {
            kill_and_wait_standby(&mut self.child);
        }
        if let Some(handle) = self.stdout_reader.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.stderr_reader.take() {
            let _ = handle.join();
        }
    }
}

fn kill_and_wait_standby(child: &mut Child) {
    #[cfg(unix)]
    if let Ok(pgid) = i32::try_from(child.id()) {
        // SAFETY: standby child called setpgid(0, 0) in pre_exec.
        unsafe {
            let _ = libc::kill(-pgid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Run `executable` (`yt-dlp`) off-thread to resolve `url` into playable stream(s).
pub fn resolve_with_yt_dlp(
    executable: &Path,
    url: &str,
    format: &str,
    timeout: Duration,
    control: &Arc<ResolveControl>,
) -> Result<ResolvedUrlStream, UrlResolveError> {
    resolve_with_yt_dlp_args_and_env(executable, url, format, timeout, control, &[], &[])
}

/// [`resolve_with_yt_dlp`] with `extra` `yt-dlp` options
/// ([`yt_dlp_resolve_args_with`]) and environment overrides applied only to the
/// spawned `yt-dlp` process (e.g. an isolated or allowed `DENO_DIR`).
pub fn resolve_with_yt_dlp_args_and_env(
    executable: &Path,
    url: &str,
    format: &str,
    timeout: Duration,
    control: &Arc<ResolveControl>,
    extra: &[String],
    extra_env: &[(&str, &OsStr)],
) -> Result<ResolvedUrlStream, UrlResolveError> {
    let args = yt_dlp_resolve_args_with(url, format, extra);
    let stdout = run_yt_dlp_with_env(
        executable,
        &args,
        timeout,
        control,
        MAX_STDOUT_BYTES,
        extra_env,
    )?;
    parse_yt_dlp_json_with_format_policy(&stdout, url, is_default_vod_format(format))
}

/// Both stream and flat playlist lookups use the configured executable, process
/// group, deadline and output limits. A flat entry is never a playable stream.
fn run_yt_dlp(
    executable: &Path,
    args: &[String],
    timeout: Duration,
    control: &ResolveControl,
    stdout_limit: usize,
) -> Result<String, UrlResolveError> {
    run_yt_dlp_with_env(executable, args, timeout, control, stdout_limit, &[])
}

fn run_yt_dlp_with_env(
    executable: &Path,
    args: &[String],
    timeout: Duration,
    control: &ResolveControl,
    stdout_limit: usize,
    extra_env: &[(&str, &OsStr)],
) -> Result<String, UrlResolveError> {
    if control.is_cancelled() {
        return Err(UrlResolveError::Cancelled);
    }
    if control.refuses(args) {
        return Err(cookies_withdrawn());
    }

    let mut command = Command::new(executable);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in extra_env {
        command.env(key, value);
    }
    // yt-dlp copies the whole cookie database of the browser into its temporary folder, and
    // leaves the copy there when it is stopped. The folder goes when this function returns:
    // whatever ran in it has ended by then.
    let own_temp = args
        .iter()
        .any(|arg| arg == "--cookies-from-browser")
        .then(|| tempfile::Builder::new().prefix("okp-yt-dlp-").tempdir())
        .transpose()
        .map_err(|error| UrlResolveError::Failed {
            detail: format!("Could not make a temporary folder for yt-dlp: {error}"),
        })?;
    if let Some(own) = &own_temp {
        for key in ["TMPDIR", "TMP", "TEMP"] {
            command.env(key, own.path());
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setpgid(0, 0) is async-signal-safe and isolates the child in its
        // own process group so cancellation kills yt-dlp and any helper subprocesses.
        unsafe {
            command.pre_exec(|| {
                if libc::setpgid(0, 0) != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    #[cfg(windows)]
    let job = ToolJob::prepare(&mut command, false).map_err(|error| UrlResolveError::Failed {
        detail: format!("yt-dlp could not be started: {error}"),
    })?;

    let mut child = crate::process_spawn::spawn(&mut command).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            UrlResolveError::ToolMissing
        } else {
            UrlResolveError::Failed {
                detail: format!("yt-dlp could not be started: {error}"),
            }
        }
    })?;

    let pid = child.id();
    #[cfg(unix)]
    if let Err(error) = control.register_pid(pid) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(UrlResolveError::Failed {
            detail: format!("Could not track yt-dlp process: {error}"),
        });
    }
    #[cfg(windows)]
    {
        if let Err(error) = job.adopt(&child) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(UrlResolveError::Failed {
                detail: format!("Could not track yt-dlp process: {error}"),
            });
        }
        control.register_job(job);
    }

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_reader = thread::spawn(move || read_bounded(stdout_pipe, stdout_limit));
    let stderr_reader = thread::spawn(move || read_bounded(stderr_pipe, MAX_STDERR_BYTES));
    await_yt_dlp_child(
        &mut child,
        args,
        pid,
        stdout_reader,
        stderr_reader,
        timeout,
        control,
    )
}

fn cookies_withdrawn() -> UrlResolveError {
    UrlResolveError::Failed {
        detail: "A private session does not use your YouTube cookies.".to_owned(),
    }
}

fn await_yt_dlp_child(
    child: &mut Child,
    args: &[String],
    pid: u32,
    stdout_reader: thread::JoinHandle<PipeResult>,
    stderr_reader: thread::JoinHandle<PipeResult>,
    timeout: Duration,
    control: &ResolveControl,
) -> Result<String, UrlResolveError> {
    let deadline = Instant::now() + timeout;
    let outcome: Result<ExitStatus, UrlResolveError> = loop {
        if control.is_cancelled() {
            terminate_child(child, control);
            break Err(UrlResolveError::Cancelled);
        }
        if control.refuses(args) {
            terminate_child(child, control);
            break Err(cookies_withdrawn());
        }
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    terminate_child(child, control);
                    break Err(UrlResolveError::TimedOut);
                }
                thread::sleep(POLL_INTERVAL);
            }
            Err(error) => {
                terminate_child(child, control);
                break Err(UrlResolveError::Failed {
                    detail: format!("yt-dlp wait failed: {error}"),
                });
            }
        }
    };

    #[cfg(unix)]
    control.clear_pid(pid);
    #[cfg(not(unix))]
    let _ = pid;

    let stdout = stdout_reader
        .join()
        .unwrap_or_else(|_| Err(io::Error::other("stdout reader panicked")));
    let stderr = stderr_reader
        .join()
        .unwrap_or_else(|_| Err(io::Error::other("stderr reader panicked")));
    #[cfg(windows)]
    control.clear_job();

    let status = outcome?;
    if control.is_cancelled() {
        return Err(UrlResolveError::Cancelled);
    }

    let stderr_text = stderr
        .map(|(bytes, _)| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default();

    if !status.success() {
        return Err(classify_yt_dlp_stderr(&stderr_text, status.code()));
    }

    let (stdout_bytes, truncated) = stdout.map_err(|error| UrlResolveError::Failed {
        detail: format!("Failed reading yt-dlp output: {error}"),
    })?;
    if truncated {
        return Err(UrlResolveError::Failed {
            detail: "yt-dlp returned more metadata than OK Player can safely inspect.".to_owned(),
        });
    }

    String::from_utf8(stdout_bytes).map_err(|_| UrlResolveError::Failed {
        detail: "yt-dlp returned non-UTF-8 metadata.".to_owned(),
    })
}

fn terminate_child(child: &mut std::process::Child, control: &ResolveControl) {
    #[cfg(unix)]
    {
        control.signal_process_group(libc::SIGTERM);
        let grace = Instant::now() + TERM_GRACE;
        while Instant::now() < grace {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            thread::sleep(POLL_INTERVAL);
        }
        control.signal_process_group(libc::SIGKILL);
    }
    #[cfg(windows)]
    control.stop_job();
    #[cfg(not(any(unix, windows)))]
    let _ = control;
    let _ = child.kill();
    let _ = child.wait();
}

fn read_bounded(pipe: Option<impl Read>, limit: usize) -> io::Result<(Vec<u8>, bool)> {
    let Some(mut pipe) = pipe else {
        return Ok((Vec::new(), false));
    };
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    let mut truncated = false;
    loop {
        let read = pipe.read(&mut buf)?;
        if read == 0 {
            break;
        }
        let remaining = limit.saturating_sub(out.len());
        if remaining > 0 {
            let take = read.min(remaining);
            out.extend_from_slice(&buf[..take]);
        }
        if read > remaining {
            truncated = true;
        }
    }
    Ok((out, truncated))
}

/// Parse `yt-dlp --dump-single-json` output into a validated [`ResolvedUrlStream`].
pub fn parse_yt_dlp_json(
    raw: &str,
    original_url: &str,
) -> Result<ResolvedUrlStream, UrlResolveError> {
    parse_yt_dlp_json_with_format_policy(raw, original_url, true)
}

/// Like [`parse_yt_dlp_json`], but skips the default equal-quality H.264 tie-break
/// whenever the caller requested a custom `ytdl-format`.
pub fn parse_yt_dlp_json_with_format_policy(
    raw: &str,
    original_url: &str,
    allow_h264_tie_break: bool,
) -> Result<ResolvedUrlStream, UrlResolveError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(UrlResolveError::NotPlayableMedia {
            detail: "yt-dlp returned no stream metadata.".to_owned(),
        });
    }
    let root = match serde_json::from_str::<RawRootJson>(trimmed) {
        Ok(RawRootJson::Object(root)) => root,
        Ok(RawRootJson::NonObject) => {
            return Err(UrlResolveError::NotPlayableMedia {
                detail: "This link does not contain a playable video or audio stream.".to_owned(),
            });
        }
        Err(_) => {
            return Err(UrlResolveError::Failed {
                detail: "yt-dlp returned unreadable JSON metadata.".to_owned(),
            });
        }
    };
    let (entry_storage, post) = root.into_entry();
    let Some(entry) = entry_storage else {
        return Err(UrlResolveError::NotPlayableMedia {
            detail: "This link does not contain a playable video or audio stream.".to_owned(),
        });
    };

    let title = non_empty_str_slice(entry.title.as_deref());
    let is_live = entry.is_live.unwrap_or(false)
        || entry
            .live_status
            .as_deref()
            .is_some_and(|status| status.eq_ignore_ascii_case("is_live"));
    let duration = if is_live {
        None
    } else {
        entry
            .duration
            .filter(|value| value.is_finite() && *value > 0.0)
    };
    let allow_vod_h264_tie_break = allow_h264_tie_break
        && !is_live
        && duration.is_some_and(|d| d.is_finite() && d > 0.0)
        && youtube_open::is_youtube_url(original_url);

    let chapters = if is_live {
        Vec::new()
    } else {
        collect_sorted_chapters(
            entry
                .chapters
                .as_deref()
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|chapter| Some((chapter.start_time?, chapter.title.as_deref()))),
        )
    };

    // A playlist page's entry may carry no picture of its own; the page's then stands in.
    let thumbnail_url = extract_thumbnail(entry.thumbnail.as_deref(), entry.thumbnails.as_deref())
        .or_else(|| {
            let post = post.as_ref()?;
            extract_thumbnail(post.thumbnail.as_deref(), post.thumbnails.as_deref())
        });
    let streams = extract_streams(&entry, allow_vod_h264_tie_break)?;
    let top_headers = entry.http_headers.as_ref();
    let user_agent = streams
        .headers
        .and_then(|h| h.user_agent.clone())
        .or_else(|| top_headers.and_then(|h| h.user_agent.clone()));
    let referrer = streams
        .headers
        .and_then(|h| h.referer.clone())
        .or_else(|| top_headers.and_then(|h| h.referer.clone()));

    let storyboard = crate::youtube_storyboard::Storyboard::parse_iter(
        original_url,
        duration,
        &chapters,
        entry
            .formats
            .as_deref()
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|format| {
                let fragments = format.fragments.as_deref()?;
                Some(crate::youtube_storyboard::StoryboardFormat {
                    format_id: format.format_id.as_deref(),
                    protocol: format.protocol.as_deref(),
                    width: format.width,
                    height: format.height,
                    columns: format.columns,
                    rows: format.rows,
                    fps: format.fps.and_then(|f| f.as_f64),
                    fragments_len: fragments.len(),
                    fragment_url: Box::new(move |idx| {
                        fragments
                            .get(idx)
                            .and_then(|item| item.as_ref())
                            .and_then(|item| item.url.as_deref())
                            .map(std::borrow::Cow::Borrowed)
                    }),
                })
            }),
    );

    let storyboard_timeline = crate::youtube_storyboard_timeline::StoryboardTimeline::from_formats(
        original_url,
        entry
            .formats
            .as_deref()
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|format| {
                let fragments = format.fragments.as_deref()?;
                Some(crate::youtube_storyboard_timeline::TimelineFormat {
                    format_id: format.format_id.clone(),
                    protocol: format.protocol.clone(),
                    width: format.width,
                    height: format.height,
                    columns: format.columns,
                    rows: format.rows,
                    fps: format.fps.and_then(|f| f.as_f64),
                    frame_count: None,
                    sheet_urls: fragments
                        .iter()
                        .map(|item| {
                            item.as_ref()
                                .and_then(|item| item.url.clone())
                                .unwrap_or_default()
                        })
                        .collect(),
                })
            }),
    )
    .map(std::sync::Arc::new);

    let resolved = ResolvedUrlStream {
        original_url: original_url.to_owned(),
        media_url: streams.media_url,
        audio_url: streams.audio_url,
        title,
        youtube: youtube_access::YoutubeVideo::from_page(
            original_url,
            entry.id.as_deref(),
            entry.description.as_deref(),
        )
        .map(|video| video.with_details(entry.page_details())),
        web_page: entry.web_page(original_url, post.as_ref()),
        duration,
        is_live,
        user_agent,
        referrer,
        storyboard,
        storyboard_timeline,
        chapters,
        thumbnail_url,
        media_content_length: streams.media_content_length,
        audio_content_length: streams.audio_content_length,
        media_ext: streams.media_ext,
        audio_ext: streams.audio_ext,
        video_height: streams.video_height,
        video_width: streams.video_width,
        av1: streams.av1,
    };
    crate::page_facts::remember_stream(&resolved, true);
    crate::youtube_captions::remember_extractor(original_url, trimmed);
    Ok(resolved)
}

/// The poster yt-dlp reports for a page: its `thumbnail`, or else the
/// `thumbnails` entry it prefers (highest `preference`, then the largest, then
/// the later one, as yt-dlp sorts best last).
fn extract_thumbnail(
    direct_thumbnail: Option<&str>,
    thumbnails: Option<&[Option<RawThumbnail>]>,
) -> Option<String> {
    if let Some(url) = playable_network_stream_url_str(direct_thumbnail) {
        return Some(url);
    }
    thumbnails?
        .iter()
        .enumerate()
        .filter_map(|(index, item)| {
            let thumbnail = item.as_ref()?;
            let url = playable_network_stream_url_str(thumbnail.url.as_deref())?;
            let preference = thumbnail.preference.unwrap_or(0);
            let area = thumbnail
                .width
                .unwrap_or(0)
                .saturating_mul(thumbnail.height.unwrap_or(0));
            Some(((preference, area, index), url))
        })
        .max_by_key(|(rank, _)| *rank)
        .map(|(_, url)| url)
}

/// Read yt-dlp's `chapters` array: entries with a finite, non-negative
/// `start_time`, sorted, at most one per start.
pub(crate) fn extract_chapters(value: Option<&Value>) -> Vec<ResolvedChapter> {
    collect_sorted_chapters(
        value
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|chapter| {
                Some((
                    chapter.get("start_time").and_then(Value::as_f64)?,
                    chapter.get("title").and_then(Value::as_str),
                ))
            }),
    )
}

fn collect_sorted_chapters<'a>(
    items: impl Iterator<Item = (f64, Option<&'a str>)>,
) -> Vec<ResolvedChapter> {
    let mut chapters: Vec<ResolvedChapter> = items
        .filter(|(start, _)| start.is_finite() && *start >= 0.0)
        .map(|(start, title)| ResolvedChapter {
            start,
            title: non_empty_str_slice(title),
        })
        .collect();
    chapters.sort_by(|a, b| a.start.total_cmp(&b.start));
    chapters.dedup_by(|later, earlier| later.start == earlier.start);
    chapters
}

struct ExtractedStreams<'a> {
    media_url: String,
    audio_url: Option<String>,
    headers: Option<&'a RawHeaders>,
    media_content_length: Option<u64>,
    audio_content_length: Option<u64>,
    media_ext: Option<String>,
    audio_ext: Option<String>,
    video_height: Option<u64>,
    video_width: Option<u64>,
    av1: Option<Av1Video>,
}

fn exact_filesize_u64(filesize: Option<u64>) -> Option<u64> {
    filesize.filter(|len| *len > 0)
}

fn sanitized_format_ext_str(ext: Option<&str>) -> Option<String> {
    let ext = ext?.trim();
    (!ext.is_empty() && ext.len() <= 8 && ext.bytes().all(|b| b.is_ascii_alphanumeric()))
        .then(|| ext.to_ascii_lowercase())
}

fn is_h264_codec_str(value: Option<&str>) -> bool {
    value.is_some_and(|codec| codec.trim().to_ascii_lowercase().starts_with("avc1"))
}

fn is_av1_codec_str(value: Option<&str>) -> bool {
    value.is_some_and(|codec| codec.trim().to_ascii_lowercase().starts_with("av01"))
}

fn is_googlevideo_direct(url: &str) -> bool {
    crate::youtube_stream::is_eligible_stream_url(url)
}

/// Prefer hardware-decoded H.264 (`avc1`) when an equal-resolution, equal-fps,
/// equal-dynamic-range direct YouTube stream is present in `entry["formats"]`.
/// Never lowers resolution, framerate, or HDR.
fn equivalent_h264_video<'a>(
    entry: &'a RawYtDlpEntry,
    selected: &'a RawFormat,
    selected_url: &str,
    selected_agent: Option<&str>,
) -> Option<(String, &'a RawFormat)> {
    if is_h264_codec_str(selected.vcodec.as_deref()) {
        return None;
    }
    equivalent_video(
        entry,
        selected,
        selected_url,
        selected_agent,
        is_h264_codec_str,
    )
}

/// The track of another codec with the resolution, frame rate, dynamic range and client of
/// `selected`, which is a direct YouTube stream.
fn equivalent_video<'a>(
    entry: &'a RawYtDlpEntry,
    selected: &'a RawFormat,
    selected_url: &str,
    selected_agent: Option<&str>,
    is_codec: fn(Option<&str>) -> bool,
) -> Option<(String, &'a RawFormat)> {
    if !is_googlevideo_direct(selected_url) {
        return None;
    }
    let target_height = selected.height?;
    let target_fps = selected.fps.and_then(|f| f.as_u64);
    let target_dr = selected.dynamic_range.as_deref().unwrap_or("SDR");
    entry
        .formats
        .as_deref()?
        .iter()
        .flatten()
        .filter(|format| {
            !codec_present_str(format.acodec.as_deref())
                && is_codec(format.vcodec.as_deref())
                && !is_non_media_fields(
                    format.ext.as_deref(),
                    format.vcodec.as_deref(),
                    format.acodec.as_deref(),
                )
                && format.height == Some(target_height)
                && (target_fps.is_none() || format.fps.and_then(|f| f.as_u64) == target_fps)
                && format
                    .dynamic_range
                    .as_deref()
                    .unwrap_or("SDR")
                    .eq_ignore_ascii_case(target_dr)
                && format
                    .http_headers
                    .as_ref()
                    .and_then(|h| h.user_agent.as_deref())
                    == selected_agent
        })
        .filter_map(|format| {
            let url = playable_network_stream_url_str(format.url.as_deref())?;
            if !is_googlevideo_direct(&url) {
                return None;
            }
            let rate = format.vbr.or(format.tbr).unwrap_or(0.0);
            Some((rate, url, format))
        })
        .max_by(|left, right| left.0.total_cmp(&right.0))
        .map(|(_, url, format)| (url, format))
}

fn extract_streams(
    entry: &RawYtDlpEntry,
    allow_h264_tie_break: bool,
) -> Result<ExtractedStreams<'_>, UrlResolveError> {
    if let Some(formats) = entry.requested_formats.as_deref() {
        let mut video: Option<(String, &RawFormat)> = None;
        let mut audio: Option<(String, &RawFormat)> = None;
        for format in formats.iter().flatten() {
            let Some(url) = playable_network_stream_url_str(format.url.as_deref()) else {
                continue;
            };
            if is_non_media_fields(
                format.ext.as_deref(),
                format.vcodec.as_deref(),
                format.acodec.as_deref(),
            ) {
                continue;
            }
            let has_video = codec_present_str(format.vcodec.as_deref());
            let has_audio = codec_present_str(format.acodec.as_deref());
            if has_video && video.is_none() {
                video = Some((url, format));
            } else if has_audio && audio.is_none() {
                audio = Some((url, format));
            } else if !has_video && !has_audio {
                continue;
            }
        }
        if let Some((mut video_url, mut video_fmt)) = video {
            // The engine sends one User-Agent for both streams. A stream bound
            // to another client's agent is refused (HTTP 403, silent playback),
            // so the audio comes from the video's client when it has any.
            let headers = video_fmt.http_headers.as_ref();
            let video_agent = headers.and_then(|h| h.user_agent.as_deref());
            if allow_h264_tie_break
                && let Some((h264_url, h264_fmt)) =
                    equivalent_h264_video(entry, video_fmt, &video_url, video_agent)
            {
                video_url = h264_url;
                video_fmt = h264_fmt;
            }
            let av1 = (allow_h264_tie_break && is_h264_codec_str(video_fmt.vcodec.as_deref()))
                .then(|| {
                    equivalent_video(entry, video_fmt, &video_url, video_agent, is_av1_codec_str)
                })
                .flatten()
                .map(|(media_url, format)| Av1Video {
                    media_url,
                    content_length: exact_filesize_u64(format.filesize),
                    ext: sanitized_format_ext_str(format.ext.as_deref()),
                });
            let audio = match audio {
                Some((_, audio_fmt))
                    if video_agent.is_some()
                        && audio_fmt
                            .http_headers
                            .as_ref()
                            .and_then(|h| h.user_agent.as_deref())
                            != video_agent =>
                {
                    same_agent_audio(
                        entry,
                        video_agent,
                        allow_h264_tie_break.then_some(audio_fmt),
                    )
                    .or(audio)
                }
                other => other,
            };
            let separate_audio = audio.filter(|(audio_url, _)| audio_url != &video_url);
            return Ok(ExtractedStreams {
                media_url: video_url,
                audio_url: separate_audio.as_ref().map(|(url, _)| url.clone()),
                headers: video_fmt.http_headers.as_ref(),
                media_content_length: exact_filesize_u64(video_fmt.filesize),
                audio_content_length: separate_audio
                    .as_ref()
                    .and_then(|(_, fmt)| exact_filesize_u64(fmt.filesize)),
                media_ext: sanitized_format_ext_str(video_fmt.ext.as_deref()),
                audio_ext: separate_audio
                    .and_then(|(_, fmt)| sanitized_format_ext_str(fmt.ext.as_deref())),
                video_height: video_fmt.height.filter(|height| *height > 0),
                video_width: video_fmt.width.filter(|width| *width > 0),
                av1,
            });
        }
        if let Some((audio_url, audio_fmt)) = audio {
            return Ok(ExtractedStreams {
                media_url: audio_url,
                audio_url: None,
                headers: audio_fmt.http_headers.as_ref(),
                media_content_length: exact_filesize_u64(audio_fmt.filesize),
                audio_content_length: None,
                media_ext: sanitized_format_ext_str(audio_fmt.ext.as_deref()),
                audio_ext: None,
                video_height: None,
                video_width: None,
                av1: None,
            });
        }
        return Err(UrlResolveError::NotPlayableMedia {
            detail: "This link does not contain a playable video or audio stream.".to_owned(),
        });
    }

    if is_non_media_fields(
        entry.ext.as_deref(),
        entry.vcodec.as_deref(),
        entry.acodec.as_deref(),
    ) {
        return Err(UrlResolveError::NotPlayableMedia {
            detail: "This link does not contain a playable video or audio stream.".to_owned(),
        });
    }
    let Some(url) = playable_network_stream_url_str(entry.url.as_deref()) else {
        return Err(UrlResolveError::NotPlayableMedia {
            detail: "This link does not contain a playable video or audio stream.".to_owned(),
        });
    };
    Ok(ExtractedStreams {
        media_url: url,
        audio_url: None,
        headers: entry.http_headers.as_ref(),
        media_content_length: exact_filesize_u64(entry.filesize),
        audio_content_length: None,
        media_ext: sanitized_format_ext_str(entry.ext.as_deref()),
        audio_ext: None,
        video_height: codec_present_str(entry.vcodec.as_deref())
            .then(|| entry.height.filter(|height| *height > 0))
            .flatten(),
        video_width: codec_present_str(entry.vcodec.as_deref())
            .then(|| entry.width.filter(|width| *width > 0))
            .flatten(),
        av1: None,
    })
}

/// The best audio-only format of `entry` whose User-Agent is `agent`.
fn same_agent_audio<'a>(
    entry: &'a RawYtDlpEntry,
    agent: Option<&str>,
    youtube_audio: Option<&RawFormat>,
) -> Option<(String, &'a RawFormat)> {
    entry
        .formats
        .as_deref()?
        .iter()
        .flatten()
        .filter(|format| {
            !codec_present_str(format.vcodec.as_deref())
                && codec_present_str(format.acodec.as_deref())
                && !is_non_media_fields(
                    format.ext.as_deref(),
                    format.vcodec.as_deref(),
                    format.acodec.as_deref(),
                )
                && youtube_audio.is_none_or(|selected| selected.same_youtube_audio(format))
                && format
                    .http_headers
                    .as_ref()
                    .and_then(|h| h.user_agent.as_deref())
                    == agent
        })
        .filter_map(|format| {
            let url = playable_network_stream_url_str(format.url.as_deref())?;
            let rate = format.abr.or(format.tbr).unwrap_or(0.0);
            Some((rate, url, format))
        })
        .max_by(|left, right| left.0.total_cmp(&right.0))
        .map(|(_, url, format)| (url, format))
}

fn is_non_media_fields(ext: Option<&str>, vcodec: Option<&str>, acodec: Option<&str>) -> bool {
    const NON_MEDIA_EXTS: &[&str] = &[
        "mhtml", "html", "htm", "jpg", "jpeg", "png", "webp", "gif", "svg", "vtt", "srt", "json",
    ];
    if ext.is_some_and(|e| NON_MEDIA_EXTS.contains(&e.to_ascii_lowercase().as_str())) {
        return true;
    }
    let vcodec_none = vcodec.is_some_and(|codec| codec.eq_ignore_ascii_case("none"));
    let acodec_none = acodec.is_some_and(|codec| codec.eq_ignore_ascii_case("none"));
    vcodec_none && acodec_none
}

fn codec_present_str(value: Option<&str>) -> bool {
    match value {
        Some(codec) => {
            let trimmed = codec.trim();
            !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("none")
        }
        // When yt-dlp omits vcodec/acodec on a muxed stream, treat it as present.
        None => true,
    }
}

fn playable_network_stream_url_str(value: Option<&str>) -> Option<String> {
    let raw = value?.trim();
    let (scheme, rest) = raw.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    if rest.is_empty() || raw.chars().any(char::is_whitespace) {
        return None;
    }
    Some(raw.to_owned())
}

fn non_empty_str_slice(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(ToOwned::to_owned)
}

enum RawRootJson {
    Object(Box<RawYtDlpRoot>),
    NonObject,
}

impl<'de> Deserialize<'de> for RawRootJson {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct RootVisitor;
        impl<'de> Visitor<'de> for RootVisitor {
            type Value = RawRootJson;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                let root =
                    RawYtDlpRoot::deserialize(serde::de::value::MapAccessDeserializer::new(map))?;
                Ok(RawRootJson::Object(Box::new(root)))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(RawRootJson::NonObject)
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(RawRootJson::NonObject)
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(RawRootJson::NonObject)
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(RawRootJson::NonObject)
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(RawRootJson::NonObject)
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(RawRootJson::NonObject)
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(RawRootJson::NonObject)
            }
        }
        deserializer.deserialize_any(RootVisitor)
    }
}

#[derive(Default, Deserialize)]
struct RawYtDlpRoot {
    #[serde(default, deserialize_with = "lenient::opt_string")]
    _type: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_obj_vec")]
    entries: Option<Vec<Option<RawYtDlpEntry>>>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    id: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    title: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    description: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    channel: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    uploader: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    channel_id: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    channel_url: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    uploader_id: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    uploader_url: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    upload_date: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    release_date: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_u64")]
    view_count: Option<u64>,
    #[serde(default, deserialize_with = "lenient::opt_u64")]
    like_count: Option<u64>,
    #[serde(default, deserialize_with = "lenient::opt_string_vec")]
    categories: Option<Vec<String>>,
    #[serde(default, deserialize_with = "lenient::opt_string_vec")]
    tags: Option<Vec<String>>,
    #[serde(default, deserialize_with = "lenient::opt_bool")]
    is_live: Option<bool>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    live_status: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_f64")]
    duration: Option<f64>,
    #[serde(default, deserialize_with = "lenient::opt_obj_vec")]
    chapters: Option<Vec<Option<RawChapter>>>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    thumbnail: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_obj_vec")]
    thumbnails: Option<Vec<Option<RawThumbnail>>>,
    #[serde(default, deserialize_with = "lenient::opt_obj_vec")]
    requested_formats: Option<Vec<Option<RawFormat>>>,
    #[serde(default, deserialize_with = "lenient::opt_obj_vec")]
    formats: Option<Vec<Option<RawFormat>>>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    url: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    ext: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    vcodec: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    acodec: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_u64")]
    filesize: Option<u64>,
    #[serde(default, deserialize_with = "lenient::opt_u64")]
    height: Option<u64>,
    #[serde(default, deserialize_with = "lenient::opt_u64")]
    width: Option<u64>,
    #[serde(default, deserialize_with = "lenient::opt_headers")]
    http_headers: Option<RawHeaders>,
}

impl RawYtDlpRoot {
    /// The entry to play. For a playlist page, also what is said of the page.
    fn into_entry(mut self) -> (Option<RawYtDlpEntry>, Option<RawYtDlpEntry>) {
        let playlist = self
            ._type
            .as_deref()
            .is_some_and(|kind| kind.eq_ignore_ascii_case("playlist"));
        let entries = self.entries.take();
        let own = RawYtDlpEntry {
            id: self.id,
            title: self.title,
            description: self.description,
            channel: self.channel,
            uploader: self.uploader,
            channel_id: self.channel_id,
            channel_url: self.channel_url,
            uploader_id: self.uploader_id,
            uploader_url: self.uploader_url,
            upload_date: self.upload_date,
            release_date: self.release_date,
            view_count: self.view_count,
            like_count: self.like_count,
            categories: self.categories,
            tags: self.tags,
            is_live: self.is_live,
            live_status: self.live_status,
            duration: self.duration,
            chapters: self.chapters,
            thumbnail: self.thumbnail,
            thumbnails: self.thumbnails,
            requested_formats: self.requested_formats,
            formats: self.formats,
            url: self.url,
            ext: self.ext,
            vcodec: self.vcodec,
            acodec: self.acodec,
            filesize: self.filesize,
            height: self.height,
            width: self.width,
            http_headers: self.http_headers,
        };
        if playlist {
            let first = entries.into_iter().flatten().flatten().next();
            return (first, Some(own));
        }
        (Some(own), None)
    }
}

#[derive(Default, Deserialize)]
struct RawYtDlpEntry {
    #[serde(default, deserialize_with = "lenient::opt_string")]
    id: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    title: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    description: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    channel: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    uploader: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    channel_id: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    channel_url: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    uploader_id: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    uploader_url: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    upload_date: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    release_date: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_u64")]
    view_count: Option<u64>,
    #[serde(default, deserialize_with = "lenient::opt_u64")]
    like_count: Option<u64>,
    #[serde(default, deserialize_with = "lenient::opt_string_vec")]
    categories: Option<Vec<String>>,
    #[serde(default, deserialize_with = "lenient::opt_string_vec")]
    tags: Option<Vec<String>>,
    #[serde(default, deserialize_with = "lenient::opt_bool")]
    is_live: Option<bool>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    live_status: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_f64")]
    duration: Option<f64>,
    #[serde(default, deserialize_with = "lenient::opt_obj_vec")]
    chapters: Option<Vec<Option<RawChapter>>>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    thumbnail: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_obj_vec")]
    thumbnails: Option<Vec<Option<RawThumbnail>>>,
    #[serde(default, deserialize_with = "lenient::opt_obj_vec")]
    requested_formats: Option<Vec<Option<RawFormat>>>,
    #[serde(default, deserialize_with = "lenient::opt_obj_vec")]
    formats: Option<Vec<Option<RawFormat>>>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    url: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    ext: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    vcodec: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    acodec: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_u64")]
    filesize: Option<u64>,
    #[serde(default, deserialize_with = "lenient::opt_u64")]
    height: Option<u64>,
    #[serde(default, deserialize_with = "lenient::opt_u64")]
    width: Option<u64>,
    #[serde(default, deserialize_with = "lenient::opt_headers")]
    http_headers: Option<RawHeaders>,
}

impl RawYtDlpEntry {
    /// The watch page facts yt-dlp reports besides the streams (#1328).
    fn page_details(&self) -> youtube_access::YoutubeVideoDetails {
        youtube_access::YoutubeVideoDetails {
            channel: self.channel.clone().or_else(|| self.uploader.clone()),
            channel_url: self
                .channel_url
                .clone()
                .or_else(|| self.channel_id.clone())
                .or_else(|| self.uploader_url.clone()),
            published: self
                .upload_date
                .clone()
                .or_else(|| self.release_date.clone()),
            view_count: self.view_count,
            like_count: self.like_count,
            categories: self.categories.clone().unwrap_or_default(),
            tags: self.tags.clone().unwrap_or_default(),
        }
    }

    /// The same facts for a Facebook or Instagram video. `post` describes the
    /// page itself when this entry is one item of it.
    fn web_page(&self, original: &str, post: Option<&Self>) -> Option<WebPage> {
        let page = WebPage::from_page(original)?;
        let details = |entry: &Self| {
            let user_name = entry.channel.as_deref();
            youtube_access::YoutubeVideoDetails {
                channel_url: page.author_url(
                    entry
                        .uploader_url
                        .as_deref()
                        .or(entry.channel_url.as_deref()),
                    entry.uploader_id.as_deref(),
                    user_name,
                ),
                ..entry.page_details()
            }
        };
        let mut facts = details(self);
        if let Some(post) = post {
            facts.merge(details(post));
        }
        let text = |entry: &'_ Self| non_empty_str_slice(entry.description.as_deref());
        let description = post.and_then(text).or_else(|| text(self));
        Some(page.with_details(description.as_deref(), facts))
    }
}

#[derive(Default, Deserialize)]
struct RawChapter {
    #[serde(default, deserialize_with = "lenient::opt_f64")]
    start_time: Option<f64>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    title: Option<String>,
}

#[derive(Default, Deserialize)]
struct RawThumbnail {
    #[serde(default, deserialize_with = "lenient::opt_string")]
    url: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_i64")]
    preference: Option<i64>,
    #[serde(default, deserialize_with = "lenient::opt_u64")]
    width: Option<u64>,
    #[serde(default, deserialize_with = "lenient::opt_u64")]
    height: Option<u64>,
}

#[derive(Default, Deserialize)]
struct RawFragment {
    #[serde(default, deserialize_with = "lenient::opt_string")]
    url: Option<String>,
}

#[derive(Clone, Copy)]
struct RawFps {
    as_u64: Option<u64>,
    as_f64: Option<f64>,
}

#[derive(Default, Deserialize)]
struct RawFormat {
    #[serde(default, deserialize_with = "lenient::opt_string")]
    format_id: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    protocol: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    url: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    ext: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    vcodec: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    acodec: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    language: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    format_note: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_f64")]
    language_preference: Option<f64>,
    #[serde(default, deserialize_with = "lenient::opt_u64")]
    filesize: Option<u64>,
    #[serde(default, deserialize_with = "lenient::opt_u64")]
    width: Option<u64>,
    #[serde(default, deserialize_with = "lenient::opt_u64")]
    height: Option<u64>,
    #[serde(default, deserialize_with = "lenient::opt_u64")]
    columns: Option<u64>,
    #[serde(default, deserialize_with = "lenient::opt_u64")]
    rows: Option<u64>,
    #[serde(default, deserialize_with = "lenient::opt_fps")]
    fps: Option<RawFps>,
    #[serde(default, deserialize_with = "lenient::opt_string")]
    dynamic_range: Option<String>,
    #[serde(default, deserialize_with = "lenient::opt_f64")]
    vbr: Option<f64>,
    #[serde(default, deserialize_with = "lenient::opt_f64")]
    tbr: Option<f64>,
    #[serde(default, deserialize_with = "lenient::opt_f64")]
    abr: Option<f64>,
    #[serde(default, deserialize_with = "lenient::opt_headers")]
    http_headers: Option<RawHeaders>,
    #[serde(default, deserialize_with = "lenient::opt_obj_vec")]
    fragments: Option<Vec<Option<RawFragment>>>,
}

impl RawFormat {
    fn same_youtube_audio(&self, other: &Self) -> bool {
        let original = |format: &Self| {
            format
                .language_preference
                .is_some_and(|score| score >= 10.0)
                || format.note_contains("(original)")
        };
        let same_language = match (self.language.as_deref(), other.language.as_deref()) {
            (Some(selected), Some(other)) => {
                (selected.eq_ignore_ascii_case(other)
                    || crate::subtitle_sidecars::same_language(selected, other))
                    && !other.to_ascii_lowercase().ends_with("-desc")
            }
            (None, None) => !other.note_contains("dub") && !other.note_contains("(default)"),
            _ => false,
        };
        same_language && !other.note_contains("descriptive") && original(self) == original(other)
    }

    fn note_contains(&self, part: &str) -> bool {
        self.format_note
            .as_deref()
            .is_some_and(|note| note.to_ascii_lowercase().contains(part))
    }
}

#[derive(Default)]
struct RawHeaders {
    user_agent: Option<String>,
    referer: Option<String>,
}

mod lenient {
    use super::*;

    fn skip_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<(), A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(())
    }

    fn skip_map<'de, A: MapAccess<'de>>(mut map: A) -> Result<(), A::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(())
    }

    pub(super) fn opt_string<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<String>, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<String>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(Some(v.to_owned()))
            }
            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(Some(v))
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                skip_seq(seq)?;
                Ok(None)
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                skip_map(map)?;
                Ok(None)
            }
        }
        deserializer.deserialize_any(V)
    }

    pub(super) fn opt_bool<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<bool>, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<bool>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(Some(v))
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                skip_seq(seq)?;
                Ok(None)
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                skip_map(map)?;
                Ok(None)
            }
        }
        deserializer.deserialize_any(V)
    }

    pub(super) fn opt_u64<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<u64>, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<u64>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(Some(v))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(u64::try_from(v).ok())
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                skip_seq(seq)?;
                Ok(None)
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                skip_map(map)?;
                Ok(None)
            }
        }
        deserializer.deserialize_any(V)
    }

    pub(super) fn opt_i64<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<i64>, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<i64>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(Some(v))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(i64::try_from(v).ok())
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                skip_seq(seq)?;
                Ok(None)
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                skip_map(map)?;
                Ok(None)
            }
        }
        deserializer.deserialize_any(V)
    }

    pub(super) fn opt_f64<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<f64>, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<f64>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
                Ok(Some(v))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(Some(v as f64))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(Some(v as f64))
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                skip_seq(seq)?;
                Ok(None)
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                skip_map(map)?;
                Ok(None)
            }
        }
        deserializer.deserialize_any(V)
    }

    pub(super) fn opt_fps<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<RawFps>, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<RawFps>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(Some(RawFps {
                    as_u64: Some(v),
                    as_f64: Some(v as f64),
                }))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(Some(RawFps {
                    as_u64: u64::try_from(v).ok(),
                    as_f64: Some(v as f64),
                }))
            }
            fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
                Ok(Some(RawFps {
                    as_u64: None,
                    as_f64: Some(v),
                }))
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                skip_seq(seq)?;
                Ok(None)
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                skip_map(map)?;
                Ok(None)
            }
        }
        deserializer.deserialize_any(V)
    }

    pub(super) fn opt_headers<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<RawHeaders>, D::Error> {
        struct HeaderVal(Option<String>);
        impl<'de> Deserialize<'de> for HeaderVal {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                opt_string(deserializer).map(HeaderVal)
            }
        }
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<RawHeaders>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut headers = RawHeaders::default();
                while let Some(key) = map.next_key::<String>()? {
                    let clean = |v: Option<String>| {
                        v.as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty() && !s.contains('\r') && !s.contains('\n'))
                            .map(ToOwned::to_owned)
                    };
                    if key.eq_ignore_ascii_case("User-Agent") {
                        let v = map.next_value::<HeaderVal>()?.0;
                        if headers.user_agent.is_none() {
                            headers.user_agent = clean(v);
                        }
                    } else if key.eq_ignore_ascii_case("Referer") {
                        let v = map.next_value::<HeaderVal>()?.0;
                        if headers.referer.is_none() {
                            headers.referer = clean(v);
                        }
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(Some(headers))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                skip_seq(seq)?;
                Ok(None)
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
        }
        deserializer.deserialize_any(V)
    }

    /// A list's string items; any other value, or item, is absent.
    pub(super) fn opt_string_vec<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Vec<String>>, D::Error> {
        let value = Value::deserialize(deserializer)?;
        Ok(value.as_array().map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        }))
    }

    pub(super) fn opt_obj_vec<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
        deserializer: D,
    ) -> Result<Option<Vec<Option<T>>>, D::Error> {
        struct ObjSlot<T>(Option<T>);
        impl<'de, T: Deserialize<'de>> Deserialize<'de> for ObjSlot<T> {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct SlotVisitor<T>(std::marker::PhantomData<T>);
                impl<'de, T: Deserialize<'de>> Visitor<'de> for SlotVisitor<T> {
                    type Value = ObjSlot<T>;
                    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        f.write_str("any JSON value")
                    }
                    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                        T::deserialize(serde::de::value::MapAccessDeserializer::new(map))
                            .map(Some)
                            .map(ObjSlot)
                    }
                    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                        skip_seq(seq)?;
                        Ok(ObjSlot(None))
                    }
                    fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                        Ok(ObjSlot(None))
                    }
                    fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                        Ok(ObjSlot(None))
                    }
                    fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                        Ok(ObjSlot(None))
                    }
                    fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                        Ok(ObjSlot(None))
                    }
                    fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                        Ok(ObjSlot(None))
                    }
                    fn visit_unit<E>(self) -> Result<Self::Value, E> {
                        Ok(ObjSlot(None))
                    }
                }
                deserializer.deserialize_any(SlotVisitor(std::marker::PhantomData))
            }
        }
        struct V<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for V<T> {
            type Value = Option<Vec<Option<T>>>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut items = Vec::new();
                while let Some(slot) = seq.next_element::<ObjSlot<T>>()? {
                    items.push(slot.0);
                }
                Ok(Some(items))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                skip_map(map)?;
                Ok(None)
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
        }
        deserializer.deserialize_any(V(std::marker::PhantomData))
    }
}

/// Classify a non-zero `yt-dlp` exit from its stderr into a concise, actionable error.
#[must_use]
pub fn classify_yt_dlp_stderr(stderr: &str, exit_code: Option<i32>) -> UrlResolveError {
    let lower = stderr.to_ascii_lowercase();
    let summary = sanitize_stderr_summary(stderr, exit_code);

    // yt-dlp's own verdict that no extractor (not even the generic one) handles
    // the URL, exactly as it words it: "ERROR: Unsupported URL: <url>". A phrase
    // inside some extractor's own message is not that verdict.
    if stderr
        .lines()
        .any(|line| line.trim_start().starts_with("ERROR: Unsupported URL:"))
    {
        return UrlResolveError::Unsupported { detail: summary };
    }

    // YouTube's bot wall: "Sign in to confirm you're not a bot" (with a straight
    // or a typographic apostrophe). It is not an outdated extractor: the
    // recovery chain in `youtube_access` answers it.
    if stderr.lines().any(|line| {
        let line = line.trim_start();
        line.starts_with("ERROR: [youtube") && line.to_ascii_lowercase().contains("not a bot")
    }) {
        return UrlResolveError::BotWall {
            detail: summary,
            tried: Vec::new(),
            sign_in: SignInOffer::Unavailable,
        };
    }

    // A login, age or membership gate. Checked before the outdated patterns:
    // yt-dlp words an age gate "Sign in to confirm your age", which is not a
    // stale extractor. A private video ("Private video. Sign in if you've been
    // granted access") stays unavailable below.
    const SIGN_IN_PATTERNS: &[&str] = &[
        "confirm your age",
        "age-restricted",
        "age restricted",
        "need to log in",
        "login required",
        "log in to",
        "login to view",
        "logged-in",
        "members-only",
        "members only",
        "join this channel",
        "requires authentication",
        "authentication is required",
        "only available to registered users",
        "only available for registered users",
        "account cookies",
    ];
    // Judge yt-dlp's own verdict, the ERROR line: a warning such as "Skipping
    // age-restricted formats" must not turn a private video into a sign-in
    // gate. Without an ERROR line every line counts.
    let error_lines = stderr
        .lines()
        .filter(|line| line.trim_start().starts_with("ERROR:"))
        .collect::<Vec<_>>()
        .join("\n")
        .to_ascii_lowercase();
    let verdict = if error_lines.is_empty() {
        lower.as_str()
    } else {
        error_lines.as_str()
    };
    if SIGN_IN_PATTERNS
        .iter()
        .any(|needle| verdict.contains(needle))
    {
        return UrlResolveError::SignInRequired { detail: summary };
    }

    const OUTDATED_PATTERNS: &[&str] = &[
        "please update yt-dlp",
        "yt-dlp -u",
        "update yt-dlp",
        "nsig extraction failed",
        "unable to extract",
        "extractor error",
        "extractorerror",
        "outdated",
        "unsupported version",
        "sabr",
        "http error 403",
    ];
    if OUTDATED_PATTERNS
        .iter()
        .any(|needle| lower.contains(needle))
    {
        return UrlResolveError::OutdatedResolver { detail: summary };
    }

    const NON_PLAYABLE_PATTERNS: &[&str] = &[
        "no video formats found",
        "not a video",
        "this live event will begin",
        "premieres in",
        "private video",
        "video unavailable",
        "this video is unavailable",
        "requested format is not available",
    ];
    if NON_PLAYABLE_PATTERNS
        .iter()
        .any(|needle| lower.contains(needle))
    {
        return UrlResolveError::NotPlayableMedia { detail: summary };
    }

    UrlResolveError::Failed { detail: summary }
}

fn sanitize_stderr_summary(stderr: &str, exit_code: Option<i32>) -> String {
    let line = stderr
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("ERROR:"))
        .or_else(|| stderr.lines().map(str::trim).find(|line| !line.is_empty()));
    match line {
        Some(raw) => {
            // Never the raw line: it can carry cookies, tokens and private
            // query parameters (#1251).
            let truncated = extractor_error::sanitize_extractor_reason(
                raw.strip_prefix("ERROR:").unwrap_or(raw),
            );
            if truncated.is_empty() {
                fallback_exit_detail(exit_code)
            } else {
                truncated
            }
        }
        None => fallback_exit_detail(exit_code),
    }
}

fn fallback_exit_detail(exit_code: Option<i32>) -> String {
    match exit_code {
        Some(code) => format!("yt-dlp exited with status {code}"),
        None => "yt-dlp terminated unexpectedly".to_owned(),
    }
}

/// Convert a [`UrlResolveError`] into the shared failure card diagnostic.
#[must_use]
pub fn diagnose_resolve_error(error: &UrlResolveError) -> PlaybackFailureDiagnostic {
    let mut diagnostic = diagnose_resolve_class(error);
    // The card says why yt-dlp failed, sanitized (#1251). The bot wall keeps
    // its own wording: the user never sees yt-dlp's cookie advice there.
    if !matches!(
        error,
        UrlResolveError::BotWall { .. }
            | UrlResolveError::ToolMissing
            | UrlResolveError::TimedOut
            | UrlResolveError::Cancelled
    ) && let Some(reason) = error.reason()
    {
        diagnostic.message = with_extractor_reason(&diagnostic.message, &reason);
        diagnostic.detail = reason;
    }
    diagnostic
}

/// `message` followed by the sanitized extractor `reason` on its own line.
#[must_use]
pub fn with_extractor_reason(message: &str, reason: &str) -> String {
    format!("{message}\n{EXTRACTOR_REASON_PREFIX}{reason}")
}

/// How the failure card introduces the extractor's own reason.
pub const EXTRACTOR_REASON_PREFIX: &str = "yt-dlp: ";

fn diagnose_resolve_class(error: &UrlResolveError) -> PlaybackFailureDiagnostic {
    match error {
        UrlResolveError::ToolMissing => PlaybackFailureDiagnostic {
            kind: PlaybackFailureKind::Application,
            title: "yt-dlp unavailable".to_owned(),
            message: youtube_open::tooling_missing_notice(),
            detail: format!("{YOUTUBE_RESOLVER} is not installed."),
        },
        UrlResolveError::Unsupported { detail } => PlaybackFailureDiagnostic {
            kind: PlaybackFailureKind::Application,
            title: "No playable video found".to_owned(),
            message: "yt-dlp does not recognise this link as a video page.".to_owned(),
            detail: detail.clone(),
        },
        UrlResolveError::OutdatedResolver { detail } => PlaybackFailureDiagnostic {
            kind: PlaybackFailureKind::Application,
            title: "Update yt-dlp".to_owned(),
            message: "yt-dlp could not extract a playable stream from this link. Update yt-dlp and retry."
                .to_owned(),
            detail: detail.clone(),
        },
        UrlResolveError::BotWall { tried, sign_in, .. } => {
            youtube_access::bot_wall_diagnostic(tried, *sign_in)
        }
        UrlResolveError::NotPlayableMedia { detail } => PlaybackFailureDiagnostic {
            kind: PlaybackFailureKind::Application,
            title: "No playable video found".to_owned(),
            message: "This link does not point to a playable video stream.".to_owned(),
            detail: detail.clone(),
        },
        UrlResolveError::SignInRequired { detail } => PlaybackFailureDiagnostic {
            kind: PlaybackFailureKind::Application,
            title: "Sign-in required".to_owned(),
            message: "This site only plays this link for a signed-in account.".to_owned(),
            detail: detail.clone(),
        },
        UrlResolveError::TimedOut => PlaybackFailureDiagnostic {
            kind: PlaybackFailureKind::Application,
            title: "Stream lookup timed out".to_owned(),
            message: "yt-dlp took too long to resolve this link. Check your connection and retry."
                .to_owned(),
            detail: "yt-dlp timed out while resolving the stream.".to_owned(),
        },
        UrlResolveError::Cancelled => PlaybackFailureDiagnostic {
            kind: PlaybackFailureKind::Application,
            title: "Stream lookup cancelled".to_owned(),
            message: "Stream resolution was cancelled.".to_owned(),
            detail: "yt-dlp resolution was cancelled.".to_owned(),
        },
        UrlResolveError::Failed { detail } => PlaybackFailureDiagnostic {
            kind: PlaybackFailureKind::Application,
            title: "Playback failed".to_owned(),
            message: "yt-dlp could not resolve this link. You can retry or choose another source."
                .to_owned(),
            detail: detail.clone(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    /// As yt-dlp does it: a copy of the cookies in the temporary folder, for as long as it runs.
    #[cfg(unix)]
    #[test]
    fn a_run_that_reads_a_browser_leaves_no_copy_of_its_cookies() {
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum End {
            ByItself,
            Cancelled,
            Withdrawn,
            TimedOut,
        }
        for end in [End::ByItself, End::Cancelled, End::Withdrawn, End::TimedOut] {
            let folder = tempfile::tempdir().unwrap();
            let tool = folder.path().join("yt-dlp");
            let hold = if end == End::ByItself {
                "exit 0"
            } else {
                "exec sleep 600"
            };
            okp_test_fixtures::write_executable(
                &tool,
                format!(
                    r#"#!/bin/sh
copy=$(mktemp -d "$TMPDIR/copy.XXXXXX") || exit 1
echo secret > "$copy/temporary.sqlite"
cd "$(dirname "$0")" || exit 1
printf '%s' "$copy" > where.part
mv where.part where
{hold}
"#
                ),
            );
            let control = Arc::new(ResolveControl::new());
            let (stop, begun) = (Arc::clone(&control), folder.path().join("where"));
            let viewer = thread::spawn(move || {
                let limit = Instant::now() + Duration::from_secs(20);
                while !begun.exists() && Instant::now() < limit {
                    thread::sleep(Duration::from_millis(5));
                }
                match end {
                    End::Cancelled => {
                        stop.cancel();
                    }
                    End::Withdrawn => stop.withdraw_viewer_cookies(),
                    End::ByItself | End::TimedOut => {}
                }
            });
            let args = ["--cookies-from-browser", "firefox"].map(str::to_owned);
            let timeout = Duration::from_secs(if end == End::TimedOut { 10 } else { 30 });
            let result = run_yt_dlp(&tool, &args, timeout, &control, 1024);
            viewer.join().unwrap();
            assert_eq!(result.is_ok(), end == End::ByItself, "{end:?}: {result:?}");
            if end == End::TimedOut {
                assert_eq!(result, Err(UrlResolveError::TimedOut));
            }
            let copy = PathBuf::from(fs::read_to_string(folder.path().join("where")).unwrap());
            let left = copy.exists();
            let _ = fs::remove_dir_all(&copy);
            assert!(!left, "{end:?} left {copy:?}");
        }
    }

    #[test]
    fn a_run_with_the_viewers_cookies_does_not_start_once_they_are_withdrawn() {
        let missing = Path::new("/nonexistent/yt-dlp");
        let run = |control: &ResolveControl, arg: &str| {
            let args = [arg.to_owned(), "value".to_owned()];
            run_yt_dlp(missing, &args, Duration::from_secs(5), control, 1024).unwrap_err()
        };
        let control = ResolveControl::new();
        // A program that is not there says that a start was tried.
        let started = run(&control, "--cookies");
        assert_ne!(started, cookies_withdrawn());
        control.withdraw_viewer_cookies();
        for arg in ["--cookies", "--cookies-from-browser"] {
            assert_eq!(run(&control, arg), cookies_withdrawn(), "{arg}");
        }
        assert_eq!(run(&control, "--format"), started);
    }

    /// As the single-file `yt-dlp.exe`: a loader whose child does the work and holds the
    /// output. Nothing here ends by itself for a minute.
    #[cfg(windows)]
    #[test]
    fn cancelling_ends_the_loader_and_the_program_it_started() {
        let folder = tempfile::tempdir().unwrap();
        let (loader, held) = (folder.path().join("loader.cmd"), folder.path().join("held"));
        // The first ping gives the job time to take the loader in, as unpacking does.
        fs::write(
            &loader,
            "@echo off\r\nping -n 2 127.0.0.1 > nul\r\ncmd.exe /d /c \"%~dp0program.cmd\"\r\n",
        )
        .unwrap();
        fs::write(
            folder.path().join("program.cmd"),
            "@echo off\r\nping -n 60 127.0.0.1 > \"%~dp0held\"\r\n",
        )
        .unwrap();
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        let args = ["/d", "/c", loader.to_str().unwrap()].map(str::to_owned);
        let control = ResolveControl::new();

        let (result, waited) = thread::scope(|scope| {
            let run = scope.spawn(|| {
                run_yt_dlp(
                    &system.join("cmd.exe"),
                    &args,
                    Duration::from_secs(50),
                    &control,
                    MAX_STDOUT_BYTES,
                )
            });
            let deadline = Instant::now() + Duration::from_secs(30);
            while !held.exists() {
                assert!(Instant::now() < deadline, "the program did not start");
                thread::sleep(Duration::from_millis(5));
            }
            let cancelled = Instant::now();
            control.cancel();
            (run.join().unwrap(), cancelled.elapsed())
        });

        assert!(
            matches!(result, Err(UrlResolveError::Cancelled)),
            "{result:?}"
        );
        // The call waits for the loader itself, so that one is gone too.
        assert!(waited < Duration::from_secs(2), "it took {waited:?}");
        // Windows does not delete a file that a running program writes to.
        fs::remove_file(&held).expect("the program still runs");
    }

    #[test]
    fn plan_open_url_validates_and_routes_direct_and_extractor_urls() {
        assert_eq!(
            plan_open_url("  https://example.com/stream.mp4  ", false),
            OpenUrlPlan::PlayDirect {
                url: "https://example.com/stream.mp4".to_owned()
            }
        );
        assert_eq!(
            plan_open_url("rtsp://camera.local/live", false),
            OpenUrlPlan::PlayDirect {
                url: "rtsp://camera.local/live".to_owned()
            }
        );
        assert_eq!(
            plan_open_url("https://www.youtube.com/watch?v=abc123", true),
            OpenUrlPlan::PlayResolved {
                url: "https://www.youtube.com/watch?v=abc123".to_owned()
            }
        );
        assert_eq!(
            plan_open_url("https://youtu.be/abc123", false),
            OpenUrlPlan::ToolingMissing {
                url: "https://youtu.be/abc123".to_owned(),
                message: youtube_open::tooling_missing_notice(),
            }
        );
        assert_eq!(
            plan_open_url("https://x.com/user/status/123", true),
            OpenUrlPlan::PlayResolved {
                url: "https://x.com/user/status/123".to_owned()
            }
        );
        assert_eq!(
            plan_open_url("https://x.com/user/status/123", false),
            OpenUrlPlan::ToolingMissing {
                url: "https://x.com/user/status/123".to_owned(),
                message: youtube_open::tooling_missing_notice(),
            }
        );
        for invalid in [
            "",
            "   ",
            "not a url",
            "file:///Users/me/clip.mp4",
            "watch https://youtu.be/abc",
        ] {
            assert_eq!(
                plan_open_url(invalid, true),
                OpenUrlPlan::Invalid {
                    message: INVALID_URL_NOTICE.to_owned()
                },
                "{invalid}"
            );
        }
    }

    const FACEBOOK_STORY: &str =
        "https://www.facebook.com/stories/100064123456789/UzpfSVNDOjE2NDY2MzQ1NjQ5MDQ2NTM=/";

    #[test]
    fn url_route_sends_every_web_page_through_yt_dlp_and_keeps_direct_media_direct() {
        for (url, route) in [
            (FACEBOOK_STORY, UrlRoute::Page),
            ("https://vimeo.com/123456", UrlRoute::Page),
            ("https://example.com/watch?v=1", UrlRoute::Page),
            ("http://127.0.0.1:8080/live", UrlRoute::Page),
            (
                "https://www.youtube.com/watch?v=abc123",
                UrlRoute::ExtractorOnly,
            ),
            ("https://youtu.be/abc123?t=42", UrlRoute::ExtractorOnly),
            ("https://x.com/user/status/123", UrlRoute::ExtractorOnly),
            ("https://cdn.example.com/clip.mp4", UrlRoute::Direct),
            (
                "https://cdn.example.com/Clip.MKV?token=1#t=5",
                UrlRoute::Direct,
            ),
            ("https://cdn.example.com/song.flac", UrlRoute::Direct),
            ("https://cdn.example.com/live/index.m3u8", UrlRoute::Direct),
            (
                "https://cdn.example.com/live/index.M3U8?sig=a",
                UrlRoute::Direct,
            ),
            (
                "https://cdn.example.com/dash/manifest.mpd",
                UrlRoute::Direct,
            ),
            ("https://radio.example.com/listen.pls", UrlRoute::Direct),
            ("http://127.0.0.1:8080/live.y4m", UrlRoute::Direct),
            ("http://camera.local/feed.mjpeg", UrlRoute::Direct),
            ("rtsp://camera.local/live", UrlRoute::Direct),
            ("smb://nas.local/share/movie", UrlRoute::Direct),
            ("rtmp://live.example.com/app/key", UrlRoute::Direct),
        ] {
            assert_eq!(url_route(url), route, "{url}");
            assert_eq!(needs_yt_dlp(url), route != UrlRoute::Direct, "{url}");
            assert_eq!(
                requires_yt_dlp(url),
                route == UrlRoute::ExtractorOnly,
                "{url}"
            );
        }
    }

    #[test]
    fn plan_open_url_resolves_any_web_page_and_opens_it_directly_without_yt_dlp() {
        assert_eq!(
            plan_open_url(FACEBOOK_STORY, true),
            OpenUrlPlan::PlayResolved {
                url: FACEBOOK_STORY.to_owned()
            }
        );
        assert_eq!(
            plan_open_url(FACEBOOK_STORY, false),
            OpenUrlPlan::PlayDirect {
                url: FACEBOOK_STORY.to_owned()
            }
        );
        assert_eq!(
            plan_open_url("https://cdn.example.com/live/index.m3u8", true),
            OpenUrlPlan::PlayDirect {
                url: "https://cdn.example.com/live/index.m3u8".to_owned()
            }
        );
    }

    #[test]
    fn unsupported_url_falls_back_to_direct_only_for_pages_yt_dlp_is_optional_for() {
        let unsupported = classify_yt_dlp_stderr(
            "ERROR: Unsupported URL: http://127.0.0.1:8080/live\n",
            Some(1),
        );
        assert_eq!(
            unsupported,
            UrlResolveError::Unsupported {
                detail: "Unsupported URL: http://127.0.0.1:8080/live".to_owned()
            }
        );
        assert!(falls_back_to_direct(
            &unsupported,
            "http://127.0.0.1:8080/live"
        ));
        assert!(falls_back_to_direct(&unsupported, FACEBOOK_STORY));
        assert!(!falls_back_to_direct(
            &unsupported,
            "https://www.youtube.com/feed/library"
        ));
        assert_eq!(
            diagnose_resolve_error(&unsupported).title,
            "No playable video found"
        );
        // Only yt-dlp's own "Unsupported URL:" verdict counts, not the phrase.
        let extractor = classify_yt_dlp_stderr(
            "ERROR: [vimeo] 1: unsupported URL format for this embed\n",
            Some(1),
        );
        assert!(!matches!(extractor, UrlResolveError::Unsupported { .. }));
        assert!(!falls_back_to_direct(&extractor, "https://vimeo.com/1"));

        // A page yt-dlp knows but cannot open reports why, never a libmpv code.
        let login = classify_yt_dlp_stderr(
            "ERROR: [facebook] 123: This content isn't available because you need to log in\n",
            Some(1),
        );
        assert!(!falls_back_to_direct(&login, FACEBOOK_STORY));
        assert!(diagnose_resolve_error(&login).detail.contains("log in"));
        let private = classify_yt_dlp_stderr("ERROR: [vimeo] 1: Private video\n", Some(1));
        assert!(matches!(private, UrlResolveError::NotPlayableMedia { .. }));
        assert!(!falls_back_to_direct(&private, "https://vimeo.com/1"));
    }

    #[test]
    fn the_default_selector_starts_at_most_at_1080p_and_still_falls_back() {
        let (first, rest) = DEFAULT_YTDL_FORMAT.split_once('/').unwrap();
        assert_eq!(first, "bestvideo[height<=1080]+bestaudio");
        assert!(rest.ends_with("bestvideo+bestaudio/best"), "{rest}");
    }

    #[test]
    fn yt_dlp_offers_the_av1_track_of_the_same_picture_and_client_beside_h264() {
        let (h264, av1, audio) = (
            "https://v1.googlevideo.com/videoplayback?itag=137",
            "https://v1.googlevideo.com/videoplayback?itag=399",
            "https://v2.googlevideo.com/videoplayback?itag=251",
        );
        let stream = |change: &dyn Fn(&mut Value), policy: bool| {
            let track = |url: &str, codec: &str, size: u64| {
                serde_json::json!({
                    "url": url, "vcodec": codec, "acodec": "none", "height": 1080, "fps": 24,
                    "dynamic_range": "SDR", "ext": "mp4", "filesize": size,
                    "http_headers": {"User-Agent": "UA-A"}
                })
            };
            let mut other = track(av1, "av01.0.08M.08", 20);
            change(&mut other);
            let page = serde_json::json!({
                "duration": 600,
                "requested_formats": [track(h264, "avc1.640028", 10), {
                    "url": audio, "vcodec": "none", "acodec": "opus", "ext": "webm",
                    "http_headers": {"User-Agent": "UA-A"}
                }],
                "formats": [track(h264, "avc1.640028", 10), other]
            });
            let page = page.to_string();
            let url = "https://www.youtube.com/watch?v=abc123";
            parse_yt_dlp_json_with_format_policy(&page, url, policy).unwrap()
        };
        let mut found = stream(&|_| (), true);
        assert_eq!(found.media_url, h264, "H.264 stays the first choice");
        assert!(found.choose_av1());
        assert_eq!(
            (found.media_url.as_str(), found.media_content_length),
            (av1, Some(20))
        );
        assert_eq!(found.audio_url.as_deref(), Some(audio));

        for (field, value) in [
            ("height", serde_json::json!(720)),
            ("fps", serde_json::json!(60)),
            ("dynamic_range", serde_json::json!("HDR10")),
            ("http_headers", serde_json::json!({"User-Agent": "UA-B"})),
            ("vcodec", serde_json::json!("vp9")),
        ] {
            let found = stream(&|track| track[field] = value.clone(), true);
            assert_eq!(found.av1, None, "{field}");
        }
        assert_eq!(stream(&|_| (), false).av1, None, "the viewer's own format");
    }

    #[test]
    fn select_ytdl_format_honors_user_override_then_site_policy_then_default() {
        assert_eq!(
            select_ytdl_format("https://www.youtube.com/watch?v=abc", std::iter::empty()),
            DEFAULT_YTDL_FORMAT
        );
        assert_eq!(
            select_ytdl_format("https://x.com/user/status/1", std::iter::empty()),
            network_media::X_TWITTER_YTDL_FORMAT
        );
        assert_eq!(
            select_ytdl_format(
                "https://x.com/user/status/1",
                [("ytdl-format", "best[height<=720]")]
            ),
            "best[height<=720]"
        );
    }

    #[test]
    fn discover_yt_dlp_in_requires_executable_regular_file() {
        let root = tempfile::tempdir().expect("tempdir");
        let bin = root.path().join("bin");
        let fallback = root.path().join("homebrew").join("bin");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(&fallback).unwrap();

        // Windows tells a program by its name, the others by its permissions.
        let program = format!("{YOUTUBE_RESOLVER}{}", std::env::consts::EXE_SUFFIX);
        let non_exec = bin.join(YOUTUBE_RESOLVER);
        fs::write(&non_exec, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        fs::set_permissions(&non_exec, fs::Permissions::from_mode(0o644)).unwrap();

        let exec_tool = fallback.join(program);
        fs::write(&exec_tool, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        fs::set_permissions(&exec_tool, fs::Permissions::from_mode(0o755)).unwrap();

        let system = UrlResolverConfig::default();
        assert_eq!(
            discover_yt_dlp_in(&system, Some(bin.as_os_str()), &[]),
            None,
            "non-executable file on PATH must not count"
        );
        assert_eq!(
            discover_yt_dlp_in(
                &system,
                Some(bin.as_os_str()),
                std::slice::from_ref(&fallback)
            ),
            Some(exec_tool.clone()),
            "fallback directory supplies executable yt-dlp"
        );

        let missing = UrlResolverConfig {
            mode: UrlResolverMode::Missing,
            ..UrlResolverConfig::default()
        };
        assert_eq!(
            discover_yt_dlp_in(
                &missing,
                Some(fallback.as_os_str()),
                std::slice::from_ref(&fallback)
            ),
            None
        );

        let explicit = UrlResolverConfig {
            mode: UrlResolverMode::Executable,
            executable: Some(exec_tool.clone()),
            timeout_ms: DEFAULT_RESOLVE_TIMEOUT_MS,
            managed_executable: None,
        };
        assert_eq!(
            discover_yt_dlp_in(&explicit, None, &[]),
            Some(exec_tool.clone())
        );

        // The player's own copy wins over PATH once installed; a missing copy
        // leaves PATH in charge, and an explicit path still wins over both.
        let managed_tool = root.path().join("managed-yt-dlp");
        let with_managed = UrlResolverConfig {
            managed_executable: Some(managed_tool.clone()),
            ..UrlResolverConfig::default()
        };
        assert_eq!(
            discover_yt_dlp_in(&with_managed, None, std::slice::from_ref(&fallback)),
            Some(exec_tool.clone()),
            "a managed copy that is not installed yet does not hide PATH"
        );
        fs::write(&managed_tool, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        fs::set_permissions(&managed_tool, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            discover_yt_dlp_in(&with_managed, None, std::slice::from_ref(&fallback)),
            Some(managed_tool.clone())
        );
        let explicit_and_managed = UrlResolverConfig {
            managed_executable: Some(managed_tool),
            ..explicit
        };
        assert_eq!(
            discover_yt_dlp_in(&explicit_and_managed, None, &[]),
            Some(exec_tool)
        );
    }

    #[test]
    fn youtube_description_comes_only_from_the_playable_entry_for_the_original_page() {
        let json = r#"{
            "_type": "playlist",
            "description": "Playlist",
            "entries": [{
                "id": "fixture0001",
                "description": "  First line\n\n第二行  ",
                "url": "https://media.example/video.mp4?sig=secret",
                "webpage_url": "http://127.0.0.1:8096/other?token=private"
            }]
        }"#;
        let page = "https://www.youtube.com/watch?v=fixture0001";
        let video = parse_yt_dlp_json(json, page).unwrap().youtube.unwrap();
        assert_eq!(video.page_url, page);
        assert_eq!(video.description.as_deref(), Some("First line\n\n第二行"));
        for other in ["https://youtu.be/fixture0002", "https://example.test/page"] {
            assert!(parse_yt_dlp_json(json, other).unwrap().youtube.is_none());
        }
    }

    #[test]
    fn youtube_page_details_come_from_the_playable_entry_and_stay_public() {
        let json = r#"{
            "id": "fixture0001",
            "description": "Full text",
            "url": "https://media.example/video.mp4",
            "uploader": "Uploader Name",
            "channel_url": "https://www.youtube.com/channel/UCaaaaaaaaaaaaaaaaaaaaaa",
            "upload_date": "20240229",
            "view_count": 1234567,
            "like_count": "not a number",
            "categories": ["Music", 7, null],
            "tags": ["  live\nset ", "LIVE SET", "https://r1.googlevideo.com/videoplayback", "Encore"]
        }"#;
        let page = "https://www.youtube.com/watch?v=fixture0001";
        let video = parse_yt_dlp_json(json, page).unwrap().youtube.unwrap();
        let details = &video.details;
        assert_eq!(details.channel.as_deref(), Some("Uploader Name"));
        assert_eq!(
            details.channel_url.as_deref(),
            Some("https://www.youtube.com/channel/UCaaaaaaaaaaaaaaaaaaaaaa")
        );
        assert_eq!(details.published.as_deref(), Some("2024-02-29"));
        assert_eq!(details.view_count, Some(1_234_567));
        assert_eq!(details.like_count, None);
        assert_eq!(details.categories, ["Music"]);
        assert_eq!(details.tags, ["live set", "Encore"]);

        let channel_first = json
            .replace(r#""uploader""#, r#""channel": "Channel Name", "uploader""#)
            .replace("20240229", "20230229");
        let video = parse_yt_dlp_json(&channel_first, page)
            .unwrap()
            .youtube
            .unwrap();
        assert_eq!(video.details.channel.as_deref(), Some("Channel Name"));
        assert_eq!(video.details.published, None, "2023 had no 29 February");
        // A page that is not a YouTube video carries no details at all.
        assert!(
            parse_yt_dlp_json(json, "https://example.test/page")
                .unwrap()
                .youtube
                .is_none()
        );
    }

    #[test]
    fn a_facebook_or_instagram_video_brings_its_page_author_date_and_text() {
        let reel = "https://m.facebook.com/reel/123/?mibextid=private";
        let stream = parse_yt_dlp_json(
            r#"{
                "id": "123",
                "title": "A reel",
                "description": " Line one\n0:05 Drop ",
                "url": "https://video.example/a.mp4?sig=secret",
                "webpage_url": "https://www.facebook.com/login/?next=private",
                "uploader": "Some Page",
                "uploader_id": "100",
                "upload_date": "20261220",
                "view_count": 42
            }"#,
            reel,
        )
        .unwrap();
        assert!(stream.youtube.is_none());
        let page = stream.web_page.unwrap();
        assert_eq!(page.site, "Facebook");
        assert_eq!(page.page_url, "https://www.facebook.com/reel/123");
        assert_eq!(page.description.as_deref(), Some("Line one\n0:05 Drop"));
        assert_eq!(page.details.channel.as_deref(), Some("Some Page"));
        assert_eq!(
            page.details.channel_url.as_deref(),
            Some("https://www.facebook.com/100")
        );
        assert_eq!(page.details.published.as_deref(), Some("2026-12-20"));
        assert_eq!(page.details.view_count, Some(42));

        // A post with several items: the post has the text, the item the stream.
        let post = r#"{
            "_type": "playlist",
            "title": "Post by some.one",
            "description": "The post",
            "uploader": "Some One",
            "channel": "some.one",
            "upload_date": "20261219",
            "entries": [{
                "id": "a", "title": "Video 1", "like_count": 7,
                "url": "https://video.example/b.mp4"
            }]
        }"#;
        let page = parse_yt_dlp_json(post, "https://www.instagram.com/p/Cx1/?igsh=private")
            .unwrap()
            .web_page
            .unwrap();
        assert_eq!(page.page_url, "https://www.instagram.com/p/Cx1");
        assert_eq!(page.description.as_deref(), Some("The post"));
        assert_eq!(page.details.channel.as_deref(), Some("some.one"));
        assert_eq!(
            page.details.channel_url.as_deref(),
            Some("https://www.instagram.com/some.one")
        );
        assert_eq!(page.details.published.as_deref(), Some("2026-12-19"));
        assert_eq!(page.details.like_count, Some(7));

        let other = parse_yt_dlp_json(post, "https://example.test/p/Cx1").unwrap();
        assert!(other.web_page.is_none());
    }

    #[test]
    fn parse_yt_dlp_json_supports_muxed_dash_live_playlist_and_rejects_non_video() {
        let original = "https://www.youtube.com/watch?v=abc123";
        let muxed = parse_yt_dlp_json(
            r#"{
                "title": "Muxed Talk",
                "duration": 125.5,
                "url": "https://cdn.example/video.mp4",
                "vcodec": "avc1",
                "acodec": "mp4a",
                "http_headers": {"User-Agent": "OKP-Test/1.0", "Referer": "https://www.youtube.com/"}
            }"#,
            original,
        )
        .expect("muxed stream parses");
        assert_eq!(muxed.original_url, original);
        assert_eq!(muxed.media_url, "https://cdn.example/video.mp4");
        assert_eq!(muxed.audio_url, None);
        assert_eq!(muxed.title.as_deref(), Some("Muxed Talk"));
        assert_eq!(muxed.duration, Some(125.5));
        assert!(!muxed.is_live);
        assert_eq!(muxed.user_agent.as_deref(), Some("OKP-Test/1.0"));
        assert_eq!(muxed.referrer.as_deref(), Some("https://www.youtube.com/"));

        let dash = parse_yt_dlp_json(
            r#"{
                "title": "DASH Video",
                "duration": 60,
                "requested_formats": [
                    {"url": "https://cdn.example/v.mp4", "vcodec": "avc1", "acodec": "none"},
                    {"url": "https://cdn.example/a.m4a", "vcodec": "none", "acodec": "mp4a"}
                ]
            }"#,
            original,
        )
        .expect("DASH formats parse");
        assert_eq!(dash.media_url, "https://cdn.example/v.mp4");
        assert_eq!(dash.audio_url.as_deref(), Some("https://cdn.example/a.m4a"));

        // Video from one client, audio from another whose URL is bound to
        // its own agent: the audio is taken from the video's client.
        let mixed = parse_yt_dlp_json(
            r#"{
                "title": "Mixed Clients",
                "requested_formats": [
                    {"url": "https://cdn.example/v.m3u8", "vcodec": "avc1", "acodec": "none",
                     "http_headers": {"User-Agent": "Safari-Client"}},
                    {"url": "https://cdn.example/vr-audio.webm", "vcodec": "none", "acodec": "opus",
                     "http_headers": {"User-Agent": "VR-Client"}}
                ],
                "formats": [
                    {"url": "https://cdn.example/vr-audio.webm", "vcodec": "none", "acodec": "opus",
                     "abr": 160, "http_headers": {"User-Agent": "VR-Client"}},
                    {"url": "https://cdn.example/safari-low.m4a", "vcodec": "none", "acodec": "mp4a",
                     "abr": 48, "http_headers": {"User-Agent": "Safari-Client"}},
                    {"url": "https://cdn.example/safari-high.m4a", "vcodec": "none", "acodec": "mp4a",
                     "abr": 128, "http_headers": {"User-Agent": "Safari-Client"}},
                    {"url": "https://cdn.example/v.m3u8", "vcodec": "avc1", "acodec": "none",
                     "http_headers": {"User-Agent": "Safari-Client"}}
                ]
            }"#,
            original,
        )
        .expect("mixed-client formats parse");
        assert_eq!(mixed.user_agent.as_deref(), Some("Safari-Client"));
        assert_eq!(
            mixed.audio_url.as_deref(),
            Some("https://cdn.example/safari-high.m4a")
        );

        let live = parse_yt_dlp_json(
            r#"{
                "title": "Live News",
                "is_live": true,
                "duration": 999,
                "url": "https://cdn.example/live.m3u8"
            }"#,
            original,
        )
        .expect("live stream parses");
        assert!(live.is_live);
        assert_eq!(live.duration, None);

        let playlist = parse_yt_dlp_json(
            r#"{
                "_type": "playlist",
                "entries": [
                    {"title": "First Entry", "url": "https://cdn.example/first.mp4"}
                ]
            }"#,
            original,
        )
        .expect("playlist entry parses");
        assert_eq!(playlist.title.as_deref(), Some("First Entry"));
        assert_eq!(playlist.media_url, "https://cdn.example/first.mp4");

        // Non-video / storyboard / file:// URLs must be rejected.
        assert!(matches!(
            parse_yt_dlp_json(
                r#"{"title": "Storyboard", "ext": "mhtml", "vcodec": "none", "acodec": "none", "url": "https://cdn.example/sb.mhtml"}"#,
                original
            ),
            Err(UrlResolveError::NotPlayableMedia { .. })
        ));
        assert!(matches!(
            parse_yt_dlp_json(
                r#"{"title": "Local Escape", "url": "file:///etc/passwd"}"#,
                original
            ),
            Err(UrlResolveError::NotPlayableMedia { .. })
        ));
    }

    #[test]
    fn youtube_audio_policy_preserves_language_when_matching_the_video_agent() {
        let original = "https://youtu.be/fixture0001";
        let selected_audio = "https://example.test/ru-mismatched.m4a";
        let compatible_audio = "https://example.test/ru-compatible.m4a";
        let response = serde_json::json!({
            "duration": 30,
            "requested_formats": [
                {"url":"https://example.test/video.mp4","height":1080,"vcodec":"avc1","acodec":"none",
                 "http_headers":{"User-Agent":"video-agent"}},
                {"url":selected_audio,"language":"ru","vcodec":"none","acodec":"mp4a",
                 "http_headers":{"User-Agent":"other-agent"}}
            ],
            "formats": [
                {"url":compatible_audio,"language":"rus","vcodec":"none","acodec":"mp4a","abr":64,
                 "http_headers":{"User-Agent":"video-agent"}},
                {"url":"https://example.test/eng.m4a","language":"eng","vcodec":"none","acodec":"mp4a","abr":256,
                 "http_headers":{"User-Agent":"video-agent"}}
            ]
        });
        let stream = parse_yt_dlp_json(&response.to_string(), original).unwrap();
        assert_eq!(stream.video_height, Some(1080));
        assert_eq!(stream.audio_url.as_deref(), Some(compatible_audio));
    }

    #[test]
    fn parse_yt_dlp_json_prefers_h264_only_at_matching_resolution_fps_and_dynamic_range() {
        let original = "https://www.youtube.com/watch?v=abc123";
        let av1_1080 = "https://v1.googlevideo.com/videoplayback?itag=399";
        let h264_1080 = "https://v1.googlevideo.com/videoplayback?itag=299";
        let h264_720 = "https://v1.googlevideo.com/videoplayback?itag=298";
        let audio = "https://v2.googlevideo.com/videoplayback?itag=251";

        let upgraded = parse_yt_dlp_json(
            &serde_json::json!({
                "duration": 600,
                "requested_formats": [
                    {
                        "url": av1_1080, "vcodec": "av01.0.09M.08", "acodec": "none",
                        "height": 1080, "fps": 60, "dynamic_range": "SDR", "ext": "mp4",
                        "filesize": 135906768, "http_headers": {"User-Agent": "UA-A"}
                    },
                    {
                        "url": audio, "vcodec": "none", "acodec": "opus", "ext": "webm",
                        "filesize": 10267329, "http_headers": {"User-Agent": "UA-A"}
                    }
                ],
                "formats": [
                    {
                        "url": h264_720, "vcodec": "avc1.4D4020", "acodec": "none",
                        "height": 720, "fps": 60, "dynamic_range": "SDR", "ext": "mp4",
                        "filesize": 159981757, "vbr": 3489, "http_headers": {"User-Agent": "UA-A"}
                    },
                    {
                        "url": h264_1080, "vcodec": "avc1.64002A", "acodec": "none",
                        "height": 1080, "fps": 60, "dynamic_range": "SDR", "ext": "mp4",
                        "filesize": 282209171, "vbr": 6731, "http_headers": {"User-Agent": "UA-A"}
                    }
                ]
            })
            .to_string(),
            original,
        )
        .unwrap();
        assert_eq!(upgraded.media_url, h264_1080);
        assert_eq!(upgraded.media_content_length, Some(282_209_171));
        assert_eq!(upgraded.audio_content_length, Some(10_267_329));
        assert_eq!(upgraded.media_ext.as_deref(), Some("mp4"));
        assert_eq!(upgraded.audio_ext.as_deref(), Some("webm"));
        // Only a track of the page's whole list is offered, and this one was the picked one.
        assert_eq!(upgraded.av1, None);

        // Must NEVER downgrade HDR or 60fps to SDR / lower resolution.
        let hdr_kept = parse_yt_dlp_json(
            &serde_json::json!({
                "duration": 600,
                "requested_formats": [
                    {
                        "url": av1_1080, "vcodec": "av01.0.09M.10", "acodec": "none",
                        "height": 1080, "fps": 60, "dynamic_range": "HDR10", "ext": "mp4",
                        "filesize": 135906768, "http_headers": {"User-Agent": "UA-A"}
                    },
                    {
                        "url": audio, "vcodec": "none", "acodec": "opus", "ext": "webm",
                        "http_headers": {"User-Agent": "UA-A"}
                    }
                ],
                "formats": [
                    {
                        "url": h264_1080, "vcodec": "avc1.64002A", "acodec": "none",
                        "height": 1080, "fps": 60, "dynamic_range": "SDR", "ext": "mp4",
                        "http_headers": {"User-Agent": "UA-A"}
                    }
                ]
            })
            .to_string(),
            original,
        )
        .unwrap();
        assert_eq!(hdr_kept.media_url, av1_1080);

        // Custom user ytdl-format must NEVER be overridden, nor non-YouTube/spoofed host paths.
        let sdr_payload = serde_json::json!({
            "duration": 600,
            "requested_formats": [
                {
                    "url": av1_1080, "vcodec": "av01.0.09M.08", "acodec": "none",
                    "height": 1080, "fps": 60, "dynamic_range": "SDR", "ext": "mp4",
                    "filesize": 135906768, "http_headers": {"User-Agent": "UA-A"}
                },
                {
                    "url": audio, "vcodec": "none", "acodec": "opus", "ext": "webm",
                    "http_headers": {"User-Agent": "UA-A"}
                }
            ],
            "formats": [
                {
                    "url": h264_1080, "vcodec": "avc1.64002A", "acodec": "none",
                    "height": 1080, "fps": 60, "dynamic_range": "SDR", "ext": "mp4",
                    "vbr": 6731, "http_headers": {"User-Agent": "UA-A"}
                }
            ]
        })
        .to_string();
        let custom_kept =
            parse_yt_dlp_json_with_format_policy(&sdr_payload, original, false).unwrap();
        assert_eq!(custom_kept.media_url, av1_1080);
        let non_yt_kept = parse_yt_dlp_json(&sdr_payload, "https://vimeo.com/12345").unwrap();
        assert_eq!(non_yt_kept.media_url, av1_1080);

        // Substring host spoofing must not qualify as googlevideo direct.
        assert!(!is_googlevideo_direct(
            "https://evil.example/.googlevideo.com/videoplayback?itag=299"
        ));
    }

    #[test]
    fn page_thumbnail_comes_from_thumbnail_or_the_best_of_thumbnails() {
        let original = "https://www.facebook.com/watch/?v=1";
        let explicit = parse_yt_dlp_json(
            r#"{"url": "https://cdn.example/v.mp4",
                "thumbnail": "https://img.example/best.jpg",
                "thumbnails": [{"url": "https://img.example/other.jpg", "preference": 9}]}"#,
            original,
        )
        .expect("parses");
        assert_eq!(
            explicit.thumbnail_url.as_deref(),
            Some("https://img.example/best.jpg")
        );

        let listed = parse_yt_dlp_json(
            r#"{"url": "https://cdn.example/v.mp4",
                "thumbnail": "file:///etc/passwd",
                "thumbnails": [
                    {"url": "https://img.example/small.jpg", "width": 120, "height": 90},
                    {"url": "https://img.example/large.webp", "width": 1280, "height": 720},
                    {"url": "https://img.example/medium.jpg", "width": 640, "height": 360},
                    {"url": "file:///tmp/huge.png", "width": 9000, "height": 9000},
                    {"url": "https://img.example/unsized.jpg"}
                ]}"#,
            original,
        )
        .expect("parses");
        assert_eq!(
            listed.thumbnail_url.as_deref(),
            Some("https://img.example/large.webp")
        );

        let preferred = parse_yt_dlp_json(
            r#"{"url": "https://cdn.example/v.mp4",
                "thumbnails": [
                    {"url": "https://img.example/a.jpg", "preference": -5, "width": 1920, "height": 1080},
                    {"url": "https://img.example/b.jpg", "preference": 1},
                    {"url": "https://img.example/c.jpg", "preference": 1}
                ]}"#,
            original,
        )
        .expect("parses");
        assert_eq!(
            preferred.thumbnail_url.as_deref(),
            Some("https://img.example/c.jpg")
        );

        let playlist = parse_yt_dlp_json(
            r#"{"_type": "playlist", "thumbnail": "https://img.example/page.jpg",
                "entries": [{"url": "https://cdn.example/first.mp4"}]}"#,
            original,
        )
        .expect("parses");
        assert_eq!(
            playlist.thumbnail_url.as_deref(),
            Some("https://img.example/page.jpg")
        );

        let none =
            parse_yt_dlp_json(r#"{"url": "https://cdn.example/v.mp4"}"#, original).expect("parses");
        assert_eq!(none.thumbnail_url, None);
    }

    #[test]
    fn page_chapters_parse_sorted_and_become_an_ffmetadata_document() {
        let original = "https://www.youtube.com/watch?v=abc123";
        let resolved = parse_yt_dlp_json(
            r#"{
                "title": "Talk",
                "duration": 600,
                "url": "https://cdn.example/video.mp4",
                "chapters": [
                    {"start_time": 175.0, "end_time": 438.0, "title": "Second; a=b #2"},
                    {"start_time": 0.0, "end_time": 175.0, "title": "Бумажуля"},
                    {"start_time": 438.5, "title": "  "},
                    {"start_time": -1, "title": "Bad"},
                    {"title": "No start"}
                ]
            }"#,
            original,
        )
        .expect("stream with chapters parses");
        assert_eq!(
            resolved.chapters,
            vec![
                ResolvedChapter {
                    start: 0.0,
                    title: Some("Бумажуля".to_owned())
                },
                ResolvedChapter {
                    start: 175.0,
                    title: Some("Second; a=b #2".to_owned())
                },
                ResolvedChapter {
                    start: 438.5,
                    title: None
                },
            ]
        );
        assert_eq!(
            resolved.chapters_ffmetadata().as_deref(),
            Some(
                ";FFMETADATA1\n\
                 [CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=175000\ntitle=Бумажуля\n\
                 [CHAPTER]\nTIMEBASE=1/1000\nSTART=175000\nEND=438500\ntitle=Second\\; a\\=b \\#2\n\
                 [CHAPTER]\nTIMEBASE=1/1000\nSTART=438500\nEND=600000\n"
            )
        );

        let plain = parse_yt_dlp_json(
            r#"{"title": "No chapters", "duration": 60, "url": "https://cdn.example/v.mp4"}"#,
            original,
        )
        .expect("stream without chapters parses");
        assert!(plain.chapters.is_empty());
        assert_eq!(plain.chapters_ffmetadata(), None);

        let live = parse_yt_dlp_json(
            r#"{"is_live": true, "url": "https://cdn.example/live.m3u8",
                "chapters": [{"start_time": 0, "title": "Live"}]}"#,
            original,
        )
        .expect("live stream parses");
        assert!(live.chapters.is_empty());
    }

    #[test]
    fn chapters_ffmetadata_skips_out_of_range_and_preserves_valid_and_largest_supported() {
        let original = "https://www.youtube.com/watch?v=abc123";
        let mut resolved = parse_yt_dlp_json(
            r#"{"title": "Talk", "duration": 600, "url": "https://cdn.example/video.mp4"}"#,
            original,
        )
        .expect("base stream parses");

        // Largest finite f64 seconds whose rounded milliseconds stay strictly below 2^63.
        let max_supported_secs = 9_223_372_036_854_774.0_f64;
        resolved.duration = Some(f64::MAX);
        resolved.chapters = vec![
            ResolvedChapter {
                start: -1.0,
                title: Some("Negative".to_owned()),
            },
            ResolvedChapter {
                start: f64::NAN,
                title: Some("NaN".to_owned()),
            },
            ResolvedChapter {
                start: f64::INFINITY,
                title: Some("PosInf".to_owned()),
            },
            ResolvedChapter {
                start: f64::NEG_INFINITY,
                title: Some("NegInf".to_owned()),
            },
            ResolvedChapter {
                start: 0.0,
                title: Some("Intro".to_owned()),
            },
            ResolvedChapter {
                start: 12.5,
                title: Some("Middle".to_owned()),
            },
            ResolvedChapter {
                start: max_supported_secs,
                title: Some("MaxSupported".to_owned()),
            },
            ResolvedChapter {
                start: i64::MAX as f64 / 1000.0,
                title: Some("I64Overflow".to_owned()),
            },
            ResolvedChapter {
                start: u64::MAX as f64 / 1000.0,
                title: Some("U64Overflow".to_owned()),
            },
            ResolvedChapter {
                start: f64::MAX,
                title: Some("F64Max".to_owned()),
            },
        ];

        assert_eq!(
            resolved.chapters_ffmetadata().as_deref(),
            Some(
                ";FFMETADATA1\n\
                 [CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=12500\ntitle=Intro\n\
                 [CHAPTER]\nTIMEBASE=1/1000\nSTART=12500\nEND=9223372036854773760\ntitle=Middle\n\
                 [CHAPTER]\nTIMEBASE=1/1000\nSTART=9223372036854773760\nEND=9223372036854773761\ntitle=MaxSupported\n"
            )
        );

        // When every chapter is unrepresentable, export returns None rather than an empty header.
        resolved.chapters = vec![
            ResolvedChapter {
                start: f64::MAX,
                title: Some("F64Max".to_owned()),
            },
            ResolvedChapter {
                start: u64::MAX as f64 / 1000.0,
                title: Some("U64Overflow".to_owned()),
            },
            ResolvedChapter {
                start: i64::MAX as f64 / 1000.0,
                title: Some("I64Overflow".to_owned()),
            },
            ResolvedChapter {
                start: -5.0,
                title: Some("Negative".to_owned()),
            },
            ResolvedChapter {
                start: f64::NAN,
                title: Some("NaN".to_owned()),
            },
            ResolvedChapter {
                start: f64::INFINITY,
                title: Some("Inf".to_owned()),
            },
        ];
        assert_eq!(resolved.chapters_ffmetadata(), None);

        // Out-of-range chapter after a valid chapter does not shadow a valid stream duration.
        resolved.duration = Some(30.0);
        resolved.chapters = vec![
            ResolvedChapter {
                start: 0.0,
                title: Some("Intro".to_owned()),
            },
            ResolvedChapter {
                start: f64::MAX,
                title: Some("Bad".to_owned()),
            },
        ];
        assert_eq!(
            resolved.chapters_ffmetadata().as_deref(),
            Some(";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=30000\ntitle=Intro\n")
        );

        // Negative control: normal valid chapters keep exact START/END timestamps unchanged.
        resolved.duration = Some(25.0);
        resolved.chapters = vec![
            ResolvedChapter {
                start: 0.0,
                title: Some("First".to_owned()),
            },
            ResolvedChapter {
                start: 10.25,
                title: Some("Second".to_owned()),
            },
        ];
        assert_eq!(
            resolved.chapters_ffmetadata().as_deref(),
            Some(
                ";FFMETADATA1\n\
                 [CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=10250\ntitle=First\n\
                 [CHAPTER]\nTIMEBASE=1/1000\nSTART=10250\nEND=25000\ntitle=Second\n"
            )
        );
    }

    #[test]
    fn classify_yt_dlp_stderr_maps_the_youtube_bot_wall_to_its_own_class() {
        // The exact text #1117 reported, with yt-dlp's typographic apostrophe.
        let stderr = "ERROR: [youtube] yAOEZbQL2H0: Sign in to confirm you\u{2019}re not a bot. \
                      Use --cookies-from-browser or --cookies for the authentication. \
                      See  https://github.com/yt-dlp/yt-dlp/wiki/FAQ  for how to manually pass cookies.\n";
        let error = classify_yt_dlp_stderr(stderr, Some(1));
        let UrlResolveError::BotWall { tried, sign_in, .. } = &error else {
            panic!("the bot wall is its own class, got {error:?}");
        };
        assert!(tried.is_empty());
        assert_eq!(*sign_in, SignInOffer::Unavailable);
        let straight = classify_yt_dlp_stderr(
            "ERROR: [youtube] abc: Sign in to confirm you're not a bot\n",
            Some(1),
        );
        assert!(matches!(straight, UrlResolveError::BotWall { .. }));
        // The user never sees yt-dlp's own words or its cookie advice.
        let diagnostic = diagnose_resolve_error(&error);
        for text in [&diagnostic.title, &diagnostic.message, &diagnostic.detail] {
            assert!(!text.contains("--cookies"), "{text}");
            assert!(!text.contains("Sign in to confirm"), "{text}");
        }
        assert!(
            diagnostic
                .message
                .contains("OK Player tried the current yt-dlp")
        );
        // Only YouTube's own error line counts, not the phrase elsewhere.
        let elsewhere = classify_yt_dlp_stderr(
            "ERROR: [generic] x: this page says you are not a bot\n",
            Some(1),
        );
        assert!(!matches!(elsewhere, UrlResolveError::BotWall { .. }));
        // An age gate is not the bot wall.
        let age = classify_yt_dlp_stderr(
            "ERROR: [youtube] abc: Sign in to confirm your age. This video may be inappropriate\n",
            Some(1),
        );
        assert!(!matches!(age, UrlResolveError::BotWall { .. }));
    }

    #[test]
    fn extra_resolve_args_go_before_the_end_of_options() {
        let extra = [
            "--extractor-args".to_owned(),
            "youtube:player_client=mweb".to_owned(),
        ];
        let args = yt_dlp_resolve_args_with("https://youtu.be/abcdefghijk", "best", &extra);
        let end = args
            .iter()
            .position(|arg| arg == "--")
            .expect("options end");
        let at = args
            .iter()
            .position(|arg| arg == "--extractor-args")
            .expect("extra options are passed");
        assert!(at < end);
        assert_eq!(
            args.last().map(String::as_str),
            Some("https://youtu.be/abcdefghijk")
        );
    }

    #[test]
    fn classify_yt_dlp_stderr_maps_outdated_non_video_and_generic_errors() {
        let outdated = classify_yt_dlp_stderr(
            "ERROR: [youtube] abc: nsig extraction failed. Please update yt-dlp\n",
            Some(1),
        );
        assert!(matches!(outdated, UrlResolveError::OutdatedResolver { .. }));
        let diag = diagnose_resolve_error(&outdated);
        assert_eq!(diag.title, "Update yt-dlp");
        assert!(diag.message.contains("Update yt-dlp"));

        let non_video =
            classify_yt_dlp_stderr("ERROR: [youtube] abc: No video formats found!\n", Some(1));
        assert!(matches!(
            non_video,
            UrlResolveError::NotPlayableMedia { .. }
        ));
        assert_eq!(
            diagnose_resolve_error(&non_video).title,
            "No playable video found"
        );

        let generic = classify_yt_dlp_stderr("ERROR: network unreachable\n", Some(1));
        assert!(matches!(generic, UrlResolveError::Failed { .. }));
        assert_eq!(diagnose_resolve_error(&generic).title, "Playback failed");
    }

    #[cfg(unix)]
    #[test]
    fn resolve_with_fake_yt_dlp_handles_success_timeout_and_cancellation() {
        let root = tempfile::tempdir().expect("tempdir");
        let fake = root.path().join("fake-yt-dlp");
        okp_test_fixtures::write_executable(
            &fake,
            r#"#!/bin/sh
case "$*" in
  *okvideo*)
    printf '{"title":"Fake Clip","duration":12,"url":"http://127.0.0.1:9999/clip.mp4"}\n'
    exit 0
    ;;
  *outdated*)
    printf 'ERROR: [youtube] outdated: Please update yt-dlp\n' >&2
    exit 1
    ;;
  *slow*)
    sleep 30
    exit 0
    ;;
esac
exit 1
"#,
        );

        let control = Arc::new(ResolveControl::new());
        let ok = resolve_with_yt_dlp(
            &fake,
            "https://www.youtube.com/watch?v=okvideo",
            DEFAULT_YTDL_FORMAT,
            Duration::from_secs(5),
            &control,
        )
        .expect("fake yt-dlp succeeds");
        assert_eq!(ok.title.as_deref(), Some("Fake Clip"));
        assert_eq!(ok.media_url, "http://127.0.0.1:9999/clip.mp4");

        let outdated = resolve_with_yt_dlp(
            &fake,
            "https://www.youtube.com/watch?v=outdated",
            DEFAULT_YTDL_FORMAT,
            Duration::from_secs(5),
            &control,
        );
        assert!(matches!(
            outdated,
            Err(UrlResolveError::OutdatedResolver { .. })
        ));

        let timed_out = resolve_with_yt_dlp(
            &fake,
            "https://www.youtube.com/watch?v=slow",
            DEFAULT_YTDL_FORMAT,
            Duration::from_millis(120),
            &control,
        );
        assert_eq!(timed_out, Err(UrlResolveError::TimedOut));

        let cancel_control = Arc::new(ResolveControl::new());
        let canceller = Arc::clone(&cancel_control);
        let cancel_thread = thread::spawn(move || {
            thread::sleep(Duration::from_millis(80));
            canceller.cancel();
        });
        let cancelled = resolve_with_yt_dlp(
            &fake,
            "https://www.youtube.com/watch?v=slow",
            DEFAULT_YTDL_FORMAT,
            Duration::from_secs(5),
            &cancel_control,
        );
        cancel_thread.join().unwrap();
        assert_eq!(cancelled, Err(UrlResolveError::Cancelled));
    }

    /// A long video's metadata (formats and automatic captions in every
    /// language) is larger than 8 MiB with current yt-dlp; it must still resolve.
    #[cfg(unix)]
    #[test]
    fn resolve_accepts_metadata_larger_than_eight_mebibytes() {
        let root = tempfile::tempdir().expect("tempdir");
        let padding = "x".repeat(12 * 1024 * 1024);
        let json = format!(
            r#"{{"title":"Long Clip","duration":3600,"url":"http://127.0.0.1:9999/clip.mp4","automatic_captions":{{"pad":"{padding}"}}}}"#
        );
        let payload = root.path().join("metadata.json");
        fs::write(&payload, json).unwrap();
        let fake = root.path().join("fake-yt-dlp");
        okp_test_fixtures::write_executable(
            &fake,
            format!("#!/bin/sh\ncat '{}'\n", payload.display()),
        );

        let resolved = resolve_with_yt_dlp(
            &fake,
            "https://www.youtube.com/watch?v=longvideo",
            DEFAULT_YTDL_FORMAT,
            Duration::from_secs(20),
            &Arc::new(ResolveControl::new()),
        )
        .expect("12 MiB of metadata resolves");
        assert_eq!(resolved.title.as_deref(), Some("Long Clip"));
        assert_eq!(resolved.media_url, "http://127.0.0.1:9999/clip.mp4");
    }

    #[test]
    fn typed_yt_dlp_parser_handles_non_object_lenient_fields_and_storyboard() {
        assert!(matches!(
            parse_yt_dlp_json("null", "https://www.youtube.com/watch?v=abc123"),
            Err(UrlResolveError::NotPlayableMedia { .. })
        ));
        assert!(matches!(
            parse_yt_dlp_json("[1,2,3]", "https://www.youtube.com/watch?v=abc123"),
            Err(UrlResolveError::NotPlayableMedia { .. })
        ));

        let raw = r#"{
            "id": "fixture0001",
            "title": "  Chapters & Poster  ",
            "description": "Public description",
            "duration": 120.0,
            "http_headers": {"user-agent": "TopUA", "referer": "https://www.youtube.com/", "extra": 42},
            "chapters": [
                {"start_time": 0, "title": "Intro"},
                "not-an-object",
                {"start_time": "invalid"},
                {"start_time": 30, "title": "Main"}
            ],
            "thumbnails": [
                {"url": "https://i.ytimg.com/small.jpg", "width": 120, "height": 90, "preference": 1},
                {"url": "https://i.ytimg.com/large.jpg", "width": 1280, "height": 720, "preference": 5}
            ],
            "formats": [
                {
                    "format_id": "sb0",
                    "protocol": "mhtml",
                    "width": 160,
                    "height": 90,
                    "columns": 5,
                    "rows": 5,
                    "fps": 1.0,
                    "fragments": [{"url": "https://i.ytimg.com/sb/fixture0001/0.jpg"}]
                }
            ],
            "requested_formats": [
                {"url": "https://r1.googlevideo.com/v", "vcodec": "avc1", "acodec": "none", "height": 1080, "filesize": 1000},
                {"url": "https://r1.googlevideo.com/a", "vcodec": "none", "acodec": "mp4a", "filesize": 200}
            ],
            "subtitles": {"en": [{"url": "https://example.invalid"}]},
            "heatmap": [{"start_time": 0, "value": 1.0}]
        }"#;
        let parsed = parse_yt_dlp_json(raw, "https://www.youtube.com/watch?v=fixture0001")
            .expect("typed parser handles extra metadata and lenient fields");
        assert_eq!(parsed.title.as_deref(), Some("Chapters & Poster"));
        assert_eq!(
            parsed.thumbnail_url.as_deref(),
            Some("https://i.ytimg.com/large.jpg")
        );
        assert_eq!(parsed.chapters.len(), 2);
        assert!(parsed.storyboard.is_some());
        let timeline = parsed
            .storyboard_timeline
            .as_deref()
            .expect("the seek hover gets the whole-timeline plan too");
        assert_eq!(
            timeline.cell_at(7.0),
            Some(crate::youtube_storyboard_timeline::TimelineCell {
                sheet: 0,
                column: 2,
                row: 1
            })
        );
        // A chapterless video has no chapter plan but still a hover plan (#1441).
        let chapterless = raw.replace(r#""chapters": ["#, r#""unused_chapters": ["#);
        let parsed_chapterless =
            parse_yt_dlp_json(&chapterless, "https://www.youtube.com/watch?v=fixture0001").unwrap();
        assert!(parsed_chapterless.storyboard.is_none());
        assert!(parsed_chapterless.storyboard_timeline.is_some());
        assert!(!format!("{parsed:?}").contains("i.ytimg.com/sb/"));
        assert_eq!(parsed.user_agent.as_deref(), Some("TopUA"));
        assert_eq!(parsed.video_height, Some(1080));
        assert_eq!(parsed.media_content_length, Some(1000));
        assert_eq!(parsed.audio_content_length, Some(200));
    }

    #[cfg(unix)]
    #[test]
    fn standby_yt_dlp_resolves_via_stdin_and_kills_process_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("standby-yt-dlp");
        okp_test_fixtures::write_executable(
            &script,
            r#"#!/bin/sh
if [ "$#" -ge 2 ]; then
  if ! IFS= read -r line; then
    sleep 30
    exit 0
  fi
  printf '{"title":"Batch OK","duration":42,"url":"http://127.0.0.1:9/v.mp4"}\n'
fi
"#,
        );

        let key = StandbyKey {
            executable: script.clone(),
            args: yt_dlp_batch_args_with(DEFAULT_YTDL_FORMAT, &[]),
            env: vec![("DENO_NO_UPDATE_CHECK".to_owned(), OsString::from("1"))],
        };
        let mut standby = StandbyYtDlp::spawn(key.clone()).expect("spawn standby");
        assert!(standby.matches_and_alive(&key));
        let wrong_key = StandbyKey {
            executable: script.clone(),
            args: yt_dlp_batch_args_with("best", &[]),
            env: vec![],
        };
        assert!(!standby.matches_and_alive(&wrong_key));

        let control = ResolveControl::new();
        let resolved = standby
            .resolve_url(
                "https://www.youtube.com/watch?v=fixture0001",
                DEFAULT_YTDL_FORMAT,
                Duration::from_secs(5),
                &control,
            )
            .expect("standby resolves URL from stdin");
        assert_eq!(resolved.title.as_deref(), Some("Batch OK"));

        // Dropping an unconsumed standby must terminate the child process promptly.
        let unconsumed_script = dir.path().join("sleeper");
        let pid_file = dir.path().join("sleeper.pid");
        okp_test_fixtures::write_executable(
            &unconsumed_script,
            format!("#!/bin/sh\necho $$ > '{}'\nsleep 30\n", pid_file.display()),
        );
        let sleeper_key = StandbyKey {
            executable: unconsumed_script,
            args: vec![],
            env: vec![],
        };
        let sleeper = StandbyYtDlp::spawn(sleeper_key).expect("spawn sleeper");
        let wait_pid = Instant::now() + Duration::from_secs(30);
        let pid_str = loop {
            if let Ok(text) = fs::read_to_string(&pid_file)
                && !text.trim().is_empty()
            {
                break text.trim().to_owned();
            }
            assert!(Instant::now() < wait_pid, "sleeper pid not written");
            thread::sleep(Duration::from_millis(10));
        };
        let pid: i32 = pid_str.parse().unwrap();
        drop(sleeper);
        // SAFETY: kill(pid, 0) probes whether the process still exists after Drop reaped it.
        let alive = unsafe { libc::kill(pid, 0) == 0 };
        assert!(!alive, "dropped standby process {pid} survived Drop");
    }

    #[cfg(unix)]
    #[test]
    fn standby_yt_dlp_cancellation_kills_in_flight_worker_immediately() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("slow-standby");
        let pid_file = dir.path().join("slow.pid");
        okp_test_fixtures::write_executable(
            &script,
            format!(
                r#"#!/bin/sh
echo $$ > '{}'
IFS= read -r _url || exit 1
sleep 30
"#,
                pid_file.display()
            ),
        );

        let key = StandbyKey {
            executable: script,
            args: yt_dlp_batch_args_with(DEFAULT_YTDL_FORMAT, &[]),
            env: vec![],
        };
        let standby = StandbyYtDlp::spawn(key).expect("spawn slow standby");
        let wait_pid = Instant::now() + Duration::from_secs(30);
        let pid_str = loop {
            if let Ok(text) = fs::read_to_string(&pid_file)
                && !text.trim().is_empty()
            {
                break text.trim().to_owned();
            }
            assert!(Instant::now() < wait_pid, "slow standby pid not written");
            thread::sleep(Duration::from_millis(10));
        };
        let pid: i32 = pid_str.parse().unwrap();
        let control = Arc::new(ResolveControl::new());
        let cancel = Arc::clone(&control);
        let cancel_thread = thread::spawn(move || {
            thread::sleep(Duration::from_millis(60));
            cancel.cancel();
        });
        let started = Instant::now();
        let outcome = standby.resolve_url(
            "https://www.youtube.com/watch?v=slow",
            DEFAULT_YTDL_FORMAT,
            Duration::from_secs(30),
            &control,
        );
        cancel_thread.join().unwrap();
        assert_eq!(outcome, Err(UrlResolveError::Cancelled));
        // The script sleeps for 30 seconds, and the resolver would wait as long.
        assert!(started.elapsed() < Duration::from_secs(10));
        // SAFETY: kill(pid, 0) checks the process is already reaped after cancel.
        let alive = unsafe { libc::kill(pid, 0) == 0 };
        assert!(!alive, "cancelled standby process {pid} still alive");
    }
}
