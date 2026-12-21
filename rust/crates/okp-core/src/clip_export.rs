//! Portable eligibility, output naming, FFmpeg planning, progress parsing, and
//! actual-duration verification for exporting an A-B clip or animated GIF.
//!
//! Shells own presentation (native save picker, progress sheet, error display).
//! This module owns the shared rules and command planning so macOS, Linux, and
//! Windows agree on eligibility, naming, bounds, and duration checks.

use std::env;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::time_code;

mod editor;
pub use editor::*;

/// The shortest deliberate export selection accepted by the product model.
pub const MIN_EXPORT_DURATION_SECONDS: f64 = 1.0;
/// The longest selection accepted by the export workflow.
pub const MAX_EXPORT_DURATION_SECONDS: f64 = 300.0;
/// Default clip span used when opening Export Clip without an active A–B loop.
pub const DEFAULT_CLIP_SPAN_SECONDS: f64 = 10.0;
/// Small upper-bound slack when comparing an end timestamp against container duration.
const DURATION_BOUND_EPSILON_SECONDS: f64 = 0.05;

/// Duration policy supplied to the eligibility evaluator.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClipExportLimits {
    pub min_seconds: f64,
    pub max_seconds: f64,
}

impl Default for ClipExportLimits {
    fn default() -> Self {
        Self {
            min_seconds: MIN_EXPORT_DURATION_SECONDS,
            max_seconds: MAX_EXPORT_DURATION_SECONDS,
        }
    }
}

impl ClipExportLimits {
    fn is_valid(self) -> bool {
        self.min_seconds.is_finite()
            && self.max_seconds.is_finite()
            && self.min_seconds >= 0.0
            && self.max_seconds >= self.min_seconds
    }
}

/// Runtime support discovered for the FFmpeg encoder path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipExportTooling {
    Available,
    MissingFfmpeg,
}

/// How the session discovers or overrides `ffmpeg` for clip export.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipExporterMode {
    /// Discover `ffmpeg` on `PATH` and standard macOS package manager paths.
    #[default]
    Auto,
    /// Use an explicit executable path (used by tests and hosted verification).
    Executable,
    /// Pretend `ffmpeg` is unavailable (used to verify missing-tooling UX).
    Disabled,
}

/// Configuration for locating `ffmpeg`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClipExporterConfig {
    pub mode: ClipExporterMode,
    pub executable: Option<PathBuf>,
}

/// A validated A-B interval in seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClipExportSelection {
    pub start_seconds: f64,
    pub end_seconds: f64,
}

impl ClipExportSelection {
    pub fn duration_seconds(self) -> f64 {
        self.end_seconds - self.start_seconds
    }
}

/// The format selected in the Export Clip sheet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipExportFormat {
    #[default]
    VideoClip,
    AnimatedGif,
}

impl ClipExportFormat {
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::VideoClip => "mp4",
            Self::AnimatedGif => "gif",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::VideoClip => "Video Clip (MP4)",
            Self::AnimatedGif => "Animated GIF",
        }
    }
}

/// Audio for an MP4 export, independent of the player's volume and track IDs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipExportAudio {
    /// Include the first embedded audio stream, if present.
    #[default]
    Original,
    /// Produce a video-only file with no audio stream.
    Muted,
}

/// Pure command payload ready for an encoder implementation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClipExportRequest {
    pub selection: ClipExportSelection,
    pub format: ClipExportFormat,
}

/// Eligibility shown by the A-B export entry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ClipExportEligibility {
    NoSelection,
    InvalidRange,
    SelectionTooShort {
        duration_seconds: f64,
        min_seconds: f64,
    },
    SelectionTooLong {
        duration_seconds: f64,
        max_seconds: f64,
    },
    MissingTooling,
    Ready(ClipExportSelection),
}

impl ClipExportEligibility {
    pub const fn is_ready(self) -> bool {
        matches!(self, Self::Ready(_))
    }

    /// Builds the encoder-facing command only after all shared checks pass.
    pub const fn request(self, format: ClipExportFormat) -> Option<ClipExportRequest> {
        match self {
            Self::Ready(selection) => Some(ClipExportRequest { selection, format }),
            _ => None,
        }
    }

    /// Human-readable status text for this eligibility outcome.
    #[must_use]
    pub fn reason(self) -> String {
        match self {
            Self::NoSelection => "Set both start and end times to export".to_owned(),
            Self::InvalidRange => "End time must be after start time".to_owned(),
            Self::SelectionTooShort { min_seconds, .. } => {
                format!("Select at least {}", format_limit_label(min_seconds))
            }
            Self::SelectionTooLong { max_seconds, .. } => {
                format!("Select {} or less", format_limit_label(max_seconds))
            }
            Self::MissingTooling => {
                "FFmpeg is required to export clips. Install FFmpeg and try again.".to_owned()
            }
            Self::Ready(selection) => format!(
                "Ready to export ({})",
                format_duration_summary(selection.duration_seconds())
            ),
        }
    }
}

/// Evaluates the current A-B endpoints without performing any I/O.
pub fn clip_export_eligibility(
    a_seconds: Option<f64>,
    b_seconds: Option<f64>,
    tooling: ClipExportTooling,
    limits: ClipExportLimits,
) -> ClipExportEligibility {
    let (Some(start_seconds), Some(end_seconds)) = (a_seconds, b_seconds) else {
        return ClipExportEligibility::NoSelection;
    };
    if !limits.is_valid()
        || !start_seconds.is_finite()
        || !end_seconds.is_finite()
        || start_seconds < 0.0
        || end_seconds <= start_seconds
    {
        return ClipExportEligibility::InvalidRange;
    }

    let selection = ClipExportSelection {
        start_seconds,
        end_seconds,
    };
    let duration_seconds = selection.duration_seconds();
    // Subtracting two independently parsed frame labels can lose a few ULPs
    // at an inclusive limit. Keep the allowance below a nanosecond.
    let roundoff = (2.0 * end_seconds * f64::EPSILON).min(1e-9);
    if duration_seconds + roundoff < limits.min_seconds {
        return ClipExportEligibility::SelectionTooShort {
            duration_seconds,
            min_seconds: limits.min_seconds,
        };
    }
    if duration_seconds - roundoff > limits.max_seconds {
        return ClipExportEligibility::SelectionTooLong {
            duration_seconds,
            max_seconds: limits.max_seconds,
        };
    }
    if tooling == ClipExportTooling::MissingFfmpeg {
        return ClipExportEligibility::MissingTooling;
    }

    ClipExportEligibility::Ready(selection)
}

/// Media source classification fed into source-level clip export eligibility.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ClipExportSourceKind {
    None,
    /// FFmpeg reads a local file: the opened file, a staged Jellyfin excerpt,
    /// or the replay copy of an online video.
    Local {
        duration_seconds: Option<f64>,
    },
    /// FFmpeg reads the selected range from a direct HTTP(S) media URL.
    Stream {
        duration_seconds: Option<f64>,
    },
    /// An online source clip export cannot read, and why.
    Network(NetworkClipBlock),
}

/// Why clip export cannot read the open network stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkClipBlock {
    /// A live or unseekable stream: it has no fixed timeline to cut from.
    Live,
    /// A protocol other than HTTP(S), such as RTSP, RTMP, SRT or SMB.
    UnsupportedProtocol,
    /// The address carries a user name or password. FFmpeg would receive it
    /// on its command line, where other processes can read it.
    EmbeddedCredentials,
    /// Playback uses the signed-in account; only public videos are exported.
    AccountStream,
    /// A site page (YouTube and similar) has no replay copy in a Private Session.
    PrivateSession,
    /// A site page has no replay copy because the Replay Cache is off.
    ReplayCacheOff,
    /// The replay copy of this site page is still being saved.
    AwaitingReplayCopy,
    /// No replay copy exists for this site page and none is being saved.
    ReplayCopyUnavailable,
}

impl NetworkClipBlock {
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            Self::Live => {
                "Live streams cannot be exported as clips: they have no fixed timeline to cut from."
            }
            Self::UnsupportedProtocol => {
                "Clip export reads HTTP and HTTPS streams only. This stream uses another protocol."
            }
            Self::EmbeddedCredentials => {
                "This stream address contains a user name or password, so clip export does not read it."
            }
            Self::AccountStream => {
                "This video plays through your signed-in account. Clip export reads public videos only."
            }
            Self::PrivateSession => {
                "Clips from this site are cut from its replay copy, which a Private Session does not keep."
            }
            Self::ReplayCacheOff => {
                "Clips from this site are cut from its replay copy. Turn on Replay Cache in Settings and reopen the video."
            }
            Self::AwaitingReplayCopy => {
                "Clips from this site are cut from its replay copy, which is still being saved. Try again when it finishes."
            }
            Self::ReplayCopyUnavailable => {
                "Clips from this site are cut from its replay copy, and none could be saved for this video."
            }
        }
    }
}

/// What the session knows about the open online source, beyond its URL.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetworkClipFacts {
    /// The resolver reported a live stream.
    pub live: bool,
    /// The stream plays through the signed-in account.
    pub account: bool,
    /// A verified local replay copy of this source.
    pub replay_copy: Option<PathBuf>,
    /// Why no replay copy exists yet, when there is none.
    pub replay: ReplayCopyState,
}

/// Replay Cache state for an online source that has no replay copy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReplayCopyState {
    #[default]
    Unavailable,
    Private,
    Disabled,
    Saving,
}

/// How clip export reads an online source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NetworkClipAccess {
    /// Cut from the local replay copy; no network access.
    ReplayCopy(PathBuf),
    /// FFmpeg reads the selected range from this direct media URL.
    Stream(String),
    Blocked(NetworkClipBlock),
}

/// Decide how clip export can read the online source at `url`. No I/O.
///
/// A replay copy wins over the network. A direct media URL (its last path
/// segment names a media file) is read over HTTP(S). A site page such as a
/// YouTube watch URL is only cut from its replay copy: its playback URLs are
/// signed, short-lived and belong to the resolver.
#[must_use]
pub fn network_clip_access(url: &str, facts: &NetworkClipFacts) -> NetworkClipAccess {
    if facts.live {
        return NetworkClipAccess::Blocked(NetworkClipBlock::Live);
    }
    if let Some(copy) = facts.replay_copy.clone() {
        return NetworkClipAccess::ReplayCopy(copy);
    }
    if facts.account {
        return NetworkClipAccess::Blocked(NetworkClipBlock::AccountStream);
    }
    let Some((scheme, rest)) = url.trim().split_once("://") else {
        return NetworkClipAccess::Blocked(NetworkClipBlock::UnsupportedProtocol);
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return NetworkClipAccess::Blocked(NetworkClipBlock::UnsupportedProtocol);
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        return NetworkClipAccess::Blocked(NetworkClipBlock::EmbeddedCredentials);
    }
    if url != url.trim() || url.chars().any(char::is_whitespace) || authority.is_empty() {
        return NetworkClipAccess::Blocked(NetworkClipBlock::UnsupportedProtocol);
    }
    if crate::media_formats::is_direct_media_url(url) {
        return NetworkClipAccess::Stream(url.to_owned());
    }
    NetworkClipAccess::Blocked(match facts.replay {
        ReplayCopyState::Private => NetworkClipBlock::PrivateSession,
        ReplayCopyState::Disabled => NetworkClipBlock::ReplayCacheOff,
        ReplayCopyState::Saving => NetworkClipBlock::AwaitingReplayCopy,
        ReplayCopyState::Unavailable => NetworkClipBlock::ReplayCopyUnavailable,
    })
}

/// Protocols FFmpeg may use while reading a direct media URL. `file`, `pipe`,
/// `concat` and every other local or nested protocol stay closed.
pub const STREAM_PROTOCOL_WHITELIST: &str = "http,https,tcp,tls,crypto";
/// Give up on a stalled stream read instead of hanging the export (µs).
const STREAM_READ_TIMEOUT_MICROS: &str = "30000000";

/// Point an FFmpeg/ffprobe argument vector built for a local input at `url`,
/// limited to HTTP(S) and bounded by a read timeout.
#[must_use]
pub fn stream_input_args(mut args: Vec<String>, url: &str) -> Vec<String> {
    let Some(input) = args.iter().position(|arg| arg == "-i") else {
        return args;
    };
    if let Some(value) = args.get_mut(input + 1) {
        url.clone_into(value);
    }
    args.splice(
        input..input,
        [
            "-protocol_whitelist",
            STREAM_PROTOCOL_WHITELIST,
            "-rw_timeout",
            STREAM_READ_TIMEOUT_MICROS,
        ]
        .map(str::to_owned),
    );
    args
}

/// Remove the stream address from an FFmpeg diagnostic before it reaches the
/// UI: signed query strings and tokens must not be shown or copied.
#[must_use]
pub fn redact_stream_failure(message: &str, url: &str) -> String {
    let message = if url.is_empty() {
        message.to_owned()
    } else {
        message.replace(url, "the stream")
    };
    // FFmpeg also names redirect targets and segment URLs. Any word that
    // looks like an address goes, keeping only a trailing separator.
    message
        .split(' ')
        .map(|word| {
            if !word.contains("://") {
                return word.to_owned();
            }
            let suffix = if word.ends_with(':') || word.ends_with(',') {
                &word[word.len() - 1..]
            } else {
                ""
            };
            format!("the stream{suffix}")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Source-level eligibility independent of a particular start/end selection.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ClipExportSourceEligibility {
    NoMedia,
    UnsupportedNetworkSource(NetworkClipBlock),
    UnknownDuration,
    SourceTooShort {
        duration_seconds: f64,
        min_seconds: f64,
    },
    MissingTooling,
    Eligible {
        duration_seconds: f64,
    },
}

impl ClipExportSourceEligibility {
    #[must_use]
    pub const fn is_eligible(self) -> bool {
        matches!(self, Self::Eligible { .. })
    }

    #[must_use]
    pub const fn duration_seconds(self) -> Option<f64> {
        match self {
            Self::Eligible { duration_seconds }
            | Self::SourceTooShort {
                duration_seconds, ..
            } => Some(duration_seconds),
            _ => None,
        }
    }

    #[must_use]
    pub fn reason(self) -> Option<String> {
        match self {
            Self::NoMedia => Some("Open a video or audio file to export a clip.".to_owned()),
            Self::UnsupportedNetworkSource(block) => Some(block.reason().to_owned()),
            Self::UnknownDuration => {
                Some("Cannot export a clip from media with an unknown duration.".to_owned())
            }
            Self::SourceTooShort { min_seconds, .. } => Some(format!(
                "Media is shorter than the {} minimum clip duration.",
                format_limit_label(min_seconds)
            )),
            Self::MissingTooling => {
                Some("FFmpeg is required to export clips. Install FFmpeg and try again.".to_owned())
            }
            Self::Eligible { .. } => None,
        }
    }
}

/// Evaluate whether the currently loaded media and FFmpeg tooling can export a clip.
#[must_use]
pub fn evaluate_source_eligibility(
    source: ClipExportSourceKind,
    tooling: ClipExportTooling,
    limits: ClipExportLimits,
) -> ClipExportSourceEligibility {
    let duration_seconds = match source {
        ClipExportSourceKind::None => return ClipExportSourceEligibility::NoMedia,
        ClipExportSourceKind::Network(block) => {
            return ClipExportSourceEligibility::UnsupportedNetworkSource(block);
        }
        ClipExportSourceKind::Local { duration_seconds }
        | ClipExportSourceKind::Stream { duration_seconds } => duration_seconds,
    };

    let Some(duration_seconds) = duration_seconds.filter(|value| value.is_finite() && *value > 0.0)
    else {
        return ClipExportSourceEligibility::UnknownDuration;
    };

    if limits.is_valid() && duration_seconds < limits.min_seconds {
        return ClipExportSourceEligibility::SourceTooShort {
            duration_seconds,
            min_seconds: limits.min_seconds,
        };
    }

    if tooling == ClipExportTooling::MissingFfmpeg {
        return ClipExportSourceEligibility::MissingTooling;
    }

    ClipExportSourceEligibility::Eligible { duration_seconds }
}

/// Full range validation combining source eligibility, range parsing, duration
/// bounds, and `clip_export_eligibility`.
#[derive(Clone, Debug, PartialEq)]
pub enum ClipRangeValidation {
    IneligibleSource(ClipExportSourceEligibility),
    InvalidStartText(String),
    InvalidEndText(String),
    ExceedsDuration {
        end_seconds: f64,
        duration_seconds: f64,
    },
    Range(ClipExportEligibility),
}

impl ClipRangeValidation {
    #[must_use]
    pub const fn selection(&self) -> Option<ClipExportSelection> {
        match self {
            Self::Range(ClipExportEligibility::Ready(selection)) => Some(*selection),
            _ => None,
        }
    }

    #[must_use]
    pub const fn is_ready(&self) -> bool {
        self.selection().is_some()
    }

    #[must_use]
    pub fn reason(&self) -> String {
        match self {
            Self::IneligibleSource(source) => source
                .reason()
                .unwrap_or_else(|| "Clip export is unavailable".to_owned()),
            Self::InvalidStartText(message) | Self::InvalidEndText(message) => message.clone(),
            Self::ExceedsDuration {
                duration_seconds, ..
            } => format!(
                "End time exceeds media duration ({})",
                time_code::format_clock(*duration_seconds)
            ),
            Self::Range(eligibility) => eligibility.reason(),
        }
    }
}

/// Validate a numeric `(start, end)` pair against an already-evaluated source.
#[must_use]
pub fn evaluate_range(
    source: ClipExportSourceEligibility,
    start_seconds: Option<f64>,
    end_seconds: Option<f64>,
    limits: ClipExportLimits,
) -> ClipRangeValidation {
    let ClipExportSourceEligibility::Eligible { duration_seconds } = source else {
        return ClipRangeValidation::IneligibleSource(source);
    };

    if let Some(end) = end_seconds
        && end.is_finite()
        && end > duration_seconds + DURATION_BOUND_EPSILON_SECONDS
    {
        return ClipRangeValidation::ExceedsDuration {
            end_seconds: end,
            duration_seconds,
        };
    }

    let clamped_end = end_seconds.map(|end| {
        if end.is_finite() && end > duration_seconds {
            duration_seconds
        } else {
            end
        }
    });

    ClipRangeValidation::Range(clip_export_eligibility(
        start_seconds,
        clamped_end,
        ClipExportTooling::Available,
        limits,
    ))
}

/// Parse user-entered start and end timecode strings (`MM:SS`, `HH:MM:SS`, or seconds)
/// and evaluate them against the active source.
#[must_use]
pub fn evaluate_range_text(
    source: ClipExportSourceEligibility,
    start_text: &str,
    end_text: &str,
    limits: ClipExportLimits,
) -> (Option<f64>, Option<f64>, ClipRangeValidation) {
    if !source.is_eligible() {
        return (None, None, ClipRangeValidation::IneligibleSource(source));
    }
    let Some(start) = time_code::parse(Some(start_text)) else {
        return (
            None,
            time_code::parse(Some(end_text)),
            ClipRangeValidation::InvalidStartText("Enter a valid start timecode".to_owned()),
        );
    };
    let Some(end) = time_code::parse(Some(end_text)) else {
        return (
            Some(start),
            None,
            ClipRangeValidation::InvalidEndText("Enter a valid end timecode".to_owned()),
        );
    };
    let validation = evaluate_range(source, Some(start), Some(end), limits);
    (Some(start), Some(end), validation)
}

/// Choose initial start/end seconds for the Export Clip sheet.
///
/// Uses active A–B endpoints when both are set; when only A is set, spans up to
/// [`DEFAULT_CLIP_SPAN_SECONDS`] from A; otherwise spans from the current playhead.
#[must_use]
pub fn default_range(
    ab_a: Option<f64>,
    ab_b: Option<f64>,
    position: Option<f64>,
    duration: Option<f64>,
    limits: ClipExportLimits,
) -> Option<(f64, f64)> {
    let clean_a = ab_a.filter(|v| v.is_finite() && *v >= 0.0);
    let clean_b = ab_b.filter(|v| v.is_finite() && *v >= 0.0);
    let clean_duration = duration.filter(|v| v.is_finite() && *v > 0.0);

    match (clean_a, clean_b) {
        (Some(a), Some(b)) => Some((a, b)),
        (Some(a), None) => {
            let dur = clean_duration?;
            let start = a.min((dur - limits.min_seconds).max(0.0));
            let end = (start + DEFAULT_CLIP_SPAN_SECONDS).min(dur);
            Some((start, end))
        }
        (None, Some(b)) => {
            let start = (b - DEFAULT_CLIP_SPAN_SECONDS).max(0.0);
            Some((start, b))
        }
        (None, None) => {
            let dur = clean_duration?;
            if dur < limits.min_seconds {
                return None;
            }
            let pos = position
                .filter(|v| v.is_finite() && *v >= 0.0)
                .unwrap_or(0.0);
            let start = pos.min((dur - limits.min_seconds).max(0.0));
            let end = (start + DEFAULT_CLIP_SPAN_SECONDS).min(dur);
            Some((start, end))
        }
    }
}

/// Format seconds for editable start/end timecode inputs.
/// Preserve FFmpeg's microsecond precision across repeated edits and frame steps.
#[must_use]
pub fn format_editable_time(seconds: f64) -> String {
    if !seconds.is_finite() || seconds <= 0.0 {
        return "00:00".to_owned();
    }
    let micros = (seconds * 1_000_000.0).round() as u64;
    let base = time_code::format_clock((micros / 1_000_000) as f64);
    let fraction = micros % 1_000_000;
    if fraction == 0 {
        return base;
    }
    format!("{base}.{fraction:06}")
        .trim_end_matches('0')
        .to_owned()
}

fn ffmpeg_time(seconds: f64) -> String {
    let seconds = seconds.max(0.0);
    if (seconds * 1_000.0).fract() == 0.0 {
        format!("{seconds:.3}")
    } else {
        format!("{seconds:.6}")
    }
}

/// Human-friendly duration label such as `"3.0 s"` or `"1m 05s"`.
#[must_use]
pub fn format_duration_summary(seconds: f64) -> String {
    if !seconds.is_finite() || seconds <= 0.0 {
        return "0.0 s".to_owned();
    }
    if seconds < 60.0 {
        format!("{seconds:.1} s")
    } else {
        let total = seconds.round() as u64;
        let minutes = total / 60;
        let rem = total % 60;
        format!("{minutes}m {rem:02}s")
    }
}

fn format_limit_label(seconds: f64) -> String {
    if seconds >= 60.0 && seconds % 60.0 == 0.0 {
        let minutes = (seconds / 60.0) as u64;
        format!(
            "{minutes} {}",
            if minutes == 1 { "minute" } else { "minutes" }
        )
    } else {
        let whole = seconds as u64;
        format!("{whole} {}", if whole == 1 { "second" } else { "seconds" })
    }
}

/// Build a sanitized, collision-friendly default filename for the native Save panel.
#[must_use]
pub fn suggested_clip_filename(
    title: &str,
    selection: Option<ClipExportSelection>,
    format: ClipExportFormat,
) -> String {
    let mut stem = String::with_capacity(title.len().min(80));
    let mut prev_space = false;
    for ch in title.trim().chars() {
        if stem.chars().count() >= 80 {
            break;
        }
        let replacement = if ch.is_control()
            || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
        {
            ' '
        } else {
            ch
        };
        if replacement.is_whitespace() {
            if !prev_space && !stem.is_empty() {
                stem.push(' ');
            }
            prev_space = true;
        } else {
            stem.push(replacement);
            prev_space = false;
        }
    }
    let stem = stem.trim_matches([' ', '.']);
    let stem = if stem.is_empty() { "clip" } else { stem };

    let range_suffix = selection.map(|sel| {
        let start = time_code::format_clock(sel.start_seconds).replace(':', "-");
        let end = time_code::format_clock(sel.end_seconds).replace(':', "-");
        format!(" {start} to {end}")
    });

    match range_suffix {
        Some(suffix) => format!("{stem}{suffix}.{}", format.extension()),
        None => format!("{stem}.{}", format.extension()),
    }
}

/// Why a proposed clip export destination cannot be written safely.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipExportDestinationError {
    EmptyPath,
    MissingParent,
    ExtensionMismatch { expected: &'static str },
    MatchesSource,
    AlreadyExists,
    InspectFailed(String),
}

impl fmt::Display for ClipExportDestinationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyPath => f.write_str("Choose a valid local destination filename."),
            Self::MissingParent => f.write_str("Choose a destination inside a local folder."),
            Self::ExtensionMismatch { expected } => {
                write!(f, "Destination filename must end with .{expected}.")
            }
            Self::MatchesSource => {
                f.write_str("Export destination cannot overwrite the source media file.")
            }
            Self::AlreadyExists => {
                f.write_str("A file already exists at that destination; choose another name.")
            }
            Self::InspectFailed(detail) => {
                write!(f, "Could not inspect destination folder: {detail}")
            }
        }
    }
}

/// Validate destination path safety before spawning FFmpeg.
pub fn validate_destination(
    source: &Path,
    destination: &Path,
    format: ClipExportFormat,
) -> Result<(), ClipExportDestinationError> {
    if destination.as_os_str().is_empty() || destination.file_name().is_none() {
        return Err(ClipExportDestinationError::EmptyPath);
    }
    let Some(parent) = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    else {
        return Err(ClipExportDestinationError::MissingParent);
    };

    let expected_ext = format.extension();
    let actual_ext = destination
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.trim().to_ascii_lowercase());
    if actual_ext.as_deref() != Some(expected_ext) {
        return Err(ClipExportDestinationError::ExtensionMismatch {
            expected: expected_ext,
        });
    }

    if paths_refer_to_same_target(source, destination) {
        return Err(ClipExportDestinationError::MatchesSource);
    }

    if !parent.is_dir() {
        return Err(ClipExportDestinationError::MissingParent);
    }

    match fs::symlink_metadata(destination) {
        Ok(_) => Err(ClipExportDestinationError::AlreadyExists),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(ClipExportDestinationError::InspectFailed(error.to_string())),
    }
}

fn paths_refer_to_same_target(source: &Path, destination: &Path) -> bool {
    if source == destination {
        return true;
    }
    let canonical_source = fs::canonicalize(source).ok();
    let canonical_dest_parent = destination.parent().and_then(|p| fs::canonicalize(p).ok());
    if let (Some(src), Some(parent), Some(name)) = (
        canonical_source,
        canonical_dest_parent,
        destination.file_name(),
    ) && src == parent.join(name)
    {
        return true;
    }
    false
}

/// Prefix and suffix for an exclusive sibling staging file owned by one export job.
/// Keeps `.partial` for cleanup identification and the container extension so FFmpeg
/// recognizes the muxer format cleanly.
#[must_use]
pub fn staging_file_parts(destination: &Path, format: ClipExportFormat) -> (String, String) {
    let stem = destination
        .file_stem()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("clip");
    let safe_stem: String = stem.chars().take(48).collect();
    (
        format!(".{safe_stem}.ok-player-clip-"),
        format!(".partial.{}", format.extension()),
    )
}

/// Discover an executable `ffmpeg` according to `config`.
#[must_use]
pub fn discover_ffmpeg(config: &ClipExporterConfig) -> Option<PathBuf> {
    match config.mode {
        ClipExporterMode::Disabled => None,
        ClipExporterMode::Executable => config
            .executable
            .as_ref()
            .filter(|path| is_executable_file(path))
            .cloned(),
        ClipExporterMode::Auto => find_ffmpeg_on_system(),
    }
}

fn find_ffmpeg_on_system() -> Option<PathBuf> {
    let binary_name = if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };
    if let Some(paths) = env::var_os("PATH") {
        for dir in env::split_paths(&paths) {
            let candidate = dir.join(binary_name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    // Finder launches GUI apps with a minimal PATH. Honour the user's existing
    // CLI installation without modifying the environment of the entire app.
    #[cfg(target_os = "macos")]
    if let Some(binary) = env::var_os("HOME").and_then(|home| user_ffmpeg(Path::new(&home))) {
        return Some(binary);
    }
    #[cfg(unix)]
    {
        for dir in ["/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin"] {
            let candidate = Path::new(dir).join(binary_name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(any(target_os = "macos", all(unix, test)))]
fn user_ffmpeg(home: &Path) -> Option<PathBuf> {
    let candidate = home.join(".local/bin/ffmpeg");
    (home.is_absolute() && is_executable_file(&candidate)).then_some(candidate)
}

#[cfg(all(unix, test))]
#[test]
fn finder_fallback_requires_an_absolute_home_and_an_executable_file() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let bin = home.path().join(".local/bin");
    fs::create_dir_all(&bin).unwrap();
    let file = bin.join("ffmpeg");
    fs::write(&file, b"").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(user_ffmpeg(home.path()), None);
    fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(user_ffmpeg(home.path()), Some(file));
    assert_eq!(user_ffmpeg(Path::new(".")), None);
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Build the FFmpeg argument vector for accurate clip/GIF encoding into `staged_output`.
#[must_use]
pub fn build_encode_args(
    source: &Path,
    selection: ClipExportSelection,
    format: ClipExportFormat,
    staged_output: &Path,
) -> Vec<String> {
    build_encode_args_with_audio(
        source,
        selection,
        format,
        ClipExportAudio::Original,
        staged_output,
    )
}

/// GIF is always silent. A muted MP4 requires video, while the original
/// mapping still accepts an audio-only source.
#[must_use]
pub fn build_encode_args_with_audio(
    source: &Path,
    selection: ClipExportSelection,
    format: ClipExportFormat,
    audio: ClipExportAudio,
    staged_output: &Path,
) -> Vec<String> {
    encode_args(source, selection, format, audio, staged_output, None)
}

fn encode_args(
    source: &Path,
    selection: ClipExportSelection,
    format: ClipExportFormat,
    audio: ClipExportAudio,
    staged_output: &Path,
    video_filter: Option<String>,
) -> Vec<String> {
    let start = ffmpeg_time(selection.start_seconds);
    let duration = ffmpeg_time(selection.duration_seconds());
    let mut args = vec![
        "-nostdin".to_owned(),
        "-hide_banner".to_owned(),
        "-loglevel".to_owned(),
        "error".to_owned(),
        "-progress".to_owned(),
        "pipe:1".to_owned(),
        "-nostats".to_owned(),
        "-y".to_owned(),
        "-ss".to_owned(),
        start,
        "-i".to_owned(),
        source.to_string_lossy().into_owned(),
        "-t".to_owned(),
        duration,
        // A short clip can be shared independently of its source. Do not
        // carry across location, titles, per-stream labels or chapter data.
        "-map_metadata".to_owned(),
        "-1".to_owned(),
        "-map_metadata:s".to_owned(),
        "-1".to_owned(),
        "-map_chapters".to_owned(),
        "-1".to_owned(),
    ];

    match format {
        ClipExportFormat::VideoClip => {
            match audio {
                ClipExportAudio::Original => args.extend([
                    "-map".to_owned(),
                    if video_filter.is_some() {
                        "0:v:0"
                    } else {
                        "0:v:0?"
                    }
                    .to_owned(),
                    "-map".to_owned(),
                    "0:a:0?".to_owned(),
                ]),
                ClipExportAudio::Muted => {
                    args.extend(["-map".to_owned(), "0:v:0".to_owned(), "-an".to_owned()])
                }
            }
            if let Some(graph) = video_filter {
                // Bound the scale/LUT filter worker pool independently of the encoder.
                args.extend(["-filter_threads".to_owned(), "2".to_owned()]);
                args.extend(["-vf".to_owned(), graph]);
                args.extend(
                    [
                        "-colorspace",
                        "bt709",
                        "-color_primaries",
                        "bt709",
                        "-color_trc",
                        "bt709",
                        "-color_range",
                        "tv",
                    ]
                    .map(str::to_owned),
                );
            }
            args.extend([
                "-c:v".to_owned(),
                "libx264".to_owned(),
                "-preset".to_owned(),
                "veryfast".to_owned(),
                "-crf".to_owned(),
                "20".to_owned(),
                "-pix_fmt".to_owned(),
                "yuv420p".to_owned(),
            ]);
            if audio == ClipExportAudio::Original {
                args.extend([
                    "-c:a".to_owned(),
                    "aac".to_owned(),
                    "-b:a".to_owned(),
                    "128k".to_owned(),
                ]);
            }
            args.extend([
                "-movflags".to_owned(),
                "+faststart".to_owned(),
                "-f".to_owned(),
                "mp4".to_owned(),
            ]);
        }
        ClipExportFormat::AnimatedGif => {
            args.extend([
                "-map".to_owned(),
                "0:v:0".to_owned(),
                "-an".to_owned(),
                "-vf".to_owned(),
                "fps=12,scale=min(640\\,iw):-1:flags=lanczos,split[s0][s1];[s0]palettegen[p];[s1][p]paletteuse"
                    .to_owned(),
                "-loop".to_owned(),
                "0".to_owned(),
                "-f".to_owned(),
                "gif".to_owned(),
            ]);
        }
    }

    args.push(staged_output.to_string_lossy().into_owned());
    args
}

/// Build the FFmpeg argument vector that decodes `output` to null in order to
/// measure actual decoded duration without requiring a separate `ffprobe` binary.
#[must_use]
pub fn build_probe_args(output: &Path) -> Vec<String> {
    vec![
        "-nostdin".to_owned(),
        "-hide_banner".to_owned(),
        "-loglevel".to_owned(),
        "info".to_owned(),
        "-i".to_owned(),
        output.to_string_lossy().into_owned(),
        "-f".to_owned(),
        "null".to_owned(),
        "-".to_owned(),
        "-progress".to_owned(),
        "pipe:1".to_owned(),
        "-nostats".to_owned(),
    ]
}

/// Parsed live progress sample from FFmpeg's `-progress pipe:1` output.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClipExportProgressSample {
    pub encoded_seconds: Option<f64>,
    pub fraction: Option<f64>,
    pub percent: Option<u8>,
    pub ended: bool,
}

/// Parse one line from FFmpeg `-progress pipe:1`.
#[must_use]
pub fn parse_progress_line(
    line: &str,
    requested_duration: f64,
) -> Option<ClipExportProgressSample> {
    let trimmed = line.trim();
    if let Some(value) = trimmed.strip_prefix("out_time_us=") {
        let micros: i64 = value.trim().parse().ok()?;
        if micros < 0 {
            return None;
        }
        return Some(progress_from_seconds(
            micros as f64 / 1_000_000.0,
            requested_duration,
        ));
    }
    if let Some(value) = trimmed.strip_prefix("out_time_ms=") {
        // FFmpeg historically names the microsecond field `out_time_ms`.
        let micros: i64 = value.trim().parse().ok()?;
        if micros < 0 {
            return None;
        }
        return Some(progress_from_seconds(
            micros as f64 / 1_000_000.0,
            requested_duration,
        ));
    }
    if let Some(value) = trimmed.strip_prefix("out_time=") {
        let seconds = time_code::parse(Some(value.trim()))?;
        return Some(progress_from_seconds(seconds, requested_duration));
    }
    if let Some(value) = trimmed.strip_prefix("progress=")
        && value.trim() == "end"
    {
        return Some(ClipExportProgressSample {
            encoded_seconds: None,
            fraction: Some(1.0),
            percent: Some(100),
            ended: true,
        });
    }
    None
}

fn progress_from_seconds(
    encoded_seconds: f64,
    requested_duration: f64,
) -> ClipExportProgressSample {
    let fraction = if requested_duration.is_finite() && requested_duration > 0.0 {
        (encoded_seconds / requested_duration).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let percent = (fraction * 100.0).round().clamp(0.0, 100.0) as u8;
    ClipExportProgressSample {
        encoded_seconds: Some(encoded_seconds),
        fraction: Some(fraction),
        percent: Some(percent),
        ended: false,
    }
}

/// Extract actual media duration (seconds) from `build_probe_args` stdout/stderr.
///
/// Prefers the final decoded `out_time_us=` / `out_time=` emitted by `-progress pipe:1`,
/// falling back to `Duration: HH:MM:SS.xx` in FFmpeg stderr.
#[must_use]
pub fn parse_probed_duration(stdout: &str, stderr: &str) -> Option<f64> {
    let mut decoded_seconds: Option<f64> = None;
    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(value) = trimmed
            .strip_prefix("out_time_us=")
            .or_else(|| trimmed.strip_prefix("out_time_ms="))
            && let Ok(micros) = value.trim().parse::<i64>()
            && micros > 0
        {
            decoded_seconds = Some(micros as f64 / 1_000_000.0);
        } else if let Some(value) = trimmed.strip_prefix("out_time=")
            && let Some(seconds) = time_code::parse(Some(value.trim()))
            && seconds > 0.0
        {
            decoded_seconds = Some(seconds);
        }
    }
    if decoded_seconds.is_some() {
        return decoded_seconds;
    }

    for line in stderr.lines() {
        if let Some(after) = line.split("Duration:").nth(1) {
            let token = after.split(',').next().unwrap_or("").trim();
            if let Some(seconds) = time_code::parse(Some(token))
                && seconds > 0.0
            {
                return Some(seconds);
            }
        }
    }
    None
}

/// Result of comparing probed output duration against the requested A–B range.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DurationVerification {
    pub requested_seconds: f64,
    pub actual_seconds: f64,
    pub delta_seconds: f64,
    pub tolerance_seconds: f64,
    pub within_bounds: bool,
}

/// Verify that the produced clip's actual duration agrees with the requested range.
#[must_use]
pub fn verify_actual_duration(requested_seconds: f64, actual_seconds: f64) -> DurationVerification {
    let tolerance_seconds = if requested_seconds.is_finite() && requested_seconds > 0.0 {
        (requested_seconds * 0.15).clamp(0.5, 1.5)
    } else {
        0.5
    };
    let delta_seconds = if requested_seconds.is_finite() && actual_seconds.is_finite() {
        (actual_seconds - requested_seconds).abs()
    } else {
        f64::INFINITY
    };
    let within_bounds = requested_seconds.is_finite()
        && requested_seconds > 0.0
        && actual_seconds.is_finite()
        && actual_seconds > 0.0
        && delta_seconds <= tolerance_seconds;
    DurationVerification {
        requested_seconds,
        actual_seconds,
        delta_seconds,
        tolerance_seconds,
        within_bounds,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: ClipExportLimits = ClipExportLimits {
        min_seconds: 1.0,
        max_seconds: 30.0,
    };

    #[test]
    fn missing_endpoint_is_no_selection() {
        assert_eq!(
            clip_export_eligibility(None, None, ClipExportTooling::Available, LIMITS),
            ClipExportEligibility::NoSelection
        );
        assert_eq!(
            clip_export_eligibility(Some(5.0), None, ClipExportTooling::Available, LIMITS),
            ClipExportEligibility::NoSelection
        );
    }

    #[test]
    fn reversed_non_finite_and_negative_ranges_are_invalid() {
        for (a, b) in [
            (Some(8.0), Some(8.0)),
            (Some(9.0), Some(8.0)),
            (Some(-1.0), Some(8.0)),
            (Some(f64::NAN), Some(8.0)),
            (Some(1.0), Some(f64::INFINITY)),
        ] {
            assert_eq!(
                clip_export_eligibility(a, b, ClipExportTooling::Available, LIMITS),
                ClipExportEligibility::InvalidRange
            );
        }
    }

    #[test]
    fn duration_limits_are_inclusive_and_report_both_overflow_sides() {
        assert!(matches!(
            clip_export_eligibility(Some(5.0), Some(5.5), ClipExportTooling::Available, LIMITS),
            ClipExportEligibility::SelectionTooShort { .. }
        ));
        assert!(matches!(
            clip_export_eligibility(Some(5.0), Some(36.0), ClipExportTooling::Available, LIMITS),
            ClipExportEligibility::SelectionTooLong { .. }
        ));
        assert!(
            clip_export_eligibility(Some(5.0), Some(6.0), ClipExportTooling::Available, LIMITS)
                .is_ready()
        );
        assert!(
            clip_export_eligibility(Some(5.0), Some(35.0), ClipExportTooling::Available, LIMITS)
                .is_ready()
        );
    }

    #[test]
    fn valid_selection_without_ffmpeg_reports_missing_tooling() {
        assert_eq!(
            clip_export_eligibility(
                Some(12.0),
                Some(22.0),
                ClipExportTooling::MissingFfmpeg,
                LIMITS
            ),
            ClipExportEligibility::MissingTooling
        );
    }

    #[test]
    fn ready_selection_builds_the_future_encoder_command() {
        let eligibility =
            clip_export_eligibility(Some(12.0), Some(22.0), ClipExportTooling::Available, LIMITS);
        let request = eligibility
            .request(ClipExportFormat::AnimatedGif)
            .expect("ready selection should form a command");

        assert_eq!(request.selection.start_seconds, 12.0);
        assert_eq!(request.selection.end_seconds, 22.0);
        assert_eq!(request.selection.duration_seconds(), 10.0);
        assert_eq!(request.format, ClipExportFormat::AnimatedGif);
    }

    #[test]
    fn mp4_maps_only_first_source_audio_by_default_and_none_when_muted() {
        let source = Path::new("input.mkv");
        let output = Path::new("clip.mp4");
        let selection = ClipExportSelection {
            start_seconds: 2.25,
            end_seconds: 5.25,
        };
        let format = ClipExportFormat::VideoClip;
        let plan = |audio| build_encode_args_with_audio(source, selection, format, audio, output);
        let original = plan(ClipExportAudio::Original);
        assert_eq!(
            original,
            build_encode_args(source, selection, format, output)
        );
        assert!(
            original
                .windows(4)
                .any(|w| w == ["-map", "0:v:0?", "-map", "0:a:0?"])
        );
        assert!(original.windows(2).any(|w| w == ["-c:a", "aac"]));
        assert!(!original.iter().any(|arg| arg == "-an"));

        let muted = plan(ClipExportAudio::Muted);
        assert!(muted.windows(3).any(|w| w == ["-map", "0:v:0", "-an"]));
        assert_eq!(muted.iter().filter(|arg| *arg == "-map").count(), 1);
        assert!(
            !muted
                .iter()
                .any(|arg| matches!(arg.as_str(), "-c:a" | "-b:a"))
        );
        assert!(muted.windows(2).any(|w| w == ["-c:v", "libx264"]));
        assert!(muted.windows(2).any(|w| w == ["-t", "3.000"]));
    }

    #[test]
    fn gif_is_always_silent_regardless_of_mp4_audio_choice() {
        let source = Path::new("input.mkv");
        let output = Path::new("clip.gif");
        let selection = ClipExportSelection {
            start_seconds: 1.0,
            end_seconds: 3.0,
        };
        let format = ClipExportFormat::AnimatedGif;
        let args = build_encode_args(source, selection, format, output);
        assert_eq!(
            args,
            build_encode_args_with_audio(source, selection, format, ClipExportAudio::Muted, output)
        );
        assert!(args.iter().any(|arg| arg == "-an"));
    }

    #[test]
    fn invalid_limits_fail_closed() {
        assert_eq!(
            clip_export_eligibility(
                Some(1.0),
                Some(2.0),
                ClipExportTooling::Available,
                ClipExportLimits {
                    min_seconds: 10.0,
                    max_seconds: 1.0,
                },
            ),
            ClipExportEligibility::InvalidRange
        );
    }

    #[test]
    fn source_eligibility_explains_network_unknown_short_and_missing_ffmpeg() {
        let net = evaluate_source_eligibility(
            ClipExportSourceKind::Network(NetworkClipBlock::Live),
            ClipExportTooling::Available,
            LIMITS,
        );
        assert_eq!(
            net,
            ClipExportSourceEligibility::UnsupportedNetworkSource(NetworkClipBlock::Live)
        );
        assert_eq!(
            net.reason().as_deref(),
            Some(NetworkClipBlock::Live.reason())
        );

        let stream = evaluate_source_eligibility(
            ClipExportSourceKind::Stream {
                duration_seconds: Some(42.0),
            },
            ClipExportTooling::Available,
            LIMITS,
        );
        assert_eq!(
            stream,
            ClipExportSourceEligibility::Eligible {
                duration_seconds: 42.0
            }
        );
        assert_eq!(
            evaluate_source_eligibility(
                ClipExportSourceKind::Stream {
                    duration_seconds: Some(42.0)
                },
                ClipExportTooling::MissingFfmpeg,
                LIMITS,
            ),
            ClipExportSourceEligibility::MissingTooling
        );

        let unknown = evaluate_source_eligibility(
            ClipExportSourceKind::Local {
                duration_seconds: None,
            },
            ClipExportTooling::Available,
            LIMITS,
        );
        assert_eq!(unknown, ClipExportSourceEligibility::UnknownDuration);
        assert!(unknown.reason().unwrap().contains("unknown duration"));

        let short = evaluate_source_eligibility(
            ClipExportSourceKind::Local {
                duration_seconds: Some(0.4),
            },
            ClipExportTooling::Available,
            LIMITS,
        );
        assert!(matches!(
            short,
            ClipExportSourceEligibility::SourceTooShort { .. }
        ));

        let missing = evaluate_source_eligibility(
            ClipExportSourceKind::Local {
                duration_seconds: Some(18.0),
            },
            ClipExportTooling::MissingFfmpeg,
            LIMITS,
        );
        assert_eq!(missing, ClipExportSourceEligibility::MissingTooling);
        assert!(missing.reason().unwrap().contains("FFmpeg"));

        let ok = evaluate_source_eligibility(
            ClipExportSourceKind::Local {
                duration_seconds: Some(18.0),
            },
            ClipExportTooling::Available,
            LIMITS,
        );
        assert!(ok.is_eligible());
        assert_eq!(ok.reason(), None);
    }

    #[test]
    fn network_access_prefers_the_replay_copy_reads_direct_urls_and_explains_the_rest() {
        let public = NetworkClipFacts::default();
        let direct = "https://media.example.test/films/Demo%20Clip.MP4?token=abc";
        assert_eq!(
            network_clip_access(direct, &public),
            NetworkClipAccess::Stream(direct.to_owned())
        );
        assert_eq!(
            network_clip_access("http://media.example.test/a/b.mkv", &public),
            NetworkClipAccess::Stream("http://media.example.test/a/b.mkv".to_owned())
        );

        let copy = PathBuf::from("replay/abc.mp4");
        let cached = NetworkClipFacts {
            replay_copy: Some(copy.clone()),
            ..NetworkClipFacts::default()
        };
        let page = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
        assert_eq!(
            network_clip_access(page, &cached),
            NetworkClipAccess::ReplayCopy(copy.clone())
        );
        assert_eq!(
            network_clip_access(direct, &cached),
            NetworkClipAccess::ReplayCopy(copy)
        );

        let blocked = |url: &str, facts: NetworkClipFacts| match network_clip_access(url, &facts) {
            NetworkClipAccess::Blocked(block) => block,
            other => panic!("{url} should be blocked, got {other:?}"),
        };
        let live = NetworkClipFacts {
            live: true,
            replay_copy: Some(PathBuf::from("stale.mp4")),
            ..NetworkClipFacts::default()
        };
        assert_eq!(blocked(direct, live), NetworkClipBlock::Live);
        let account = NetworkClipFacts {
            account: true,
            ..NetworkClipFacts::default()
        };
        assert_eq!(blocked(page, account), NetworkClipBlock::AccountStream);
        for url in [
            "rtsp://camera.example.test/live.mp4",
            "smb://nas/share/movie.mkv",
            "okp-internal",
        ] {
            assert_eq!(
                blocked(url, NetworkClipFacts::default()),
                NetworkClipBlock::UnsupportedProtocol,
                "{url}"
            );
        }
        assert_eq!(
            blocked(
                "https://user:secret@media.example.test/a.mp4",
                NetworkClipFacts::default()
            ),
            NetworkClipBlock::EmbeddedCredentials
        );
        for (state, block) in [
            (ReplayCopyState::Private, NetworkClipBlock::PrivateSession),
            (ReplayCopyState::Disabled, NetworkClipBlock::ReplayCacheOff),
            (
                ReplayCopyState::Saving,
                NetworkClipBlock::AwaitingReplayCopy,
            ),
            (
                ReplayCopyState::Unavailable,
                NetworkClipBlock::ReplayCopyUnavailable,
            ),
        ] {
            let facts = NetworkClipFacts {
                replay: state,
                ..NetworkClipFacts::default()
            };
            assert_eq!(blocked(page, facts), block);
        }

        // Every explanation is specific; none is the old blanket refusal.
        let reasons: std::collections::HashSet<_> = [
            NetworkClipBlock::Live,
            NetworkClipBlock::UnsupportedProtocol,
            NetworkClipBlock::EmbeddedCredentials,
            NetworkClipBlock::AccountStream,
            NetworkClipBlock::PrivateSession,
            NetworkClipBlock::ReplayCacheOff,
            NetworkClipBlock::AwaitingReplayCopy,
            NetworkClipBlock::ReplayCopyUnavailable,
        ]
        .map(NetworkClipBlock::reason)
        .into_iter()
        .collect();
        assert_eq!(reasons.len(), 8);
    }

    #[test]
    fn stream_input_reads_only_http_with_a_timeout_and_failures_hide_the_address() {
        let selection = ClipExportSelection {
            start_seconds: 2.0,
            end_seconds: 5.0,
        };
        let url = "https://cdn.example.test/v.mp4?sig=SECRET";
        let args = stream_input_args(
            build_encode_args(
                Path::new("placeholder"),
                selection,
                ClipExportFormat::VideoClip,
                Path::new("out.partial.mp4"),
            ),
            url,
        );
        let input = args.iter().position(|a| a == "-i").unwrap();
        assert_eq!(args[input + 1], url);
        assert!(!args.iter().any(|a| a == "placeholder"));
        let whitelist = args
            .iter()
            .position(|a| a == "-protocol_whitelist")
            .unwrap();
        assert!(whitelist < input);
        assert_eq!(args[whitelist + 1], "http,https,tcp,tls,crypto");
        let timeout = args.iter().position(|a| a == "-rw_timeout").unwrap();
        assert!(timeout < input);
        // Seeking stays an input option, so FFmpeg requests the range, not the whole file.
        let seek = args.iter().position(|a| a == "-ss").unwrap();
        assert!(seek < input);
        assert_eq!(args.last().map(String::as_str), Some("out.partial.mp4"));

        let probe = stream_input_args(build_color_probe_args(Path::new("placeholder")), url);
        assert_eq!(
            probe[probe.iter().position(|a| a == "-i").unwrap() + 1],
            url
        );

        assert_eq!(
            redact_stream_failure(&format!("{url}: Server returned 403 Forbidden"), url),
            "the stream: Server returned 403 Forbidden"
        );
        assert_eq!(
            redact_stream_failure(
                "Redirecting to HTTPS://other.example.test/x?token=t, failed",
                url
            ),
            "Redirecting to the stream, failed"
        );
        assert_eq!(
            redact_stream_failure("Invalid data found when processing input", url),
            "Invalid data found when processing input"
        );
    }

    #[test]
    fn range_text_parsing_validates_bounds_and_timecodes() {
        let eligible = ClipExportSourceEligibility::Eligible {
            duration_seconds: 18.0,
        };
        let (s, e, ok) = evaluate_range_text(eligible, "00:02", "00:05", LIMITS);
        assert_eq!((s, e), (Some(2.0), Some(5.0)));
        assert!(ok.is_ready());
        assert_eq!(ok.selection().unwrap().duration_seconds(), 3.0);

        let (_, _, beyond) = evaluate_range_text(eligible, "00:02", "00:25", LIMITS);
        assert!(matches!(
            beyond,
            ClipRangeValidation::ExceedsDuration { .. }
        ));
        assert!(beyond.reason().contains("exceeds media duration"));

        let (_, _, bad_start) = evaluate_range_text(eligible, "not-a-time", "00:05", LIMITS);
        assert!(matches!(
            bad_start,
            ClipRangeValidation::InvalidStartText(_)
        ));
    }

    #[test]
    fn suggested_filename_sanitizes_title_and_includes_range_and_extension() {
        let sel = Some(ClipExportSelection {
            start_seconds: 2.0,
            end_seconds: 5.0,
        });
        assert_eq!(
            suggested_clip_filename("Episode: 01 / Cut?", sel, ClipExportFormat::VideoClip),
            "Episode 01 Cut 00-02 to 00-05.mp4"
        );
        assert_eq!(
            suggested_clip_filename("   ", sel, ClipExportFormat::AnimatedGif),
            "clip 00-02 to 00-05.gif"
        );
    }

    #[test]
    fn validate_destination_blocks_source_overwrite_existing_file_and_wrong_extension() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source.mp4");
        fs::write(&source, b"original").unwrap();

        assert_eq!(
            validate_destination(&source, &source, ClipExportFormat::VideoClip),
            Err(ClipExportDestinationError::MatchesSource)
        );

        let wrong_ext = root.path().join("out.mkv");
        assert_eq!(
            validate_destination(&source, &wrong_ext, ClipExportFormat::VideoClip),
            Err(ClipExportDestinationError::ExtensionMismatch { expected: "mp4" })
        );

        let existing = root.path().join("existing.mp4");
        fs::write(&existing, b"keep").unwrap();
        assert_eq!(
            validate_destination(&source, &existing, ClipExportFormat::VideoClip),
            Err(ClipExportDestinationError::AlreadyExists)
        );

        let fresh = root.path().join("clip.mp4");
        assert_eq!(
            validate_destination(&source, &fresh, ClipExportFormat::VideoClip),
            Ok(())
        );
    }

    #[test]
    fn progress_and_duration_verification_parse_and_bound_check() {
        let half = parse_progress_line("out_time_us=1500000", 3.0).unwrap();
        assert_eq!(half.percent, Some(50));
        assert!(!half.ended);

        let end = parse_progress_line("progress=end", 3.0).unwrap();
        assert!(end.ended);
        assert_eq!(end.percent, Some(100));

        assert_eq!(
            parse_probed_duration(
                "out_time_us=1000000\nout_time_us=3040000\nprogress=end\n",
                ""
            ),
            Some(3.04)
        );
        assert_eq!(
            parse_probed_duration("", "  Duration: 00:00:03.12, start: 0.000000"),
            Some(3.12)
        );

        assert!(verify_actual_duration(3.0, 3.04).within_bounds);
        assert!(!verify_actual_duration(3.0, 6.5).within_bounds);
        assert!(!verify_actual_duration(3.0, 0.0).within_bounds);
    }
}
