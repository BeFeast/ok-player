use std::any::Any;
use std::ffi::{CStr, CString, NulError};
use std::fmt;
use std::path::{Path, PathBuf};
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;

use libc::{c_char, c_int, c_void};
use okp_core::subtitle_kind::{self, SubtitleKind};
use thiserror::Error;

use crate::ffi;
use crate::pump::EventPump;
use crate::subtitle_layout::{LayoutRecord, SubtitlePlace};

mod album;
pub use album::{AlbumPlayer, AlbumState};
pub(crate) mod jellyfin;
mod poster;
mod upright;
mod youtube;

pub use poster::{
    MARKER_THUMB_HEIGHT, MARKER_THUMB_WIDTH, POSTER_HEIGHT, POSTER_WIDTH, PosterSample,
    decode_frame_at, decode_history_poster, history_poster_key, sample_history_poster,
};
pub(crate) use upright::SoftwareRotation;

pub(crate) const AUDIO_NORMALIZATION_FILTER_LABEL: &str = "@okpnorm";
const AUDIO_NORMALIZATION_FILTER: &str = "@okpnorm:dynaudnorm";
const AUDIO_DEVICE_AUTO: &str = "auto";
const LEGACY_TRANSPARENT_SUBTITLE_BACKGROUND: &str = "0.0/0.0";
/// The style override in libmpv 0.36, and its name in later ones.
const TEXT_DIRECTION_OPTIONS: [&str; 2] = ["sub-ass-force-style", "sub-ass-style-overrides"];
/// libass: the base direction of a line is that of its first letter.
const FOLLOW_TEXT_DIRECTION: &str = "Encoding=-1";
/// Later libmpv follows the text by itself, and this lays the lines out from the left again.
const FROM_THE_LEFT_OPTION: &str = "sub-vsfilter-bidi-compat";
/// A style for a name that no file has, so it changes nothing. libmpv builds a track anew only when
/// the list of styles changes, and one that has been on the screen keeps its direction until then.
/// A style without a name would also replace the direction that an ASS file has set for itself.
const BUILD_ANEW: &str = "ok-player-from-the-left.Encoding=1";

/// Which way the lines of the subtitles on the screen are laid out. Both subtitles share it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubtitleLayout {
    /// Each line takes the direction of its own text.
    FollowText,
    /// The same, with an ASS file on the screen, which must keep what its styles say.
    KeepAuthored,
    /// Text files that were typed for a layout from the left. ASS files keep theirs here too.
    FromTheLeft,
}
const DEFERRED_TERMINATE_TIMEOUT: Duration = Duration::from_millis(250);
const WAYLAND_EMBED_DISPLAY_OPTION: &str = "wayland-embed-display";
const WAYLAND_EMBED_PARENT_OPTION: &str = "wayland-embed-parent";
const WAYLAND_EMBED_SIZE_OPTION: &str = "wayland-embed-size";
const WAYLAND_EMBED_SCALE_OPTION: &str = "wayland-embed-scale";
const WAYLAND_EMBED_PRESENTATION_LOG_OPTION: &str = "wayland-embed-presentation-log";
/// mpv drags its own toplevel when the user presses on the video surface.
/// In embedded mode the video is a subsurface inside the host window and mpv
/// owns no toplevel at all, so that request dereferences a NULL xdg_toplevel
/// and kills the process (#627). The host window owns dragging; mpv must not.
const WINDOW_DRAGGING_OPTION: &str = "window-dragging";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderTargetSize {
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderUpdateHandle {
    context: NonNull<ffi::mpv_render_context>,
}

// SAFETY: libmpv explicitly allows `mpv_render_context_update()` to be called
// from the application's chosen render thread. The GTK shell only transports
// this pointer through a callback notifier; actual update/render calls are
// scheduled back onto the GTK main context before the context is destroyed.
unsafe impl Send for RenderUpdateHandle {}
unsafe impl Sync for RenderUpdateHandle {}

/// An opaque native Wayland display kept alive for an mpv render context.
///
/// The owner is type-erased so shells can retain their toolkit display object
/// without making `okp-mpv` depend on toolkit-specific types.
pub struct NativeWaylandDisplay {
    pointer: NonNull<c_void>,
    _owner: Box<dyn Any>,
}

/// Native resources used by the optional patched-libmpv Wayland DMA-BUF VO.
///
/// The owner is type-erased so a shell can retain both its toolkit display and
/// parent surface without making `okp-mpv` depend on toolkit-specific types.
#[derive(Clone)]
pub struct WaylandDmabufTarget {
    display: NonNull<c_void>,
    parent_surface: NonNull<c_void>,
    _owner: Arc<dyn Any>,
}

impl WaylandDmabufTarget {
    /// Wrap a `wl_display*` and `wl_surface*` together with their toolkit owner.
    ///
    /// # Safety
    ///
    /// Both pointers must belong to `owner` and remain valid while retaining
    /// `owner`. The surface must be on the supplied display connection.
    pub unsafe fn new<T: 'static>(
        display: NonNull<c_void>,
        parent_surface: NonNull<c_void>,
        owner: T,
    ) -> Self {
        Self {
            display,
            parent_surface,
            _owner: Arc::new(owner),
        }
    }
}

impl fmt::Debug for WaylandDmabufTarget {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WaylandDmabufTarget")
            .field("display", &self.display)
            .field("parent_surface", &self.parent_surface)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaylandPresentationFeedback {
    Presented {
        observed_monotonic_ns: u64,
        presented_ns: u64,
        refresh_ns: u32,
        sequence: u64,
        flags: u32,
        width: i32,
        height: i32,
    },
    Discarded {
        observed_monotonic_ns: u64,
    },
}

impl NativeWaylandDisplay {
    /// Wrap a native `wl_display*` together with the resource that owns it.
    ///
    /// # Safety
    ///
    /// `pointer` must identify the `wl_display` owned by `owner`, and it must
    /// remain valid for as long as retaining `owner` keeps that display alive.
    pub unsafe fn new<T: 'static>(pointer: NonNull<c_void>, owner: T) -> Self {
        Self {
            pointer,
            _owner: Box::new(owner),
        }
    }

    fn pointer(&self) -> NonNull<c_void> {
        self.pointer
    }
}

impl fmt::Debug for NativeWaylandDisplay {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NativeWaylandDisplay")
            .field("pointer", &self.pointer)
            .finish_non_exhaustive()
    }
}

/// Display dimensions carried by lifecycle events after mpv has applied pixel
/// aspect and rotation. Shells consume this payload instead of issuing a
/// blocking property read from their UI thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoDimensions {
    pub width: i32,
    pub height: i32,
}

impl RenderTargetSize {
    fn is_valid(self) -> bool {
        self.width > 0 && self.height > 0
    }

    fn area(self) -> i64 {
        i64::from(self.width) * i64::from(self.height)
    }

    fn max_components(self, other: RenderTargetSize) -> RenderTargetSize {
        RenderTargetSize {
            width: self.width.max(other.width),
            height: self.height.max(other.height),
        }
    }
}

fn pointer_option_value(pointer: NonNull<c_void>) -> String {
    (pointer.as_ptr() as usize).to_string()
}

fn render_size_option_value(size: RenderTargetSize) -> String {
    format!("{}x{}", size.width.max(1), size.height.max(1))
}

impl RenderUpdateHandle {
    pub fn update_has_frame(self) -> bool {
        let flags = unsafe { ffi::mpv_render_context_update(self.context.as_ptr()) };
        flags & ffi::MPV_RENDER_UPDATE_FRAME != 0
    }

    pub fn render_current_frame(self, width: i32, height: i32) -> Result<(), MpvError> {
        render_context_frame(self.context, width, height)
    }

    pub fn report_swap(self) {
        unsafe {
            ffi::mpv_render_context_report_swap(self.context.as_ptr());
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct PlaybackState {
    pub time_pos: Option<f64>,
    pub duration: Option<f64>,
    pub paused: bool,
    pub volume: Option<f64>,
    /// libmpv's audio `mute` flag, which `--mute` or a `set_mute` turns on.
    pub mute: bool,
    pub speed: Option<f64>,
    /// Seconds currently cached ahead of the playhead. Observed by the event
    /// pump so shells can render a buffered timeline without a UI-thread read.
    pub cache_duration: Option<f64>,
    /// Container frame rate, present only for video with a declared FPS. Feeds
    /// the transient seek/frame-step readout (PRD P4-N4); `None` for audio-only
    /// or frame-rate-less sources, which then show a timecode without a frame.
    pub container_fps: Option<f64>,
    /// Whether libmpv reports the active stream as seekable (`seekable` flag).
    /// `Some(false)` distinguishes unseekable live HTTP/TS/MJPEG streams even
    /// when libmpv's demuxer cache reports a growing buffered duration.
    pub seekable: Option<bool>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PlaybackDiagnostics {
    pub hwdec_current: Option<String>,
    pub decoder_drops: i64,
    pub vo_drops: i64,
    /// mpv's `core-idle`: the core is not actively playing, which includes
    /// waiting on the network cache. The media clock is not expected to advance
    /// while this is set, so it is not evidence about the decoder.
    pub core_idle: bool,
    /// mpv's `paused-for-cache`: playback is held while the demuxer cache
    /// refills. Distinct from the user-facing `pause` property.
    pub paused_for_cache: bool,
    /// A seek can wait for a remote keyframe without pausing for cache.
    pub seeking: bool,
    /// The file is being closed in the middle of a seek. `seeking` is over by then, and the clock can
    /// still be at the target, which was never reached.
    pub never_arrived: bool,
    /// The file is on this computer, with no server that could go away. A seek in it arrives as soon as
    /// the pictures up to its target are decoded.
    pub on_disk: bool,
    /// Since when the last seek is under way.
    pub seek_since: Option<Instant>,
    /// mpv's `cache-buffering-state`: how far, in percent (0-100), the cache
    /// has refilled towards resuming playback; `None` without a cache.
    pub cache_buffering_state: Option<i64>,
}

impl PlaybackDiagnostics {
    /// The clock is at the target of a seek that is under way, or that never arrived: nobody has been
    /// there yet. In a file on this computer the target is the place at once, however long the picture
    /// takes.
    #[must_use]
    pub fn arriving(&self) -> Option<SeekUnderWay> {
        let waits = !self.on_disk && (self.seeking || self.never_arrived);
        waits.then_some(SeekUnderWay {
            since: self.seek_since,
        })
    }
}

/// A seek whose target a server has still to send.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SeekUnderWay {
    since: Option<Instant>,
}

impl SeekUnderWay {
    /// A server that is there answers a seek within half a second or so, and a slow line takes longer.
    /// After this long it has most likely gone away, and nobody will ever be at the target.
    pub const ANSWERS_WITHIN: Duration = Duration::from_secs(3);

    /// `since`: when the viewer asked for the last seek.
    #[must_use]
    pub fn since(since: Instant) -> Self {
        Self { since: Some(since) }
    }

    /// Whether the target is the place of a viewer who leaves the film now: they see it on the clock
    /// and do not wait for the picture. Not for what is written while the film stays open, nor for a
    /// film whose connection broke.
    #[must_use]
    pub fn is_place_on_leaving(self, now: Instant) -> bool {
        let waited = |since| now.saturating_duration_since(since);
        self.since
            .is_some_and(|since| waited(since) < Self::ANSWERS_WITHIN)
    }
}

/// `gone`: a seek waits for a server that does not answer. `starts_again`: a film that repeats is on its
/// way to its start, and was watched to its end before.
fn place_before_seek(gone: bool, starts_again: bool, played: Option<f64>) -> Option<f64> {
    played.filter(|_| gone && !starts_again)
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct AbLoopState {
    pub a: Option<f64>,
    pub b: Option<f64>,
}

impl AbLoopState {
    pub fn is_active(self) -> bool {
        self.a.is_some() || self.b.is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDevice {
    pub name: String,
    pub label: String,
    pub selected: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AudioOutput {
    pub devices: Vec<AudioDevice>,
    pub device: Option<String>,
    pub normalization: Option<bool>,
    pub replaygain: Option<bool>,
    pub downmix: Option<bool>,
    pub channels: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Chapter {
    pub index: i64,
    pub time: f64,
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioMetadata {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
}

pub use okp_core::media_info::{InfoRow, InfoSection, InfoTrack, MediaInfo};
pub use okp_core::player::{EngineTrack as Track, TrackKind};

/// Lifecycle events the engine fires, drained oldest-first via
/// [`Mpv::take_lifecycle_events`](crate::Mpv::take_lifecycle_events). Load and
/// reconfiguration events carry display dimensions read by the background pump,
/// while failure and warning events carry the path mpv reported for their
/// source. The shell can therefore react without a blocking UI-thread property
/// read and can drop a stale event whose source has already been superseded.
/// Not `Copy` because `path` is a `String`.
/// Not `Eq` because `EndFile::last_duration` is an `f64`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawScreenshot {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    /// Raw pixel rows in libmpv's `bgr0` format (4 bytes per pixel: B, G, R, unused).
    pub bgr0: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MpvEvent {
    /// libmpv could not build a `lavfi-complex` audio graph (for example an engine whose
    /// FFmpeg lacks a filter the graph names). The previous audio keeps playing.
    AudioGraphFailed {
        message: String,
    },
    /// libmpv logged a decoder problem while the source was open. This is
    /// diagnostic only: the engine has not said the source failed, and the
    /// shell must not stop playback on it. `EndFile` is the failure event.
    DecoderWarning {
        path: Option<String>,
        diagnostic_messages: Vec<String>,
    },
    /// libmpv could not open an external file it was given with the source,
    /// such as the separate audio stream of a resolved page. The source plays
    /// on without it (a silent video), so no `EndFile` follows. Carries the
    /// log lines up to the failure, which name the HTTP status of a refusal.
    ExternalFileFailed {
        path: Option<String>,
        diagnostic_messages: Vec<String>,
    },
    EndFile {
        reason: EndFileReason,
        path: Option<String>,
        diagnostic_messages: Vec<String>,
        /// The last finite duration the pump observed for the ended source, since
        /// mpv has already unloaded it and observes none by the time the shell
        /// drains this event. `None` when no duration was ever observed. Lets an
        /// end of file be reported as a completion even for a source that never
        /// got a history row (#768).
        last_duration: Option<f64>,
    },
    CommandReply {
        request_id: u64,
        error: c_int,
    },
    ScreenshotRawReply {
        request_id: u64,
        frame: RawScreenshot,
    },
    FileLoaded {
        video_dimensions: Option<VideoDimensions>,
    },
    VideoReconfig {
        video_dimensions: Option<VideoDimensions>,
    },
    /// Decoding/presentation has resumed after loading or seeking. Unlike FileLoaded,
    /// this is emitted only after the new source has a frame ready for capture.
    PlaybackRestart {
        path: Option<String>,
    },
    Shutdown,
}

/// A lifecycle event and the playlist entry it is about, drained via
/// [`Mpv::take_lifecycle_events_with_entries`]. An owner that replaces media
/// compares the id with the one [`Mpv::load_with_file_options`] returned, so a
/// late event of the replaced entry is never taken for the new one: unlike the
/// `path` fields, which the pump reads after the fact, the id comes with the
/// event itself.
#[derive(Debug, Clone, PartialEq)]
pub struct EntryEvent {
    pub event: MpvEvent,
    /// The ended entry for `EndFile`; for every other event, the entry libmpv
    /// started most recently. `None` until libmpv has reported an entry.
    pub playlist_entry_id: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndFileReason {
    Eof,
    Stop,
    Quit,
    Error(c_int),
    Redirect,
    Unknown(c_int),
}

impl EndFileReason {
    pub fn is_eof(self) -> bool {
        matches!(self, Self::Eof)
    }
}

#[derive(Debug, Error)]
pub enum MpvError {
    #[error("libmpv returned null handle")]
    NullHandle,
    #[error("string contains an interior nul byte")]
    InteriorNul(#[from] NulError),
    #[error("libmpv call failed with code {0}")]
    LibMpv(c_int),
    #[error("libmpv render context is not initialized")]
    MissingRenderContext,
    #[error("software render surface dimensions, stride, or storage are invalid")]
    InvalidSoftwareSurface,
}

pub fn error_description(code: c_int) -> String {
    let description = unsafe { ffi::mpv_error_string(code) };
    if description.is_null() {
        return format!("libmpv error {code}");
    }

    unsafe { CStr::from_ptr(description) }
        .to_string_lossy()
        .into_owned()
}

/// How long the window may wait for an answer of the engine.
const ANSWER_PATIENCE: Duration = Duration::from_millis(100);

/// A bare, non-owning handle over which every mpv property read is issued.
///
/// It carries no debug guard, so it is safe to use from the background event
/// pump: the guard exists to catch reads on the *UI* thread, and the pump reads
/// off it deliberately. `Mpv` owns the handle and its destruction; `RawReader`
/// only borrows the pointer, which the libmpv client API allows to be used from
/// any thread concurrently with commands and rendering.
#[derive(Clone, Copy)]
pub(crate) struct RawReader {
    handle: NonNull<ffi::mpv_handle>,
}

// SAFETY: the libmpv client API (mpv_get_property/mpv_command/mpv_wait_event/…)
// is documented as thread-safe; the render API used on the UI thread is a
// separate, independently thread-safe surface. `RawReader` never touches the
// render context.
unsafe impl Send for RawReader {}
unsafe impl Sync for RawReader {}

const IMPORT_TAG: &str = "\u{1f}okp-sub:";

struct TrackNames {
    title: Option<String>,
    language: Option<String>,
    file: Option<String>,
    import: Option<u64>,
}

impl RawReader {
    pub(crate) fn set_subtitle_layout(&self, layout: SubtitleLayout) -> Result<(), MpvError> {
        let is_from_the_left = layout == SubtitleLayout::FromTheLeft;
        let from_the_left = if is_from_the_left { "yes" } else { "no" };
        let follows_by_itself = self
            .set_string_property(&format!("options/{FROM_THE_LEFT_OPTION}"), from_the_left)
            .is_ok();
        let style = match (follows_by_itself, layout) {
            (true, SubtitleLayout::FromTheLeft) => BUILD_ANEW,
            // An older libmpv has only the style, and it reaches ASS files too.
            (false, SubtitleLayout::FollowText) => FOLLOW_TEXT_DIRECTION,
            _ => "",
        };
        self.command(&["set", TEXT_DIRECTION_OPTIONS[0], style])
    }

    pub(crate) fn new(handle: NonNull<ffi::mpv_handle>) -> Self {
        Self { handle }
    }

    pub(crate) fn handle(&self) -> NonNull<ffi::mpv_handle> {
        self.handle
    }

    pub(crate) fn command_async(&self, args: &[&str], request: u64) -> Result<(), MpvError> {
        let (_c_args, ptrs) = command_args(args)?;
        check(unsafe { ffi::mpv_command_async(self.handle.as_ptr(), request, ptrs.as_ptr()) })
    }

    pub(crate) fn command(&self, args: &[&str]) -> Result<(), MpvError> {
        // `_c_args` owns the CString buffers `ptrs` points into; it must outlive
        // the mpv call, so it is bound (not dropped) for the whole scope.
        let (_c_args, ptrs) = command_args(args)?;
        check(unsafe { ffi::mpv_command(self.handle.as_ptr(), ptrs.as_ptr()) })
    }

    pub(crate) fn set_string_property(&self, name: &str, value: &str) -> Result<(), MpvError> {
        let name = CString::new(name)?;
        let value = CString::new(value)?;
        // MPV_FORMAT_STRING passes char**; libmpv copies the string.
        let mut value_ptr = value.as_ptr();
        check(unsafe {
            ffi::mpv_set_property(
                self.handle.as_ptr(),
                name.as_ptr(),
                ffi::MPV_FORMAT_STRING,
                (&mut value_ptr as *mut *const c_char).cast(),
            )
        })
    }

    /// The path/URL mpv reports for the current entry — the file path for local media
    /// or the URL string for a stream. Read by the pump at `EndFile` time so the
    /// shell can match the ended source against the current one and drop a stale
    /// `EndFile::Error` whose source was superseded. `None` when mpv has no current
    /// entry (e.g. it cleared `path` before the pump read it).
    pub(crate) fn path(&self) -> Option<String> {
        self.get_string("path").ok().flatten()
    }

    pub(crate) fn playback_state(&self) -> Result<PlaybackState, MpvError> {
        Ok(PlaybackState {
            time_pos: self.get_double("time-pos")?,
            duration: self.get_double("duration")?,
            paused: self.get_flag("pause")?.unwrap_or(false),
            volume: self.get_double("volume")?,
            mute: self.get_flag("mute")?.unwrap_or(false),
            speed: self.get_double("speed")?,
            cache_duration: self
                .get_double("demuxer-cache-duration")?
                .filter(|value| value.is_finite() && *value >= 0.0),
            container_fps: self
                .get_double("container-fps")?
                .filter(|fps| fps.is_finite() && *fps > 0.0),
            seekable: self.get_flag("seekable")?,
        })
    }

    pub(crate) fn avsync(&self) -> Option<f64> {
        self.get_double("avsync")
            .ok()
            .flatten()
            .filter(|v| v.is_finite())
    }

    pub(crate) fn playback_diagnostics(&self) -> Result<PlaybackDiagnostics, MpvError> {
        Ok(PlaybackDiagnostics {
            hwdec_current: self.get_string("hwdec-current")?,
            decoder_drops: self
                .get_i64("decoder-frame-drop-count")?
                .unwrap_or(0)
                .max(0),
            vo_drops: self.get_i64("frame-drop-count")?.unwrap_or(0).max(0),
            core_idle: self.get_flag("core-idle")?.unwrap_or(false),
            paused_for_cache: self.get_flag("paused-for-cache")?.unwrap_or(false),
            seeking: self.get_flag("seeking")?.unwrap_or(false),
            never_arrived: false, // takes the look before this one, so the pump knows
            on_disk: false,       // the pump knows the file as well
            seek_since: None,     // and when the seek was asked for
            cache_buffering_state: self.get_i64("cache-buffering-state")?,
        })
    }

    /// The display size of the video. `left_on_screen` is what [`Self::size_on_screen`] last
    /// said about the file before this one.
    pub(crate) fn video_dimensions(
        &self,
        left_on_screen: Option<VideoDimensions>,
    ) -> Result<Option<VideoDimensions>, MpvError> {
        video_track_dimensions(
            self.get_flag("current-tracks/video/albumart")?,
            |name| self.get_i64(name),
            left_on_screen,
        )
    }

    /// An album cover counts as a picture without contributing to window sizing.
    pub(crate) fn album_art_ready(&self) -> bool {
        self.get_flag("current-tracks/video/albumart")
            .ok()
            .flatten()
            == Some(true)
            && rotated_size(&|name| self.get_i64(name), FILTER_INPUT_SIZE)
                .ok()
                .flatten()
                .is_some()
    }

    /// The size of the picture the renderer holds right now, whichever file it came from.
    pub(crate) fn size_on_screen(&self) -> Option<VideoDimensions> {
        rotated_size(&|name| self.get_i64(name), RENDERER_SIZE)
            .ok()
            .flatten()
    }

    pub fn ab_loop_state(&self) -> Result<AbLoopState, MpvError> {
        Ok(AbLoopState {
            a: self
                .get_string("ab-loop-a")?
                .as_deref()
                .and_then(parse_ab_loop_point),
            b: self
                .get_string("ab-loop-b")?
                .as_deref()
                .and_then(parse_ab_loop_point),
        })
    }

    pub(crate) fn secondary_subtitle_id(&self) -> Result<Option<i64>, MpvError> {
        Ok(self.get_i64("secondary-sid")?.filter(|id| *id > 0))
    }

    pub(crate) fn subtitle_delay(&self) -> Result<f64, MpvError> {
        Ok(self.get_double("sub-delay")?.unwrap_or(0.0))
    }

    pub(crate) fn audio_delay(&self) -> Result<f64, MpvError> {
        Ok(self.get_double("audio-delay")?.unwrap_or(0.0))
    }

    pub(crate) fn subtitle_scale(&self) -> Result<f64, MpvError> {
        Ok(self.get_double("sub-scale")?.unwrap_or(1.0))
    }

    /// mpv's `audio-pts`: the audio output clock, which only advances once
    /// samples reach the device. Read for the opt-in open trace only.
    pub(crate) fn audio_pts(&self) -> Option<f64> {
        self.get_double("audio-pts").ok().flatten()
    }

    pub(crate) fn speed(&self) -> Result<f64, MpvError> {
        Ok(self.get_double("speed")?.unwrap_or(1.0))
    }

    /// Attached pictures are video streams in libmpv's track list, but they
    /// don't turn an audio file into a movie.
    pub(crate) fn audio_metadata(&self) -> Result<Option<AudioMetadata>, MpvError> {
        let count = self.get_i64("track-list/count")?.unwrap_or(0);
        let mut has_audio = false;
        for index in 0..count {
            let prefix = format!("track-list/{index}");
            match self.get_string(&format!("{prefix}/type"))?.as_deref() {
                Some("audio") => has_audio = true,
                Some("video")
                    if !self
                        .get_flag(&format!("{prefix}/albumart"))?
                        .unwrap_or(false) =>
                {
                    return Ok(None);
                }
                _ => {}
            }
        }
        if !has_audio {
            return Ok(None);
        }
        Ok(Some(AudioMetadata {
            title: self.get_string("metadata/by-key/title")?,
            artist: self.get_string("metadata/by-key/artist")?,
            album: self.get_string("metadata/by-key/album")?,
        }))
    }

    /// The title and the language of a track. A subtitle chosen on the page of a Jellyfin film is
    /// one of the server's, though libmpv knows only its temporary file.
    fn track_names(&self, prefix: &str, kind: TrackKind) -> Result<TrackNames, MpvError> {
        let file = self.get_string(&format!("{prefix}/external-filename"))?;
        let mut title = self.get_string(&format!("{prefix}/title"))?;
        let mut import = None;
        if kind == TrackKind::Subtitle
            && file.is_some()
            && let Some((label, id)) = title
                .as_deref()
                .and_then(|text| text.rsplit_once(IMPORT_TAG))
            && let Ok(id) = id.parse()
        {
            import = Some(id);
            title = Some(label.to_owned());
        }
        let page_subtitle = file.as_deref().and_then(|path| {
            okp_core::jellyfin::page_subtitle_language(path).map(|language| (path, language))
        });
        let language = if let Some((path, language)) = page_subtitle {
            title = Some(okp_core::jellyfin::page_subtitle_title(path));
            Some(language.to_owned())
        } else {
            self.get_string(&format!("{prefix}/lang"))?
        };
        Ok(TrackNames {
            title,
            language,
            file,
            import,
        })
    }

    pub(crate) fn tracks(&self) -> Result<Vec<Track>, MpvError> {
        self.tracks_with_imports(|_, _| true)
    }

    pub(crate) fn tracks_with_imports(
        &self,
        mut include: impl FnMut(u64, &mut Track) -> bool,
    ) -> Result<Vec<Track>, MpvError> {
        let count = self.get_i64("track-list/count")?.unwrap_or(0).max(0);
        let mut tracks = Vec::new();

        for index in 0..count {
            let prefix = format!("track-list/{index}");
            let Some(kind) = self.get_string(&format!("{prefix}/type"))? else {
                continue;
            };
            let kind = match kind.as_str() {
                "audio" => TrackKind::Audio,
                "sub" => TrackKind::Subtitle,
                _ => continue,
            };

            let TrackNames {
                title,
                language: lang,
                file,
                import,
            } = self.track_names(&prefix, kind)?;
            let flag = |name: &str| {
                let value = self.get_flag(&format!("{prefix}/{name}"));
                value.map(|value| value.unwrap_or(false))
            };
            let external = flag("external")?;
            // The title of a file of its own is the name of that file.
            let told = title.as_deref();
            let told = told.filter(|_| !external && kind == TrackKind::Subtitle);
            let flags = SubtitleKind {
                forced: flag("forced")?,
                hearing_impaired: flag("hearing-impaired")?,
            };
            let marks = subtitle_kind::kind_of(flags, told);
            let mut track = Track {
                id: self.get_i64(&format!("{prefix}/id"))?.unwrap_or(0),
                kind,
                selected: self
                    .get_flag(&format!("{prefix}/selected"))?
                    .unwrap_or(false),
                external,
                external_filename: file,
                default: self
                    .get_flag(&format!("{prefix}/default"))?
                    .unwrap_or(false),
                forced: marks.forced,
                hearing_impaired: marks.hearing_impaired,
                visual_impaired: flag("visual-impaired")?,
                title,
                lang,
                codec: self.get_string(&format!("{prefix}/codec"))?,
                audio_channels: self.get_string(&format!("{prefix}/audio-channels"))?,
            };
            if external && import.is_some_and(|request| !include(request, &mut track)) {
                continue;
            }
            tracks.push(track);
        }

        Ok(tracks)
    }

    pub(crate) fn chapters(&self) -> Result<Vec<Chapter>, MpvError> {
        let count = self.get_i64("chapter-list/count")?.unwrap_or(0).max(0);
        let mut chapters = Vec::new();

        for index in 0..count {
            let prefix = format!("chapter-list/{index}");
            let Some(time) = self.get_double(&format!("{prefix}/time"))? else {
                continue;
            };

            chapters.push(Chapter {
                index,
                time,
                title: self.get_string(&format!("{prefix}/title"))?,
            });
        }

        Ok(chapters)
    }

    pub(crate) fn media_info(&self, path: Option<&Path>) -> Result<MediaInfo, MpvError> {
        let title = self
            .get_string("media-title")
            .ok()
            .flatten()
            .filter(|title| !title.trim().is_empty())
            .or_else(|| path.map(display_path_name))
            .unwrap_or_else(|| "Untitled media".to_owned());
        let path_text = path.map(|path| path.display().to_string());
        let mut sections = Vec::new();

        let mut file = InfoSection::new("File");
        file.add_option(
            "Container",
            self.get_string("file-format")?
                .map(|container| friendly_container(&container)),
        );
        let bytes = self.get_i64("file-size")?.filter(|size| *size > 0);
        let duration = self
            .get_double("duration")?
            .filter(|seconds| seconds.is_finite() && *seconds > 0.0);
        file.add_option("Size", bytes.map(format_bytes));
        file.add_option("Duration", duration.map(format_duration));
        if let Some((bytes, seconds)) = bytes.zip(duration) {
            file.add(
                "Average Bitrate",
                format_bitrate((bytes as f64 * 8.0 / seconds) as i64),
            );
        }
        file.add_option("Path", path_text.clone());
        push_section(&mut sections, file);

        let mut video = InfoSection::new("Video");
        // video-codec describes the active decoder and may include backend
        // placeholders. video-format is the selected stream's codec ID.
        video.add_option(
            "Codec",
            self.get_string("video-format")?
                .map(|codec| friendly_codec(&codec)),
        );
        let width = self
            .get_i64("video-params/w")?
            .or(self.get_i64("width")?)
            .filter(|value| *value > 0);
        let height = self
            .get_i64("video-params/h")?
            .or(self.get_i64("height")?)
            .filter(|value| *value > 0);
        if let (Some(width), Some(height)) = (width, height) {
            video.add("Resolution", format!("{width} x {height}"));
        }
        if let Some(prefix) = self.selected_track_prefix("video")? {
            video.add_option(
                "Profile",
                self.get_string(&format!("{prefix}/codec-profile"))?,
            );
            video.add_option(
                "Bitrate",
                self.get_i64(&format!("{prefix}/demux-bitrate"))?
                    .filter(|bitrate| *bitrate > 0)
                    .map(format_bitrate),
            );
        }
        let display_width = self.get_i64("video-params/dw")?.filter(|value| *value > 0);
        let display_height = self.get_i64("video-params/dh")?.filter(|value| *value > 0);
        if let (Some(display_width), Some(display_height)) = (display_width, display_height)
            && (Some(display_width) != width || Some(display_height) != height)
        {
            video.add(
                "Display Size",
                format!("{display_width} x {display_height}"),
            );
        }
        video.add_option(
            "Aspect",
            self.get_double("video-params/aspect")?
                .filter(|aspect| aspect.is_finite() && *aspect > 0.0)
                .map(format_aspect_ratio),
        );
        video.add_option(
            "Container FPS",
            self.get_double("container-fps")?
                .filter(|fps| fps.is_finite() && *fps > 0.0)
                .map(format_fps),
        );
        video.add_option(
            "Estimated FPS",
            self.get_double("estimated-vf-fps")?
                .filter(|fps| fps.is_finite() && *fps > 0.0)
                .map(format_fps),
        );
        let pixel_format = self.get_string("video-params/pixelformat")?;
        let hardware_format = self.get_string("video-params/hw-pixelformat")?;
        add_video_pixel_format(
            &mut video,
            pixel_format.as_deref(),
            hardware_format.as_deref(),
        );
        video.add_option(
            "Color Space",
            self.get_string("video-params/colormatrix")?
                .map(|value| friendly_color_matrix(&value)),
        );
        video.add_option(
            "Levels",
            self.get_string("video-params/colorlevels")?
                .map(|value| friendly_color_levels(&value)),
        );
        let transfer = self.get_string("video-params/gamma")?;
        let primaries = self.get_string("video-params/primaries")?;
        let signal_peak = self
            .get_double("video-params/sig-peak")?
            .filter(|value| value.is_finite() && *value > 0.0);
        let peak_luminance = self
            .get_double("video-params/max-luma")?
            .filter(|value| value.is_finite() && *value > 0.0);
        video.add_option(
            "Dynamic Range",
            dynamic_range_summary(
                transfer.as_deref(),
                primaries.as_deref(),
                signal_peak,
                peak_luminance,
            ),
        );
        video.add_option("Transfer", transfer.map(|value| friendly_transfer(&value)));
        video.add_option(
            "Primaries",
            primaries.map(|value| friendly_primaries(&value)),
        );
        video.add_option(
            "Chroma Location",
            self.get_string("video-params/chroma-location")?,
        );
        video.add_option(
            "Signal Peak",
            signal_peak.map(|value| format!("{value:.3}")),
        );
        video.add_option(
            "Peak Luminance",
            peak_luminance.map(|value| format!("{value:.0} nits")),
        );
        video.add_option(
            "Rotation",
            self.get_i64("video-params/rotate")?
                .filter(|value| *value != 0)
                .map(|value| format!("{value} deg")),
        );
        push_section(&mut sections, video);

        let mut audio = InfoSection::new("Audio");
        audio.add_option(
            "Codec",
            self.get_string("audio-codec")?
                .map(|codec| friendly_codec(&codec)),
        );
        if let Some(prefix) = self.selected_track_prefix("audio")? {
            audio.add_option("Track", selected_track_title(self, &prefix)?);
            audio.add_option("Language", self.get_string(&format!("{prefix}/lang"))?);
            audio.add_option(
                "Channels",
                self.get_string(&format!("{prefix}/audio-channels"))?,
            );
            audio.add_option(
                "Sample Rate",
                self.get_i64(&format!("{prefix}/demux-samplerate"))?
                    .filter(|sample_rate| *sample_rate > 0)
                    .map(format_sample_rate),
            );
            audio.add_option(
                "Bitrate",
                self.get_i64(&format!("{prefix}/demux-bitrate"))?
                    .filter(|bitrate| *bitrate > 0)
                    .map(format_bitrate),
            );
        }
        audio.add_option("Output Format", self.get_string("audio-params/format")?);
        audio.add_option(
            "Output Channels",
            self.get_string("audio-params/hr-channels")?,
        );
        audio.add_option(
            "Output Rate",
            self.get_i64("audio-params/samplerate")?
                .filter(|sample_rate| *sample_rate > 0)
                .map(format_sample_rate),
        );
        push_section(&mut sections, audio);

        let chapters = self.chapters()?;
        let mut chapter_section = InfoSection::new("Chapters");
        if !chapters.is_empty() {
            chapter_section.add("Count", chapters.len().to_string());
            if let Some(first) = chapters.first() {
                chapter_section.add(
                    "First",
                    first
                        .title
                        .as_deref()
                        .filter(|title| !title.is_empty())
                        .map(|title| format!("{} ({})", title, format_duration(first.time)))
                        .unwrap_or_else(|| format_duration(first.time)),
                );
            }
        }
        push_section(&mut sections, chapter_section);

        let mut tags = InfoSection::new("Tags");
        for (key, label) in [
            ("title", "Title"),
            ("artist", "Artist"),
            ("album", "Album"),
            ("genre", "Genre"),
            ("date", "Date"),
            ("comment", "Comment"),
            ("encoder", "Encoder"),
        ] {
            tags.add_option(label, self.get_string(&format!("metadata/by-key/{key}"))?);
        }
        push_section(&mut sections, tags);
        push_section(&mut sections, self.playback_info()?);

        Ok(MediaInfo {
            title,
            path: path_text,
            sections,
            tracks: self.info_tracks()?,
        })
    }

    pub(crate) fn playing_entry_id(&self) -> Option<i64> {
        let index = self.get_i64("playlist-playing-pos").ok().flatten()?;
        (index >= 0)
            .then(|| self.get_i64(&format!("playlist/{index}/id")).ok().flatten())
            .flatten()
    }

    pub(crate) fn playback_info(&self) -> Result<InfoSection, MpvError> {
        let mut stats = InfoSection::new("Playback");
        stats.add_option("Hardware Decode", self.get_string("hwdec-current")?);
        stats.add_option("Video Output", self.get_string("current-vo")?);
        stats.add_option("Scaler", self.get_string("scale")?);
        stats.add_option("Tone Mapping", self.get_string("tone-mapping")?);
        stats.add_option("Sync Mode", self.get_string("video-sync")?);
        stats.add_option(
            "A/V Sync",
            self.get_double("avsync")?
                .filter(|value| value.is_finite())
                .map(|value| format!("{value:+.3} s")),
        );
        stats.add_option(
            "Dropped Frames",
            self.get_i64("frame-drop-count")?
                .filter(|value| *value >= 0)
                .map(|value| value.to_string()),
        );
        stats.add_option(
            "Delayed Frames",
            self.get_i64("vo-delayed-frame-count")?
                .filter(|value| *value >= 0)
                .map(|value| value.to_string()),
        );
        stats.add_option(
            "Cache",
            self.get_double("demuxer-cache-duration")?
                .filter(|value| value.is_finite() && *value >= 0.0)
                .map(|value| format!("{value:.1} s")),
        );
        stats.add_option(
            "Display FPS",
            self.get_double("display-fps")?
                .filter(|fps| fps.is_finite() && *fps > 0.0)
                .map(format_fps),
        );
        stats.add_option(
            "Decoder Dropped Frames",
            self.get_i64("decoder-frame-drop-count")?
                .filter(|value| *value >= 0)
                .map(|value| value.to_string()),
        );
        stats.add_option(
            "Position",
            self.get_double("time-pos")?
                .filter(|value| value.is_finite() && *value >= 0.0)
                .map(|value| format!("{value:.1} s")),
        );
        Ok(stats)
    }

    fn get_double(&self, name: &str) -> Result<Option<f64>, MpvError> {
        let name = CString::new(name)?;
        let mut value = 0.0;
        let code = unsafe {
            ffi::mpv_get_property(
                self.handle.as_ptr(),
                name.as_ptr(),
                ffi::MPV_FORMAT_DOUBLE,
                &mut value as *mut _ as *mut c_void,
            )
        };

        if code < 0 { Ok(None) } else { Ok(Some(value)) }
    }

    pub(crate) fn get_flag(&self, name: &str) -> Result<Option<bool>, MpvError> {
        let name = CString::new(name)?;
        let mut value: c_int = 0;
        let code = unsafe {
            ffi::mpv_get_property(
                self.handle.as_ptr(),
                name.as_ptr(),
                ffi::MPV_FORMAT_FLAG,
                &mut value as *mut _ as *mut c_void,
            )
        };

        if code < 0 {
            Ok(None)
        } else {
            Ok(Some(value != 0))
        }
    }

    pub(crate) fn get_i64(&self, name: &str) -> Result<Option<i64>, MpvError> {
        let name = CString::new(name)?;
        let mut value: i64 = 0;
        let code = unsafe {
            ffi::mpv_get_property(
                self.handle.as_ptr(),
                name.as_ptr(),
                ffi::MPV_FORMAT_INT64,
                &mut value as *mut _ as *mut c_void,
            )
        };

        if code < 0 { Ok(None) } else { Ok(Some(value)) }
    }

    pub(crate) fn get_string(&self, name: &str) -> Result<Option<String>, MpvError> {
        let name = CString::new(name)?;
        let value = unsafe { ffi::mpv_get_property_string(self.handle.as_ptr(), name.as_ptr()) };
        if value.is_null() {
            return Ok(None);
        }

        let text = unsafe { CStr::from_ptr(value) }
            .to_string_lossy()
            .into_owned();
        unsafe {
            ffi::mpv_free(value.cast::<c_void>());
        }

        if text.is_empty() {
            Ok(None)
        } else {
            Ok(Some(text))
        }
    }

    fn selected_track_prefix(&self, kind: &str) -> Result<Option<String>, MpvError> {
        let count = self.get_i64("track-list/count")?.unwrap_or(0).max(0);
        for index in 0..count {
            let prefix = format!("track-list/{index}");
            if self.get_string(&format!("{prefix}/type"))?.as_deref() == Some(kind)
                && self
                    .get_flag(&format!("{prefix}/selected"))?
                    .unwrap_or(false)
            {
                return Ok(Some(prefix));
            }
        }

        Ok(None)
    }

    fn info_tracks(&self) -> Result<Vec<InfoTrack>, MpvError> {
        let count = self.get_i64("track-list/count")?.unwrap_or(0).max(0);
        // mpv flags both the primary and the secondary caption as `selected`, so
        // read `secondary-sid` to name each subtitle slot explicitly instead of
        // a bare "Selected" that would read the same on both.
        let secondary_sid = self.secondary_subtitle_id()?;
        let mut tracks = Vec::new();

        for index in 0..count {
            let prefix = format!("track-list/{index}");
            let Some(kind) = self.get_string(&format!("{prefix}/type"))? else {
                continue;
            };
            let kind = match kind.as_str() {
                "audio" => TrackKind::Audio,
                "sub" => TrackKind::Subtitle,
                _ => continue,
            };

            let id = self.get_i64(&format!("{prefix}/id"))?.unwrap_or(0);
            let TrackNames {
                title, language, ..
            } = self.track_names(&prefix, kind)?;
            let title = title
                .or_else(|| language.clone())
                .filter(|title| !title.is_empty())
                .unwrap_or_else(|| format!("Track {id}"));
            let codec = self.get_string(&format!("{prefix}/codec"))?;
            let external = self
                .get_flag(&format!("{prefix}/external"))?
                .unwrap_or(false);
            let default = self
                .get_flag(&format!("{prefix}/default"))?
                .unwrap_or(false);
            let selected = self
                .get_flag(&format!("{prefix}/selected"))?
                .unwrap_or(false);

            let mut details = Vec::new();
            if kind == TrackKind::Subtitle {
                // Distinguish the two caption slots on the media surface; the
                // secondary is matched by id since its `selected` flag is set too.
                if secondary_sid == Some(id) {
                    details.push("Secondary".to_owned());
                } else if selected {
                    details.push("Primary".to_owned());
                }
            } else if selected {
                details.push("Selected".to_owned());
            }
            if let Some(language) = language {
                details.push(language);
            }
            if let Some(codec) = codec {
                details.push(friendly_codec(&codec));
                // Tag bitmap subtitle tracks so the media surface never presents
                // them as text tracks the appearance presets could restyle.
                if kind == TrackKind::Subtitle
                    && okp_core::subtitle_format::is_image_subtitle(Some(&codec))
                {
                    details.push("Image".to_owned());
                }
            }
            if kind == TrackKind::Audio {
                if let Some(channels) = self.get_string(&format!("{prefix}/audio-channels"))? {
                    details.push(channels);
                }
                if let Some(sample_rate) = self
                    .get_i64(&format!("{prefix}/demux-samplerate"))?
                    .filter(|sample_rate| *sample_rate > 0)
                {
                    details.push(format_sample_rate(sample_rate));
                }
                if let Some(bitrate) = self
                    .get_i64(&format!("{prefix}/demux-bitrate"))?
                    .filter(|bitrate| *bitrate > 0)
                {
                    details.push(format_bitrate(bitrate));
                }
            }
            if external {
                details.push("External".to_owned());
            }
            if default {
                details.push("Default".to_owned());
            }

            tracks.push(InfoTrack {
                id,
                kind,
                selected,
                external,
                default,
                title,
                detail: details.join(" · "),
            });
        }

        Ok(tracks)
    }
}

/// The OpenGL render context [`Mpv::create_render_context`] and
/// [`Mpv::create_opengl_renderer`] share.
fn create_opengl_render_context(
    handle: NonNull<ffi::mpv_handle>,
    native_wayland_display: Option<NonNull<c_void>>,
    advanced_control: bool,
) -> Result<Option<NonNull<ffi::mpv_render_context>>, MpvError> {
    let api = CString::new("opengl")?;
    #[cfg(any(target_os = "macos", windows))]
    let get_proc_address =
        get_proc_address as unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void;
    #[cfg(not(any(target_os = "macos", windows)))]
    let get_proc_address = if native_wayland_display.is_some() {
        get_egl_proc_address as unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void
    } else {
        get_proc_address as unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void
    };
    let mut init_params = ffi::mpv_opengl_init_params {
        get_proc_address: Some(get_proc_address),
        get_proc_address_ctx: ptr::null_mut(),
    };
    let mut advanced_control_value = c_int::from(advanced_control);
    let mut params = render_context_parameters(
        &api,
        &mut init_params,
        native_wayland_display,
        advanced_control.then_some(&mut advanced_control_value),
    );

    let mut context = ptr::null_mut();
    check(unsafe {
        ffi::mpv_render_context_create(&mut context, handle.as_ptr(), params.as_mut_ptr())
    })?;
    Ok(NonNull::new(context))
}

/// Called by libmpv, on one of its own threads, whenever a caller-owned render
/// context has something for the render thread: a new frame, or (with advanced
/// control) a request only the render thread can serve. It must only wake the
/// render thread, which then calls [`OpenGlRenderer::update`]; calling libmpv
/// from the callback itself deadlocks.
pub type RenderUpdate = Box<dyn Fn() + Send + Sync>;

/// The render API of a caller-owned render context. The software API exists so
/// tests can drive the same update-callback and advanced-control path without
/// an OpenGL context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClientRenderApi {
    OpenGl,
    #[cfg(test)]
    Software,
}

/// An OpenGL render context its creator owns (see
/// [`Mpv::create_opengl_renderer`]), created with libmpv's advanced control and
/// an update callback. Dropping it removes the callback and frees the context;
/// the OpenGL context it was created under must be current then.
///
/// One frame is: the update callback fires; the render thread calls
/// [`Self::update`], which also serves libmpv's queued render-thread requests;
/// when it reports a frame, [`Self::draw`] draws it; once the shell has
/// presented the result, [`Self::report_swap`] tells libmpv.
pub struct OpenGlRenderer {
    context: NonNull<ffi::mpv_render_context>,
    /// Boxed again so libmpv holds a thin pointer to it. libmpv may call it
    /// until `Drop` has removed it, and only then is it released.
    on_update: Box<RenderUpdate>,
    /// Swaps reported to libmpv through this context so far.
    swaps: u64,
    /// Whether the last draw consumed a new video frame, as opposed to a
    /// redraw of the current one or a display-sync repeat.
    drew_new_frame: bool,
    /// New video frames drawn and then presented through this context so far.
    presented: u64,
}

impl fmt::Debug for OpenGlRenderer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OpenGlRenderer")
            .field("context", &self.context)
            .field("swaps", &self.swaps)
            .field("presented", &self.presented)
            .finish_non_exhaustive()
    }
}

// SAFETY: libmpv lets a render context be used from any thread, provided its
// calls never overlap; every method takes `&mut self` and `Drop` owns the value,
// so they cannot. The update callback is `Send + Sync`.
unsafe impl Send for OpenGlRenderer {}

impl OpenGlRenderer {
    /// Create a caller-owned render context with advanced control and install
    /// `on_update` before returning, as advanced control requires.
    fn create(
        handle: NonNull<ffi::mpv_handle>,
        api: ClientRenderApi,
        on_update: RenderUpdate,
    ) -> Result<Self, MpvError> {
        let context = match api {
            ClientRenderApi::OpenGl => create_opengl_render_context(handle, None, true)?,
            #[cfg(test)]
            ClientRenderApi::Software => {
                let mut advanced_control: c_int = 1;
                let mut params = [
                    ffi::mpv_render_param {
                        param_type: ffi::MPV_RENDER_PARAM_API_TYPE,
                        data: c"sw".as_ptr().cast_mut().cast(),
                    },
                    ffi::mpv_render_param {
                        param_type: ffi::MPV_RENDER_PARAM_ADVANCED_CONTROL,
                        data: ptr::from_mut(&mut advanced_control).cast(),
                    },
                    ffi::mpv_render_param {
                        param_type: ffi::MPV_RENDER_PARAM_INVALID,
                        data: ptr::null_mut(),
                    },
                ];
                let mut context = ptr::null_mut();
                check(unsafe {
                    ffi::mpv_render_context_create(
                        &mut context,
                        handle.as_ptr(),
                        params.as_mut_ptr(),
                    )
                })?;
                NonNull::new(context)
            }
        }
        .ok_or(MpvError::MissingRenderContext)?;
        let renderer = Self {
            context,
            on_update: Box::new(on_update),
            swaps: 0,
            drew_new_frame: false,
            presented: 0,
        };
        let callback_ctx = ptr::from_ref::<RenderUpdate>(&renderer.on_update)
            .cast_mut()
            .cast::<c_void>();
        unsafe {
            ffi::mpv_render_context_set_update_callback(
                context.as_ptr(),
                Some(render_update_trampoline),
                callback_ctx,
            );
        }
        Ok(renderer)
    }

    /// Serve libmpv's queued render-thread requests and report whether a new
    /// frame is due. Call it every time the update callback has fired, even when
    /// nothing will be drawn: with advanced control libmpv may be waiting for it.
    pub fn update(&mut self) -> bool {
        RenderUpdateHandle {
            context: self.context,
        }
        .update_has_frame()
    }

    /// Draw the due frame, or redraw the current one, into the bound framebuffer
    /// of `width` by `height` pixels. It does not report the swap: call
    /// [`Self::report_swap`] once the result has been presented. A non-positive
    /// size draws nothing.
    pub fn draw(&mut self, width: i32, height: i32) -> Result<(), MpvError> {
        self.drew_new_frame = false;
        if width <= 0 || height <= 0 {
            return Ok(());
        }
        let new_frame = next_frame_is_new(self.context);
        render_context_frame(self.context, width, height)?;
        self.drew_new_frame = new_frame;
        Ok(())
    }

    /// Tell libmpv that the frame drawn last has been presented, so it can time
    /// the next one. Returns the number of swaps reported through this context
    /// so far, this one included, so a shell can check that every frame it
    /// presented reached libmpv.
    pub fn report_swap(&mut self) -> u64 {
        RenderUpdateHandle {
            context: self.context,
        }
        .report_swap();
        self.swaps += 1;
        if std::mem::take(&mut self.drew_new_frame) {
            self.presented += 1;
        }
        self.swaps
    }

    /// New video frames presented through this context so far: draws that
    /// consumed a frame libmpv queued (not a redraw or a display-sync repeat)
    /// and were followed by [`Self::report_swap`]. A frame libmpv queued but
    /// replaced before it was drawn is not counted, so this measures what
    /// reached the screen rather than what was decoded.
    pub fn presented_frames(&self) -> u64 {
        self.presented
    }
}

/// Whether the frame the next render call consumes is a new video frame. Reads
/// render API metadata only, never a core property.
fn next_frame_is_new(context: NonNull<ffi::mpv_render_context>) -> bool {
    let mut info = ffi::mpv_render_frame_info::default();
    let result = unsafe {
        ffi::mpv_render_context_get_info(
            context.as_ptr(),
            ffi::mpv_render_param {
                param_type: ffi::MPV_RENDER_PARAM_NEXT_FRAME_INFO,
                data: (&mut info as *mut ffi::mpv_render_frame_info).cast(),
            },
        )
    };
    result >= 0
        && info.flags & ffi::MPV_RENDER_FRAME_INFO_PRESENT != 0
        && info.flags & (ffi::MPV_RENDER_FRAME_INFO_REDRAW | ffi::MPV_RENDER_FRAME_INFO_REPEAT) == 0
}

impl Drop for OpenGlRenderer {
    fn drop(&mut self) {
        // The callback is removed before the context is freed, and `on_update`
        // is released only after this returns.
        unsafe {
            ffi::mpv_render_context_set_update_callback(
                self.context.as_ptr(),
                None,
                ptr::null_mut(),
            );
            ffi::mpv_render_context_free(self.context.as_ptr());
        }
    }
}

/// libmpv's update callback for an [`OpenGlRenderer`]: `ctx` is its
/// `on_update`.
unsafe extern "C" fn render_update_trampoline(ctx: *mut c_void) {
    let on_update = unsafe { &*ctx.cast::<RenderUpdate>() };
    on_update();
}

fn render_context_parameters(
    api: &CStr,
    init_params: &mut ffi::mpv_opengl_init_params,
    native_wayland_display: Option<NonNull<c_void>>,
    advanced_control: Option<&mut c_int>,
) -> Vec<ffi::mpv_render_param> {
    let mut params = vec![
        ffi::mpv_render_param {
            param_type: ffi::MPV_RENDER_PARAM_API_TYPE,
            data: api.as_ptr().cast_mut().cast(),
        },
        ffi::mpv_render_param {
            param_type: ffi::MPV_RENDER_PARAM_OPENGL_INIT_PARAMS,
            data: ptr::from_mut(init_params).cast(),
        },
    ];
    if let Some(display) = native_wayland_display {
        params.push(ffi::mpv_render_param {
            param_type: ffi::MPV_RENDER_PARAM_WL_DISPLAY,
            data: display.as_ptr(),
        });
    }
    if let Some(advanced_control) = advanced_control {
        params.push(ffi::mpv_render_param {
            param_type: ffi::MPV_RENDER_PARAM_ADVANCED_CONTROL,
            data: ptr::from_mut(advanced_control).cast(),
        });
    }
    params.push(ffi::mpv_render_param {
        param_type: ffi::MPV_RENDER_PARAM_INVALID,
        data: ptr::null_mut(),
    });
    params
}

pub struct Mpv {
    handle: NonNull<ffi::mpv_handle>,
    render_context: Option<NonNull<ffi::mpv_render_context>>,
    // Must be released after `mpv_render_context_free`: libmpv may use the
    // native display until that call returns.
    render_context_native_wayland_display: Option<NativeWaylandDisplay>,
    wayland_dmabuf_target: Option<WaylandDmabufTarget>,
    pump: Option<EventPump>,
    jellyfin_load_hook: OnceLock<()>,
    answer_patience: Duration,
    next_request_id: AtomicU64,
    loadfile_has_index: bool,
    default_video_aspect: String,
    /// The scaling options this engine started with, to go back to after a heavy
    /// video. Empty when the viewer's mpv.conf decides about scaling.
    usual_scaling: Vec<(&'static str, String)>,
    viewer_chose_scaling: bool,
    viewer_chose_direction: bool,
    subtitle_layout: LayoutRecord,
    /// An album has no subtitles, and its engine changes songs without a break.
    prepare_subtitle_layout: bool,
    light_scaling: AtomicBool,
    discover_subtitles: bool,
    discover_audio: bool,
    native_subtitle_autoload: String,
    auto_load_external_subtitles: Arc<AtomicBool>,
    software_rotation: Arc<SoftwareRotation>,
    /// `keep-open` and `keep-open-pause` as the viewer's mpv.conf has them.
    usual_end: Option<[String; 2]>,
    /// The shell wants the end held for a film that repeats, and the engine was told so.
    end_wanted: AtomicBool,
    end_told: AtomicBool,
    /// The last load brought a hold of its own: see [`Self::held_end`].
    end_loaded: AtomicBool,
    /// The file goes back from its end to its start and is shown there already.
    back_to_start: AtomicBool,
    #[cfg(debug_assertions)]
    blocking_read_guard: crate::guard::BlockingReadGuard,
}

/// Options that define embedded playback, applied before `mpv_initialize`.
///
/// The display pointer is negotiated separately because its acceptance is what
/// tells us whether this libmpv understands embedding at all.
///
/// `window-dragging` is off for a structural reason, not a preference: mpv
/// starts a toplevel move itself when the user presses on the video surface,
/// but an embedded video plane is a subsurface of the host window and mpv owns
/// no toplevel, so the request dereferences a NULL `xdg_toplevel` and kills the
/// process (#627). Window dragging belongs to the host shell.
pub(crate) fn embedded_pre_init_options(
    target: &WaylandDmabufTarget,
    size: RenderTargetSize,
    scale: i32,
    presentation_log: bool,
) -> Vec<(&'static str, String)> {
    vec![
        (
            WAYLAND_EMBED_PARENT_OPTION,
            pointer_option_value(target.parent_surface),
        ),
        (WAYLAND_EMBED_SIZE_OPTION, render_size_option_value(size)),
        (WAYLAND_EMBED_SCALE_OPTION, scale.max(1).to_string()),
        (
            WAYLAND_EMBED_PRESENTATION_LOG_OPTION,
            if presentation_log { "yes" } else { "no" }.to_owned(),
        ),
        (WINDOW_DRAGGING_OPTION, "no".to_owned()),
    ]
}

/// See [`Mpv::option_screener`]. Options written here never reach a playing
/// engine: the handle is dropped without `mpv_initialize`.
pub struct MpvOptionScreener(Mpv);

impl MpvOptionScreener {
    pub fn check(&self, name: &str, value: &str) -> Result<(), String> {
        self.0.set_option(name, value).map_err(|error| {
            let detail = match error {
                MpvError::LibMpv(code) => error_description(code),
                other => other.to_string(),
            };
            format!("libmpv rejected {name} ({detail}).")
        })
    }
}

impl Mpv {
    pub fn new() -> Result<Self, MpvError> {
        Self::new_with_options("no", &[])
    }

    pub fn new_with_options(hwdec: &str, options: &[(String, String)]) -> Result<Self, MpvError> {
        let mut this = Self::new_uninitialized()?;
        this.configure_before_initialize(hwdec, "libmpv", options)?;
        this.initialize()
    }

    /// Create a headless libmpv handle (`vo=null`, `hwdec=no`) and disable
    /// scripting hooks (`load-scripts`, `ytdl`) when the runtime exposes them.
    /// Bundled no-Lua runtimes (such as macOS) omit those options, so a missing
    /// option means the hook is already absent.
    pub fn new_headless_with_options(options: &[(String, String)]) -> Result<Self, MpvError> {
        let mut this = Self::new_uninitialized()?;
        this.configure_before_initialize("no", "null", options)?;
        for name in ["load-scripts", "ytdl"] {
            this.set_option_if_supported(name, "no")?;
        }
        this.initialize()
    }

    /// Ask this libmpv build to parse options on an isolated handle. The caller
    /// must screen the option names before passing them here.
    pub fn validate_advanced_options(
        options: &[okp_core::raw_mpv_config::RawMpvOption],
    ) -> Result<(), String> {
        if options.is_empty() {
            return Ok(());
        }
        // The running engine has already set LC_NUMERIC for libmpv. Do not
        // change process locale again when validating an edit.
        let candidate = Self::create_uninitialized_handle()
            .map_err(|error| format!("Could not validate mpv.conf: {error}"))?;
        for option in options {
            candidate
                .set_option(&option.name, &option.value)
                .map_err(|error| {
                    let detail = match error {
                        MpvError::LibMpv(code) => error_description(code),
                        other => other.to_string(),
                    };
                    format!(
                        "Line {}: libmpv rejected {} ({detail}).",
                        option.line, option.name
                    )
                })?;
        }
        Ok(())
    }

    /// An isolated, never-initialized handle that asks this libmpv build to
    /// parse one option at a time, so a startup snippet can drop exactly the
    /// lines libmpv refuses instead of failing engine creation as a whole (#770).
    pub fn option_screener() -> Result<MpvOptionScreener, MpvError> {
        Self::new_uninitialized().map(MpvOptionScreener)
    }

    pub fn deband_option(&self) -> Result<Option<String>, MpvError> {
        self.reader().get_string("options/deband")
    }

    /// Read the effective value, including an active file-local override.
    pub fn load_unsafe_playlists(&self) -> Result<Option<bool>, MpvError> {
        self.reader().get_flag("options/load-unsafe-playlists")
    }

    pub fn set_deband_option(&self, value: &str) -> Result<(), MpvError> {
        self.set_string_property("options/deband", value)
    }

    /// Try the OK Player patched-libmpv Wayland DMA-BUF embedding contract.
    ///
    /// `Ok(None)` means the linked libmpv does not expose that optional
    /// contract. The caller should continue with the ordinary render API.
    pub fn try_new_with_wayland_dmabuf(
        hwdec: &str,
        options: &[(String, String)],
        target: WaylandDmabufTarget,
        size: RenderTargetSize,
        scale: i32,
        presentation_log: bool,
    ) -> Result<Option<Self>, MpvError> {
        let mut this = Self::new_uninitialized()?;
        if !this.set_option_if_supported(
            WAYLAND_EMBED_DISPLAY_OPTION,
            &pointer_option_value(target.display),
        )? {
            return Ok(None);
        }
        for (name, value) in embedded_pre_init_options(&target, size, scale, presentation_log) {
            this.set_option(name, &value)?;
        }
        this.configure_before_initialize(hwdec, "dmabuf-wayland,libmpv", options)?;
        this.wayland_dmabuf_target = Some(target);
        Ok(Some(this.initialize()?))
    }

    fn new_uninitialized() -> Result<Self, MpvError> {
        unsafe {
            libc::setlocale(libc::LC_NUMERIC, c"C".as_ptr());
        }
        Self::create_uninitialized_handle()
    }

    fn create_uninitialized_handle() -> Result<Self, MpvError> {
        crate::ffmpeg_log::keep();
        let handle = NonNull::new(unsafe { ffi::mpv_create() }).ok_or(MpvError::NullHandle)?;
        let this = Self {
            handle,
            render_context: None,
            render_context_native_wayland_display: None,
            wayland_dmabuf_target: None,
            pump: None,
            jellyfin_load_hook: OnceLock::new(),
            answer_patience: ANSWER_PATIENCE,
            next_request_id: AtomicU64::new(1),
            loadfile_has_index: true,
            default_video_aspect: "no".to_owned(),
            usual_scaling: Vec::new(),
            viewer_chose_scaling: false,
            viewer_chose_direction: false,
            subtitle_layout: LayoutRecord::default(),
            prepare_subtitle_layout: true,
            light_scaling: AtomicBool::new(false),
            discover_subtitles: true,
            discover_audio: true,
            native_subtitle_autoload: "exact".to_owned(),
            auto_load_external_subtitles: Arc::new(AtomicBool::new(true)),
            software_rotation: Arc::default(),
            usual_end: None,
            end_wanted: AtomicBool::new(false),
            end_told: AtomicBool::new(false),
            end_loaded: AtomicBool::new(false),
            back_to_start: AtomicBool::new(false),
            #[cfg(debug_assertions)]
            blocking_read_guard: Default::default(),
        };

        Ok(this)
    }

    fn configure_before_initialize(
        &mut self,
        hwdec: &str,
        video_output: &str,
        options: &[(String, String)],
    ) -> Result<(), MpvError> {
        self.set_option("terminal", "no")?;
        self.set_option("config", "no")?;
        self.set_option("idle", "yes")?;
        self.set_option("force-window", "no")?;
        self.set_option("vo", video_output)?;
        self.set_option("hwdec", hwdec)?;
        // Clients that do not run an event pump keep native mpv discovery.
        self.set_option("sub-auto", "exact")?;
        // Auto honors an embedded track marked as default. libmpv 0.36, used
        // by the macOS bundle, defaults to disabling this fallback.
        self.set_option_if_supported("subs-fallback", "default")?;
        self.discover_subtitles = !options
            .iter()
            .any(|(name, _)| name == "sub-auto" || name.starts_with("sub-file-paths"));
        // An explicit audio-file-auto=no is an opt-out even though it is also
        // mpv's default. Leave custom match rules and search paths to mpv.
        self.discover_audio = !options.iter().any(|(name, _)| {
            name == "audio-file-auto"
                || name.starts_with("audio-file-paths")
                || name.starts_with("audio-exts")
        });
        if let Some((_, value)) = options.iter().rev().find(|(name, _)| name == "sub-auto") {
            self.native_subtitle_autoload.clone_from(value);
        }
        // Preserve authored ASS/SSA styling. `scale` is deliberate: mpv keeps
        // script fonts, colors, inline layout, and signs, but still honors OK
        // Player's explicit sub-scale/sub-pos controls. Older supported libmpv
        // builds do not expose the secondary-slot equivalent, so that option is
        // best-effort while every other setup error remains fatal. The GTK raw-
        // config parser protects both names so a preset cannot silently cross
        // the native-style boundary.
        self.set_option("sub-ass-override", "scale")?;
        self.set_option_if_supported("secondary-sub-ass-override", "scale")?;
        // libass lays every line out from the left unless it is told to look at the text.
        // The session turns this off for the tracks it would harm.
        self.viewer_chose_direction = options.iter().any(|(name, _)| {
            TEXT_DIRECTION_OPTIONS.contains(&name.as_str()) || name == FROM_THE_LEFT_OPTION
        });
        #[cfg(target_os = "macos")]
        if !self.viewer_chose_direction {
            self.set_option_if_supported(TEXT_DIRECTION_OPTIONS[0], FOLLOW_TEXT_DIRECTION)?;
        }
        self.apply_options(options)?;
        self.viewer_chose_scaling = okp_core::render_load::viewer_chose_scaling(options);
        // The sound server shows this beside the stream, in every volume mixer. The default is the
        // title of the media, which a private session must not tell, so no preset brings it back.
        self.set_option("title", "OK Player")?;
        Ok(())
    }

    fn initialize(mut self) -> Result<Self, MpvError> {
        check(unsafe { ffi::mpv_initialize(self.handle.as_ptr()) })?;
        jellyfin::register(self.handle)?;
        youtube::register(self.handle)?;
        // Read once before the UI/event pump starts; URL loads never query properties.
        let reader = RawReader::new(self.handle);
        self.loadfile_has_index =
            loadfile_has_index_argument(reader.get_string("mpv-version")?.as_deref());
        // Older mpv releases interpret "no" as square pixels. Restore the
        // runtime's default value when the app selects Auto.
        if let Some(value) = reader.get_string("option-info/video-aspect-override/default-value")? {
            self.default_video_aspect = value;
        }
        if let (Some(open), Some(pause)) = (
            reader.get_string("options/keep-open")?,
            reader.get_string("options/keep-open-pause")?,
        ) {
            self.usual_end = Some([open, pause]);
        }
        // The viewer's mpv.conf can set these in a file that it includes. Names do not show that.
        let effective = |name: &str| reader.get_string(&format!("options/{name}")).ok().flatten();
        let own = cfg!(target_os = "macos").then_some(FOLLOW_TEXT_DIRECTION);
        self.viewer_chose_direction |= effective(TEXT_DIRECTION_OPTIONS[0]).as_deref() != own
            || effective(FROM_THE_LEFT_OPTION).is_some_and(|value| value != "no");
        if !self.viewer_chose_scaling {
            for (name, _) in okp_core::render_load::LIGHT_SCALING {
                if let Some(value) = reader.get_string(&format!("options/{name}"))? {
                    self.usual_scaling.push((name, value));
                }
            }
        }
        let level = crate::ffmpeg_log::level();
        check(unsafe { ffi::mpv_request_log_messages(self.handle.as_ptr(), level.as_ptr()) })?;

        Ok(self)
    }

    pub fn uses_wayland_dmabuf(&self) -> bool {
        self.wayland_dmabuf_target.is_some()
    }

    pub fn set_wayland_dmabuf_geometry(
        &self,
        size: RenderTargetSize,
        scale: i32,
    ) -> Result<(), MpvError> {
        if !self.uses_wayland_dmabuf() {
            return Ok(());
        }
        let size = render_size_option_value(size);
        let scale = scale.max(1).to_string();
        self.command_async(&["set", WAYLAND_EMBED_SIZE_OPTION, &size])?;
        self.command_async(&["set", WAYLAND_EMBED_SCALE_OPTION, &scale])
    }

    /// Mark the calling thread as the UI (GLib main-context) thread. In debug
    /// builds, every later blocking property read issued from this thread is
    /// counted and hard-logged with a backtrace — the Rust twin of the Windows
    /// DEBUG render-thread guard (see `guard` for why it logs instead of
    /// aborting). No-op in release builds.
    pub fn mark_ui_thread(&self) {
        #[cfg(debug_assertions)]
        self.blocking_read_guard.mark_ui_thread();
    }

    /// Number of blocking property reads issued from the marked UI thread.
    /// Debug builds only; exists so tests can assert the tripwire fires.
    #[cfg(debug_assertions)]
    pub fn blocking_read_violations(&self) -> usize {
        self.blocking_read_guard.violations()
    }

    /// Start the background event pump: observe the properties the shell cares
    /// about, register the wakeup callback, and spawn the thread that reads
    /// state off the UI thread. Idempotent; call once after the handle is
    /// created (and, in the shell, after `mark_ui_thread`).
    ///
    /// On Linux, `audio-device-list` / `audio-device` observation is skipped
    /// when no PipeWire daemon socket is reachable so libmpv's PipeWire hotplug
    /// teardown cannot stall the core thread in `pw_thread_loop_stop` (#1285).
    pub fn start_event_pump(&mut self) {
        if self.pump.is_none() {
            self.enable_sidecar_discovery();
            self.pump = Some(if audio_device_observation_available() {
                EventPump::start(
                    self.handle,
                    Arc::clone(&self.auto_load_external_subtitles),
                    Arc::clone(&self.software_rotation),
                    self.subtitle_layout.clone(),
                )
            } else {
                EventPump::start_without_audio_devices(
                    self.handle,
                    Arc::clone(&self.auto_load_external_subtitles),
                    Arc::clone(&self.software_rotation),
                    self.subtitle_layout.clone(),
                )
            });
        }
    }

    /// Start the event pump without observing desktop audio-device properties.
    ///
    /// Headless acceptance sessions have no desktop audio service. Asking
    /// libmpv to enumerate `audio-device-list` there can enter PipeWire setup
    /// and teardown while the first window is still being realized. Normal
    /// player sessions use [`Mpv::start_event_pump`] and keep device discovery.
    pub fn start_event_pump_without_audio_devices(&mut self) {
        if self.pump.is_none() {
            self.enable_sidecar_discovery();
            self.pump = Some(EventPump::start_without_audio_devices(
                self.handle,
                Arc::clone(&self.auto_load_external_subtitles),
                Arc::clone(&self.software_rotation),
                self.subtitle_layout.clone(),
            ));
        }
    }

    fn enable_sidecar_discovery(&mut self) {
        let registered = crate::sidecar_subtitles::register(
            self.handle,
            self.discover_subtitles,
            self.discover_audio,
            self.prepare_subtitle_layout && self.offers_subtitle_text_direction(),
        );
        self.discover_subtitles &= registered;
        if self.discover_subtitles
            && let Err(error) = self.set_string_property("options/sub-auto", "no")
        {
            eprintln!("[okp-mpv] could not switch subtitle discovery: {error}");
        }
    }

    fn reader(&self) -> RawReader {
        RawReader::new(self.handle)
    }

    /// Read the live playback scalars synchronously. This is a blocking mpv
    /// call and trips the debug guard on the marked UI thread — the shell reads
    /// from [`Mpv::observed_playback_state`] instead. Kept as the guarded read
    /// the tripwire test exercises and the regression backstop for new callers.
    pub fn playback_state(&self) -> Result<PlaybackState, MpvError> {
        #[cfg(debug_assertions)]
        self.blocking_read_guard.check_blocking_read("time-pos");
        self.reader().playback_state()
    }

    /// Latest playback scalars observed by the pump. A plain in-memory read; no
    /// mpv call, safe from the UI thread.
    pub fn observed_playback_state(&self) -> PlaybackState {
        self.pump
            .as_ref()
            .map(EventPump::playback_state)
            .map(|playback| self.shown(playback))
            .unwrap_or_default()
    }

    /// Where the engine itself is, also while [`Self::start_again`] shows the start.
    pub fn observed_engine_position(&self) -> Option<f64> {
        self.pump.as_ref()?.engine_position()
    }

    /// Where the open file, or the one that has just ended, was last played or put by a seek that
    /// arrived.
    pub fn last_place(&self) -> Option<f64> {
        self.pump.as_ref()?.place()
    }

    /// Where the open file was played before a seek that its server does not answer: that is its place
    /// still, whatever the clock shows. `None` when the clock is right or will be in a moment, see
    /// [`SeekUnderWay::is_place_on_leaving`], and before anything has played: the clock is then where the
    /// file opens.
    pub fn place_before_seek(&self) -> Option<f64> {
        let seek = self.observed_playback_diagnostics().arriving();
        let gone = seek.is_some_and(|seek| !seek.is_place_on_leaving(Instant::now()));
        let starts_again = self.back_to_start.load(Ordering::Acquire);
        place_before_seek(gone, starts_again, self.last_place())
    }

    /// How the file that ended last did it, when it is a web address that libmpv read by itself: see
    /// [`okp_core::web_stream`].
    pub fn web_end(&self) -> okp_core::web_stream::WebEnd {
        self.pump
            .as_ref()
            .map(EventPump::web_end)
            .unwrap_or_default()
    }

    fn shown(&self, mut playback: PlaybackState) -> PlaybackState {
        if self.back_to_start.load(Ordering::Acquire) {
            playback.time_pos = playback.time_pos.map(|_| 0.0);
        }
        playback
    }

    /// Keep the file open at its end, which [`Self::observed_end`] tells, or let it end.
    /// One that stands at its end then ends at once.
    pub fn hold_at_end(&self, hold: bool) -> Result<(), MpvError> {
        self.end_wanted.store(hold, Ordering::Release);
        self.tell_end(false)
    }

    /// Tell the engine of [`Self::hold_at_end`], if that is news. It is never in force over a load that
    /// holds by itself: libmpv would come back to it after that file, and hold every one that follows.
    /// `sync`: a load that does not queue comes next, and would overtake what does.
    fn tell_end(&self, sync: bool) -> Result<(), MpvError> {
        let Some([open, pause]) = &self.usual_end else {
            return Ok(());
        };
        let hold =
            self.end_wanted.load(Ordering::Acquire) && !self.end_loaded.load(Ordering::Acquire);
        if self.end_told.swap(hold, Ordering::AcqRel) == hold {
            return Ok(());
        }
        if let Some(pump) = &self.pump {
            pump.repeats(hold);
        }
        // The engine must never hold the end with a pause of its own in between.
        let options = if hold {
            [("keep-open-pause", "no"), ("keep-open", "always")]
        } else {
            [
                ("keep-open", open.as_str()),
                ("keep-open-pause", pause.as_str()),
            ]
        };
        for (name, value) in options {
            if sync {
                self.set_string_property(name, value)?;
            } else {
                self.command_async(&["set", name, value])?;
            }
        }
        Ok(())
    }

    /// The next load has these options.
    fn loads_with(&self, options: &[(&str, String)], sync: bool) -> Result<(), MpvError> {
        let holds = options
            .iter()
            .any(|(name, _)| *name == crate::pump::KEEP_OPEN);
        if let Some(pump) = &self.pump {
            pump.holds(holds);
        }
        self.end_loaded.store(holds, Ordering::Release);
        self.tell_end(sync)
    }

    /// Options of a load of `url`, a web address that libmpv is to read by itself: it is held at its end
    /// for one look at it, see [`okp_core::web_stream`]. None for a viewer who keeps files open.
    pub fn held_end(&self, url: &str) -> Vec<(&'static str, String)> {
        let usual = self
            .usual_end
            .as_ref()
            .is_some_and(|[open, _]| open == "no");
        if !usual || self.pump.is_none() || !okp_core::web_stream::is_web_address(url) {
            return Vec::new();
        }
        // The engine must not pause there: nobody has asked for that.
        vec![
            (crate::pump::KEEP_OPEN, crate::pump::HOLDS.to_owned()),
            ("keep-open-pause", "no".to_owned()),
        ]
    }

    /// Since when the file stands still at its end. None while it plays, and without a file.
    pub fn observed_end(&self) -> Option<Instant> {
        self.pump.as_ref().and_then(EventPump::end)
    }

    /// Whether the engine has put out a picture of `entry`, the number that a load was given. Until
    /// then it may still have the last one of the file before. None: of whatever it plays.
    pub fn shows_picture_since(&self, entry: Option<i64>) -> bool {
        self.pump
            .as_ref()
            .is_some_and(|pump| pump.shows_picture_since(entry))
    }

    /// Go from the end that is held to the start. The start is what is reported until
    /// [`Self::started_again`].
    pub fn start_again(&self) -> Result<(), MpvError> {
        self.back_to_start.store(true, Ordering::Release);
        if let Some(pump) = &self.pump {
            pump.starts_over();
        }
        self.seek_absolute(0.0)
            .inspect_err(|_| self.started_again())
    }

    /// The engine is where it says it is again.
    pub fn started_again(&self) {
        self.back_to_start.store(false, Ordering::Release);
    }

    pub fn observed_avsync(&self) -> Option<f64> {
        self.pump.as_ref().and_then(EventPump::avsync)
    }

    pub fn observed_playback_diagnostics(&self) -> PlaybackDiagnostics {
        self.pump
            .as_ref()
            .map(EventPump::playback_diagnostics)
            .unwrap_or_default()
    }

    /// [`Self::observed_playback_state`] and [`Self::observed_playback_diagnostics`] of the
    /// same pump pass.
    pub fn observed_playback_with_diagnostics(&self) -> (PlaybackState, PlaybackDiagnostics) {
        self.pump
            .as_ref()
            .map(EventPump::playback_with_diagnostics)
            .map(|(playback, diagnostics)| (self.shown(playback), diagnostics))
            .unwrap_or_default()
    }

    pub fn take_wayland_presentation_feedback(&self) -> Vec<WaylandPresentationFeedback> {
        self.pump
            .as_ref()
            .map(EventPump::take_wayland_presentation_feedback)
            .unwrap_or_default()
    }

    pub fn observed_ab_loop_state(&self) -> AbLoopState {
        self.pump
            .as_ref()
            .map(EventPump::ab_loop_state)
            .unwrap_or_default()
    }

    /// The endpoints the pump last reported and how many of this client's A-B loop
    /// writes they include. Compare with [`Self::ab_loop_writes`].
    pub fn observed_ab_loop_with_writes(&self) -> (AbLoopState, u64) {
        self.pump
            .as_ref()
            .map(EventPump::ab_loop_with_writes)
            .unwrap_or_default()
    }

    /// How many A-B loop writes this client has finished. A pump report that
    /// includes fewer of them was read before the latest one.
    pub fn ab_loop_writes(&self) -> u64 {
        self.pump
            .as_ref()
            .map(EventPump::ab_loop_writes)
            .unwrap_or_default()
    }

    fn note_ab_loop_write(&self) {
        if let Some(pump) = &self.pump {
            pump.note_ab_loop_write();
        }
    }

    /// The first subtitle that is on and the subtitle delay, asked of the engine itself: what the
    /// event pump has observed is from before a command that has just returned. None when the
    /// engine is busy: a window that hangs is worse than an answer that is a poll late.
    pub fn subtitle_and_delay_now(&self) -> Option<(Option<i64>, f64)> {
        let ([first, _], delay) = self.subtitles_and_delay_now()?;
        Some((first, delay))
    }

    /// The same with the second subtitle.
    pub fn subtitles_and_delay_now(&self) -> Option<([Option<i64>; 2], f64)> {
        let asks = |reader: &RawReader| {
            let subtitle = |slot| Some(reader.get_i64(slot).ok()?.filter(|id| *id > 0));
            let subtitles = [subtitle("sid")?, subtitle("secondary-sid")?];
            Some((subtitles, reader.subtitle_delay().ok()?))
        };
        self.pump.as_ref()?.ask(self.answer_patience, asks)?
    }

    /// Wait so long for an answer of the engine. For tests: a machine that is busy with others
    /// says nothing about the player.
    pub fn wait_for_answers(&mut self, patience: Duration) {
        self.answer_patience = patience;
    }

    pub fn observed_subtitle_delay(&self) -> f64 {
        self.pump
            .as_ref()
            .map(EventPump::subtitle_delay)
            .unwrap_or(0.0)
    }

    pub fn observed_audio_delay(&self) -> f64 {
        self.pump
            .as_ref()
            .map(EventPump::audio_delay)
            .unwrap_or(0.0)
    }

    pub fn observed_subtitle_scale(&self) -> f64 {
        self.pump
            .as_ref()
            .map(EventPump::subtitle_scale)
            .unwrap_or(1.0)
    }

    pub fn observed_speed(&self) -> f64 {
        self.pump.as_ref().map(EventPump::speed).unwrap_or(1.0)
    }

    pub fn observed_secondary_subtitle_id(&self) -> Option<i64> {
        self.pump
            .as_ref()
            .and_then(EventPump::secondary_subtitle_id)
    }

    /// Scale the picture the cheap way while a heavy video such as 4K60 is open,
    /// and as usual again for the next one (#1706). Reads only what the event pump
    /// has observed, so it may run on every poll of the UI thread. Returns the new
    /// state when it changed.
    pub fn follow_video_load(&self) -> Option<bool> {
        let dimensions = self.observed_video_dimensions()?;
        let frames = self.observed_playback_state().container_fps?;
        let light = okp_core::render_load::needs_light_scaling(
            dimensions.width.into(),
            dimensions.height.into(),
            frames,
        );
        self.set_light_scaling(light).then_some(light)
    }

    fn set_light_scaling(&self, light: bool) -> bool {
        if self.usual_scaling.is_empty()
            || self.light_scaling.swap(light, Ordering::AcqRel) == light
        {
            return false;
        }
        for (name, usual) in &self.usual_scaling {
            let cheap = okp_core::render_load::LIGHT_SCALING
                .iter()
                .find(|(option, _)| option == name)
                .map(|(_, value)| *value);
            let value = if light { cheap.unwrap_or(usual) } else { usual };
            if let Err(error) = self.command_async(&["set", name, value]) {
                eprintln!("Could not set {name}={value}: {error}");
            }
        }
        true
    }

    pub fn observed_video_dimensions(&self) -> Option<VideoDimensions> {
        self.pump.as_ref().and_then(EventPump::video_dimensions)
    }

    pub fn observed_audio_metadata(&self) -> Option<AudioMetadata> {
        self.pump.as_ref().and_then(EventPump::audio_metadata)
    }

    pub fn observed_chapters(&self) -> Vec<Chapter> {
        self.pump
            .as_ref()
            .map(EventPump::chapters)
            .unwrap_or_default()
    }

    /// Replace the chapter list of the loaded media without reopening it.
    pub fn set_chapters(&self, chapters: &[(f64, Option<&str>)]) -> Result<(), MpvError> {
        let titles: Vec<_> = chapters
            .iter()
            .map(|(_, title)| CString::new(title.unwrap_or_default()))
            .collect::<Result<_, _>>()?;
        let mut entries: Vec<_> = chapters
            .iter()
            .zip(&titles)
            .map(|((seconds, _), title)| {
                [
                    ffi::mpv_node {
                        value: ffi::mpv_node_value { double_: *seconds },
                        format: ffi::MPV_FORMAT_DOUBLE,
                    },
                    ffi::mpv_node {
                        value: ffi::mpv_node_value {
                            string: title.as_ptr().cast_mut(),
                        },
                        format: ffi::MPV_FORMAT_STRING,
                    },
                ]
            })
            .collect();
        let mut keys = [c"time".as_ptr().cast_mut(), c"title".as_ptr().cast_mut()];
        let mut maps: Vec<_> = entries
            .iter_mut()
            .map(|entry| ffi::mpv_node_list {
                num: entry.len() as c_int,
                values: entry.as_mut_ptr(),
                keys: keys.as_mut_ptr(),
            })
            .collect();
        let mut values: Vec<_> = maps
            .iter_mut()
            .map(|map| ffi::mpv_node {
                value: ffi::mpv_node_value { list: map },
                format: ffi::MPV_FORMAT_NODE_MAP,
            })
            .collect();
        let mut list = ffi::mpv_node_list {
            num: values.len() as c_int,
            values: values.as_mut_ptr(),
            keys: ptr::null_mut(),
        };
        let mut node = ffi::mpv_node {
            value: ffi::mpv_node_value { list: &mut list },
            format: ffi::MPV_FORMAT_NODE_ARRAY,
        };
        // SAFETY: all node lists and strings live through the synchronous call.
        check(unsafe {
            ffi::mpv_set_property(
                self.handle.as_ptr(),
                c"chapter-list".as_ptr(),
                ffi::MPV_FORMAT_NODE,
                (&mut node as *mut ffi::mpv_node).cast(),
            )
        })
    }

    pub fn observed_tracks(&self) -> Vec<Track> {
        self.pump
            .as_ref()
            .map(EventPump::tracks)
            .unwrap_or_default()
    }

    pub fn observed_tracks_and_secondary_subtitle(&self) -> (Vec<Track>, Option<i64>) {
        self.pump
            .as_ref()
            .map(EventPump::tracks_and_secondary_subtitle)
            .unwrap_or_default()
    }

    pub fn observed_audio_devices(&self) -> Vec<AudioDevice> {
        self.pump
            .as_ref()
            .map(EventPump::audio_devices)
            .unwrap_or_default()
    }

    pub fn observed_audio_output(&self) -> AudioOutput {
        self.pump
            .as_ref()
            .map(EventPump::audio_output)
            .unwrap_or_default()
    }

    pub fn observed_media_info(&self) -> Option<MediaInfo> {
        self.pump.as_ref().and_then(EventPump::media_info)
    }

    /// Cached inspection data bound to the libmpv load that produced it.
    /// Ask the pump for another statistics sample without blocking this caller.
    pub fn inspect_media_info(&self) -> Option<(i64, MediaInfo)> {
        self.pump.as_ref().and_then(EventPump::inspect_media_info)
    }

    /// The last sample, without asking for another.
    pub fn inspected_media_info(&self) -> Option<(i64, MediaInfo)> {
        self.pump.as_ref().and_then(EventPump::inspected_media_info)
    }

    /// Whether the sample that [`Self::inspect_media_info`] asked for is still being taken.
    pub fn is_inspecting(&self) -> bool {
        self.pump.as_ref().is_some_and(EventPump::is_inspecting)
    }

    /// Drain the lifecycle events (`FileLoaded`/`EndFile`/`Shutdown`) the pump
    /// has queued since the last call, oldest first.
    pub fn take_lifecycle_events(&self) -> Vec<MpvEvent> {
        self.pump
            .as_ref()
            .map(EventPump::take_lifecycle_events)
            .unwrap_or_default()
    }

    /// [`Self::take_lifecycle_events`] with the playlist entry of each event.
    /// Both drain the same queue, so an owner uses one or the other.
    pub fn take_lifecycle_events_with_entries(&self) -> Vec<EntryEvent> {
        self.pump
            .as_ref()
            .map(EventPump::take_lifecycle_events_with_entries)
            .unwrap_or_default()
    }

    /// Register a callback the event pump invokes on its own thread after every
    /// pass that refreshed the observed state, once that pass's lifecycle events
    /// are queued. It lets an owner react to engine changes instead of polling
    /// the `observed_*` reads; the callback must be cheap and must not block, as
    /// the pump waits for it. `None` removes it. Without a started pump (see
    /// [`Self::start_event_pump`]) there is nothing to observe and the call is
    /// ignored.
    pub fn set_observation_listener(&self, listener: Option<Arc<dyn Fn() + Send + Sync>>) {
        if let Some(pump) = self.pump.as_ref() {
            pump.set_observation_listener(listener);
        }
    }

    /// The song that was open is not shown any more: its tags are not those of what comes next.
    pub fn forget_audio_metadata(&self) {
        if let Some(pump) = self.pump.as_ref() {
            pump.forget_audio_metadata();
        }
    }

    /// Tell the pump which local path backs the current media so `media-info`
    /// reports the same title/path the shell used to pass synchronously.
    pub fn set_media_source(&self, source: Option<PathBuf>) {
        if let Some(pump) = self.pump.as_ref() {
            pump.set_media_source(source);
        }
    }

    /// Create the OpenGL render context, optionally enabling Wayland native
    /// display interop for direct hardware decoding.
    ///
    /// When supplied, the display resource is retained until
    /// [`Self::destroy_render_context`] frees the libmpv render context.
    pub fn create_render_context(
        &mut self,
        native_wayland_display: Option<NativeWaylandDisplay>,
        advanced_control: bool,
    ) -> Result<(), MpvError> {
        if self.render_context.is_some() {
            return Ok(());
        }

        self.render_context = create_opengl_render_context(
            self.handle,
            native_wayland_display
                .as_ref()
                .map(NativeWaylandDisplay::pointer),
            advanced_control,
        )?;
        if self.render_context.is_some() {
            self.render_context_native_wayland_display = native_wayland_display;
        }

        Ok(())
    }

    /// Create an OpenGL render context owned by the caller rather than by this
    /// handle, so an owner that shares the engine between threads behind `&Mpv`
    /// can still render. The caller's OpenGL context must be current. libmpv
    /// allows one render context per engine: this fails while the one from
    /// [`Self::create_render_context`] exists, and vice versa.
    ///
    /// The context is created with libmpv's advanced control, and `on_update` is
    /// installed before this returns (see [`RenderUpdate`]). Advanced control
    /// binds the render thread: it must never wait for a thread that is calling
    /// other libmpv functions, and it must call [`OpenGlRenderer::update`]
    /// promptly whenever `on_update` fires.
    ///
    /// # Safety
    /// The renderer must be dropped before this `Mpv`, with the OpenGL context it
    /// was created under current.
    pub unsafe fn create_opengl_renderer(
        &self,
        on_update: RenderUpdate,
    ) -> Result<OpenGlRenderer, MpvError> {
        OpenGlRenderer::create(self.handle, ClientRenderApi::OpenGl, on_update)
    }

    /// Create libmpv's CPU-only render context. This is the no-device fallback
    /// used when the Linux renderer policy selects playback without a DRI device.
    pub fn create_software_render_context(&mut self) -> Result<(), MpvError> {
        if self.render_context.is_some() {
            return Ok(());
        }

        let mut params = software_render_context_parameters();
        let mut context = ptr::null_mut();
        check(unsafe {
            ffi::mpv_render_context_create(&mut context, self.handle.as_ptr(), params.as_mut_ptr())
        })?;
        self.render_context = NonNull::new(context);
        self.render_context
            .map(|_| ())
            .ok_or(MpvError::MissingRenderContext)
    }

    /// Create the software render context for live playback, with the picture turned
    /// upright in the filter chain. libmpv's software renderer cannot rotate and aborts on
    /// a rotated source, so this session never hands it one (see `upright`). The headless
    /// poster decoder keeps [`Mpv::create_software_render_context`] and turns its frames
    /// itself.
    pub fn create_software_playback_render_context(&mut self) -> Result<(), MpvError> {
        self.software_rotation.enable(&self.reader())?;
        self.create_software_render_context()
    }

    pub fn render_update_handle(&self) -> Result<RenderUpdateHandle, MpvError> {
        Ok(RenderUpdateHandle {
            context: self.render_context.ok_or(MpvError::MissingRenderContext)?,
        })
    }

    /// Install libmpv's render update callback.
    ///
    /// # Safety
    ///
    /// `callback_ctx` must remain valid until this method is called with `None`
    /// or the render context is destroyed. The callback must only wake the
    /// application's render thread; it must not call libmpv directly.
    pub unsafe fn set_render_update_callback(
        &mut self,
        callback: Option<unsafe extern "C" fn(*mut c_void)>,
        callback_ctx: *mut c_void,
    ) -> Result<(), MpvError> {
        let context = self
            .render_context
            .ok_or(MpvError::MissingRenderContext)?
            .as_ptr();
        unsafe {
            ffi::mpv_render_context_set_update_callback(context, callback, callback_ctx);
        }
        Ok(())
    }

    /// Say what the next film gets of its subtitles once it has loaded, to be called before that
    /// load. Their layout is there then before libmpv turns the first of them on (#1809). It is
    /// about that load only, and a load of which nothing is said has nothing of an earlier one.
    pub fn expect_subtitles(&self, given: Option<crate::AskGiven>) {
        self.subtitle_layout.expect(given);
    }

    pub fn load_file(&self, path: &Path) -> Result<(), MpvError> {
        self.load_file_entry(path).map(|_| ())
    }

    /// Queue a local file and return its entry id lower bound, as in
    /// [`Self::load_file_async`].
    pub fn load_file_entry(&self, path: &Path) -> Result<Option<i64>, MpvError> {
        self.load_file_async(path)
    }

    /// Queue a local `loadfile` without waiting for libmpv's core thread.
    /// Used on the UI thread during startup and interactive opens so a busy
    /// core cannot block the GTK main loop or delay MPRIS status updates (#1162).
    ///
    /// Returns the lowest playlist entry id the queued entry can receive (libmpv
    /// allocates ids in increasing order), so [`EntryEvent::playlist_entry_id`]
    /// values below it belong to superseded sources (#769). `None` without an
    /// event pump.
    pub fn load_file_async(&self, path: &Path) -> Result<Option<i64>, MpvError> {
        self.reserve_and_queue_load(path, |args| {
            check(unsafe { ffi::mpv_command_async(self.handle.as_ptr(), 0, args.as_ptr()) })
        })
    }

    /// Reserve an entry id for `path`, then let `queue` hand its `loadfile` to
    /// libmpv. In that order: libmpv may start the entry before `queue` returns,
    /// and an id reserved after that would make the entry's own events look
    /// superseded. A load that could not be queued reserves nothing.
    fn reserve_and_queue_load(
        &self,
        path: &Path,
        queue: impl FnOnce(&[*const c_char]) -> Result<(), MpvError>,
    ) -> Result<Option<i64>, MpvError> {
        if let Some(pump) = self.pump.as_ref() {
            pump.begin_media_load(Some(path));
        }
        self.subtitle_layout.loads(&path.to_string_lossy());
        let command = CString::new("loadfile")?;
        let path = path_to_cstring(path)?;
        let args = [command.as_ptr(), path.as_ptr(), ptr::null()];

        self.reserve_entry_and_submit(|| queue(&args))
    }

    // Every interactive load uses the same libmpv async queue. A synchronous
    // loadfile can overtake an earlier queued command on a busy core (#1669).
    fn reserve_entry_and_submit(
        &self,
        submit: impl FnOnce() -> Result<(), MpvError>,
    ) -> Result<Option<i64>, MpvError> {
        let _loads = self.pump.as_ref().map(EventPump::loads);
        let reserved = self.pump.as_ref().map(EventPump::next_entry);
        submit()?;
        if let (Some(pump), Some(id)) = (self.pump.as_ref(), reserved) {
            pump.note_entry(id);
        }
        Ok(reserved)
    }

    pub fn load_url(&self, url: &str) -> Result<(), MpvError> {
        self.load_url_with_ytdl_format(url, None)
    }

    /// Load a URL with an optional file-local yt-dlp selector. mpv restores file-local
    /// options after the source ends, so a site-specific selection cannot leak into the
    /// next URL loaded by this engine.
    pub fn load_url_with_ytdl_format(
        &self,
        url: &str,
        ytdl_format: Option<&str>,
    ) -> Result<(), MpvError> {
        if let Some(pump) = self.pump.as_ref() {
            pump.begin_media_load(None);
        }
        self.subtitle_layout.loads(url);

        let args = load_url_command_args(url, ytdl_format, self.loadfile_has_index);
        let args = args.iter().map(String::as_str).collect::<Vec<_>>();
        self.reserve_entry_and_submit(|| self.command_async(&args))
            .map(|_| ())
    }

    fn prepare_jellyfin_load(&self, target: &str) {
        if self.pump.is_some() && okp_core::jellyfin::is_saved_playlist_stream(target) {
            self.jellyfin_load_hook
                .get_or_init(|| jellyfin::register_load_hook(self.handle));
        }
    }

    /// Replace the current media with `target` (a local path or a URL), with
    /// file-local `options`: libmpv applies them to this entry only and restores
    /// them when it ends, so a start position cannot leak into the next load.
    /// Returns the same reserved entry id lower bound as [`Self::load_file_async`].
    pub fn load_with_file_options(
        &self,
        target: &str,
        options: &[(&str, String)],
    ) -> Result<Option<i64>, MpvError> {
        if let Some(pump) = self.pump.as_ref() {
            pump.begin_media_load(None);
        }
        self.prepare_jellyfin_load(target);
        self.subtitle_layout.loads(target);
        self.loads_with(options, false)?;
        let args = load_command_args(target, options, self.loadfile_has_index);
        let args = args.iter().map(String::as_str).collect::<Vec<_>>();
        self.reserve_entry_and_submit(|| self.command_async(&args))
    }

    /// For dedicated synchronous engines only (session and poster decoding).
    /// These callers need the actual command result and never queue interactive loads.
    pub fn load_with_file_options_sync(
        &self,
        target: &str,
        options: &[(&str, String)],
    ) -> Result<Option<i64>, MpvError> {
        if let Some(pump) = self.pump.as_ref() {
            pump.begin_media_load(None);
        }
        self.prepare_jellyfin_load(target);
        self.subtitle_layout.loads(target);
        self.loads_with(options, true)?;
        let args = load_command_args(target, options, self.loadfile_has_index);
        let args = args.iter().map(String::as_str).collect::<Vec<_>>();
        let (_c_args, ptrs) = command_args(&args)?;
        let _loads = self.pump.as_ref().map(EventPump::loads);

        let mut result = ffi::mpv_node {
            value: ffi::mpv_node_value { int64: 0 },
            format: ffi::MPV_FORMAT_NONE,
        };
        check(unsafe { ffi::mpv_command_ret(self.handle.as_ptr(), ptrs.as_ptr(), &mut result) })?;
        // libmpv filled `result` because the command succeeded; it is freed
        // only in that case.
        let entry = unsafe { node_map_int64(&result, "playlist_entry_id") };
        unsafe { ffi::mpv_free_node_contents(&mut result) };
        let entry = entry.filter(|id| *id > 0).or_else(|| {
            self.reader()
                .get_i64("playlist/0/id")
                .ok()
                .flatten()
                .filter(|id| *id > 0)
        });
        if let (Some(pump), Some(id)) = (self.pump.as_ref(), entry) {
            pump.note_entry(id);
        }
        Ok(entry)
    }

    pub fn add_subtitle_file(&self, path: &Path) -> Result<(), MpvError> {
        check(crate::subtitle_charset::add(&self.reader(), path)?)
    }

    /// Add without selecting. The pump owns this request until libmpv replies,
    /// even if the caller has already discarded the old file's UI state.
    pub fn import_subtitle_async(
        &self,
        path: &str,
        title: &str,
        language: &str,
        request_id: u64,
    ) -> Result<(), MpvError> {
        self.import_subtitle_while(path, title, language, request_id, None)
    }

    /// As with an owned import, but also discard a late subtitle if the shell closes its scope.
    pub fn import_subtitle_while(
        &self,
        path: &str,
        title: &str,
        language: &str,
        request_id: u64,
        cancelled: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<(), MpvError> {
        let Some(pump) = &self.pump else {
            return self.command_async_with_userdata(
                &["sub-add", path, "auto", title, language],
                request_id,
            );
        };
        // sub-add does not return a track ID. Give the new track an identity
        // independent of its filename, which can be in use by both films.
        let label = if title.is_empty() {
            path.rsplit('/').next().unwrap_or(path)
        } else {
            title
        };
        let tagged = format!("{label}{IMPORT_TAG}{request_id}");
        let prepare = pump.prepare_subtitle(request_id, path, tagged, language, cancelled);
        std::thread::Builder::new()
            .name("okp-subtitle-read".into())
            .spawn(prepare)
            .map_err(|_| MpvError::LibMpv(ffi::MPV_ERROR_LOADING_FAILED))?;
        Ok(())
    }

    /// Add a file again that the viewer had added before the same media was loaded once more, and
    /// tell its track. What is selected stays. None when the file does not open.
    pub fn give_back_subtitle_file(&self, path: &Path) -> Result<Option<i64>, MpvError> {
        crate::subtitle_charset::give_back(&self.reader(), path)
    }

    /// Like [`Self::add_subtitle_file`], without waiting for the file: the reply to `request_id`
    /// tells how it went.
    pub fn add_subtitle_file_async(&self, path: &str, request_id: u64) -> Result<(), MpvError> {
        let path = Path::new(path);
        let (title, language) = crate::subtitle_charset::names(&self.reader(), path);
        self.add_named_subtitle_path_async(path, &title, &language, request_id)
    }

    /// Submit a subtitle import with labels the shell already knows, without querying the engine.
    pub fn add_named_subtitle_path_async(
        &self,
        path: &Path,
        title: &str,
        language: &str,
        request_id: u64,
    ) -> Result<(), MpvError> {
        let file = path_to_cstring(path)?;
        let (title, language) = (CString::new(title)?, CString::new(language)?);
        let mut args = [
            c"sub-add".as_ptr(),
            file.as_ptr(),
            c"cached".as_ptr(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
        ];
        if !title.is_empty() {
            args[3] = title.as_ptr();
            args[4] = language.as_ptr();
        }
        if let Some(pump) = &self.pump {
            pump.note_subtitle(request_id, path.to_owned());
        }
        check(unsafe { ffi::mpv_command_async(self.handle.as_ptr(), request_id, args.as_ptr()) })
    }

    /// Add a subtitle file of the server that the film is from. Unlike a file the viewer adds, it
    /// neither turns subtitles on nor replaces the one that is on.
    /// `title`: of [`okp_core::jellyfin::server_subtitle_title`].
    pub fn add_server_subtitle(
        &self,
        path: &str,
        title: &str,
        language: &str,
    ) -> Result<(), MpvError> {
        self.command_async_with_userdata(&["sub-add", path, "auto", title, language], 0)
    }

    /// Change the hardware decoder of a running engine.
    ///
    /// This goes through the property interface, not `mpv_set_option_string`:
    /// libmpv only honours option writes before `mpv_initialize`, so an option
    /// write here would be silently ignored and the engine would keep decoding
    /// the way it already was. The Settings toggle and the copy-back demotion
    /// in the shell both depend on this taking effect mid-session (issue #675).
    pub fn set_hwdec(&self, value: &str) -> Result<(), MpvError> {
        self.set_string_property("hwdec", value)
    }

    pub fn apply_options(&self, options: &[(String, String)]) -> Result<(), MpvError> {
        for (name, value) in options {
            self.set_option(name, value)?;
        }

        Ok(())
    }

    pub fn cycle_pause(&self) -> Result<(), MpvError> {
        self.command_async(&["cycle", "pause"])
    }

    pub fn set_paused(&self, paused: bool) -> Result<(), MpvError> {
        self.command_async(&["set", "pause", if paused { "yes" } else { "no" }])
    }

    /// Set pause in load order and return the prior engine flag.
    pub fn replace_paused_sync(&self, paused: bool) -> Result<bool, MpvError> {
        let previous = self.reader().get_flag("pause")?.unwrap_or(false);
        self.command(&["set", "pause", if paused { "yes" } else { "no" }])?;
        Ok(previous)
    }

    pub fn stop(&self) -> Result<(), MpvError> {
        self.forget_audio_metadata();
        self.command_async(&["stop"])
    }

    /// Synchronously stop playback so a subsequent synchronous `loadfile`
    /// cannot race an earlier queued async `stop`.
    pub fn stop_sync(&self) -> Result<(), MpvError> {
        self.forget_audio_metadata();
        self.command(&["stop"])
    }

    pub fn seek_absolute(&self, seconds: f64) -> Result<(), MpvError> {
        let seconds = seconds.max(0.0).to_string();
        self.command_async(&["seek", &seconds, "absolute+exact"])
    }

    pub fn seek_relative(&self, seconds: f64) -> Result<(), MpvError> {
        self.command_async(&["seek", &seconds.to_string(), "relative+exact"])
    }

    pub fn frame_step(&self) -> Result<(), MpvError> {
        self.command_async(&["frame-step"])
    }

    pub fn frame_step_async_with_userdata(&self, request_id: u64) -> Result<(), MpvError> {
        self.command_async_with_userdata(&["frame-step"], request_id)
    }

    pub fn frame_back_step(&self) -> Result<(), MpvError> {
        self.command_async(&["frame-back-step"])
    }

    pub fn frame_back_step_async_with_userdata(&self, request_id: u64) -> Result<(), MpvError> {
        self.command_async_with_userdata(&["frame-back-step"], request_id)
    }

    pub fn seek_previous_subtitle_cue(&self) -> Result<(), MpvError> {
        self.command_async(&["sub-seek", "-1"])
    }

    pub fn seek_next_subtitle_cue(&self) -> Result<(), MpvError> {
        self.command_async(&["sub-seek", "1"])
    }

    pub fn seek_subtitle_cue_async_with_userdata(
        &self,
        step: i32,
        userdata: u64,
    ) -> Result<(), MpvError> {
        let direction = if step < 0 { "-1" } else { "1" };
        self.command_async_with_userdata(&["sub-seek", direction], userdata)
    }

    pub fn ab_loop_state(&self) -> Result<AbLoopState, MpvError> {
        RawReader::new(self.handle).ab_loop_state()
    }

    pub fn toggle_ab_loop(&self) -> Result<(), MpvError> {
        self.command(&["ab-loop"])?;
        self.note_ab_loop_write();
        Ok(())
    }

    pub fn set_ab_loop_points(&self, a: f64, b: f64) -> Result<(), MpvError> {
        self.set_ab_loop(a, b)
    }

    /// Install explicit rehearsal boundaries in seconds. A missing B endpoint
    /// must not leave a stray A marker behind if this engine rejects the pair.
    pub fn set_ab_loop(&self, start: f64, end: f64) -> Result<(), MpvError> {
        self.set_string_property("ab-loop-a", &format!("{start:.6}"))?;
        if let Err(error) = self.set_string_property("ab-loop-b", &format!("{end:.6}")) {
            let _ = self.clear_ab_loop();
            return Err(error);
        }
        self.note_ab_loop_write();
        Ok(())
    }

    /// Put back the points that a file had before it was loaded once more.
    pub fn restore_ab_loop(&self, points: AbLoopState) -> Result<(), MpvError> {
        for (name, point) in [("ab-loop-a", points.a), ("ab-loop-b", points.b)] {
            let point = point.map_or_else(|| "no".to_owned(), |at| format!("{at:.6}"));
            self.set_string_property(name, &point)?;
        }
        self.note_ab_loop_write();
        Ok(())
    }

    /// From the next file on, `options` start anew with each file. Those that the viewer's
    /// mpv.conf names stay.
    pub fn reset_with_each_file(&self, options: &str) -> Result<(), MpvError> {
        let named = RawReader::new(self.handle)
            .get_string("reset-on-next-file")?
            .unwrap_or_default();
        let all: Vec<_> = named
            .split(',')
            .chain(options.split(','))
            .filter(|name| !name.is_empty())
            .collect();
        self.command(&["set", "reset-on-next-file", &all.join(",")])
    }

    pub fn clear_ab_loop(&self) -> Result<(), MpvError> {
        self.set_string_property("ab-loop-a", "no")?;
        self.set_string_property("ab-loop-b", "no")?;
        self.note_ab_loop_write();
        Ok(())
    }

    pub fn screenshot_to_file_async(
        &self,
        path: &Path,
        include_subtitles: bool,
    ) -> Result<u64, MpvError> {
        let request_id = self.next_request_id.fetch_add(1, Ordering::Relaxed);
        self.screenshot_to_file_async_with_userdata(path, include_subtitles, request_id)?;
        Ok(request_id)
    }

    pub fn screenshot_to_file_async_with_userdata(
        &self,
        path: &Path,
        include_subtitles: bool,
        request_id: u64,
    ) -> Result<(), MpvError> {
        let path = path.to_string_lossy();
        self.command_async_with_userdata(
            &[
                "screenshot-to-file",
                &path,
                screenshot_mode(include_subtitles),
            ],
            request_id,
        )
    }

    /// Capture the current frame in memory via libmpv's `screenshot-raw` command,
    /// returning raw `bgr0` pixels in `MpvEvent::ScreenshotRawReply` without
    /// depending on FFmpeg image encoders compiled into libmpv.
    pub fn screenshot_raw_async_with_userdata(
        &self,
        include_subtitles: bool,
        request_id: u64,
    ) -> Result<(), MpvError> {
        let cmd = CString::new("screenshot-raw")?;
        let mode = CString::new(screenshot_mode(include_subtitles))?;
        let mut values = [
            ffi::mpv_node {
                value: ffi::mpv_node_value {
                    string: cmd.as_ptr().cast_mut(),
                },
                format: ffi::MPV_FORMAT_STRING,
            },
            ffi::mpv_node {
                value: ffi::mpv_node_value {
                    string: mode.as_ptr().cast_mut(),
                },
                format: ffi::MPV_FORMAT_STRING,
            },
        ];
        let mut list = ffi::mpv_node_list {
            num: values.len() as c_int,
            values: values.as_mut_ptr(),
            keys: ptr::null_mut(),
        };
        let mut args = ffi::mpv_node {
            value: ffi::mpv_node_value {
                list: &mut list as *mut ffi::mpv_node_list,
            },
            format: ffi::MPV_FORMAT_NODE_ARRAY,
        };
        check(unsafe { ffi::mpv_command_node_async(self.handle.as_ptr(), request_id, &mut args) })
    }

    pub fn set_volume(&self, volume: f64) -> Result<(), MpvError> {
        self.set_double("volume", volume.clamp(0.0, 130.0))
    }

    pub fn set_speed(&self, speed: f64) -> Result<(), MpvError> {
        self.set_double("speed", speed.clamp(0.25, 4.0))
    }

    pub fn set_brightness(&self, value: f64) -> Result<(), MpvError> {
        self.set_double("brightness", video_adjustment(value))
    }

    pub fn set_contrast(&self, value: f64) -> Result<(), MpvError> {
        self.set_double("contrast", video_adjustment(value))
    }

    pub fn set_saturation(&self, value: f64) -> Result<(), MpvError> {
        self.set_double("saturation", video_adjustment(value))
    }

    pub fn set_gamma(&self, value: f64) -> Result<(), MpvError> {
        self.set_double("gamma", video_adjustment(value))
    }

    pub fn set_video_adjustments(
        &self,
        brightness: f64,
        contrast: f64,
        saturation: f64,
        gamma: f64,
    ) -> Result<(), MpvError> {
        self.set_brightness(brightness)?;
        self.set_contrast(contrast)?;
        self.set_saturation(saturation)?;
        self.set_gamma(gamma)
    }

    pub fn set_video_aspect_override(&self, value: &str) -> Result<(), MpvError> {
        let value = if value == "no" {
            &self.default_video_aspect
        } else {
            value
        };
        self.command(&["set", "video-aspect-override", value])
    }

    pub fn set_video_rotation(&self, degrees: i64) -> Result<(), MpvError> {
        if self.software_rotation.is_enabled() {
            return self.software_rotation.set_user(&self.reader(), degrees);
        }
        let degrees = normalized_video_rotation(degrees).to_string();
        self.command(&["set", "video-rotate", &degrees])
    }

    pub fn set_video_zoom(&self, value: f64) -> Result<(), MpvError> {
        self.set_double("video-zoom", video_zoom(value))
    }

    pub fn set_video_pan(&self, x: f64, y: f64) -> Result<(), MpvError> {
        self.set_double("video-pan-x", video_pan(x))?;
        self.set_double("video-pan-y", video_pan(y))
    }

    pub fn set_video_fill_screen(&self, enabled: bool) -> Result<(), MpvError> {
        self.set_double("panscan", if enabled { 1.0 } else { 0.0 })
    }

    pub fn set_video_deinterlace(&self, enabled: bool) -> Result<(), MpvError> {
        self.command(&["set", "deinterlace", if enabled { "yes" } else { "no" }])
    }

    pub fn apply_video_geometry(
        &self,
        geometry: okp_core::video_geometry::VideoGeometry,
    ) -> Result<(), MpvError> {
        let geometry = geometry.normalized();
        self.set_video_aspect_override(geometry.aspect.mpv_value())?;
        self.set_video_zoom(geometry.mpv_zoom())?;
        self.set_video_pan(geometry.pan_x, geometry.pan_y)?;
        self.set_video_rotation(geometry.rotation_degrees)?;
        self.set_video_fill_screen(geometry.fill_screen)?;
        self.set_video_deinterlace(geometry.deinterlace)
    }

    pub fn set_picture_adjustment(
        &self,
        adjustment: okp_core::settings_store::PictureAdjustment,
        value: f64,
    ) -> Result<(), MpvError> {
        self.set_double(adjustment.key(), video_adjustment(value))
    }

    pub fn reset_video_transform(&self) -> Result<(), MpvError> {
        self.set_video_rotation(0)?;
        self.set_video_zoom(0.0)?;
        self.set_video_pan(0.0, 0.0)?;
        self.set_video_fill_screen(false)?;
        self.set_video_deinterlace(false)?;
        self.set_video_aspect_override("no")
    }

    pub fn set_audio_normalization(&self, enabled: bool) -> Result<(), MpvError> {
        let _ = self.command(&["af", "remove", AUDIO_NORMALIZATION_FILTER_LABEL]);
        if enabled {
            self.command(&["af", "add", AUDIO_NORMALIZATION_FILTER])
        } else {
            Ok(())
        }
    }

    /// The macOS runtime may ship libavfilter with a reduced filter set.
    #[cfg(target_os = "macos")]
    pub fn supports_dynamic_audio_normalization(&self) -> bool {
        self.has_ffmpeg_filter(c"dynaudnorm")
    }

    #[cfg(target_os = "macos")]
    fn has_ffmpeg_filter(&self, name: &CStr) -> bool {
        type GetFilter = unsafe extern "C" fn(*const c_char) -> *const c_void;
        // libmpv has already loaded libavfilter. Probe its public lookup
        // without changing the playback graph.
        let address = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"avfilter_get_by_name".as_ptr()) };
        if address.is_null() {
            return false;
        }
        // avfilter_get_by_name takes a C string and returns an opaque
        // AVFilter pointer, or null when the filter is absent.
        let lookup = unsafe { std::mem::transmute::<*mut c_void, GetFilter>(address) };
        !unsafe { lookup(name.as_ptr()) }.is_null()
    }

    pub fn set_replaygain_normalization(&self, enabled: bool) -> Result<(), MpvError> {
        self.command(&["set", "replaygain", if enabled { "track" } else { "no" }])
    }

    pub fn set_downmix_surround_to_stereo(&self, enabled: bool) -> Result<(), MpvError> {
        self.command(&["set", "audio-channels", downmix_audio_channels(enabled)])
    }

    pub fn set_preferred_audio_language(&self, language: &str) -> Result<(), MpvError> {
        self.command(&["set", "alang", language])
    }

    pub fn select_subtitle(&self, id: Option<i64>) -> Result<(), MpvError> {
        let value = track_id_or_off(id);
        self.command(&["set", "sid", &value])
    }

    /// Only the libmpv of the Mac and of Linux have been looked at with this, and the viewer's
    /// mpv.conf decides.
    pub fn offers_subtitle_text_direction(&self) -> bool {
        cfg!(any(target_os = "macos", target_os = "linux")) && !self.viewer_chose_direction
    }

    /// Without the offer above nothing changes.
    pub fn set_subtitle_layout(&self, layout: SubtitleLayout) -> Result<(), MpvError> {
        if !self.offers_subtitle_text_direction() {
            return Ok(());
        }
        self.subtitle_layout
            .set(layout, |layout| self.reader().set_subtitle_layout(layout))
    }

    /// [`Self::set_subtitle_layout`] before `choosing` comes on, while there may be a subtitle in the
    /// `staying` place, which stays. An older libmpv builds that one anew without the lines that have
    /// begun. Turned off before the change and on after it, it reads them again (#1809); in a pause
    /// they are drawn when the film plays on.
    pub fn set_subtitle_layout_beside(
        &self,
        layout: SubtitleLayout,
        staying: SubtitlePlace,
        choosing: Option<i64>,
    ) -> Result<(), MpvError> {
        let later = format!("options/{FROM_THE_LEFT_OPTION}");
        let keeps_lines = matches!(self.reader().get_string(&later), Ok(Some(_)));
        if keeps_lines || !self.offers_subtitle_text_direction() {
            return self.set_subtitle_layout(layout);
        }
        self.set_subtitle_layout_and_read_again(layout, staying, choosing)
    }

    /// Whatever happens to the layout, the one that stays is asked to come back, and an error of that
    /// is returned.
    fn set_subtitle_layout_and_read_again(
        &self,
        layout: SubtitleLayout,
        staying: SubtitlePlace,
        choosing: Option<i64>,
    ) -> Result<(), MpvError> {
        let slot = match staying {
            SubtitlePlace::First => "sid",
            SubtitlePlace::Second => "secondary-sid",
        };
        // Asked now: what the pump has seen is older than a choice that was made just before.
        let on = self.reader().get_string(slot).ok().flatten();
        let on = on.and_then(|id| id.parse::<i64>().ok());
        let Some(id) = on.filter(|id| *id > 0 && Some(*id) != choosing) else {
            return self.set_subtitle_layout(layout);
        };
        if self.command(&["set", slot, "no"]).is_err() {
            return self.set_subtitle_layout(layout);
        }
        let changed = self.set_subtitle_layout(layout);
        let on = || self.command(&["set", slot, &id.to_string()]);
        on().or_else(|_| on())?;
        changed
    }

    /// What the engine has now. It sets the layout itself when a film loads.
    pub fn subtitle_layout(&self) -> SubtitleLayout {
        self.subtitle_layout.now()
    }

    pub fn select_secondary_subtitle(&self, id: Option<i64>) -> Result<(), MpvError> {
        let value = track_id_or_off(id);
        self.command(&["set", "secondary-sid", &value])
    }

    /// Set the preferred subtitle language list (`slang`) used by mpv on subsequent opens.
    /// An empty string clears the preference back to file default.
    pub fn set_subtitle_language_preference(&self, languages: &str) -> Result<(), MpvError> {
        self.set_string_property("options/slang", languages.trim())
    }

    /// Enable or disable automatic loading of external same-stem and tagged sidecar subtitles
    /// on subsequent opens.
    pub fn set_external_subtitle_autoload(&self, enabled: bool) -> Result<(), MpvError> {
        let native = if enabled && (!self.discover_subtitles || self.pump.is_none()) {
            self.native_subtitle_autoload.as_str()
        } else {
            "no"
        };
        self.set_string_property("options/sub-auto", native)?;
        self.auto_load_external_subtitles
            .store(enabled, Ordering::Release);
        Ok(())
    }

    pub fn select_audio(&self, id: Option<i64>) -> Result<(), MpvError> {
        let value = track_id_or_off(id);
        self.command(&["set", "aid", &value])
    }

    pub fn set_audio_device(&self, name: &str) -> Result<(), MpvError> {
        self.command(&["set", "audio-device", normalized_audio_device_name(name)])
    }

    /// Restore a saved audio output if it is present in the observed device
    /// list. Reads the pump snapshot (no blocking mpv call) and only issues the
    /// `set` command when the device is available.
    pub fn restore_audio_device(&self, name: &str) -> Result<bool, MpvError> {
        let name = normalized_audio_device_name(name);
        if name == AUDIO_DEVICE_AUTO {
            return Ok(false);
        }

        if self
            .observed_audio_devices()
            .iter()
            .any(|device| device.name == name)
        {
            self.set_audio_device(name)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn set_subtitle_delay(&self, seconds: f64) -> Result<(), MpvError> {
        self.set_double("sub-delay", seconds.clamp(-600.0, 600.0))
    }

    pub fn adjust_subtitle_delay(&self, delta_seconds: f64) -> Result<(), MpvError> {
        self.set_subtitle_delay(self.observed_subtitle_delay() + delta_seconds)
    }

    pub fn set_audio_delay(&self, seconds: f64) -> Result<(), MpvError> {
        self.set_double("audio-delay", seconds.clamp(-600.0, 600.0))
    }

    pub fn set_subtitle_scale(&self, scale: f64) -> Result<(), MpvError> {
        self.set_double("sub-scale", scale.clamp(0.25, 4.0))
    }

    /// Queue a subtitle-scale update without waiting for libmpv's core thread.
    /// Used on the UI thread during source loads so a busy core cannot stall
    /// the window (#1285).
    pub fn set_subtitle_scale_async(&self, scale: f64) -> Result<(), MpvError> {
        self.set_double_async("sub-scale", scale.clamp(0.25, 4.0))
    }

    pub fn set_subtitle_position(&self, position: f64) -> Result<(), MpvError> {
        self.set_double("sub-pos", position.clamp(0.0, 100.0))
    }

    /// The configured baseline, read by the session before it applies any lift.
    pub fn subtitle_position(&self) -> Result<Option<f64>, MpvError> {
        RawReader::new(self.handle).get_double("sub-pos")
    }

    /// Read the legacy shared margin before the session applies transient clearance.
    pub fn subtitle_margin_y(&self) -> Result<Option<i64>, MpvError> {
        RawReader::new(self.handle).get_i64("sub-margin-y")
    }

    pub fn set_subtitle_margin_y_async(&self, margin: i64) -> Result<(), MpvError> {
        self.command_async(&["no-osd", "set", "sub-margin-y", &margin.to_string()])
    }

    /// Read the loaded libraries' versions during startup, before the render context exists.
    pub fn runtime_versions(&self) -> (Option<String>, Option<String>) {
        let reader = self.reader();
        (
            reader.get_string("mpv-version").ok().flatten(),
            reader.get_string("ffmpeg-version").ok().flatten(),
        )
    }

    /// Move subtitles without waiting for libmpv's core thread.
    /// Used on the UI thread (including in the state poll before MPRIS updates)
    /// so a busy core cannot stall the window or delay MPRIS status updates (#1162).
    ///
    /// Uses `no-osd set sub-pos` rather than `MPV_FORMAT_DOUBLE`: libmpv 0.36
    /// (bundled on macOS) defines `sub-pos` as an integer option and rejects
    /// `MPV_FORMAT_DOUBLE` asynchronously with `M_PROPERTY_INVALID_FORMAT`,
    /// whereas the string command parses cleanly on both mpv 0.36 (for integer
    /// values) and mpv 0.37+ (for fractional values).
    pub fn set_subtitle_position_async(&self, position: f64) -> Result<(), MpvError> {
        self.command_async(&["no-osd", "set", "sub-pos", &subtitle_position_arg(position)])
    }

    /// Apply one curated subtitle appearance preset live. The shell supplies the trusted option
    /// map from `okp-core`; keeping this as a narrow batch avoids exposing an arbitrary property
    /// string setter across the engine boundary. mpv 0.39 added `sub-border-style`; Ubuntu 24.04
    /// still ships mpv 0.37, where a non-transparent `sub-back-color` implicitly selects the
    /// background box. Probe the modern property with the requested trusted value, then translate
    /// the same preset intent to the legacy shadow/background fields when that command is rejected.
    pub fn set_subtitle_style(&self, options: &[(&str, &str)]) -> Result<(), MpvError> {
        let border_style = options
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("sub-border-style"))
            .map(|(_, value)| *value);
        let explicit_border_style = if let Some(value) = border_style {
            match self.command(&["set", "sub-border-style", value]) {
                Ok(()) => true,
                Err(MpvError::LibMpv(_)) => false,
                Err(error) => return Err(error),
            }
        } else {
            for (name, value) in options {
                self.command(&["set", name, value])?;
            }
            return Ok(());
        };

        for (name, value) in
            subtitle_style_options_for_engine(options, border_style, explicit_border_style)
        {
            self.command(&["set", name, value])?;
        }
        Ok(())
    }

    /// Read render API metadata only; never synchronously query core properties.
    /// The pinned v0.40 engine returns target_time in nanoseconds despite the
    /// stale microsecond wording in render.h. Preserve the raw clock sample.
    #[cfg(target_os = "linux")]
    fn next_frame_timing(&self) -> Option<(u64, i64, i64)> {
        let context = self.render_context?;
        let mut info = ffi::mpv_render_frame_info::default();
        let result = unsafe {
            ffi::mpv_render_context_get_info(
                context.as_ptr(),
                ffi::mpv_render_param {
                    param_type: ffi::MPV_RENDER_PARAM_NEXT_FRAME_INFO,
                    data: (&mut info as *mut ffi::mpv_render_frame_info).cast(),
                },
            )
        };
        if result < 0 {
            return None;
        }
        Some((info.flags, info.target_time, unsafe {
            ffi::mpv_get_time_ns(self.handle.as_ptr())
        }))
    }

    pub fn render(&mut self, width: i32, height: i32) -> Result<(), MpvError> {
        if width <= 0 || height <= 0 {
            return Ok(());
        }

        let handle = self.render_update_handle()?;
        let _ = handle.update_has_frame();
        handle.render_current_frame(width, height)?;
        handle.report_swap();

        Ok(())
    }

    /// Same rendering order as render(), with one opt-in metadata observation
    /// after update and immediately before consuming the queued frame.
    #[cfg(target_os = "linux")]
    pub fn render_with_timing(
        &mut self,
        width: i32,
        height: i32,
    ) -> Result<Option<RenderTimingSample>, MpvError> {
        if width <= 0 || height <= 0 {
            return Ok(None);
        }
        let handle = self.render_update_handle()?;
        let _ = handle.update_has_frame();
        let before = render_monotonic_ns();
        let next = self.next_frame_timing();
        let after = render_monotonic_ns();
        handle.render_current_frame(width, height)?;
        handle.report_swap();
        Ok(next.map(|(flags, target, engine)| (flags, target, engine, before, after)))
    }

    pub fn render_software(
        &mut self,
        width: i32,
        height: i32,
        stride: usize,
        pixels: &mut [u8],
    ) -> Result<(), MpvError> {
        if width <= 0 || height <= 0 {
            return Ok(());
        }

        let context = self.render_context.ok_or(MpvError::MissingRenderContext)?;
        let _ = unsafe { ffi::mpv_render_context_update(context.as_ptr()) };
        render_software_frame(context, width, height, stride, pixels)?;
        unsafe {
            ffi::mpv_render_context_report_swap(context.as_ptr());
        }
        Ok(())
    }

    pub fn destroy_render_context(&mut self) {
        if let Some(context) = self.render_context.take() {
            unsafe {
                ffi::mpv_render_context_set_update_callback(
                    context.as_ptr(),
                    None,
                    ptr::null_mut(),
                );
                ffi::mpv_render_context_free(context.as_ptr());
            }
        }
        self.render_context_native_wayland_display.take();
    }

    fn set_option(&self, name: &str, value: &str) -> Result<(), MpvError> {
        let name = CString::new(name)?;
        let value = CString::new(value)?;

        check(unsafe {
            ffi::mpv_set_option_string(self.handle.as_ptr(), name.as_ptr(), value.as_ptr())
        })
    }

    fn set_option_if_supported(&self, name: &str, value: &str) -> Result<bool, MpvError> {
        let name = CString::new(name)?;
        let value = CString::new(value)?;
        let code = unsafe {
            ffi::mpv_set_option_string(self.handle.as_ptr(), name.as_ptr(), value.as_ptr())
        };

        optional_option_result(code)
    }

    fn command(&self, args: &[&str]) -> Result<(), MpvError> {
        self.reader().command(args)
    }

    /// Fire-and-forget command dispatch for latency-sensitive transport
    /// controls (pause/seek/frame-step). It never blocks the caller on a busy
    /// core; the reply arrives as an event the pump drains and logs on failure.
    fn command_async(&self, args: &[&str]) -> Result<(), MpvError> {
        self.command_async_with_userdata(args, 0)
    }

    /// Submit a command with its caller-owned correlation ID; replies reach the event pump.
    pub fn command_async_with_userdata(
        &self,
        args: &[&str],
        request_id: u64,
    ) -> Result<(), MpvError> {
        if matches!(args.first(), Some(&"seek" | &"sub-seek"))
            && let Some(pump) = &self.pump
            && pump.seeks(args)
        {
            self.command_async(&["set", crate::pump::KEEP_OPEN, crate::pump::HOLDS])?;
        }
        self.reader().command_async(args, request_id)
    }

    fn set_string_property(&self, name: &str, value: &str) -> Result<(), MpvError> {
        self.reader().set_string_property(name, value)
    }

    fn set_double(&self, name: &str, mut value: f64) -> Result<(), MpvError> {
        let name = CString::new(name)?;

        check(unsafe {
            ffi::mpv_set_property(
                self.handle.as_ptr(),
                name.as_ptr(),
                ffi::MPV_FORMAT_DOUBLE,
                &mut value as *mut _ as *mut c_void,
            )
        })
    }

    fn set_double_async(&self, name: &str, mut value: f64) -> Result<(), MpvError> {
        let name = CString::new(name)?;

        // SAFETY: libmpv copies the double payload before `mpv_set_property_async`
        // returns, so the stack local remains valid for the full FFI call.
        check(unsafe {
            ffi::mpv_set_property_async(
                self.handle.as_ptr(),
                0,
                name.as_ptr(),
                ffi::MPV_FORMAT_DOUBLE,
                &mut value as *mut _ as *mut c_void,
            )
        })
    }
}

fn subtitle_position_arg(position: f64) -> String {
    let clamped = if position.is_nan() {
        100.0
    } else {
        position.clamp(0.0, 100.0)
    };
    let normalized = if clamped == 0.0 { 0.0 } else { clamped };
    normalized.to_string()
}

/// Whether observing `audio-device-list` is safe in the current session.
///
/// On Linux, libmpv's PipeWire hotplug init spawns a `pw_thread_loop` and tears
/// it down via `pw_thread_loop_stop()` when no daemon accepts the connection;
/// libpipewire can lose the stop wakeup and hang libmpv's core thread (#1285).
/// Probing for a listening PipeWire Unix socket avoids entering that teardown
/// path in headless or non-PipeWire sessions while preserving full audio-device
/// enumeration whenever PipeWire is running.
pub fn audio_device_observation_available() -> bool {
    #[cfg(target_os = "linux")]
    {
        let paths = pipewire_socket_paths(
            std::env::var_os("PIPEWIRE_REMOTE").as_deref(),
            std::env::var_os("PIPEWIRE_RUNTIME_DIR").as_deref(),
            std::env::var_os("XDG_RUNTIME_DIR").as_deref(),
        );
        any_unix_socket_reachable(&paths)
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

#[cfg(target_os = "linux")]
const DEFAULT_PIPEWIRE_SOCKET: &str = "pipewire-0";
#[cfg(target_os = "linux")]
const SYSTEM_PIPEWIRE_RUNTIME_DIR: &str = "/run/pipewire";

#[cfg(target_os = "linux")]
fn pipewire_socket_paths(
    pipewire_remote: Option<&std::ffi::OsStr>,
    pipewire_runtime_dir: Option<&std::ffi::OsStr>,
    xdg_runtime_dir: Option<&std::ffi::OsStr>,
) -> Vec<std::path::PathBuf> {
    let remote = pipewire_remote
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| std::ffi::OsStr::new(DEFAULT_PIPEWIRE_SOCKET));
    let remote_path = std::path::Path::new(remote);
    if remote_path.is_absolute() {
        return vec![remote_path.to_path_buf()];
    }

    let mut candidates = Vec::new();
    if let Some(runtime_dir) = pipewire_runtime_dir
        .filter(|value| !value.is_empty())
        .or_else(|| xdg_runtime_dir.filter(|value| !value.is_empty()))
    {
        candidates.push(std::path::Path::new(runtime_dir).join(remote_path));
    }
    let system_candidate = std::path::Path::new(SYSTEM_PIPEWIRE_RUNTIME_DIR).join(remote_path);
    if !candidates.contains(&system_candidate) {
        candidates.push(system_candidate);
    }
    candidates
}

#[cfg(target_os = "linux")]
fn any_unix_socket_reachable(paths: &[std::path::PathBuf]) -> bool {
    paths
        .iter()
        .any(|path| std::os::unix::net::UnixStream::connect(path).is_ok())
}

fn subtitle_style_options_for_engine<'a>(
    options: &'a [(&'a str, &'a str)],
    border_style: Option<&str>,
    explicit_border_style: bool,
) -> Vec<(&'a str, &'a str)> {
    let legacy_outline = !explicit_border_style
        && border_style.is_some_and(|style| style.eq_ignore_ascii_case("outline-and-shadow"));
    let mut resolved = Vec::with_capacity(options.len() + usize::from(legacy_outline));

    for &(name, value) in options {
        if name.eq_ignore_ascii_case("sub-border-style") {
            continue;
        }
        if legacy_outline && name.eq_ignore_ascii_case("sub-back-color") {
            resolved.push(("sub-shadow-color", value));
            resolved.push(("sub-back-color", LEGACY_TRANSPARENT_SUBTITLE_BACKGROUND));
        } else {
            resolved.push((name, value));
        }
    }

    resolved
}

fn render_context_frame(
    context: NonNull<ffi::mpv_render_context>,
    width: i32,
    height: i32,
) -> Result<(), MpvError> {
    if width <= 0 || height <= 0 {
        return Ok(());
    }

    let mut framebuffer: c_int = 0;
    unsafe {
        ffi::glGetIntegerv(ffi::GL_FRAMEBUFFER_BINDING, &mut framebuffer);
        ffi::glViewport(0, 0, width, height);
    }

    let mut fbo = ffi::mpv_opengl_fbo {
        fbo: framebuffer,
        w: width,
        h: height,
        internal_format: 0,
    };
    let mut flip_y: c_int = 1;
    let mut params = [
        ffi::mpv_render_param {
            param_type: ffi::MPV_RENDER_PARAM_OPENGL_FBO,
            data: ptr::from_mut(&mut fbo).cast(),
        },
        ffi::mpv_render_param {
            param_type: ffi::MPV_RENDER_PARAM_FLIP_Y,
            data: ptr::from_mut(&mut flip_y).cast(),
        },
        ffi::mpv_render_param {
            param_type: ffi::MPV_RENDER_PARAM_INVALID,
            data: ptr::null_mut(),
        },
    ];

    check(unsafe { ffi::mpv_render_context_render(context.as_ptr(), params.as_mut_ptr()) })
}

fn software_render_context_parameters() -> [ffi::mpv_render_param; 2] {
    [
        ffi::mpv_render_param {
            param_type: ffi::MPV_RENDER_PARAM_API_TYPE,
            data: c"sw".as_ptr().cast_mut().cast(),
        },
        ffi::mpv_render_param {
            param_type: ffi::MPV_RENDER_PARAM_INVALID,
            data: ptr::null_mut(),
        },
    ]
}

pub const fn software_render_format() -> &'static str {
    if cfg!(target_endian = "little") {
        "bgr0"
    } else {
        "0rgb"
    }
}

fn render_software_frame(
    context: NonNull<ffi::mpv_render_context>,
    width: i32,
    height: i32,
    stride: usize,
    pixels: &mut [u8],
) -> Result<(), MpvError> {
    let width = usize::try_from(width).map_err(|_| MpvError::InvalidSoftwareSurface)?;
    let height = usize::try_from(height).map_err(|_| MpvError::InvalidSoftwareSurface)?;
    let minimum_stride = width
        .checked_mul(4)
        .ok_or(MpvError::InvalidSoftwareSurface)?;
    let required = stride
        .checked_mul(height)
        .ok_or(MpvError::InvalidSoftwareSurface)?;
    if stride < minimum_stride || !stride.is_multiple_of(4) || pixels.len() < required {
        return Err(MpvError::InvalidSoftwareSurface);
    }

    let mut size = [
        i32::try_from(width).map_err(|_| MpvError::InvalidSoftwareSurface)?,
        i32::try_from(height).map_err(|_| MpvError::InvalidSoftwareSurface)?,
    ];
    let mut stride = stride;
    let format = if cfg!(target_endian = "little") {
        c"bgr0"
    } else {
        c"0rgb"
    };
    let mut params = [
        ffi::mpv_render_param {
            param_type: ffi::MPV_RENDER_PARAM_SW_SIZE,
            data: size.as_mut_ptr().cast(),
        },
        ffi::mpv_render_param {
            param_type: ffi::MPV_RENDER_PARAM_SW_FORMAT,
            data: format.as_ptr().cast_mut().cast(),
        },
        ffi::mpv_render_param {
            param_type: ffi::MPV_RENDER_PARAM_SW_STRIDE,
            data: ptr::from_mut(&mut stride).cast(),
        },
        ffi::mpv_render_param {
            param_type: ffi::MPV_RENDER_PARAM_SW_POINTER,
            data: pixels.as_mut_ptr().cast(),
        },
        ffi::mpv_render_param {
            param_type: ffi::MPV_RENDER_PARAM_INVALID,
            data: ptr::null_mut(),
        },
    ];

    check(unsafe { ffi::mpv_render_context_render(context.as_ptr(), params.as_mut_ptr()) })
}

/// Build the NUL-terminated argv libmpv expects. The `CString` vector must be
/// kept alive by the caller for as long as the pointer vector is used.
fn command_args(args: &[&str]) -> Result<(Vec<CString>, Vec<*const c_char>), MpvError> {
    let c_args = args
        .iter()
        .map(|arg| CString::new(*arg))
        .collect::<Result<Vec<_>, _>>()?;
    let mut ptrs = c_args.iter().map(|arg| arg.as_ptr()).collect::<Vec<_>>();
    ptrs.push(ptr::null());
    Ok((c_args, ptrs))
}

/// mpv 0.38 inserted the index argument before per-file options. Distribution
/// suffixes do not change the command ABI; an unavailable version retains modern syntax.
fn loadfile_has_index_argument(version: Option<&str>) -> bool {
    version_pair(version).is_none_or(|v| v >= (0, 38))
}

fn version_pair(version: Option<&str>) -> Option<(u32, u32)> {
    let version = version?;
    let version = version.trim_start_matches("mpv ").trim_start_matches('v');
    let mut parts = version.split('.');
    let major = parts.next().and_then(|part| part.parse::<u32>().ok());
    let minor = parts.next().and_then(|part| part.parse::<u32>().ok());
    major.zip(minor)
}

/// From mpv 0.40, stream_edl marks its origin as FS. Older versions
/// inherit DIRECT from loadfile and can already open a stream callback.
pub fn edl_restricts_callbacks(version: Option<&str>) -> bool {
    version_pair(version).is_some_and(|v| v >= (0, 40))
}

/// Construct file-local options in the syntax supported by the initialized engine.
fn load_url_command_args(url: &str, ytdl_format: Option<&str>, has_index: bool) -> Vec<String> {
    let options: Vec<(&str, String)> = ytdl_format
        .map(|format| ("ytdl-format", format.to_owned()))
        .into_iter()
        .collect();
    load_command_args(url, &options, has_index)
}

/// `loadfile` replacing the current media, with file-local options when there
/// are any. Each value is length-quoted (`%<bytes>%<value>`), so it may contain
/// commas or `=`.
fn load_command_args(target: &str, options: &[(&str, String)], has_index: bool) -> Vec<String> {
    let mut args = vec!["loadfile".to_owned(), target.to_owned()];
    if !options.is_empty() {
        args.push("replace".to_owned());
        if has_index {
            args.push("-1".to_owned());
        }
        args.push(
            options
                .iter()
                .map(|(name, value)| format!("{name}=%{}%{value}", value.len()))
                .collect::<Vec<_>>()
                .join(","),
        );
    }
    args
}

/// The integer at `key` in a node map, if the node is a map holding one.
///
/// # Safety
/// `node` must be a node libmpv filled in and has not freed.
unsafe fn node_map_int64(node: &ffi::mpv_node, key: &str) -> Option<i64> {
    if node.format != ffi::MPV_FORMAT_NODE_MAP {
        return None;
    }
    let list = unsafe { node.value.list.as_ref() }?;
    if list.num <= 0 || list.values.is_null() || list.keys.is_null() {
        return None;
    }
    for index in 0..list.num as usize {
        let name = unsafe { *list.keys.add(index) };
        if name.is_null() || unsafe { CStr::from_ptr(name) }.to_bytes() != key.as_bytes() {
            continue;
        }
        let value = unsafe { &*list.values.add(index) };
        // Read the union only as the member libmpv says it holds.
        if value.format != ffi::MPV_FORMAT_INT64 {
            return None;
        }
        return Some(unsafe { value.value.int64 });
    }
    None
}

fn screenshot_mode(include_subtitles: bool) -> &'static str {
    if include_subtitles {
        "subtitles"
    } else {
        "video"
    }
}

fn push_section(sections: &mut Vec<InfoSection>, section: InfoSection) {
    if !section.rows.is_empty() {
        sections.push(section);
    }
}

fn display_path_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy())
        .filter(|name| !name.is_empty())
        .map(|name| name.into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn selected_track_title(reader: &RawReader, prefix: &str) -> Result<Option<String>, MpvError> {
    let id = reader.get_i64(&format!("{prefix}/id"))?.unwrap_or(0);
    Ok(reader
        .get_string(&format!("{prefix}/title"))?
        .or(reader.get_string(&format!("{prefix}/lang"))?)
        .filter(|title| !title.is_empty())
        .or_else(|| (id > 0).then(|| format!("Track {id}"))))
}

fn friendly_container(container: &str) -> String {
    match container.to_ascii_lowercase().as_str() {
        "matroska,webm" | "matroska" | "mkv" => "Matroska / WebM".to_owned(),
        "mov,mp4,m4a,3gp,3g2,mj2" | "mov" | "mp4" => "MP4 / QuickTime".to_owned(),
        "avi" => "AVI".to_owned(),
        "mpegts" => "MPEG-TS".to_owned(),
        value => value.to_owned(),
    }
}

fn friendly_codec(codec: &str) -> String {
    // Image (bitmap) subtitle codecs get their curated name (PGS/VobSub/…) from
    // the shared core classifier so the media-info detail never echoes the raw
    // ffmpeg id (`hdmv_pgs_subtitle`).
    if let Some(name) = okp_core::subtitle_format::image_format_name(Some(codec)) {
        return name.to_owned();
    }
    match codec.to_ascii_lowercase().as_str() {
        "h264" | "avc1" => "H.264 / AVC".to_owned(),
        "hevc" | "h265" => "H.265 / HEVC".to_owned(),
        "av1" => "AV1".to_owned(),
        "vp8" => "VP8".to_owned(),
        "vp9" => "VP9".to_owned(),
        "aac" => "AAC".to_owned(),
        "ac3" => "AC-3".to_owned(),
        "eac3" => "E-AC-3".to_owned(),
        "truehd" => "Dolby TrueHD".to_owned(),
        "dts" => "DTS".to_owned(),
        "flac" => "FLAC".to_owned(),
        "mp3" => "MP3".to_owned(),
        "opus" => "Opus".to_owned(),
        "vorbis" => "Vorbis".to_owned(),
        "ass" => "ASS".to_owned(),
        "subrip" | "srt" => "SRT".to_owned(),
        "webvtt" => "WebVTT".to_owned(),
        value => value.to_ascii_uppercase(),
    }
}

fn add_video_pixel_format(
    video: &mut InfoSection,
    format: Option<&str>,
    hardware_format: Option<&str>,
) {
    // On hardware frames, mpv reports the wrapper in pixelformat and the
    // underlying pixel layout in hw-pixelformat, when the backend exposes it.
    let decoder_surface = match format {
        Some("videotoolbox" | "videotoolbox_vld") => Some("VideoToolbox"),
        Some(
            "vaapi" | "vdpau" | "cuda" | "drm_prime" | "dxva2_vld" | "d3d11" | "d3d11va_vld"
            | "d3d12" | "vulkan" | "qsv",
        ) => format,
        _ if hardware_format.is_some() => format,
        _ => None,
    };
    let pixel_format = if decoder_surface.is_some() {
        hardware_format
    } else {
        hardware_format.or(format)
    };

    if let Some(pixel_format) = pixel_format {
        video.add("Pixel Format", pixel_format);
        if let Some(bit_depth) = bit_depth_from_pixel_format(pixel_format) {
            video.add("Bit Depth", format!("{bit_depth}-bit"));
        }
    }
    if let Some(surface) = decoder_surface {
        video.add("Decoder Surface", surface);
    }
}

fn bit_depth_from_pixel_format(pixel_format: &str) -> Option<u8> {
    let value = pixel_format.to_ascii_lowercase();
    if value.contains("nv12")
        || value.contains("rgb24")
        || value.contains("rgba")
        || value.contains("bgra")
    {
        return Some(8);
    }
    if value.contains("p016") {
        return Some(16);
    }
    if value.contains("p012") {
        return Some(12);
    }
    if value.contains("p010") {
        return Some(10);
    }
    for depth in [16, 14, 12, 10, 9] {
        let depth = depth.to_string();
        if value.contains(&format!("p{depth}"))
            || value.contains(&format!("{depth}le"))
            || value.contains(&format!("{depth}be"))
        {
            return depth.parse().ok();
        }
    }
    if value.contains("yuv420p") || value.contains("yuv422p") || value.contains("yuv444p") {
        return Some(8);
    }
    None
}

fn dynamic_range_summary(
    transfer: Option<&str>,
    primaries: Option<&str>,
    signal_peak: Option<f64>,
    peak_luminance: Option<f64>,
) -> Option<String> {
    let transfer_label = transfer.map(friendly_transfer);
    let primaries_label = primaries.map(friendly_primaries);
    let hdr = transfer.is_some_and(is_hdr_transfer)
        || primaries.is_some_and(is_hdr_primaries)
        || signal_peak.is_some_and(|value| value > 1.1)
        || peak_luminance.is_some_and(|value| value >= 400.0);

    if hdr {
        let mut evidence = Vec::new();
        if let Some(transfer) = transfer_label.as_deref()
            && transfer != "Unknown"
        {
            evidence.push(transfer);
        }
        if let Some(primaries) = primaries_label.as_deref()
            && primaries != "Unknown"
        {
            evidence.push(primaries);
        }
        if evidence.is_empty() {
            Some("HDR".to_owned())
        } else {
            Some(format!("HDR ({})", evidence.join(", ")))
        }
    } else if transfer.is_some() || primaries.is_some() {
        Some("SDR".to_owned())
    } else {
        None
    }
}

fn is_hdr_transfer(value: &str) -> bool {
    matches!(
        value.to_ascii_lowercase().as_str(),
        "pq" | "smpte2084" | "st2084" | "hlg" | "arib-std-b67"
    )
}

fn is_hdr_primaries(value: &str) -> bool {
    matches!(
        value.to_ascii_lowercase().as_str(),
        "bt.2020" | "bt2020" | "bt.2100" | "bt2100"
    )
}

fn friendly_transfer(value: &str) -> String {
    match value.to_ascii_lowercase().as_str() {
        "pq" | "smpte2084" | "st2084" => "PQ / ST 2084".to_owned(),
        "hlg" | "arib-std-b67" => "HLG".to_owned(),
        "bt.1886" => "BT.1886".to_owned(),
        "srgb" => "sRGB".to_owned(),
        "gamma2.2" => "Gamma 2.2".to_owned(),
        "gamma2.8" => "Gamma 2.8".to_owned(),
        "unknown" => "Unknown".to_owned(),
        other => other.to_owned(),
    }
}

fn friendly_primaries(value: &str) -> String {
    match value.to_ascii_lowercase().as_str() {
        "bt.2020" | "bt2020" => "BT.2020".to_owned(),
        "bt.709" | "bt709" => "BT.709".to_owned(),
        "bt.601-625" => "BT.601 PAL".to_owned(),
        "bt.601-525" => "BT.601 NTSC".to_owned(),
        "dci-p3" => "DCI-P3".to_owned(),
        "display-p3" => "Display P3".to_owned(),
        "unknown" => "Unknown".to_owned(),
        other => other.to_owned(),
    }
}

fn friendly_color_matrix(value: &str) -> String {
    match value.to_ascii_lowercase().as_str() {
        "bt.2020-ncl" => "BT.2020 non-constant luminance".to_owned(),
        "bt.2020-cl" => "BT.2020 constant luminance".to_owned(),
        "bt.709" | "bt709" => "BT.709".to_owned(),
        "bt.601" | "bt601" => "BT.601".to_owned(),
        "smpte-240m" => "SMPTE 240M".to_owned(),
        "rgb" => "RGB".to_owned(),
        "unknown" => "Unknown".to_owned(),
        other => other.to_owned(),
    }
}

fn friendly_color_levels(value: &str) -> String {
    match value.to_ascii_lowercase().as_str() {
        "limited" | "tv" => "Limited / TV".to_owned(),
        "full" | "pc" => "Full / PC".to_owned(),
        "unknown" => "Unknown".to_owned(),
        other => other.to_owned(),
    }
}

fn format_bytes(bytes: i64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes.max(0) as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }

    if unit == 0 {
        format!("{} {}", value as i64, UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn format_bitrate(bits_per_second: i64) -> String {
    if bits_per_second >= 1_000_000 {
        format!("{:.1} Mbps", bits_per_second as f64 / 1_000_000.0)
    } else {
        format!("{:.0} kbps", bits_per_second as f64 / 1_000.0)
    }
}

fn format_sample_rate(hertz: i64) -> String {
    if hertz >= 1000 {
        format!("{:.1} kHz", hertz as f64 / 1000.0)
    } else {
        format!("{hertz} Hz")
    }
}

fn format_fps(fps: f64) -> String {
    format!("{fps:.3} fps")
}

fn video_adjustment(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(-100.0, 100.0)
    } else {
        0.0
    }
}

/// The display size of the current video track, where `album_art` says whether it is a song's
/// cover, or nothing when no video track is current.
///
/// A cover is a video track to libmpv, but it is no film: it neither sizes the window nor gives
/// the song a resolution. A file that ends at once can be gone before its events are read. Its
/// track is no longer current then, but the renderer still holds its picture, and whether that
/// was a cover can no longer be told: only a picture entering the filters counts.
fn video_track_dimensions<E>(
    album_art: Option<bool>,
    read: impl Fn(&str) -> Result<Option<i64>, E>,
    left_on_screen: Option<VideoDimensions>,
) -> Result<Option<VideoDimensions>, E> {
    match album_art {
        Some(true) => Ok(None),
        Some(false) => display_dimensions(read, left_on_screen),
        None => rotated_size(&read, FILTER_INPUT_SIZE),
    }
}

/// The display size of the image delivered to the renderer, from mpv's
/// properties as `read` reports them.
///
/// Prefer the renderer's output, then the display size entering the filters.
/// Each must include its own rotation, including an explicit zero. At startup
/// `width` and `height` can be stored dimensions and `video-dec-params/rotate`
/// can already be zero before mpv applies rotation and pixel aspect corrections.
/// Taking that size would spend the window's one initial fit too early (#1179).
///
/// The renderer also keeps the last file's picture until this file's first frame. The size
/// `left_on_screen` by that file says nothing about this one; taking it fitted a film to the
/// portrait clip played before it.
fn display_dimensions<E>(
    read: impl Fn(&str) -> Result<Option<i64>, E>,
    left_on_screen: Option<VideoDimensions>,
) -> Result<Option<VideoDimensions>, E> {
    match rotated_size(&read, RENDERER_SIZE)? {
        Some(size) if Some(size) != left_on_screen => Ok(Some(size)),
        _ => rotated_size(&read, FILTER_INPUT_SIZE),
    }
}

/// Width, height and rotation of the picture the renderer holds.
const RENDERER_SIZE: [&str; 3] = ["dwidth", "dheight", "video-out-params/rotate"];
/// Width, height and rotation of the open file's picture as it enters the filters.
const FILTER_INPUT_SIZE: [&str; 3] = ["video-params/dw", "video-params/dh", "video-params/rotate"];

/// The three values are separate reads, and the engine can go on to the next file between them:
/// the width of one picture with the height of another. A size counts only when a second reading
/// agrees. If none does, the size is still changing, and the engine reports the new one.
fn rotated_size<E>(
    read: &impl Fn(&str) -> Result<Option<i64>, E>,
    names: [&str; 3],
) -> Result<Option<VideoDimensions>, E> {
    let mut size = read_rotated_size(read, names)?;
    for _ in 0..3 {
        let again = read_rotated_size(read, names)?;
        if again == size {
            return Ok(size);
        }
        size = again;
    }
    Ok(None)
}

fn read_rotated_size<E>(
    read: &impl Fn(&str) -> Result<Option<i64>, E>,
    [width, height, rotation]: [&str; 3],
) -> Result<Option<VideoDimensions>, E> {
    if let (Some(width), Some(height)) = (read(width)?, read(height)?)
        && let (Ok(width), Ok(height)) = (i32::try_from(width), i32::try_from(height))
        && width > 0
        && height > 0
        && let Some(degrees) = read(rotation)?
    {
        return Ok(Some(if degrees.rem_euclid(180) == 90 {
            VideoDimensions {
                width: height,
                height: width,
            }
        } else {
            VideoDimensions { width, height }
        }));
    }
    Ok(None)
}

fn normalized_video_rotation(degrees: i64) -> i64 {
    degrees.rem_euclid(360) / 90 * 90
}

fn video_zoom(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(-20.0, 20.0)
    } else {
        0.0
    }
}

fn video_pan(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(-3.0, 3.0)
    } else {
        0.0
    }
}

fn parse_ab_loop_point(value: &str) -> Option<f64> {
    let value = value.trim();
    if value.is_empty() || value == "no" {
        return None;
    }

    value
        .parse::<f64>()
        .ok()
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
}

fn format_aspect_ratio(aspect: f64) -> String {
    const COMMON: [(u32, u32); 5] = [(4, 3), (16, 9), (16, 10), (21, 9), (64, 27)];
    for (width, height) in COMMON {
        let common = f64::from(width) / f64::from(height);
        if (aspect - common).abs() < 0.01 {
            return format!("{width}:{height}");
        }
    }

    format!("{aspect:.3}:1")
}

fn format_duration(seconds: f64) -> String {
    if !seconds.is_finite() || seconds <= 0.0 {
        return "00:00".to_owned();
    }

    let total = seconds.round() as u64;
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let seconds = total % 60;

    if hours > 0 {
        format!("{hours:02}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

/// `GL_RENDERER` of the current OpenGL context, if one is current.
pub fn current_gl_renderer() -> Option<String> {
    let name = unsafe { ffi::glGetString(ffi::GL_RENDERER) };
    if name.is_null() {
        return None;
    }
    let name = unsafe { std::ffi::CStr::from_ptr(name.cast()) };
    Some(name.to_string_lossy().into_owned())
}

pub fn current_render_target_size() -> Option<RenderTargetSize> {
    let mut viewport: [c_int; 4] = [0; 4];
    unsafe {
        ffi::glGetIntegerv(ffi::GL_VIEWPORT, viewport.as_mut_ptr());
    }

    let width = viewport[2];
    let height = viewport[3];
    if width > 0 && height > 0 {
        Some(RenderTargetSize { width, height })
    } else {
        None
    }
}

pub fn resolve_render_target_size(
    viewport: Option<RenderTargetSize>,
    resize: Option<RenderTargetSize>,
    widget_width: i32,
    widget_height: i32,
    scale_factor: i32,
) -> RenderTargetSize {
    let widget_size = RenderTargetSize {
        width: widget_width.max(1),
        height: widget_height.max(1),
    };
    let scale_factor = scale_factor.max(1);
    let scaled_widget_size = RenderTargetSize {
        width: widget_size.width.saturating_mul(scale_factor),
        height: widget_size.height.saturating_mul(scale_factor),
    };

    let mut target = resize
        .filter(|size| size.is_valid())
        .unwrap_or(widget_size)
        .max_components(scaled_widget_size);

    if let Some(viewport) = viewport.filter(|size| size.is_valid())
        && viewport.width >= target.width
        && viewport.height >= target.height
        && viewport.area() >= target.area()
    {
        target = viewport;
    }

    target
}

impl Drop for Mpv {
    fn drop(&mut self) {
        // Stop the pump before the handle is destroyed. A prompt worker joins
        // here; if libmpv has it blocked in a property/backend call, shutdown
        // hands that worker to a reaper so Drop remains bounded while handle
        // destruction still waits for the in-flight API call to finish.
        let had_pump = self.pump.is_some();
        let deferred_pump = self.pump.take().and_then(EventPump::shutdown);
        self.destroy_render_context();
        if had_pump {
            let teardown_completed = terminate_destroy_bounded(self.handle, deferred_pump);
            if !teardown_completed {
                // The embedded VO may still dereference the caller-owned
                // display and parent surface in the reaper. Their toolkit
                // owner is main-thread-bound, so retain it rather than release
                // those resources before deferred libmpv teardown completes.
                std::mem::forget(self.wayland_dmabuf_target.take());
            }
        } else {
            unsafe {
                ffi::mpv_terminate_destroy(self.handle.as_ptr());
            }
        }
    }
}

fn terminate_destroy_bounded(
    handle: NonNull<ffi::mpv_handle>,
    pump: Option<std::thread::JoinHandle<()>>,
) -> bool {
    let handle_address = handle.as_ptr() as usize;
    let (finished_tx, finished_rx) = mpsc::channel();
    let reaper = std::thread::Builder::new()
        .name("okp-mpv-reaper".to_owned())
        .spawn(move || {
            if let Some(pump) = pump {
                let _ = pump.join();
            }
            unsafe {
                ffi::mpv_terminate_destroy(handle_address as *mut ffi::mpv_handle);
            }
            let _ = finished_tx.send(());
        });
    match reaper {
        Ok(reaper) => {
            if finished_rx.recv_timeout(DEFERRED_TERMINATE_TIMEOUT).is_ok() {
                let _ = reaper.join();
                true
            } else {
                eprintln!(
                    "[okp-mpv] libmpv teardown exceeded the shutdown deadline; continuing in the reaper"
                );
                false
            }
        }
        Err(error) => {
            // The pump JoinHandle was detached when the failed spawn dropped
            // its closure. The raw libmpv handle must intentionally remain
            // alive rather than being destroyed under an in-flight API call.
            eprintln!("[okp-mpv] deferred teardown unavailable; leaking libmpv handle: {error}");
            false
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
unsafe extern "C" fn get_proc_address(_ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    let glx = unsafe { ffi::glXGetProcAddressARB(name.cast::<u8>()) };
    if !glx.is_null() {
        return glx;
    }

    unsafe { ffi::eglGetProcAddress(name) }
}

#[cfg(target_os = "macos")]
unsafe extern "C" fn get_proc_address(_ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    // OpenGL.framework is linked into this image by build.rs. Looking up through
    // RTLD_DEFAULT is the supported libmpv callback shape on macOS and covers both
    // legacy and core-profile entry points without a Linux GLX/EGL dependency.
    unsafe { libc::dlsym(libc::RTLD_DEFAULT, name) }
}

/// `wglGetProcAddress` resolves extensions and OpenGL 1.2+ only, and some drivers
/// report a miss as 1, 2, 3 or -1. OpenGL 1.1 entry points are exports of
/// `opengl32.dll`.
#[cfg(windows)]
unsafe extern "C" fn get_proc_address(_ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    let address = unsafe { ffi::wglGetProcAddress(name) };
    if !matches!(address as isize, -1..=3) {
        return address;
    }
    let module = unsafe { ffi::GetModuleHandleA(c"opengl32.dll".as_ptr()) };
    if module.is_null() {
        return ptr::null_mut();
    }
    unsafe { ffi::GetProcAddress(module, name) }
}

#[cfg(not(any(target_os = "macos", windows)))]
unsafe extern "C" fn get_egl_proc_address(_ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    let egl = unsafe { ffi::eglGetProcAddress(name) };
    if !egl.is_null() {
        return egl;
    }

    unsafe { ffi::glXGetProcAddressARB(name.cast::<u8>()) }
}

fn check(code: c_int) -> Result<(), MpvError> {
    if code < 0 {
        Err(MpvError::LibMpv(code))
    } else {
        Ok(())
    }
}

fn optional_option_result(code: c_int) -> Result<bool, MpvError> {
    if code >= 0 {
        Ok(true)
    } else if code == ffi::MPV_ERROR_OPTION_NOT_FOUND {
        Ok(false)
    } else {
        Err(MpvError::LibMpv(code))
    }
}

/// How a source whose picture played ended. Without an audio device libmpv plays the picture
/// to its end and only then reports that the audio output never opened. The film was watched,
/// so that is an end of file; a song with no output has nothing else to play and stays an error.
pub(crate) fn played_end_reason(reason: EndFileReason, picture_played: bool) -> EndFileReason {
    match reason {
        EndFileReason::Error(okp_core::playback_failure::MPV_ERROR_AO_INIT_FAILED)
            if picture_played =>
        {
            EndFileReason::Eof
        }
        reason => reason,
    }
}

pub(crate) fn end_file_reason(reason: c_int, error: c_int) -> EndFileReason {
    match reason {
        ffi::MPV_END_FILE_REASON_EOF => EndFileReason::Eof,
        ffi::MPV_END_FILE_REASON_STOP => EndFileReason::Stop,
        ffi::MPV_END_FILE_REASON_QUIT => EndFileReason::Quit,
        ffi::MPV_END_FILE_REASON_ERROR => EndFileReason::Error(error),
        ffi::MPV_END_FILE_REASON_REDIRECT => EndFileReason::Redirect,
        _ => EndFileReason::Unknown(reason),
    }
}

fn track_id_or_off(id: Option<i64>) -> String {
    id.map(|id| id.to_string())
        .unwrap_or_else(|| "no".to_owned())
}

fn normalized_audio_device_name(name: &str) -> &str {
    let name = name.trim();
    if name.is_empty() {
        AUDIO_DEVICE_AUTO
    } else {
        name
    }
}

fn downmix_audio_channels(enabled: bool) -> &'static str {
    if enabled { "stereo" } else { "auto-safe" }
}

pub(crate) fn audio_device_selected(name: &str, current: &str) -> bool {
    name == normalized_audio_device_name(current)
}

pub(crate) fn audio_device_label(name: &str, description: Option<String>) -> String {
    let description = description
        .as_deref()
        .map(str::trim)
        .filter(|description| !description.is_empty());
    if name == AUDIO_DEVICE_AUTO {
        description.unwrap_or("Automatic").to_owned()
    } else {
        description.unwrap_or(name).to_owned()
    }
}

pub(crate) fn audio_devices_from_entries(
    entries: Vec<(String, Option<String>)>,
    current: &str,
) -> Vec<AudioDevice> {
    let mut devices = entries
        .into_iter()
        .map(|(name, description)| AudioDevice {
            selected: audio_device_selected(&name, current),
            label: audio_device_label(&name, description),
            name,
        })
        .collect::<Vec<_>>();
    if !devices
        .iter()
        .any(|device| device.name == AUDIO_DEVICE_AUTO)
    {
        devices.insert(
            0,
            AudioDevice {
                name: AUDIO_DEVICE_AUTO.to_owned(),
                label: "Automatic".to_owned(),
                selected: audio_device_selected(AUDIO_DEVICE_AUTO, current),
            },
        );
    }
    devices
}

pub(crate) fn media_info_with_source(info: Option<MediaInfo>, source: &Path) -> MediaInfo {
    let source_path = source.display().to_string();
    let mut info = info.unwrap_or_else(|| MediaInfo {
        title: String::new(),
        path: None,
        sections: Vec::new(),
        tracks: Vec::new(),
    });
    let preserved = info.title.trim();
    if preserved.is_empty() || preserved == "Untitled media" {
        info.title = display_path_name(source);
    }
    info.path = Some(source_path);
    info
}

#[cfg(unix)]
pub(crate) fn path_to_cstring(path: &Path) -> Result<CString, NulError> {
    CString::new(path.as_os_str().as_bytes())
}

#[cfg(not(unix))]
pub(crate) fn path_to_cstring(path: &Path) -> Result<CString, NulError> {
    CString::new(path.to_string_lossy().as_bytes())
}

/// Raw render flags, target and engine clocks, and the enclosing monotonic bracket.
#[cfg(target_os = "linux")]
pub type RenderTimingSample = (u64, i64, i64, u64, u64);

#[cfg(target_os = "linux")]
fn render_monotonic_ns() -> u64 {
    let mut timestamp = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut timestamp) } != 0 {
        return 0;
    }
    (timestamp.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(timestamp.tv_nsec as u64)
}

#[cfg(all(test, target_os = "macos"))]
mod upright_opengl_tests;

#[cfg(test)]
mod tests {
    mod jellyfin_load;

    use std::cell::Cell;
    use std::fs;
    use std::process::{Command, Stdio};
    use std::rc::Rc;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    use okp_test_fixtures::unique_temp_dir;

    use super::*;

    fn read_properties<'a>(
        properties: &'a [(&'static str, i64)],
    ) -> impl Fn(&str) -> Result<Option<i64>, ()> + 'a {
        move |name| {
            Ok(properties
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| *value))
        }
    }

    #[test]
    fn the_target_is_the_place_on_leaving_until_the_server_should_have_answered() {
        let asked = Instant::now();
        let after = |millis| asked + Duration::from_millis(millis);
        let limit = SeekUnderWay::ANSWERS_WITHIN;
        let seek = SeekUnderWay::since(asked);
        assert!(seek.is_place_on_leaving(asked));
        assert!(seek.is_place_on_leaving(asked + limit - Duration::from_millis(1)));
        assert!(!seek.is_place_on_leaving(asked + limit));
        // Another seek begins anew.
        let next = SeekUnderWay::since(after(2900));
        assert!(next.is_place_on_leaving(after(5800)));
        assert!(!SeekUnderWay::default().is_place_on_leaving(asked));
    }

    #[test]
    fn only_a_seek_that_waits_leaves_the_film_where_it_was_played() {
        assert_eq!(place_before_seek(true, false, Some(600.0)), Some(600.0));
        // It has arrived: the clock is right.
        assert_eq!(place_before_seek(false, false, Some(600.0)), None);
        // It has not played: the clock is where it opens.
        assert_eq!(place_before_seek(true, false, None), None);
        // It repeats, and `played` is its end.
        assert_eq!(place_before_seek(true, true, Some(5400.0)), None);
    }

    #[test]
    fn a_portrait_phone_video_is_not_sized_from_its_container_before_the_first_frame() {
        // Before the first decoded frame mpv answers `width`/`height` from the
        // container's codec parameters, without a rotation (#1179).
        let before_first_frame = [("width", 3840), ("height", 2160)];
        assert_eq!(
            display_dimensions(read_properties(&before_first_frame), None),
            Ok(None),
            "a size whose rotation is unknown is not known yet"
        );

        let decoded = [
            ("video-params/dw", 3840),
            ("video-params/dh", 2160),
            ("video-params/rotate", 270),
        ];
        assert_eq!(
            display_dimensions(read_properties(&decoded), None),
            Ok(Some(VideoDimensions {
                width: 2160,
                height: 3840,
            }))
        );

        // The output filter has already turned and scaled the frame.
        let filtered = [
            ("dwidth", 1080),
            ("dheight", 1920),
            ("video-out-params/rotate", 0),
            ("video-params/dw", 3840),
            ("video-params/dh", 2160),
            ("video-params/rotate", 270),
        ];
        assert_eq!(
            display_dimensions(read_properties(&filtered), None),
            Ok(Some(VideoDimensions {
                width: 1080,
                height: 1920,
            }))
        );
    }

    #[test]
    fn a_size_read_while_the_file_changes_is_not_a_mix_of_both() {
        let landscape = [
            ("dwidth", 64),
            ("dheight", 36),
            ("video-out-params/rotate", 0),
        ];
        let portrait = [
            ("dwidth", 36),
            ("dheight", 64),
            ("video-out-params/rotate", 0),
        ];
        // The engine changes the file after each of the first reads in turn.
        for change_after in 1..=6 {
            let reads = Cell::new(0);
            let read = |name: &str| {
                reads.set(reads.get() + 1);
                if reads.get() <= change_after {
                    read_properties(&landscape)(name)
                } else {
                    read_properties(&portrait)(name)
                }
            };
            let size = display_dimensions(read, None).unwrap().unwrap();
            assert!(
                [(64, 36), (36, 64)].contains(&(size.width, size.height)),
                "changed after read {change_after}: {size:?}"
            );
        }

        // A size that never holds still is not known yet.
        let next = Cell::new(100);
        let restless = |_: &str| {
            next.set(next.get() + 1);
            Ok::<_, MpvError>(Some(next.get()))
        };
        assert!(matches!(display_dimensions(restless, None), Ok(None)));
    }

    #[test]
    fn raw_decoder_rotation_cannot_set_the_initial_display_size() {
        // At FILE_LOADED a raw zero can precede both the effective rotation
        // and pixel aspect correction. Neither stored dimension is safe yet.
        let mut properties = vec![
            ("width", 640),
            ("height", 360),
            ("video-dec-params/rotate", 0),
        ];
        assert_eq!(
            display_dimensions(read_properties(&properties), None),
            Ok(None)
        );

        properties.extend([("video-params/dw", 1280), ("video-params/dh", 360)]);
        assert_eq!(
            display_dimensions(read_properties(&properties), None),
            Ok(None)
        );

        properties.push(("video-params/rotate", 90));
        assert_eq!(
            display_dimensions(read_properties(&properties), None),
            Ok(Some(VideoDimensions {
                width: 360,
                height: 1280,
            }))
        );
    }

    #[test]
    fn a_landscape_video_keeps_its_size_through_every_tier() {
        // Negative control: an unrotated source reads the same at every tier.
        for properties in [
            vec![
                ("video-params/dw", 1920),
                ("video-params/dh", 1080),
                ("video-params/rotate", 0),
            ],
            vec![
                ("dwidth", 1920),
                ("dheight", 1080),
                ("video-out-params/rotate", 0),
            ],
        ] {
            assert_eq!(
                display_dimensions(read_properties(&properties), None),
                Ok(Some(VideoDimensions {
                    width: 1920,
                    height: 1080,
                })),
                "{properties:?}"
            );
        }
        assert_eq!(display_dimensions(read_properties(&[]), None), Ok(None));
    }

    #[test]
    fn a_cover_left_on_screen_by_an_ended_song_is_not_reported_as_video() {
        let film = Some(VideoDimensions {
            width: 1280,
            height: 720,
        });
        // The song failed at once: its track is gone, its cover is still on the renderer.
        let cover_left = [
            ("dwidth", 600),
            ("dheight", 600),
            ("video-out-params/rotate", 0),
        ];
        assert_eq!(
            video_track_dimensions(None, read_properties(&cover_left), film),
            Ok(None)
        );

        let mut playing = cover_left.to_vec();
        playing.extend([
            ("video-params/dw", 600),
            ("video-params/dh", 600),
            ("video-params/rotate", 0),
        ]);
        let square = Some(VideoDimensions {
            width: 600,
            height: 600,
        });
        for (album_art, expected) in [
            (Some(true), None),
            (Some(false), square),
            // A picture still being decoded is the open file's own.
            (None, square),
        ] {
            assert_eq!(
                video_track_dimensions(album_art, read_properties(&playing), film),
                Ok(expected),
                "{album_art:?}"
            );
        }
    }

    #[test]
    fn the_last_files_picture_does_not_size_the_file_that_follows_it() {
        let portrait_clip = Some(VideoDimensions {
            width: 720,
            height: 1280,
        });
        // The renderer still shows the clip while the film is only being opened.
        let mut properties = vec![
            ("dwidth", 720),
            ("dheight", 1280),
            ("video-out-params/rotate", 0),
        ];
        assert_eq!(
            display_dimensions(read_properties(&properties), portrait_clip),
            Ok(None)
        );

        // The film's first frame reached the filters, not the renderer yet.
        properties.extend([
            ("video-params/dw", 1920),
            ("video-params/dh", 1080),
            ("video-params/rotate", 0),
        ]);
        assert_eq!(
            display_dimensions(read_properties(&properties), portrait_clip),
            Ok(Some(VideoDimensions {
                width: 1920,
                height: 1080,
            }))
        );

        // A second clip of the same shape is still sized, from its own frame.
        let same_shape = [
            ("dwidth", 720),
            ("dheight", 1280),
            ("video-out-params/rotate", 0),
            ("video-params/dw", 720),
            ("video-params/dh", 1280),
            ("video-params/rotate", 0),
        ];
        assert_eq!(
            display_dimensions(read_properties(&same_shape), portrait_clip),
            Ok(portrait_clip)
        );
    }

    const REAL_MPV_CASE_ENV: &str = "OKP_REAL_MPV_TEST_CASE";
    /// Only a hang may reach this: one case starts a dozen engines, and a loaded build host
    /// is slow to start their threads.
    const REAL_MPV_CASE_TIMEOUT: Duration = Duration::from_secs(60);

    #[test]
    fn url_load_command_keeps_site_format_file_local() {
        let original = "https://x.com/user/status/1?source=history#scene";
        assert_eq!(
            load_url_command_args(original, Some("best[protocol=https]/best"), true),
            [
                "loadfile",
                original,
                "replace",
                "-1",
                "ytdl-format=%25%best[protocol=https]/best",
            ]
        );

        assert_eq!(
            load_url_command_args("https://www.youtube.com/watch?v=0O91lY-CoeE", None, true),
            ["loadfile", "https://www.youtube.com/watch?v=0O91lY-CoeE"]
        );
    }

    #[test]
    fn several_file_options_are_quoted_and_joined_for_one_load() {
        let options = [
            ("start", "1.5".to_owned()),
            ("sub-delay", "a,b=c".to_owned()),
        ];
        assert_eq!(
            load_command_args("/media/a b.mkv", &options, false),
            [
                "loadfile",
                "/media/a b.mkv",
                "replace",
                "start=%3%1.5,sub-delay=%5%a,b=c",
            ]
        );
        assert_eq!(
            load_command_args("/media/a.mkv", &[], true),
            ["loadfile", "/media/a.mkv"]
        );
    }

    #[test]
    fn old_and_current_engines_receive_their_supported_file_options_position() {
        for version in [
            "mpv 0.35.1",
            "mpv v0.37.0-3ubuntu1",
            "mpv v0.38.0",
            "mpv v0.40.0",
            "mpv v0.41.0",
        ] {
            let args = load_url_command_args(
                "https://x.com/user/status/1",
                Some("worst"),
                loadfile_has_index_argument(Some(version)),
            );
            let expected_index = if version.contains("0.35") || version.contains("0.37") {
                3
            } else {
                4
            };
            assert_eq!(args[expected_index], "ytdl-format=%5%worst", "{version}");
            assert_eq!(
                args.len(),
                expected_index + 1,
                "no unsupported trailing arguments: {version}"
            );
        }
    }

    #[test]
    fn file_local_format_restores_defaults_and_preserves_later_user_edits() {
        if !enter_real_mpv_case(
            "file-local-format",
            "player::tests::file_local_format_restores_defaults_and_preserves_later_user_edits",
        ) {
            return;
        }
        let root = unique_temp_dir("okp-mpv-file-local-format");
        let first = root.path().join("first.ppm");
        let second = root.path().join("second.ppm");
        write_codec_neutral_media_fixture(&first);
        write_codec_neutral_media_fixture(&second);
        let mut mpv = test_mpv();
        mpv.start_event_pump_without_audio_devices();
        let known = mpv.reader().get_string("option-info/ytdl-format/name");
        if leaves_out(
            "the yt-dlp selector of one file",
            "this libmpv is built without Lua and has no ytdl-format",
            known.ok().flatten().is_none(),
        ) {
            return;
        }
        mpv.apply_options(&[("ytdl-format".to_owned(), "initial-user-value".to_owned())])
            .expect("initial selector");
        let wait_loaded = |mpv: &Mpv| {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                if mpv
                    .take_lifecycle_events()
                    .iter()
                    .any(|event| matches!(event, MpvEvent::FileLoaded { .. }))
                {
                    break;
                }
                assert!(Instant::now() < deadline, "fixture must finish loading");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let selector = |mpv: &Mpv| {
            mpv.reader()
                .get_string("ytdl-format")
                .expect("read selector")
        };
        let temporary = okp_core::network_media::X_TWITTER_YTDL_FORMAT;
        mpv.load_url_with_ytdl_format(first.to_str().unwrap(), Some(temporary))
            .unwrap();
        wait_loaded(&mpv);
        assert_eq!(selector(&mpv).as_deref(), Some(temporary));
        mpv.load_url(second.to_str().unwrap()).unwrap();
        wait_loaded(&mpv);
        assert_eq!(selector(&mpv).as_deref(), Some("initial-user-value"));

        mpv.load_url_with_ytdl_format(first.to_str().unwrap(), Some(temporary))
            .unwrap();
        wait_loaded(&mpv);
        let edited = "bestvideo,bestaudio";
        mpv.apply_options(&[("ytdl-format".to_owned(), edited.to_owned())])
            .unwrap();
        let options = okp_core::network_media::url_load_options(
            "https://www.youtube.com/watch?v=0O91lY-CoeE",
            [("ytdl-format", edited)],
        );
        mpv.load_url_with_ytdl_format(second.to_str().unwrap(), options.ytdl_format())
            .unwrap();
        wait_loaded(&mpv);
        assert_eq!(selector(&mpv).as_deref(), Some(edited));
    }

    /// What every engine has. The session gives a file its start, tracks and title like this.
    #[test]
    fn the_options_of_one_file_end_with_it() {
        if !enter_real_mpv_case(
            "options-of-one-file",
            "player::tests::the_options_of_one_file_end_with_it",
        ) {
            return;
        }
        let root = unique_temp_dir("okp-mpv-options-of-one-file");
        let first = root.path().join("first.ppm");
        let second = root.path().join("second.ppm");
        write_codec_neutral_media_fixture(&first);
        write_codec_neutral_media_fixture(&second);
        let mut mpv = test_mpv();
        mpv.start_event_pump_without_audio_devices();
        mpv.apply_options(&[("sub-delay".to_owned(), "1.5".to_owned())])
            .unwrap();
        let load = |path: &Path, options: &[(&str, String)]| {
            mpv.load_with_file_options(path.to_str().unwrap(), options)
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !mpv
                .take_lifecycle_events()
                .iter()
                .any(|event| matches!(event, MpvEvent::FileLoaded { .. }))
            {
                assert!(Instant::now() < deadline, "fixture must finish loading");
                std::thread::sleep(Duration::from_millis(10));
            }
            mpv.reader().get_double("sub-delay").unwrap()
        };
        assert_eq!(load(&first, &[("sub-delay", "4".to_owned())]), Some(4.0));
        assert_eq!(load(&second, &[]), Some(1.5));
    }

    #[test]
    fn option_screener_reports_each_rejected_option_and_accepts_the_rest() {
        let screener = Mpv::option_screener().expect("libmpv must be loadable for okp-mpv tests");
        assert_eq!(screener.check("cache", "yes"), Ok(()));
        assert_eq!(screener.check("msg-level", "all=v"), Ok(()));
        let invalid = screener
            .check("cache", "not-a-bool")
            .expect_err("an unparsable value is refused");
        assert!(invalid.starts_with("libmpv rejected cache ("), "{invalid}");
        assert!(
            !invalid.contains("not-a-bool"),
            "values stay out: {invalid}"
        );
        let unknown = screener
            .check("okp-no-such-option", "1")
            .expect_err("an unknown option is refused");
        assert!(unknown.starts_with("libmpv rejected okp-no-such-option ("));
        // A refusal does not poison the handle for the lines after it.
        assert_eq!(screener.check("cache", "no"), Ok(()));
    }

    const SKIPPED: &str = "skipped: ";

    /// Whether a test has to leave out what this engine cannot do, and why. The answer comes from
    /// the engine itself, so a fuller one is tested in full again.
    ///
    /// Only the libraries that the macOS player ships are built without some parts: libmpv 0.36
    /// without Lua, and FFmpeg 6.0 with two filters and no encoder. Anywhere else a missing part
    /// is an error and not a reason to test less.
    fn leaves_out(what: &str, reason: &str, missing: bool) -> bool {
        if missing {
            if !cfg!(target_os = "macos") {
                panic!("{what}: {reason}. Only the macOS runtime may be built like that");
            }
            eprintln!("{SKIPPED}{what}: {reason}");
        }
        missing
    }

    /// The first of `names` that the engine's FFmpeg does not have.
    fn missing_filter(mpv: &Mpv, names: &[&'static CStr]) -> Option<&'static str> {
        #[cfg(target_os = "macos")]
        let has = |name: &CStr| mpv.has_ffmpeg_filter(name);
        #[cfg(not(target_os = "macos"))]
        let has = |_: &CStr| {
            let _ = mpv;
            true
        };
        let missing = names.iter().find(|name| !has(name))?;
        Some(missing.to_str().unwrap())
    }

    /// libmpv can refuse the first engine of a process, and the next one is no worse for it. An engine
    /// that goes is no listener any more, whoever still has a part of it.
    #[test]
    fn the_log_of_ffmpeg_has_a_keeper_after_a_failure_and_no_listener_that_is_gone() {
        if !enter_real_mpv_case(
            "ffmpeg-log-keeper",
            "player::tests::the_log_of_ffmpeg_has_a_keeper_after_a_failure_and_no_listener_that_is_gone",
        ) {
            return;
        }
        use crate::ffmpeg_log::{keep_from, state};
        unsafe extern "C" fn refuses() -> *mut ffi::mpv_handle {
            ptr::null_mut()
        }
        keep_from(refuses);
        assert_eq!(state(), (false, 0));
        let mut mpv = test_mpv();
        mpv.start_event_pump_without_audio_devices();
        assert_eq!(state(), (true, 1));
        let mut other = test_mpv();
        other.start_event_pump_without_audio_devices();
        assert_eq!(state(), (true, 2));
        drop(mpv);
        assert_eq!(state(), (true, 1));
        drop(other);
        assert_eq!(state(), (true, 0));
    }

    pub(super) fn enter_real_mpv_case(case: &str, test_name: &str) -> bool {
        if std::env::var(REAL_MPV_CASE_ENV).as_deref() == Ok(case) {
            return true;
        }

        // Each case gets process isolation, while this lock keeps those child
        // processes from tearing the same host audio backend down concurrently.
        // Pure unit tests in the parent harness remain fully parallel.
        static REAL_MPV_SUBPROCESS_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        let _guard = REAL_MPV_SUBPROCESS_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let mut child = Command::new(std::env::current_exe().expect("test binary path"))
            .args(["--exact", test_name, "--nocapture"])
            .env(REAL_MPV_CASE_ENV, case)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("real libmpv test subprocess should start");
        let deadline = Instant::now() + REAL_MPV_CASE_TIMEOUT;
        loop {
            if child
                .try_wait()
                .expect("real libmpv test subprocess should be observable")
                .is_some()
            {
                let output = child
                    .wait_with_output()
                    .expect("real libmpv test subprocess output should be readable");
                assert!(
                    output.status.success(),
                    "real libmpv case {case} failed\nstdout:\n{}\nstderr:\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
                for line in String::from_utf8_lossy(&output.stderr).lines() {
                    if line.starts_with(SKIPPED) {
                        eprintln!("{line}");
                    }
                }
                return false;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let output = child
                    .wait_with_output()
                    .expect("timed-out real libmpv test subprocess should be reaped");
                panic!(
                    "real libmpv case {case} exceeded {} seconds\nstdout:\n{}\nstderr:\n{}",
                    REAL_MPV_CASE_TIMEOUT.as_secs(),
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The render thread of a caller-owned renderer, the way a shell runs it:
    /// it waits for the update callback, serves it with `update`, and draws a
    /// frame only when `update` says one is due. After each frame it reports the
    /// swap, unless the test has stopped that. It counts the frames it drew and
    /// keeps the swap count `report_swap` returned last.
    struct RenderThread {
        frames: Arc<Mutex<RenderedFrames>>,
        report_swaps: Arc<std::sync::atomic::AtomicBool>,
        stop: Arc<std::sync::atomic::AtomicBool>,
        wake: Arc<(Mutex<bool>, std::sync::Condvar)>,
        join: Option<std::thread::JoinHandle<()>>,
    }

    #[derive(Default)]
    struct RenderedFrames {
        with_swaps: Vec<Instant>,
        without_swaps: Vec<Instant>,
        swaps: u64,
    }

    impl RenderThread {
        fn start(
            mut renderer: OpenGlRenderer,
            wake: Arc<(Mutex<bool>, std::sync::Condvar)>,
        ) -> Self {
            let frames = Arc::new(Mutex::new(RenderedFrames::default()));
            let report_swaps = Arc::new(std::sync::atomic::AtomicBool::new(true));
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let (thread_frames, thread_report, thread_stop, thread_wake) = (
                Arc::clone(&frames),
                Arc::clone(&report_swaps),
                Arc::clone(&stop),
                Arc::clone(&wake),
            );
            let join = std::thread::spawn(move || {
                let (width, height) = (64, 36);
                let stride = 64 * 4;
                let mut pixels = vec![0_u8; stride * 36];
                while !thread_stop.load(Ordering::SeqCst) {
                    let (pending, condvar) = &*thread_wake;
                    let mut woken = pending.lock().unwrap();
                    while !*woken && !thread_stop.load(Ordering::SeqCst) {
                        woken = condvar
                            .wait_timeout(woken, Duration::from_millis(50))
                            .unwrap()
                            .0;
                    }
                    let fired = std::mem::take(&mut *woken);
                    drop(woken);
                    if fired && renderer.update() {
                        render_software_frame(renderer.context, width, height, stride, &mut pixels)
                            .expect("the due frame should draw");
                        let drawn = Instant::now();
                        let swap = thread_report
                            .load(Ordering::SeqCst)
                            .then(|| renderer.report_swap());
                        let mut frames = thread_frames.lock().unwrap();
                        if let Some(swap) = swap {
                            frames.swaps = swap;
                            frames.with_swaps.push(drawn);
                        } else {
                            frames.without_swaps.push(drawn);
                        }
                    }
                }
                // The context is freed here, on the render thread, before the
                // engine goes away.
                drop(renderer);
            });
            Self {
                frames,
                report_swaps,
                stop,
                wake,
                join: Some(join),
            }
        }

        fn frames(&self) -> usize {
            let frames = self.frames.lock().unwrap();
            frames.with_swaps.len() + frames.without_swaps.len()
        }

        fn stop_reporting_swaps(&self) {
            self.report_swaps.store(false, Ordering::SeqCst);
        }

        fn median_frame_gap(&self, reporting: bool) -> Duration {
            let deadline = Instant::now() + Duration::from_secs(15);
            loop {
                let frames = self.frames.lock().unwrap();
                let times = if reporting {
                    &frames.with_swaps
                } else {
                    &frames.without_swaps
                };
                // Omit the first three draws while libmpv settles into this mode.
                if let Some(samples) = times.get(3..15) {
                    let mut gaps: Vec<_> =
                        samples.windows(2).map(|pair| pair[1] - pair[0]).collect();
                    gaps.sort_unstable();
                    return gaps[gaps.len() / 2];
                }
                drop(frames);
                assert!(
                    Instant::now() < deadline,
                    "missing frames with swap reporting={reporting}"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        fn wait_for_frames(&self, count: usize, timeout: Duration) -> bool {
            let deadline = Instant::now() + timeout;
            while self.frames() < count && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            self.frames() >= count
        }

        fn finish(mut self) {
            self.stop.store(true, Ordering::SeqCst);
            self.wake.1.notify_all();
            self.join
                .take()
                .unwrap()
                .join()
                .expect("the render thread should exit");
        }
    }

    /// A playing 30 fps image sequence of `frames` frames, drawn by a
    /// software advanced-control renderer on its own [`RenderThread`]. The
    /// sequence needs no codec beyond the PPM decoder, so it plays wherever
    /// libmpv does. Returns the engine, the render thread and the number of
    /// update callbacks so far.
    fn play_on_client_renderer(
        root: &Path,
        frames: usize,
    ) -> (Mpv, RenderThread, Arc<AtomicUsize>) {
        let mut list = String::new();
        for index in 0..frames {
            let frame = root.join(format!("frame-{index:03}.ppm"));
            let mut ppm = b"P6\n64 36\n255\n".to_vec();
            ppm.resize(ppm.len() + 64 * 36 * 3, (index * 2 % 256) as u8);
            fs::write(&frame, ppm).expect("frame should be written");
            list.push_str(frame.to_str().expect("temporary paths are UTF-8"));
            list.push('\n');
        }
        let list_path = root.join("frames.txt");
        fs::write(&list_path, list).expect("frame list should be written");

        let options = [
            ("ao".to_owned(), "null".to_owned()),
            ("mf-fps".to_owned(), "30".to_owned()),
            // No OSD, so nothing but video can ask for a redraw.
            ("osd-level".to_owned(), "0".to_owned()),
        ];
        let mut mpv = Mpv::new_with_options("no", &options)
            .expect("libmpv must be loadable for okp-mpv tests");
        mpv.start_event_pump_without_audio_devices();

        let wake = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let callbacks = Arc::new(AtomicUsize::new(0));
        let (callback_wake, callback_count) = (Arc::clone(&wake), Arc::clone(&callbacks));
        let renderer = OpenGlRenderer::create(
            mpv.handle,
            ClientRenderApi::Software,
            Box::new(move || {
                callback_count.fetch_add(1, Ordering::SeqCst);
                *callback_wake.0.lock().unwrap() = true;
                callback_wake.1.notify_one();
            }),
        )
        .expect("an advanced-control render context should be created");
        let render = RenderThread::start(renderer, wake);

        // Commands run on this thread, never on the render thread: advanced
        // control forbids the render thread to wait for the core.
        mpv.command(&["loadfile", &format!("mf://@{}", list_path.display())])
            .expect("the image sequence should load");
        (mpv, render, callbacks)
    }

    #[test]
    fn client_renderer_announces_frames_by_callback_and_goes_quiet_while_paused() {
        if !enter_real_mpv_case(
            "client-renderer-updates",
            "player::tests::client_renderer_announces_frames_by_callback_and_goes_quiet_while_paused",
        ) {
            return;
        }
        let root = unique_temp_dir("okp-mpv-client-renderer");
        let (mpv, render, callbacks) = play_on_client_renderer(root.path(), 90);
        assert!(
            render.wait_for_frames(5, Duration::from_secs(5)),
            "frames should arrive while playing; drew {} after {} callbacks",
            render.frames(),
            callbacks.load(Ordering::SeqCst)
        );

        mpv.command(&["set", "pause", "yes"]).expect("pause");
        std::thread::sleep(Duration::from_millis(500));
        let paused_at = render.frames();
        std::thread::sleep(Duration::from_secs(1));
        assert_eq!(
            render.frames(),
            paused_at,
            "nothing should be drawn while paused"
        );

        mpv.command(&["set", "pause", "no"]).expect("resume");
        assert!(
            render.wait_for_frames(paused_at + 3, Duration::from_secs(3)),
            "frames should arrive again after resuming; drew {}",
            render.frames() - paused_at
        );

        render.finish();
        drop(mpv);
        root.close().expect("frame directory should be removed");
    }

    #[test]
    fn client_renderer_swaps_reach_libmpv_and_pace_its_frames() {
        if !enter_real_mpv_case(
            "client-renderer-swaps",
            "player::tests::client_renderer_swaps_reach_libmpv_and_pace_its_frames",
        ) {
            return;
        }
        // Thirty seconds, so playback outlasts both samples on a slow runner.
        let root = unique_temp_dir("okp-mpv-client-renderer-swaps");
        let (mpv, render, callbacks) = play_on_client_renderer(root.path(), 900);
        assert!(
            render.wait_for_frames(5, Duration::from_secs(5)),
            "frames should arrive while playing; drew {} after {} callbacks",
            render.frames(),
            callbacks.load(Ordering::SeqCst)
        );
        let reporting = render.median_frame_gap(true);
        {
            let frames = render.frames.lock().unwrap();
            assert_eq!(
                frames.swaps,
                frames.with_swaps.len() as u64,
                "report_swap counts every swap reported through the context"
            );
        }

        // Once libmpv has seen a swap it waits for one after every frame it
        // presents (up to 0.2 s each), so only swaps that really reached it keep
        // the frame rate up. Without them every frame takes those 0.2 s, on a quick
        // and on a slow machine. With them it takes as long as the machine needs to
        // draw it, which is no matter as long as it is clearly less.
        render.stop_reporting_swaps();
        let silent = render.median_frame_gap(false);
        assert!(
            silent >= Duration::from_millis(180) && silent >= reporting + Duration::from_millis(30),
            "median time between frames: {reporting:?} while reporting swaps, {silent:?} after stopping"
        );

        render.finish();
        drop(mpv);
        root.close().expect("frame directory should be removed");
    }

    fn test_mpv() -> Mpv {
        let options = [
            ("vo".to_owned(), "null".to_owned()),
            ("ao".to_owned(), "null".to_owned()),
            ("pause".to_owned(), "yes".to_owned()),
        ];
        Mpv::new_with_options("no", &options).expect("libmpv must be loadable for okp-mpv tests")
    }

    #[test]
    fn render_context_parameters_include_wayland_display_only_when_present() {
        let mut init_params = ffi::mpv_opengl_init_params {
            get_proc_address: None,
            get_proc_address_ctx: ptr::null_mut(),
        };
        let without_wayland = render_context_parameters(c"opengl", &mut init_params, None, None);
        assert_eq!(
            without_wayland
                .iter()
                .map(|parameter| parameter.param_type)
                .collect::<Vec<_>>(),
            vec![
                ffi::MPV_RENDER_PARAM_API_TYPE,
                ffi::MPV_RENDER_PARAM_OPENGL_INIT_PARAMS,
                ffi::MPV_RENDER_PARAM_INVALID,
            ]
        );

        let display = NonNull::<c_void>::dangling();
        let with_wayland =
            render_context_parameters(c"opengl", &mut init_params, Some(display), None);
        assert_eq!(
            with_wayland
                .iter()
                .map(|parameter| parameter.param_type)
                .collect::<Vec<_>>(),
            vec![
                ffi::MPV_RENDER_PARAM_API_TYPE,
                ffi::MPV_RENDER_PARAM_OPENGL_INIT_PARAMS,
                ffi::MPV_RENDER_PARAM_WL_DISPLAY,
                ffi::MPV_RENDER_PARAM_INVALID,
            ]
        );
        assert_eq!(with_wayland[2].data, display.as_ptr());
        assert!(with_wayland[3].data.is_null());
    }

    #[test]
    fn native_render_context_enables_gpu_screenshot_control() {
        let mut init_params = ffi::mpv_opengl_init_params {
            get_proc_address: None,
            get_proc_address_ctx: ptr::null_mut(),
        };
        let display = NonNull::<c_void>::dangling();
        let mut advanced_control = 1;
        let params = render_context_parameters(
            c"opengl",
            &mut init_params,
            Some(display),
            Some(&mut advanced_control),
        );

        assert_eq!(
            params
                .iter()
                .map(|parameter| parameter.param_type)
                .collect::<Vec<_>>(),
            vec![
                ffi::MPV_RENDER_PARAM_API_TYPE,
                ffi::MPV_RENDER_PARAM_OPENGL_INIT_PARAMS,
                ffi::MPV_RENDER_PARAM_WL_DISPLAY,
                ffi::MPV_RENDER_PARAM_ADVANCED_CONTROL,
                ffi::MPV_RENDER_PARAM_INVALID,
            ]
        );
        assert_eq!(
            unsafe { *params[3].data.cast::<c_int>() },
            1,
            "advanced control routes GPU screenshots through the render thread"
        );
        assert!(params[4].data.is_null());
    }

    #[test]
    fn software_render_context_uses_only_the_sw_api_parameter() {
        let params = software_render_context_parameters();
        assert_eq!(
            params
                .iter()
                .map(|parameter| parameter.param_type)
                .collect::<Vec<_>>(),
            vec![
                ffi::MPV_RENDER_PARAM_API_TYPE,
                ffi::MPV_RENDER_PARAM_INVALID,
            ]
        );
        assert_eq!(unsafe { CStr::from_ptr(params[0].data.cast()) }, c"sw");
        assert!(params[1].data.is_null());
    }

    #[test]
    fn software_render_format_matches_cairo_rgb24_native_byte_order() {
        assert_eq!(
            software_render_format(),
            if cfg!(target_endian = "little") {
                "bgr0"
            } else {
                "0rgb"
            }
        );
    }

    #[test]
    fn software_render_surface_validation_fails_before_calling_libmpv() {
        let context = NonNull::<ffi::mpv_render_context>::dangling();
        assert!(matches!(
            render_software_frame(context, 4, 3, 15, &mut [0; 48]),
            Err(MpvError::InvalidSoftwareSurface)
        ));
        assert!(matches!(
            render_software_frame(context, 4, 3, 16, &mut [0; 47]),
            Err(MpvError::InvalidSoftwareSurface)
        ));
    }

    #[test]
    fn native_wayland_display_retains_its_owner_until_drop() {
        struct Owner(Rc<Cell<bool>>);

        impl Drop for Owner {
            fn drop(&mut self) {
                self.0.set(true);
            }
        }

        let dropped = Rc::new(Cell::new(false));
        let display = unsafe {
            NativeWaylandDisplay::new(NonNull::<c_void>::dangling(), Owner(Rc::clone(&dropped)))
        };
        assert!(!dropped.get());
        drop(display);
        assert!(dropped.get());
    }

    fn write_codec_neutral_media_fixture(path: &Path) -> VideoDimensions {
        write_picture(path, 16, 9)
    }

    fn write_picture(path: &Path, width: i32, height: i32) -> VideoDimensions {
        let dimensions = VideoDimensions { width, height };
        let mut ppm = format!("P6\n{} {}\n255\n", dimensions.width, dimensions.height).into_bytes();
        ppm.resize(
            ppm.len() + (dimensions.width * dimensions.height * 3) as usize,
            0x20,
        );
        fs::write(path, ppm).expect("portable pixmap fixture should be written");
        dimensions
    }

    fn wait_for_command_reply(mpv: &Mpv, request_id: u64) -> Option<c_int> {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Some(error) = mpv.take_lifecycle_events().into_iter().find_map(|event| {
                if let MpvEvent::CommandReply {
                    request_id: reply_id,
                    error,
                } = event
                    && reply_id == request_id
                {
                    return Some(error);
                }
                None
            }) {
                return Some(error);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    }

    fn assert_same_stem_sidecar_autoloaded(extension: &str, contents: &str, expected_codec: &str) {
        let case = format!("same-stem-{extension}");
        let test_name = match extension {
            "srt" => "player::tests::exact_same_stem_srt_sidecar_is_autoloaded",
            "vtt" => "player::tests::exact_same_stem_webvtt_sidecar_is_autoloaded",
            _ => panic!("unsupported sidecar extension {extension}"),
        };
        if !enter_real_mpv_case(&case, test_name) {
            return;
        }
        let root = unique_temp_dir(&format!("okp-mpv-{extension}-autoload"));
        let media = root.path().join("movie.ppm");
        write_codec_neutral_media_fixture(&media);
        fs::write(root.path().join(format!("movie.{extension}")), contents)
            .expect("subtitle sidecar should be written");

        let options = [
            ("vo".to_owned(), "null".to_owned()),
            ("ao".to_owned(), "null".to_owned()),
            // Null outputs can consume the short fixture faster than a busy
            // parallel test process polls the pump. Keep the loaded track list
            // stable instead of racing end-of-file cleanup.
            ("pause".to_owned(), "yes".to_owned()),
        ];
        let mut mpv = Mpv::new_with_options("no", &options)
            .expect("libmpv must be loadable for okp-mpv tests");
        mpv.start_event_pump_without_audio_devices();
        mpv.load_file(&media).expect("media fixture should load");

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut tracks = Vec::new();
        while Instant::now() < deadline {
            tracks = mpv.observed_tracks();
            if tracks.iter().any(|track| {
                track.kind == TrackKind::Subtitle
                    && track.external
                    && track.codec.as_deref() == Some(expected_codec)
            }) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        assert!(
            tracks.iter().any(|track| {
                track.kind == TrackKind::Subtitle
                    && track.external
                    && track.codec.as_deref() == Some(expected_codec)
            }),
            "expected same-stem .{extension} sidecar as external {expected_codec} track, got {tracks:?}"
        );

        drop(mpv);
        root.close()
            .expect("sidecar fixture directory should be removed");
    }

    #[test]
    fn exact_same_stem_srt_sidecar_is_autoloaded() {
        assert_same_stem_sidecar_autoloaded(
            "srt",
            "1\n00:00:00,000 --> 00:00:02,000\nSRT SIDECAR\n",
            "subrip",
        );
    }

    #[test]
    fn load_file_entry_stamps_distinct_entry_ids_on_endfile() {
        if !enter_real_mpv_case(
            "load-file-entry-id",
            "player::tests::load_file_entry_stamps_distinct_entry_ids_on_endfile",
        ) {
            return;
        }
        let root = unique_temp_dir("okp-mpv-entry-id");
        let clip_a = root.path().join("a.avi");
        let clip_b = root.path().join("b.avi");
        write_codec_neutral_media_fixture(&clip_a);
        write_codec_neutral_media_fixture(&clip_b);

        let options = vec![
            ("vo".to_owned(), "null".to_owned()),
            ("ao".to_owned(), "null".to_owned()),
            ("pause".to_owned(), "yes".to_owned()),
        ];
        let mut mpv = Mpv::new_with_options("no", &options).unwrap();
        mpv.start_event_pump_without_audio_devices();

        let entry_a = mpv
            .load_file_entry(&clip_a)
            .expect("load_file_entry for clip A should succeed")
            .expect("libmpv should assign a playlist_entry_id for clip A");
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut loaded_a = false;
        while !loaded_a {
            for event in mpv.take_lifecycle_events_with_entries() {
                if matches!(event.event, MpvEvent::FileLoaded { .. })
                    && event.playlist_entry_id == Some(entry_a)
                {
                    loaded_a = true;
                }
            }
            if !loaded_a {
                assert!(Instant::now() < deadline, "clip A failed to load");
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        let entry_b = mpv
            .load_file_entry(&clip_b)
            .expect("load_file_entry for clip B should succeed")
            .expect("libmpv should assign a playlist_entry_id for clip B");
        assert!(
            entry_b > entry_a,
            "second load must receive a higher playlist_entry_id ({entry_b} > {entry_a})"
        );

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut saw_end_a = false;
        let mut saw_load_b = false;
        while !(saw_end_a && saw_load_b) {
            for event in mpv.take_lifecycle_events_with_entries() {
                match event.event {
                    MpvEvent::EndFile { .. } if event.playlist_entry_id == Some(entry_a) => {
                        saw_end_a = true;
                    }
                    MpvEvent::FileLoaded { .. } if event.playlist_entry_id == Some(entry_b) => {
                        saw_load_b = true;
                    }
                    _ => {}
                }
            }
            if !(saw_end_a && saw_load_b) {
                assert!(
                    Instant::now() < deadline,
                    "expected EndFile for A ({saw_end_a}) and FileLoaded for B ({saw_load_b})"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    /// Two seconds of silence with a performer, an album and a title.
    fn write_tagged_song(path: &Path) {
        let mut list = b"INFO".to_vec();
        for (id, text) in [
            (b"INAM", "Private Title"),
            (b"IART", "Private Artist"),
            (b"IPRD", "Private Album"),
        ] {
            let mut text = text.as_bytes().to_vec();
            text.resize((text.len() + 2) & !1, 0);
            list.extend_from_slice(id);
            list.extend_from_slice(&(text.len() as u32).to_le_bytes());
            list.extend_from_slice(&text);
        }
        let sound = vec![0_u8; 32_000];
        let mut wav = b"RIFF".to_vec();
        wav.extend_from_slice(&((36 + 8 + list.len() + sound.len()) as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16_u32.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&8_000_u32.to_le_bytes());
        wav.extend_from_slice(&16_000_u32.to_le_bytes());
        wav.extend_from_slice(&2_u16.to_le_bytes());
        wav.extend_from_slice(&16_u16.to_le_bytes());
        for (id, bytes) in [(b"LIST", &list), (b"data", &sound)] {
            wav.extend_from_slice(id);
            wav.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            wav.extend_from_slice(bytes);
        }
        fs::write(path, wav).unwrap();
    }

    #[test]
    fn light_scaling_is_taken_back_and_leaves_the_viewers_choice_alone() {
        let read = |mpv: &Mpv, name: &str| mpv.reader().get_string(name).unwrap();
        // The writes are queued, so the engine takes them a moment later.
        let becomes = |mpv: &Mpv, name: &str, wanted: &str| {
            let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while read(mpv, name).as_deref() != Some(wanted) {
                assert!(
                    std::time::Instant::now() < end,
                    "{name} stayed {:?}",
                    read(mpv, name)
                );
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        let mut mpv = Mpv::new_headless_with_options(&[]).unwrap();
        let default = read(&mpv, "options/scale").expect("a default scaler");
        assert!(mpv.usual_scaling.contains(&("scale", default)));
        // The default may be bilinear itself, as in the libmpv of the Mac app. Start from
        // another scaler, so that both changes can be seen everywhere.
        let usual = "spline36";
        mpv.command_async(&["set", "scale", usual]).unwrap();
        becomes(&mpv, "options/scale", usual);
        for (name, value) in &mut mpv.usual_scaling {
            if *name == "scale" {
                *value = usual.to_owned();
            }
        }
        assert!(mpv.set_light_scaling(true));
        assert!(!mpv.set_light_scaling(true), "already light");
        for (name, value) in okp_core::render_load::LIGHT_SCALING {
            // Chroma has no scaler of its own by default and takes that of `scale`.
            if mpv.usual_scaling.iter().any(|(usual, _)| usual == name) {
                becomes(&mpv, &format!("options/{name}"), value);
            }
        }
        assert!(mpv.set_light_scaling(false));
        becomes(&mpv, "options/scale", usual);

        let own = [("scale".to_owned(), "spline36".to_owned())];
        let mpv = Mpv::new_headless_with_options(&own).unwrap();
        assert!(!mpv.set_light_scaling(true));
        assert_eq!(read(&mpv, "options/scale").as_deref(), Some("spline36"));
    }

    #[test]
    fn the_tags_of_a_song_go_with_it_and_its_title_stays_out_of_the_sound_stream() {
        if !enter_real_mpv_case(
            "song-tags",
            "player::tests::the_tags_of_a_song_go_with_it_and_its_title_stays_out_of_the_sound_stream",
        ) {
            return;
        }
        let root = unique_temp_dir("okp-mpv-song-tags");
        let song = root.path().join("song.wav");
        write_tagged_song(&song);
        let options = [
            ("ao".to_owned(), "null".to_owned()),
            ("pause".to_owned(), "yes".to_owned()),
            // A preset does not bring the name back.
            ("title".to_owned(), "${media-title}".to_owned()),
        ];
        let mut mpv = Mpv::new_headless_with_options(&options).unwrap();
        mpv.start_event_pump_without_audio_devices();
        let until = |what: &str, done: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !done() {
                assert!(Instant::now() < deadline, "never happened: {what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let is_tagged = || {
            mpv.observed_audio_metadata()
                .is_some_and(|tags| tags.artist.as_deref() == Some("Private Artist"))
        };
        // Repeat One: the same song again keeps them all the way.
        mpv.load_file_async(&song).unwrap();
        mpv.set_media_source(Some(song.clone()));
        until("the tags are read", &is_tagged);
        let _ = mpv.take_lifecycle_events();
        mpv.set_paused(false).unwrap();
        until("it ends", &|| {
            let mut events = mpv.take_lifecycle_events().into_iter();
            events.any(|event| matches!(event, MpvEvent::EndFile { reason, .. } if reason.is_eof()))
        });
        assert!(is_tagged());
        mpv.load_file_async(&song).unwrap();
        assert!(is_tagged());
        mpv.set_paused(true).unwrap();
        mpv.stop_sync().unwrap();
        mpv.set_media_source(None);

        type Leave = fn(&Mpv, &Path);
        let ways: [(&str, bool, Leave); 4] = [
            ("stopped", true, |mpv, _| mpv.stop().unwrap()),
            ("stopped at once", true, |mpv, _| mpv.stop_sync().unwrap()),
            ("another load", true, |mpv, root| {
                // Whatever comes of it, the song is over.
                let _ = mpv.load_file_async(&root.join("gone.wav"));
            }),
            // As a read that was under way sees it.
            ("the engine alone", false, |mpv, _| {
                mpv.command(&["stop"]).unwrap();
            }),
        ];
        for (how, at_once, leave) in ways {
            mpv.load_file_async(&song).unwrap();
            until("the tags are read", &is_tagged);
            let reader = RawReader::new(mpv.handle);
            assert_eq!(
                reader.get_string("media-title").unwrap().as_deref(),
                Some("Private Title")
            );
            assert_eq!(
                reader.get_string("title").unwrap().as_deref(),
                Some("OK Player")
            );
            leave(&mpv, root.path());
            if at_once {
                assert!(mpv.observed_audio_metadata().is_none(), "{how}");
            }
            until(how, &|| mpv.observed_audio_metadata().is_none());
        }
    }

    #[test]
    fn languages_in_a_subs_folder_are_offered_and_only_the_preferred_one_comes_on() {
        if !enter_real_mpv_case(
            "subs-folder",
            "player::tests::languages_in_a_subs_folder_are_offered_and_only_the_preferred_one_comes_on",
        ) {
            return;
        }
        let root = unique_temp_dir("okp-mpv-subs-folder");
        let media = root.path().join("Film.ppm");
        write_codec_neutral_media_fixture(&media);
        fs::create_dir(root.path().join("Subs")).unwrap();
        for name in ["2_Arabic.srt", "3_English.srt", "4_Hebrew.srt"] {
            let cue = "1\n00:00:00,000 --> 00:00:02,000\nCUE\n";
            fs::write(root.path().join("Subs").join(name), cue).unwrap();
        }
        let cue = "1\n00:00:00,000 --> 00:00:02,000\nCUE\n";
        let forced = root.path().join("Subs/1_Hebrew.forced.srt");
        fs::write(&forced, cue).unwrap();
        let beside = |name: &str| root.path().join(name);
        for (neighbour, preferred, expected) in [
            (None, "", None),
            (None, "heb,he", Some("Hebrew")),
            (Some("Film.en.srt"), "heb,he", Some("Hebrew")),
            (Some("Film.en.srt"), "", Some("English")),
            (Some("Film.srt"), "heb,he", Some("Film.srt")),
            (Some("Film.scribe.srt"), "heb,he", Some("Scribe")),
        ] {
            for name in ["Film.en.srt", "Film.srt", "Film.scribe.srt"] {
                if neighbour == Some(name) {
                    fs::write(beside(name), cue).unwrap();
                } else if beside(name).exists() {
                    fs::remove_file(beside(name)).unwrap();
                }
            }
            let options = [
                ("vo", "null"),
                ("ao", "null"),
                ("pause", "yes"),
                ("slang", preferred),
            ]
            .map(|(name, value)| (name.to_owned(), value.to_owned()));
            let mut mpv = Mpv::new_with_options("no", &options).unwrap();
            mpv.start_event_pump_without_audio_devices();
            mpv.load_file(&media).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            let subtitles = loop {
                let loaded = mpv
                    .take_lifecycle_events()
                    .iter()
                    .any(|event| matches!(event, MpvEvent::FileLoaded { .. }));
                if loaded {
                    let mut tracks = mpv.observed_tracks();
                    tracks.retain(|track| track.kind == TrackKind::Subtitle);
                    break tracks;
                }
                assert!(Instant::now() < deadline, "film failed to open");
                std::thread::sleep(Duration::from_millis(10));
            };
            let titles: Vec<_> = subtitles
                .iter()
                .filter_map(|t| t.title.as_deref())
                .collect();
            let folder = ["Arabic", "English", "Hebrew", "Hebrew (Forced)"];
            assert_eq!(titles[titles.len() - 4..], folder);
            let on = subtitles.iter().find(|track| track.selected);
            assert_eq!(
                on.and_then(|t| t.title.as_deref()),
                expected,
                "{subtitles:?}"
            );
        }
    }

    #[test]
    fn language_tagged_audio_sidecar_is_selectable_without_replacing_main_audio() {
        if !enter_real_mpv_case(
            "audio-sidecar",
            "player::tests::language_tagged_audio_sidecar_is_selectable_without_replacing_main_audio",
        ) {
            return;
        }
        let root = unique_temp_dir("okp-mpv-audio-sidecar");
        let media = root.path().join("Film.mp4");
        let unflagged = root.path().join("Film.mkv");
        let sidecar = root.path().join("Film.ru.m4a");
        let encode = Command::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i", "color=s=64x36:r=10:d=3"])
            .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=3"])
            .args(["-f", "lavfi", "-i", "sine=frequency=880:duration=3"])
            .args(["-map", "0:v", "-map", "1:a", "-c:v", "mpeg4", "-c:a", "aac"])
            .arg(&media)
            .args(["-map", "0:v", "-map", "1:a", "-c:v", "mpeg4", "-c:a", "aac"])
            .args(["-disposition:a:0", "0"])
            .arg(&unflagged)
            .args(["-map", "2:a", "-c:a", "aac", "-disposition:a:0", "default"])
            .arg(&sidecar)
            .status()
            .expect("ffmpeg is required for this test");
        assert!(encode.success());
        fs::write(
            root.path().join("Film.ru.srt"),
            "1\n00:00:00,000 --> 00:00:02,000\nSUBTITLE\n",
        )
        .unwrap();

        let open = |media: &Path, option: Option<(&str, &str)>| {
            let mut options = vec![
                ("vo".to_owned(), "null".to_owned()),
                ("ao".to_owned(), "null".to_owned()),
                ("pause".to_owned(), "yes".to_owned()),
            ];
            if let Some((name, value)) = option {
                options.push((name.to_owned(), value.to_owned()));
            }
            let mut mpv = Mpv::new_with_options("no", &options).unwrap();
            mpv.start_event_pump_without_audio_devices();
            mpv.load_file(media).unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            while !mpv
                .take_lifecycle_events()
                .iter()
                .any(|event| matches!(event, MpvEvent::FileLoaded { .. }))
            {
                assert!(Instant::now() < deadline, "video failed to open");
                std::thread::sleep(Duration::from_millis(10));
            }
            mpv
        };
        let mpv = open(&media, None);
        let tracks = mpv.observed_tracks();
        let audio: Vec<_> = tracks
            .iter()
            .filter(|t| t.kind == TrackKind::Audio)
            .collect();
        assert_eq!(audio.len(), 2, "{tracks:?}");
        assert!(audio[0].selected && !audio[0].external);
        let russian = audio[1];
        assert!(russian.external && !russian.selected);
        assert_eq!(russian.title.as_deref(), Some("Russian"));
        assert_eq!(russian.lang.as_deref(), Some("ru"));
        assert!(
            tracks
                .iter()
                .any(|t| t.kind == TrackKind::Subtitle && t.external)
        );
        mpv.select_audio(Some(russian.id)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !mpv
            .observed_tracks()
            .iter()
            .any(|t| t.kind == TrackKind::Audio && t.external && t.selected)
        {
            assert!(
                Instant::now() < deadline,
                "external audio should be selectable"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(mpv);

        for (option, prefer_external) in [(None, false), (Some(("alang", "rus")), true)] {
            let mpv = open(&unflagged, option);
            let tracks = mpv.observed_tracks();
            let audio: Vec<_> = tracks
                .iter()
                .filter(|t| t.kind == TrackKind::Audio)
                .collect();
            assert_eq!(audio.len(), 2, "{tracks:?}");
            // mpv 0.36 keeps the M4A disposition. In 0.41 audio-add takes
            // it from the command flags instead. Selection must agree on both.
            assert!(!audio[0].default && !audio[0].external, "{tracks:?}");
            assert!(audio[1].external, "{tracks:?}");
            assert_eq!(audio[1].title.as_deref(), Some("Russian"));
            assert_eq!(audio[0].selected, !prefer_external, "{tracks:?}");
            assert_eq!(audio[1].selected, prefer_external, "{tracks:?}");
        }

        for (option, audio, subtitles) in [
            ("audio-file-auto", false, true),
            ("sub-auto", true, false),
            ("autoload-files", false, false),
        ] {
            let mpv = open(&media, Some((option, "no")));
            let tracks = mpv.observed_tracks();
            let external = |kind| {
                tracks
                    .iter()
                    .any(|track| track.kind == kind && track.external)
            };
            assert_eq!(external(TrackKind::Audio), audio, "{option}: {tracks:?}");
            assert_eq!(
                external(TrackKind::Subtitle),
                subtitles,
                "{option}: {tracks:?}"
            );
        }
    }

    #[test]
    fn ass_override_boundary_preserves_authored_styles_with_legacy_fallback() {
        if !enter_real_mpv_case(
            "ass-override",
            "player::tests::ass_override_boundary_preserves_authored_styles_with_legacy_fallback",
        ) {
            return;
        }
        let mpv = test_mpv();

        assert_eq!(
            mpv.reader()
                .get_string("sub-ass-override")
                .expect("read primary ASS override mode")
                .as_deref(),
            Some("scale")
        );
        let secondary = mpv
            .reader()
            .get_string("secondary-sub-ass-override")
            .expect("read secondary ASS override mode when available");
        assert!(
            secondary.is_none() || secondary.as_deref() == Some("scale"),
            "supported secondary override must preserve native styling: {secondary:?}"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn subtitle_lines_follow_their_text_until_a_track_needs_the_left() {
        if !enter_real_mpv_case(
            "text-direction",
            "player::tests::subtitle_lines_follow_their_text_until_a_track_needs_the_left",
        ) {
            return;
        }
        let style = |mpv: &Mpv| {
            let value = mpv.reader().get_string("sub-ass-force-style");
            value.expect("read the style override").unwrap_or_default()
        };
        let mpv = test_mpv();
        assert_eq!(style(&mpv), "Encoding=-1");
        mpv.set_subtitle_layout(SubtitleLayout::KeepAuthored)
            .unwrap();
        assert_eq!(style(&mpv), "");
        mpv.set_subtitle_layout(SubtitleLayout::FollowText).unwrap();
        assert_eq!(style(&mpv), "Encoding=-1");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_track_is_laid_out_from_the_left_only_when_it_needs_that() {
        if !enter_real_mpv_case(
            "text-direction",
            "player::tests::a_track_is_laid_out_from_the_left_only_when_it_needs_that",
        ) {
            return;
        }
        let read = |mpv: &Mpv, name: &str| mpv.reader().get_string(name).ok().flatten();
        let mpv = test_mpv();
        let by_itself = read(&mpv, "options/sub-vsfilter-bidi-compat").is_some();
        assert!(mpv.offers_subtitle_text_direction());
        for (layout, compat, style) in [
            (
                SubtitleLayout::FromTheLeft,
                "yes",
                if by_itself { BUILD_ANEW } else { "" },
            ),
            (SubtitleLayout::KeepAuthored, "no", ""),
            (
                SubtitleLayout::FollowText,
                "no",
                if by_itself { "" } else { "Encoding=-1" },
            ),
        ] {
            mpv.set_subtitle_layout(layout).unwrap();
            if by_itself {
                assert_eq!(
                    read(&mpv, "options/sub-vsfilter-bidi-compat").as_deref(),
                    Some(compat)
                );
            }
            let set = read(&mpv, "options/sub-ass-force-style").unwrap_or_default();
            assert_eq!(set, style, "libmpv reads an empty list as nothing");
        }
        let own = [("sub-vsfilter-bidi-compat".to_owned(), "yes".to_owned())];
        if by_itself {
            let mpv = Mpv::new_with_options("no", &own).unwrap();
            assert!(!mpv.offers_subtitle_text_direction(), "the viewer decides");
        }
        // The same in a file that mpv.conf includes, where only the engine sees the names.
        let root = unique_temp_dir("okp-mpv-included-direction");
        let included = root.path().join("included.conf");
        for (line, offered) in [
            ("sub-ass-force-style=FontName=Arial", false),
            ("sub-vsfilter-bidi-compat=yes", false),
            ("sub-pos=90", true),
        ] {
            if line.contains("bidi") && !by_itself {
                continue;
            }
            fs::write(&included, format!("{line}\n")).unwrap();
            let include = ("include".to_owned(), included.to_str().unwrap().to_owned());
            let mpv = Mpv::new_with_options("no", &[include]).unwrap();
            assert_eq!(mpv.offers_subtitle_text_direction(), offered, "{line}");
        }
    }

    /// What the viewer sees, as the bytes of a picture: libmpv draws the same one for the same text.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_ass_file_is_drawn_as_its_own_styles_say_in_every_layout() {
        if !enter_real_mpv_case(
            "authored-direction",
            "player::tests::an_ass_file_is_drawn_as_its_own_styles_say_in_every_layout",
        ) {
            return;
        }
        let root = unique_temp_dir("okp-mpv-authored-direction");
        let media = root.path().join("Film.ppm");
        write_picture(&media, 640, 360);
        let line = "\u{5e9}\u{5dc}\u{5d5}\u{5dd} \u{5e2}\u{5d5}\u{5dc}\u{5dd}.";
        let ass = |name: &str, encoding: i32, align: u8| {
            let path = root.path().join(name);
            let script = format!(
                "[Script Info]\nScriptType: v4.00+\nPlayResX: 640\nPlayResY: 360\n\n[V4+ Styles]\n\
                 Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, \
                 BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, \
                 BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
                 Style: Default,sans-serif,60,&H00FFFFFF,&H00FFFFFF,&H00000000,&H00000000,0,0,0,0,\
                 100,100,0,0,1,2,0,{align},10,10,10,{encoding}\n\n[Events]\n\
                 Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
                 Dialogue: 0,0:00:00.00,0:01:00.00,Default,,0,0,0,,{line}\n"
            );
            fs::write(&path, script).unwrap();
            path
        };
        let by_text = ass("by-text.ass", -1, 8);
        let from_left = ass("from-left.ass", 1, 8);
        let srt = root.path().join("typed.srt");
        fs::write(&srt, format!("1\n00:00:00,000 --> 00:01:00,000\n{line}\n")).unwrap();

        // A new engine for each picture: what it draws after going through `layouts`. The files come
        // with the film, because libmpv 0.37 draws none that is added to a picture standing still.
        let draw =
            |files: [Option<&Path>; 2], options: &[(&str, &str)], layouts: &[SubtitleLayout]| {
                let paths: Vec<_> = files
                    .into_iter()
                    .flatten()
                    .map(|path| path.to_str().unwrap())
                    .collect();
                let shown = files.iter().flatten().count();
                let slot = |number: usize| {
                    if shown < number {
                        "no".to_owned()
                    } else {
                        number.to_string()
                    }
                };
                let (paths, first, second) = (paths.join(":"), slot(1), slot(2));
                let options: Vec<_> = [("vo", "null"), ("ao", "null"), ("pause", "yes")]
                    .iter()
                    .chain([("image-display-duration", "inf"), ("sub-auto", "no")].iter())
                    .chain([("sub-files", paths.as_str()), ("sid", &first)].iter())
                    .chain([("secondary-sid", second.as_str())].iter())
                    .chain(options)
                    .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                    .collect();
                let mut mpv = Mpv::new_with_options("no", &options).unwrap();
                mpv.start_event_pump_without_audio_devices();
                mpv.load_file(&media).unwrap();
                let deadline = Instant::now() + Duration::from_secs(5);
                while !mpv
                    .take_lifecycle_events()
                    .iter()
                    .any(|event| matches!(event, MpvEvent::FileLoaded { .. }))
                {
                    assert!(Instant::now() < deadline, "film failed to open");
                    std::thread::sleep(Duration::from_millis(10));
                }
                let picture = root.path().join("shown.png");
                // There is no picture at first, and a change takes a moment: one that stays counts.
                let shot = || {
                    let deadline = Instant::now() + Duration::from_secs(5);
                    let (mut last, mut same) = (Vec::new(), 0);
                    while same < 3 {
                        assert!(Instant::now() < deadline, "no picture stays");
                        std::thread::sleep(Duration::from_millis(50));
                        let path = picture.to_str().unwrap();
                        if mpv
                            .command(&["screenshot-to-file", path, "subtitles"])
                            .is_err()
                        {
                            continue;
                        }
                        let now = fs::read(&picture).unwrap();
                        same = if now == last { same + 1 } else { 0 };
                        last = now;
                    }
                    last
                };
                let mut shown = shot();
                for layout in layouts {
                    mpv.set_subtitle_layout(*layout).unwrap();
                    // In a pause libmpv can show nothing after a second change, until it seeks,
                    // plays or gets a track chosen.
                    mpv.command(&["seek", "0", "absolute+exact"]).unwrap();
                    shown = shot();
                }
                shown
            };
        use SubtitleLayout::{FollowText, FromTheLeft, KeepAuthored};
        let empty = draw([None, None], &[], &[]);
        let alone = |file, layouts: &[_]| {
            let shown = draw([Some(file), None], &[], layouts);
            assert!(shown != empty, "nothing is drawn after {layouts:?}");
            shown
        };
        let authored = alone(&by_text, &[]);
        assert!(
            authored != alone(&from_left, &[]),
            "the picture does not tell the direction"
        );
        assert!(authored == alone(&by_text, &[KeepAuthored]));

        let probe = Mpv::new_with_options("no", &[]).unwrap();
        let compat = "sub-vsfilter-bidi-compat";
        if !matches!(
            probe.reader().get_string(&format!("options/{compat}")),
            Ok(Some(_))
        ) {
            eprintln!("{SKIPPED}layouts beside an ASS file: this libmpv has one style for all");
            return;
        }
        for layouts in [
            &[FollowText][..],
            &[FromTheLeft],
            &[FromTheLeft, KeepAuthored],
        ] {
            assert!(authored == alone(&by_text, layouts), "{layouts:?}");
        }
        // A text file does change, on the screen and back.
        let left = draw([Some(&srt), None], &[(compat, "yes")], &[]);
        let follows = draw([Some(&srt), None], &[(compat, "no")], &[]);
        assert!(left != follows);
        assert!(left == alone(&srt, &[FromTheLeft]));
        assert!(left == alone(&srt, &[FollowText, FromTheLeft]));
        assert!(follows == alone(&srt, &[FromTheLeft, FollowText]));
        // Together: the ASS file keeps its direction beside a text file laid out from the left.
        for pair in [[&srt, &by_text], [&by_text, &srt]] {
            let pair = pair.map(|path| Some(path.as_path()));
            let both = draw(pair, &[(compat, "yes")], &[]);
            assert!(both == draw(pair, &[], &[KeepAuthored, FromTheLeft]));
            assert!(both != draw(pair, &[], &[KeepAuthored]));
        }
    }

    /// #1809: the viewer chose another text, or Off, just before the layout changes. Every libmpv can
    /// do this, though only an older one needs it.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_subtitle_that_stays_is_the_one_that_the_engine_has() {
        if !enter_real_mpv_case(
            "staying-subtitle",
            "player::tests::the_subtitle_that_stays_is_the_one_that_the_engine_has",
        ) {
            return;
        }
        let root = unique_temp_dir("okp-mpv-staying");
        let media = root.path().join("Film.ppm");
        write_picture(&media, 640, 360);
        let files = ["a.srt", "b.srt", "c.srt"].map(|name| {
            let path = root.path().join(name);
            fs::write(&path, "1\n00:00:00,000 --> 00:01:00,000\nA line\n").unwrap();
            path.to_str().unwrap().to_owned()
        });
        let files = files.join(":");
        let options = [
            ("vo", "null"),
            ("ao", "null"),
            ("pause", "yes"),
            ("image-display-duration", "inf"),
            ("sub-auto", "no"),
            ("sub-files", files.as_str()),
            ("sid", "1"),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned()));
        let mut mpv = Mpv::new_with_options("no", &options).unwrap();
        mpv.start_event_pump_without_audio_devices();
        mpv.load_file(&media).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !mpv
            .take_lifecycle_events()
            .iter()
            .any(|event| matches!(event, MpvEvent::FileLoaded { .. }))
        {
            assert!(Instant::now() < deadline, "film failed to open");
            std::thread::sleep(Duration::from_millis(10));
        }
        let has = |slot: &str| mpv.reader().get_string(slot).unwrap().unwrap();
        let mut layouts = [SubtitleLayout::KeepAuthored, SubtitleLayout::FollowText]
            .into_iter()
            .cycle();
        for (first, second) in [("2", "no"), ("no", "no"), ("1", "3"), ("no", "3")] {
            mpv.command(&["set", "secondary-sid", "no"]).unwrap();
            mpv.command(&["set", "sid", first]).unwrap();
            mpv.command(&["set", "secondary-sid", second]).unwrap();
            for place in [SubtitlePlace::First, SubtitlePlace::Second] {
                let layout = layouts.next().unwrap();
                mpv.set_subtitle_layout_and_read_again(layout, place, None)
                    .unwrap();
                assert_eq!(mpv.subtitle_layout(), layout);
                assert_eq!(
                    (&*has("sid"), &*has("secondary-sid")),
                    (first, second),
                    "{place:?}"
                );
            }
        }
    }

    #[test]
    fn a_utf16_import_prepared_after_its_owner_closed_never_reaches_the_next_file() {
        if !enter_real_mpv_case(
            "late-utf16",
            "player::tests::a_utf16_import_prepared_after_its_owner_closed_never_reaches_the_next_file",
        ) {
            return;
        }
        let root = unique_temp_dir("okp-mpv-late-utf16");
        let mut mpv = test_mpv();
        mpv.start_event_pump_without_audio_devices();
        let load = |name| {
            let song = root.path().join(name);
            write_silent_wav(&song);
            mpv.load_file(&song).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !mpv
                .take_lifecycle_events()
                .iter()
                .any(|event| matches!(event, MpvEvent::FileLoaded { .. }))
            {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        load("first.wav");
        let path = root.path().join("extra.srt");
        let cue = "\u{feff}1\n00:00:00,000 --> 00:00:05,000\nВы здесь?\n\n";
        fs::write(
            &path,
            cue.encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>(),
        )
        .unwrap();
        let path = path.to_str().unwrap();
        // Run the exact worker task only once the next song has its own copy.
        let late = mpv.pump.as_ref().unwrap().prepare_subtitle(
            41,
            path,
            format!("extra.srt{IMPORT_TAG}41"),
            "",
            None,
        );
        load("second.wav");
        mpv.import_subtitle_async(path, "", "", 42).unwrap();
        assert_eq!(wait_for_command_reply(&mpv, 42), Some(0));
        let before = mpv.reader().tracks().unwrap();
        assert_eq!(
            before
                .iter()
                .filter(|t| t.kind == TrackKind::Subtitle)
                .count(),
            1
        );
        late();
        assert!(wait_for_command_reply(&mpv, 41).is_some_and(|error| error < 0));
        assert_eq!(mpv.reader().tracks().unwrap(), before);
    }

    #[test]
    fn an_untitled_import_without_a_pump_keeps_the_native_file_label() {
        if !enter_real_mpv_case(
            "untitled-no-pump",
            "player::tests::an_untitled_import_without_a_pump_keeps_the_native_file_label",
        ) {
            return;
        }
        let root = unique_temp_dir("okp-mpv-label");
        let song = root.path().join("Film.wav");
        write_silent_wav(&song);
        let mpv = test_mpv();
        mpv.load_file(&song).unwrap();
        let wait = |wanted| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                // Without a pump the test owns the event queue.
                let event = unsafe { &*ffi::mpv_wait_event(mpv.handle.as_ptr(), 0.1) };
                if event.event_id == wanted
                    && (wanted != ffi::MPV_EVENT_COMMAND_REPLY || event.reply_userdata == 41)
                {
                    assert!(event.error >= 0);
                    return;
                }
                assert!(Instant::now() < deadline, "missing event {wanted}");
            }
        };
        wait(ffi::MPV_EVENT_FILE_LOADED);
        let file = root.path().join("my subtitles.srt");
        fs::write(&file, "1\n00:00:00,000 --> 00:00:05,000\nHello\n\n").unwrap();
        mpv.import_subtitle_async(file.to_str().unwrap(), "", "", 41)
            .unwrap();
        wait(ffi::MPV_EVENT_COMMAND_REPLY);
        let reader = mpv.reader();
        let tracks = reader.tracks().unwrap();
        let index = tracks
            .iter()
            .position(|track| track.kind == TrackKind::Subtitle)
            .unwrap();
        let raw = reader
            .get_string(&format!("track-list/{index}/title"))
            .unwrap();
        assert_eq!(raw.as_deref(), Some("my subtitles.srt"));
        assert_eq!(tracks[index].title, raw);
        assert_eq!(
            reader.info_tracks().unwrap()[index].title,
            "my subtitles.srt"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_utf_16_file_keeps_the_first_letter_of_every_line() {
        if !enter_real_mpv_case(
            "utf-16-subtitles",
            "player::tests::a_utf_16_file_keeps_the_first_letter_of_every_line",
        ) {
            return;
        }
        let dir = unique_temp_dir("okp-mpv-utf-16");
        let song = dir.path().join("Film.wav");
        write_silent_wav(&song);
        let text = "Вы не видели?\nОна здесь.\nראית? 🙂";
        let cue = format!("1\n00:00:00,000 --> 00:00:04,000\n{text}\n");
        let write = |name: &str, mark: [u8; 2], unit: fn(u16) -> [u8; 2]| {
            let path = dir.path().join(name);
            let units = cue.encode_utf16().flat_map(unit);
            fs::write(&path, mark.into_iter().chain(units).collect::<Vec<_>>()).unwrap();
            path
        };
        // One comes with the film, and the others are added by hand.
        write("Film.srt", [0xff, 0xfe], u16::to_le_bytes);
        let big = write("big.srt", [0xfe, 0xff], u16::to_be_bytes);
        let plain = dir.path().join("plain.srt");
        fs::write(&plain, &cue).unwrap();
        let mut mpv = test_mpv();
        // As in the app: the files beside a film are then found and added by okp-mpv.
        mpv.start_event_pump_without_audio_devices();
        let shown = || {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let shown = mpv.reader().get_string("sub-text").ok().flatten();
                if shown.as_deref().is_some_and(|shown| !shown.is_empty())
                    || Instant::now() > deadline
                {
                    return shown.unwrap_or_default();
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        mpv.load_file(&song).unwrap();
        assert_eq!(shown(), text, "beside the film");
        for path in [&big, &plain] {
            mpv.select_subtitle(None).unwrap();
            mpv.add_subtitle_file(path).unwrap();
            assert_eq!(shown(), text, "{path:?}");
        }
        // The way of the app: libmpv answers when it has the file, and the first look is spoiled.
        let again = write("again.srt", [0xff, 0xfe], u16::to_le_bytes);
        mpv.select_subtitle(None).unwrap();
        mpv.add_subtitle_file_async(again.to_str().unwrap(), 41)
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while shown() != text && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(shown(), text, "in the background");
        let of_file = || {
            let tracks = mpv.reader().tracks().unwrap().into_iter();
            tracks
                .filter(|track| track.external_filename.as_deref() == again.to_str())
                .count()
        };
        while of_file() > 1 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(of_file(), 1, "the spoiled one is gone");
        let usual = mpv.reader().get_string("options/sub-codepage").unwrap();
        assert_eq!(
            usual.as_deref(),
            Some("auto"),
            "the next file is looked at as before"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_volume_that_stops_responding_holds_no_events_and_loses_no_subtitle() {
        if !enter_real_mpv_case(
            "utf-16-stuck",
            "player::tests::a_volume_that_stops_responding_holds_no_events_and_loses_no_subtitle",
        ) {
            return;
        }
        fn gone(path: &Path) -> bool {
            fs::remove_file(path).unwrap();
            true
        }
        fn stuck(_: &Path) -> bool {
            loop {
                std::thread::park();
            }
        }
        let dir = unique_temp_dir("okp-mpv-utf-16-stuck");
        let song = dir.path().join("Film.wav");
        write_silent_wav(&song);
        let mut mpv = test_mpv();
        mpv.start_event_pump_without_audio_devices();
        mpv.load_file(&song).unwrap();
        let until = |what: &str, done: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !done() {
                assert!(Instant::now() < deadline, "{what}");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        // Until the film is open, libmpv may refuse a subtitle file.
        until("the film", &|| {
            mpv.take_lifecycle_events()
                .iter()
                .any(|event| matches!(event, MpvEvent::FileLoaded { .. }))
        });
        let add = |name: &str, request: u64, read: fn(&Path) -> bool| {
            let path = dir.path().join(name);
            let cue = "1\n00:00:00,000 --> 00:00:04,000\nHello\n";
            fs::write(&path, cue).unwrap();
            mpv.pump.as_ref().unwrap().read_subtitles_with(read);
            mpv.add_subtitle_file_async(path.to_str().unwrap(), request)
                .unwrap();
            until("the reply", &|| {
                mpv.take_lifecycle_events().iter().any(|event| match event {
                    MpvEvent::CommandReply { request_id, error } if *request_id == request => {
                        assert_eq!(*error, 0, "{name} is added");
                        true
                    }
                    _ => false,
                })
            });
        };
        let selected = || {
            let tracks = mpv.reader().tracks().unwrap();
            let subtitles: Vec<_> = tracks
                .into_iter()
                .filter(|track| track.kind == TrackKind::Subtitle)
                .collect();
            let selected = subtitles.iter().find(|track| track.selected);
            (
                subtitles.len(),
                selected.and_then(|track| track.title.clone()),
            )
        };
        // The second loading fails: the track the viewer has stays.
        add("first.srt", 51, gone);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(selected(), (1, Some("first.srt".to_owned())));
        // The viewer turns to Off while the file is read: the new track does not turn it on again.
        static TURNED: AtomicBool = AtomicBool::new(false);
        fn after_the_turn(_: &Path) -> bool {
            while !TURNED.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
            true
        }
        add("turned.srt", 53, after_the_turn);
        let before = mpv.reader().tracks().unwrap();
        mpv.select_subtitle(None).unwrap();
        TURNED.store(true, Ordering::SeqCst);
        until("the second track", &|| {
            let tracks = mpv.reader().tracks().unwrap();
            tracks.len() == before.len()
                && tracks
                    .iter()
                    .map(|track| track.id)
                    .ne(before.iter().map(|track| track.id))
        });
        assert_eq!(selected(), (2, None));
        // The volume is silent: events go on, and so does the way out.
        add("second.srt", 52, stuck);
        assert_eq!(selected(), (3, Some("second.srt".to_owned())));
        mpv.set_speed(1.5).unwrap();
        until("events go on", &|| {
            (mpv.pump.as_ref().unwrap().speed() - 1.5).abs() < 1e-6
        });
        let started = Instant::now();
        drop(mpv);
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn paused_exact_seeks_highlight_all_18_lyric_lines() {
        if !enter_real_mpv_case(
            "paused-lyric-seeks",
            "player::tests::paused_exact_seeks_highlight_all_18_lyric_lines",
        ) {
            return;
        }
        let dir = unique_temp_dir("okp-mpv-paused-lyrics");
        let audio = dir.path().join("lyrics.mp3");
        assert!(
            Command::new("ffmpeg")
                .args([
                    "-nostdin",
                    "-loglevel",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=440:sample_rate=44100:duration=30",
                    "-c:a",
                    "libmp3lame",
                    "-b:a",
                    "64k",
                    "-fflags",
                    "+bitexact",
                ])
                .arg(&audio)
                .status()
                .expect("ffmpeg is required for this test")
                .success()
        );

        // Use the same timestamps and sample rate as the lyrics-sidecar verifier.
        let lrc = "[00:00.20]01\n[00:01]02\n[00:02]03\n[00:03]04\n[00:04]05\n\
                   [00:05]06\n[00:06]07\n[00:07]08\n[00:08]\n[00:09]10\n\
                   [00:10.50]11\n[00:12]12\n[00:13.50]13\n[00:15]14\n\
                   [00:16.50]15\n[00:18]16\n[00:20]17\n[00:22]18";
        let lines = okp_core::lrc::parse(Some(lrc)).lines;
        assert_eq!(lines.len(), 18);

        let mut mpv = test_mpv();
        mpv.start_event_pump_without_audio_devices();
        mpv.load_file(&audio).unwrap();
        let reader = mpv.reader();
        let deadline = Instant::now() + Duration::from_secs(5);
        while reader.get_double("time-pos").ok().flatten().is_none() {
            assert!(Instant::now() < deadline, "audio did not load");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(reader.get_flag("pause").unwrap(), Some(true));

        let mut mismatches = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            let target = line.time_seconds;
            mpv.command(&["seek", &target.to_string(), "absolute+exact"])
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            let position = loop {
                if let Some(at) = reader.get_double("time-pos").ok().flatten()
                    && (at - target).abs() < 0.001
                    && reader.get_flag("seeking").unwrap() == Some(false)
                {
                    break at;
                }
                assert!(Instant::now() < deadline, "seek to {target} did not settle");
                std::thread::sleep(Duration::from_millis(10));
            };
            let active = okp_core::lrc::active_index(&lines, position);
            if active != Some(index) {
                mismatches.push((index, target, position, active));
            }
        }
        assert!(
            mismatches.is_empty(),
            "(row, target, time-pos, active): {mismatches:?}"
        );
    }

    /// The server's file goes to libmpv as it is, so what a damaged cue does there matters.
    #[test]
    fn cues_beside_a_damaged_one_keep_their_time_and_lines() {
        if !enter_real_mpv_case(
            "damaged-cues",
            "player::tests::cues_beside_a_damaged_one_keep_their_time_and_lines",
        ) {
            return;
        }
        let dir = unique_temp_dir("okp-mpv-damaged-cues");
        let song = dir.path().join("Film.wav");
        write_silent_wav(&song);
        // Eight seconds instead of a half: only the two lengths in the header change.
        let mut wav = fs::read(&song).unwrap();
        wav.resize(44 + 128_000, 0);
        wav[4..8].copy_from_slice(&(36u32 + 128_000).to_le_bytes());
        wav[40..44].copy_from_slice(&128_000u32.to_le_bytes());
        fs::write(&song, wav).unwrap();
        let text = "1\n00:00:01,000 --> 00:00:02,000\nПервая\n\n\
            2\n00:00:02,100 --> 00:00:02,200\n\n\
            3\n00:00:02,300 --> 00:00:02,100\nНазад\n\n\
            4\n00:00:03,000 --> 00:00:04,000\n- Да.\n\n- Нет.\n\n\
            5\n00:00:05,000 --> 00:00:06,000\n- מי שם?\n- אני.\n";
        let text = okp_core::srt::without_reversed_cues(text);
        fs::write(dir.path().join("Film.srt"), &*text).unwrap();
        let mut mpv = test_mpv();
        mpv.start_event_pump_without_audio_devices();
        mpv.load_file(&song).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while mpv.reader().get_string("sub-text").ok().flatten().is_none()
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        // Paused, so what is right after a seek stays. A wrong text is still there at the end.
        let shown = |time: f64, right: &dyn Fn(&str) -> bool| {
            mpv.command(&["seek", &time.to_string(), "absolute+exact"])
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                let reader = mpv.reader();
                // In this order: at its target the seek has begun, and is over when it is not
                // `seeking` after that. During it there is no text.
                let at = reader.get_double("time-pos").ok().flatten();
                let there = at.is_some_and(|at| (at - time).abs() < 0.1)
                    && reader.get_flag("seeking").ok().flatten() == Some(false);
                let text = reader.get_string("sub-text").ok().flatten();
                let text = text.unwrap_or_default();
                if there && right(&text) || Instant::now() >= deadline {
                    return text;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let seen = [
            shown(1.5, &|text| text == "Первая"),
            shown(2.4, &str::is_empty),
            shown(3.5, &|text| text.starts_with("- Да.")),
            shown(4.5, &str::is_empty),
            shown(5.5, &|text| text == "- מי שם?\n- אני."),
        ];
        assert_eq!(seen[0], "Первая");
        assert_eq!(
            seen[1], "",
            "neither the empty cue nor the reversed one, which libmpv shows until the next"
        );
        assert!(seen[2].starts_with("- Да."), "{seen:?}");
        assert_eq!(seen[3], "", "{seen:?}");
        assert_eq!(seen[4], "- מי שם?\n- אני.");
    }

    #[test]
    fn optional_option_fallback_ignores_only_unknown_option_names() {
        assert!(optional_option_result(0).expect("success"));
        assert!(
            !optional_option_result(ffi::MPV_ERROR_OPTION_NOT_FOUND)
                .expect("an older libmpv may omit the optional setting")
        );
        assert!(matches!(
            optional_option_result(-7),
            Err(MpvError::LibMpv(-7))
        ));
    }

    #[test]
    fn curated_subtitle_style_options_apply_live() {
        if !enter_real_mpv_case(
            "curated-subtitle-style",
            "player::tests::curated_subtitle_style_options_apply_live",
        ) {
            return;
        }
        let mpv = test_mpv();
        mpv.set_subtitle_style(&[
            ("sub-border-style", "background-box"),
            ("sub-border-size", "2"),
            ("sub-shadow-offset", "4"),
            ("sub-back-color", "0.0/0.0/0.0/0.72"),
        ])
        .expect("curated style should apply");

        let border_style = mpv
            .reader()
            .get_string("sub-border-style")
            .expect("read border style when supported");
        assert!(
            border_style.is_none() || border_style.as_deref() == Some("background-box"),
            "unexpected border style {border_style:?}"
        );
        assert_eq!(
            mpv.reader()
                .get_double("sub-border-size")
                .expect("read border size"),
            Some(2.0)
        );
        assert_eq!(
            mpv.reader()
                .get_double("sub-shadow-offset")
                .expect("read background margin"),
            Some(4.0)
        );

        mpv.set_subtitle_style(&[
            ("sub-border-style", "outline-and-shadow"),
            ("sub-shadow-offset", "0"),
            ("sub-back-color", "#000000"),
        ])
        .expect("outline style should restore after the background box");
        if border_style.is_some() {
            assert_eq!(
                mpv.reader()
                    .get_string("sub-border-style")
                    .expect("read restored border style")
                    .as_deref(),
                Some("outline-and-shadow")
            );
        }
    }

    #[test]
    fn legacy_subtitle_style_mapping_restores_outline_and_background_box_states() {
        let outline = subtitle_style_options_for_engine(
            &[
                ("sub-border-style", "outline-and-shadow"),
                ("sub-shadow-offset", "0"),
                ("sub-back-color", "#000000"),
            ],
            Some("outline-and-shadow"),
            false,
        );
        assert_eq!(
            outline,
            [
                ("sub-shadow-offset", "0"),
                ("sub-shadow-color", "#000000"),
                ("sub-back-color", LEGACY_TRANSPARENT_SUBTITLE_BACKGROUND),
            ]
        );

        let background_box = subtitle_style_options_for_engine(
            &[
                ("sub-border-style", "background-box"),
                ("sub-shadow-offset", "4"),
                ("sub-back-color", "0.0/0.0/0.0/0.72"),
            ],
            Some("background-box"),
            false,
        );
        assert_eq!(
            background_box,
            [
                ("sub-shadow-offset", "4"),
                ("sub-back-color", "0.0/0.0/0.0/0.72"),
            ]
        );
    }

    #[test]
    fn exact_same_stem_webvtt_sidecar_is_autoloaded() {
        assert_same_stem_sidecar_autoloaded(
            "vtt",
            "WEBVTT\n\n00:00:00.000 --> 00:00:02.000\nWEBVTT SIDECAR\n",
            "webvtt",
        );
    }

    /// Real-libmpv twin of the Windows `MpvThreadGuardTests`: blocking reads
    /// on the marked UI thread must trip the debug guard, everything else must
    /// stay clean. Loads the actual engine, so it needs libmpv at test time —
    /// same contract as CI, which installs libmpv-dev before `cargo test`.
    #[test]
    #[cfg(debug_assertions)]
    fn blocking_reads_on_the_marked_ui_thread_trip_the_guard() {
        if !enter_real_mpv_case(
            "blocking-read-guard",
            "player::tests::blocking_reads_on_the_marked_ui_thread_trip_the_guard",
        ) {
            return;
        }
        let mpv = test_mpv();

        let _ = mpv
            .playback_state()
            .expect("playback state must be readable");
        assert_eq!(
            mpv.blocking_read_violations(),
            0,
            "reads before mark_ui_thread must not be flagged"
        );

        mpv.mark_ui_thread();
        let _ = mpv
            .playback_state()
            .expect("playback state must be readable");
        assert!(
            mpv.blocking_read_violations() > 0,
            "blocking reads on the marked UI thread must be recorded"
        );
    }

    /// The event pump must start, publish observed state off the UI thread, and
    /// tear down cleanly on drop without racing `mpv_terminate_destroy`. Needs
    /// real libmpv (same contract as the guard test). Observed reads never trip
    /// the guard even after the UI thread is marked, because they never call mpv.
    #[test]
    fn event_pump_publishes_observed_state_and_shuts_down_cleanly() {
        if !enter_real_mpv_case(
            "event-pump-shutdown",
            "player::tests::event_pump_publishes_observed_state_and_shuts_down_cleanly",
        ) {
            return;
        }
        let mut mpv = test_mpv();
        mpv.mark_ui_thread();
        mpv.start_event_pump_without_audio_devices();

        // Give the pump a moment to observe the initial property values.
        std::thread::sleep(std::time::Duration::from_millis(100));

        // Idle defaults: nothing playing, so scale/speed report their 1.0
        // fallbacks and the transport scalars are absent — all read from the
        // snapshot without touching mpv.
        assert_eq!(mpv.observed_subtitle_scale(), 1.0);
        assert_eq!(mpv.observed_speed(), 1.0);
        assert!(mpv.observed_playback_state().time_pos.is_none());
        assert!(mpv.observed_video_dimensions().is_none());
        let _ = mpv.observed_tracks();
        let _ = mpv.observed_audio_devices();
        let _ = mpv.take_lifecycle_events();

        #[cfg(debug_assertions)]
        assert_eq!(
            mpv.blocking_read_violations(),
            0,
            "observed reads must never issue a blocking mpv read on the UI thread"
        );

        // Dropping here exercises pump shutdown + terminate ordering.
    }

    #[test]
    fn a_question_to_the_engine_is_answered_at_once_or_not_waited_for() {
        if !enter_real_mpv_case(
            "engine-question",
            "player::tests::a_question_to_the_engine_is_answered_at_once_or_not_waited_for",
        ) {
            return;
        }
        let options = [("ao".to_owned(), "null".to_owned())];
        let mut mpv = Mpv::new_headless_with_options(&options)
            .expect("libmpv must be loadable for okp-mpv tests");
        assert_eq!(mpv.subtitles_and_delay_now(), None, "there is no pump yet");
        mpv.mark_ui_thread();
        mpv.start_event_pump_without_audio_devices();
        mpv.wait_for_answers(Duration::from_secs(20));
        for delay in [0.5, -2.5, 0.0] {
            mpv.set_subtitle_delay(delay).unwrap();
            assert_eq!(mpv.subtitle_and_delay_now(), Some((None, delay)));
        }
        #[cfg(debug_assertions)]
        assert_eq!(mpv.blocking_read_violations(), 0);

        // The engine is busy. The window goes on, and asks nothing more meanwhile.
        let (free, busy) = mpsc::channel::<()>();
        let pump = mpv.pump.as_ref().unwrap();
        let asked = Instant::now();
        let answer = pump.ask(Duration::from_millis(20), move |_| busy.recv().is_ok());
        assert_eq!(answer, None);
        assert_eq!(mpv.subtitles_and_delay_now(), None);
        assert!(asked.elapsed() < Duration::from_secs(5));
        free.send(()).unwrap();
        let answers_again = || {
            let deadline = Instant::now() + Duration::from_secs(20);
            while mpv.subtitles_and_delay_now().is_none() {
                assert!(Instant::now() < deadline, "it never answers again");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        answers_again();
        // Nor does a question that panics end them.
        let answer = pump.ask(Duration::from_secs(20), |_| -> bool {
            panic!("the panic of a test")
        });
        assert_eq!(answer, None);
        answers_again();
    }

    #[test]
    fn lifecycle_events_carry_display_dimensions_from_the_pump_thread() {
        if !enter_real_mpv_case(
            "lifecycle-dimensions",
            "player::tests::lifecycle_events_carry_display_dimensions_from_the_pump_thread",
        ) {
            return;
        }
        let options = [
            ("vo".to_owned(), "null".to_owned()),
            ("ao".to_owned(), "null".to_owned()),
            ("pause".to_owned(), "yes".to_owned()),
        ];
        let mut mpv = Mpv::new_with_options("no", &options)
            .expect("libmpv must be loadable for okp-mpv tests");
        mpv.mark_ui_thread();
        mpv.start_event_pump_without_audio_devices();
        let root = unique_temp_dir("okp-mpv-lifecycle-dimensions");
        let media = root.path().join("dimensions.ppm");
        let expected_dimensions = write_codec_neutral_media_fixture(&media);
        mpv.load_file(&media).expect("video fixture should load");

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut dimensions = None;
        while Instant::now() < deadline && dimensions.is_none() {
            for event in mpv.take_lifecycle_events() {
                match event {
                    MpvEvent::FileLoaded { video_dimensions }
                    | MpvEvent::VideoReconfig { video_dimensions } => {
                        dimensions = dimensions.or(video_dimensions);
                    }
                    _ => {}
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        assert_eq!(dimensions, Some(expected_dimensions));
        assert_eq!(mpv.observed_video_dimensions(), dimensions);
        #[cfg(debug_assertions)]
        assert_eq!(
            mpv.blocking_read_violations(),
            0,
            "event payload generation must stay off the marked UI thread"
        );

        drop(mpv);
        root.close()
            .expect("dimension fixture directory should be removed");
    }

    #[test]
    fn every_file_in_a_row_reports_its_own_size() {
        if !enter_real_mpv_case(
            "own-size",
            "player::tests::every_file_in_a_row_reports_its_own_size",
        ) {
            return;
        }
        let root = unique_temp_dir("okp-mpv-own-size");
        let files = [(64, 36), (36, 64), (32, 18)].map(|(width, height)| {
            let path = root.path().join(format!("{width}x{height}.ppm"));
            let size = write_picture(&path, width, height);
            (path, size)
        });
        let options = [
            ("vo".to_owned(), "null".to_owned()),
            ("ao".to_owned(), "null".to_owned()),
            ("image-display-duration".to_owned(), "inf".to_owned()),
        ];
        let mut mpv = Mpv::new_with_options("no", &options).expect("libmpv");
        mpv.start_event_pump_without_audio_devices();

        for (path, expected) in files.iter().cycle().take(12) {
            mpv.load_file(path).expect("picture fixture should load");
            // The first size after the load is the one the window is fitted to.
            let (mut loaded, mut first) = (false, None);
            let deadline = Instant::now() + Duration::from_secs(3);
            while first.is_none() && Instant::now() < deadline {
                for event in mpv.take_lifecycle_events() {
                    match event {
                        MpvEvent::FileLoaded { video_dimensions } => {
                            loaded = true;
                            first = first.or(video_dimensions);
                        }
                        MpvEvent::VideoReconfig { video_dimensions } if loaded => {
                            first = first.or(video_dimensions);
                        }
                        _ => {}
                    }
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(first, Some(*expected), "{}", path.display());
        }
    }

    /// Half a second of 16-bit mono silence.
    fn write_silent_wav(path: &Path) {
        const RATE: u32 = 8_000;
        let samples = vec![0u8; RATE as usize];
        let mut wav = b"RIFF".to_vec();
        wav.extend((36 + samples.len() as u32).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        for value in [1u16, 1] {
            wav.extend(value.to_le_bytes());
        }
        wav.extend(RATE.to_le_bytes());
        wav.extend((RATE * 2).to_le_bytes());
        for value in [2u16, 16] {
            wav.extend(value.to_le_bytes());
        }
        wav.extend(b"data");
        wav.extend((samples.len() as u32).to_le_bytes());
        wav.extend(samples);
        fs::write(path, wav).expect("wav fixture should be written");
    }

    #[test]
    fn closing_during_load_or_playback_does_not_need_a_live_hook_reader() {
        if !enter_real_mpv_case(
            "unload-shutdown",
            "player::tests::closing_during_load_or_playback_does_not_need_a_live_hook_reader",
        ) {
            return;
        }
        let root = unique_temp_dir("okp-mpv-unload");
        let song = root.path().join("song.wav");
        write_silent_wav(&song);
        for playing in [false, true] {
            for stop_pump_first in [false, true] {
                let mut mpv =
                    Mpv::new_headless_with_options(&[("ao".into(), "null".into())]).unwrap();
                mpv.start_event_pump_without_audio_devices();
                mpv.load_file(&song).unwrap();
                if playing {
                    let deadline = Instant::now() + Duration::from_secs(5);
                    while !mpv
                        .take_lifecycle_events()
                        .iter()
                        .any(|event| matches!(event, MpvEvent::PlaybackRestart { .. }))
                    {
                        assert!(Instant::now() < deadline, "the song did not start");
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
                // Also exercise synchronous destruction after the reader has gone.
                // A hook waiting for that reader would hang this child process,
                // even if normal Drop could return by deferring to the reaper.
                if stop_pump_first && let Some(worker) = mpv.pump.take().unwrap().shutdown() {
                    worker.join().unwrap();
                }
                drop(mpv);
            }
        }
    }

    #[test]
    fn a_songs_cover_art_is_not_reported_as_video() {
        if !enter_real_mpv_case(
            "cover-art-dimensions",
            "player::tests::a_songs_cover_art_is_not_reported_as_video",
        ) {
            return;
        }
        let root = unique_temp_dir("okp-mpv-cover-art");
        let song = root.path().join("song.wav");
        let cover = root.path().join("cover.ppm");
        write_silent_wav(&song);
        write_codec_neutral_media_fixture(&cover);
        let options = [
            ("vo".to_owned(), "null".to_owned()),
            ("ao".to_owned(), "null".to_owned()),
            ("pause".to_owned(), "yes".to_owned()),
            (
                "cover-art-files".to_owned(),
                cover.to_string_lossy().into_owned(),
            ),
        ];
        let mut mpv = Mpv::new_with_options("no", &options).expect("libmpv");
        mpv.start_event_pump_without_audio_devices();
        mpv.load_file(&song).expect("song fixture should load");

        let mut dimensions = Vec::new();
        let mut cover_shown = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && !cover_shown {
            std::thread::sleep(Duration::from_millis(20));
            cover_shown = mpv.reader().get_i64("dwidth").unwrap() == Some(16);
        }
        // Let the pump deliver the reconfigure that announced the cover.
        std::thread::sleep(Duration::from_millis(200));
        for event in mpv.take_lifecycle_events() {
            if let MpvEvent::FileLoaded { video_dimensions }
            | MpvEvent::VideoReconfig { video_dimensions } = event
            {
                dimensions.push(video_dimensions);
            }
        }

        assert!(cover_shown, "libmpv must be showing the cover");
        assert!(!dimensions.is_empty(), "the song must have loaded");
        assert!(
            dimensions.iter().all(Option::is_none),
            "a cover must not size the window: {dimensions:?}"
        );
        assert_eq!(mpv.observed_video_dimensions(), None);
    }

    #[test]
    fn a_file_that_goes_back_from_its_end_is_shown_at_its_start() {
        if !enter_real_mpv_case(
            "back-to-start",
            "player::tests::a_file_that_goes_back_from_its_end_is_shown_at_its_start",
        ) {
            return;
        }
        let root = unique_temp_dir("okp-mpv-back-to-start");
        let song = root.path().join("song.wav");
        write_silent_wav(&song);
        let mut mpv =
            Mpv::new_with_options("no", &[("ao".to_owned(), "null".to_owned())]).expect("libmpv");
        mpv.start_event_pump_without_audio_devices();
        mpv.hold_at_end(true).unwrap();
        mpv.load_file(&song).expect("fixture should load");
        let until = |what: &str, done: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !done() {
                assert!(Instant::now() < deadline, "{what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        until("it comes to its end", &|| {
            mpv.observed_end().is_some()
                && mpv.observed_engine_position().is_some_and(|at| at > 0.0)
        });
        // Paused, so that the engine cannot come to the end again before it is asked.
        mpv.set_paused(true).unwrap();
        // As for a film of the library whose stream breaks on the way.
        use okp_core::jellyfin::{load_options, stream_read};
        let location = song.to_str().unwrap();
        stream_read(location, Instant::now(), 5, None);
        let begins = |at| {
            let mut options = load_options(location, at).into_iter();
            options.find(|(name, _)| *name == "start")
        };
        assert_eq!(begins(Some(7.0)), None);
        assert!(begins(None).is_some());
        mpv.start_again().unwrap();
        assert_eq!(mpv.observed_playback_state().time_pos, Some(0.0));
        assert_eq!(begins(None), None, "it was on its way to its start");
        mpv.started_again();
        drop(mpv);
        root.close().unwrap();
    }

    fn without_audio_output(root: &Path, options: &[(&str, &Path)]) -> Mpv {
        // Writing below a directory that does not exist is an audio output that cannot open.
        let unwritable = root.join("missing").join("out.wav");
        let mut settings = vec![
            ("vo".to_owned(), "null".to_owned()),
            ("ao".to_owned(), "pcm".to_owned()),
            (
                "ao-pcm-file".to_owned(),
                unwritable.to_string_lossy().into_owned(),
            ),
            ("image-display-duration".to_owned(), "0.3".to_owned()),
        ];
        settings.extend(
            options
                .iter()
                .map(|(name, path)| ((*name).to_owned(), path.to_string_lossy().into_owned())),
        );
        Mpv::new_with_options("no", &settings).expect("libmpv")
    }

    /// The reason libmpv ends `media` for when no audio output can be opened.
    fn end_without_audio_output(media: &Path, options: &[(&str, &Path)]) -> EndFileReason {
        let root = unique_temp_dir("okp-mpv-no-audio-output");
        let mut mpv = without_audio_output(root.path(), options);
        mpv.start_event_pump_without_audio_devices();
        mpv.load_file(media).expect("fixture should load");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            for event in mpv.take_lifecycle_events() {
                if let MpvEvent::EndFile { reason, .. } = event {
                    return reason;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the fixture never ended");
    }

    #[test]
    fn a_short_video_keeps_its_picture_until_the_pump_can_read_it() {
        if !enter_real_mpv_case(
            "late-picture",
            "player::tests::a_short_video_keeps_its_picture_until_the_pump_can_read_it",
        ) {
            return;
        }
        let root = unique_temp_dir("okp-mpv-late-picture");
        let clip = root.path().join("clip.y4m");
        let song = root.path().join("song.wav");
        let mut video = b"YUV4MPEG2 W32 H24 F25:1 Ip A1:1 C420jpeg\n".to_vec();
        for luma in [32, 96, 160, 224] {
            video.extend(b"FRAME\n");
            video.extend([luma; 32 * 24]);
            video.extend([128; 32 * 12]);
        }
        fs::write(&clip, video).unwrap();
        write_silent_wav(&song);
        let mut mpv = without_audio_output(root.path(), &[("audio-files", &song)]);
        // Keep the real pump's hooks but take over its queue before loading. Defer every
        // dimension read until libmpv has finished playing, regardless of thread timing.
        mpv.start_event_pump_without_audio_devices();
        if let Some(worker) = mpv.pump.take().unwrap().shutdown() {
            worker.join().unwrap();
        }
        mpv.load_file(&clip).unwrap();
        let mut restarted = false;
        let mut picture = None;
        let reason = loop {
            // This is now the only reader. libmpv owns the event until the next wait.
            let event = unsafe { &*ffi::mpv_wait_event(mpv.handle.as_ptr(), -1.0) };
            match event.event_id {
                ffi::MPV_EVENT_PLAYBACK_RESTART => restarted = true,
                ffi::MPV_EVENT_HOOK => {
                    if restarted {
                        picture = mpv.reader().video_dimensions(None).unwrap();
                    }
                    crate::sidecar_subtitles::handle_hook(
                        &mpv.reader(),
                        event,
                        false,
                        &mpv.subtitle_layout,
                    );
                }
                ffi::MPV_EVENT_END_FILE => {
                    let end = unsafe { &*event.data.cast::<ffi::mpv_event_end_file>() };
                    break end_file_reason(end.reason, end.error);
                }
                ffi::MPV_EVENT_SHUTDOWN => panic!("engine shut down during playback"),
                _ => {}
            }
        };
        assert!(restarted);
        assert_eq!(
            played_end_reason(reason, picture.is_some()),
            EndFileReason::Eof
        );
        assert_eq!(
            picture,
            Some(VideoDimensions {
                width: 32,
                height: 24
            })
        );
    }

    #[test]
    fn without_an_audio_output_a_watched_picture_ends_normally_and_a_song_fails() {
        if !enter_real_mpv_case(
            "no-audio-output",
            "player::tests::without_an_audio_output_a_watched_picture_ends_normally_and_a_song_fails",
        ) {
            return;
        }
        let root = unique_temp_dir("okp-mpv-no-audio-media");
        let picture = root.path().join("picture.ppm");
        let song = root.path().join("song.wav");
        write_codec_neutral_media_fixture(&picture);
        write_silent_wav(&song);

        assert_eq!(
            end_without_audio_output(&picture, &[("audio-files", &song)]),
            EndFileReason::Eof
        );
        assert_eq!(
            end_without_audio_output(&song, &[]),
            EndFileReason::Error(okp_core::playback_failure::MPV_ERROR_AO_INIT_FAILED)
        );
        // A cover is not a watched picture, however late the song's events are read.
        let cover = root.path().join("cover.ppm");
        write_picture(&cover, 600, 600);
        for _ in 0..12 {
            assert_eq!(
                end_without_audio_output(&song, &[("cover-art-files", &cover)]),
                EndFileReason::Error(okp_core::playback_failure::MPV_ERROR_AO_INIT_FAILED)
            );
        }
    }

    /// Recording a source is local snapshot projection, not a reason to repeat
    /// the full blocking libmpv metadata walk. The next `FileLoaded` event fills
    /// engine fields while the path becomes visible immediately.
    #[test]
    fn setting_the_media_source_projects_path_without_a_blocking_refresh() {
        if !enter_real_mpv_case(
            "media-source-projection",
            "player::tests::setting_the_media_source_projects_path_without_a_blocking_refresh",
        ) {
            return;
        }
        let mut mpv = test_mpv();
        mpv.mark_ui_thread();
        mpv.start_event_pump_without_audio_devices();

        // No source is recorded yet, so the snapshot has no local path.
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(
            mpv.observed_media_info().and_then(|info| info.path),
            None,
            "media_info must have no path before a source is recorded"
        );

        let source = PathBuf::from("/tmp/okp-media-source-refresh.mkv");
        mpv.set_media_source(Some(source.clone()));

        // The setter updates the in-memory projection synchronously. Keep a
        // short poll so the assertion remains valid if that implementation is
        // later moved behind a nonblocking publication channel.
        let want = Some(source.display().to_string());
        let mut observed = None;
        for _ in 0..200 {
            observed = mpv.observed_media_info().and_then(|info| info.path);
            if observed == want {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            observed, want,
            "set_media_source must project the path without a blocking metadata refresh"
        );

        #[cfg(debug_assertions)]
        assert_eq!(
            mpv.blocking_read_violations(),
            0,
            "observed reads must never issue a blocking mpv read on the UI thread"
        );
    }

    #[test]
    fn formats_media_sizes() {
        assert_eq!(format_bytes(42), "42 B");
        assert_eq!(format_bytes(1_572_864), "1.5 MB");
        assert_eq!(format_bytes(3_221_225_472), "3.0 GB");
    }

    #[test]
    fn formats_media_duration() {
        assert_eq!(format_duration(0.0), "00:00");
        assert_eq!(format_duration(125.2), "02:05");
        assert_eq!(format_duration(6906.0), "01:55:06");
    }

    #[test]
    fn formats_common_aspect_ratios() {
        assert_eq!(format_aspect_ratio(16.0 / 9.0), "16:9");
        assert_eq!(format_aspect_ratio(4.0 / 3.0), "4:3");
        assert_eq!(format_aspect_ratio(2.0), "2.000:1");
    }

    #[test]
    fn clamps_video_adjustments() {
        assert_eq!(video_adjustment(125.0), 100.0);
        assert_eq!(video_adjustment(-125.0), -100.0);
        assert_eq!(video_adjustment(f64::NAN), 0.0);
    }

    #[test]
    fn normalizes_video_transform_values() {
        assert_eq!(normalized_video_rotation(0), 0);
        assert_eq!(normalized_video_rotation(90), 90);
        assert_eq!(normalized_video_rotation(450), 90);
        assert_eq!(normalized_video_rotation(-90), 270);
        assert_eq!(video_zoom(25.0), 20.0);
        assert_eq!(video_zoom(f64::NAN), 0.0);
        assert_eq!(video_pan(-4.0), -3.0);
        assert_eq!(video_pan(f64::INFINITY), 0.0);
    }

    /// Karaoke's vocal blend routes the file's audio through `lavfi-complex`. mpv marks the
    /// tracks a graph uses as selected without a `track-list` change of its own, so the
    /// observed tracks must refresh when the graph changes or the shells never see the blend.
    #[test]
    fn observed_tracks_follow_a_lavfi_complex_audio_graph() {
        if !enter_real_mpv_case(
            "lavfi-complex-tracks",
            "player::tests::observed_tracks_follow_a_lavfi_complex_audio_graph",
        ) {
            return;
        }
        let root = unique_temp_dir("okp-lavfi-complex");
        let tone = |name: &str, frequency: u32| {
            let path = root.path().join(name);
            let status = Command::new("ffmpeg")
                .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
                .arg(format!(
                    "sine=frequency={frequency}:sample_rate=44100:duration=20"
                ))
                .args(["-c:a", "libmp3lame", "-b:a", "64k"])
                .arg(&path)
                .status()
                .expect("ffmpeg is required for this test");
            assert!(status.success());
            path
        };
        let song = tone("song.mp3", 440);
        let instrumental = tone("karaoke.mp3", 330);
        let vocals = tone("vocals.mp3", 880);
        let options = [("ao".to_owned(), "null".to_owned())];
        let mut mpv = Mpv::new_with_options("no", &options).expect("libmpv");
        mpv.start_event_pump_without_audio_devices();
        mpv.load_file(&song).expect("load the song");
        let wait_tracks = |what: &str, done: &dyn Fn(&[Track]) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let tracks = mpv.observed_tracks();
                if done(&tracks) {
                    return tracks;
                }
                assert!(Instant::now() < deadline, "{what}: {tracks:?}");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let audio = |tracks: &[Track], id: i64| {
            tracks
                .iter()
                .find(|track| track.kind == TrackKind::Audio && track.id == id)
                .map(|track| track.selected)
        };
        wait_tracks("the song loads", &|tracks| audio(tracks, 1) == Some(true));
        let path = |p: &Path| p.to_string_lossy().into_owned();
        mpv.command_async_with_userdata(
            &[
                "audio-add",
                &path(&instrumental),
                "select",
                "Karaoke instrumental",
            ],
            0,
        )
        .unwrap();
        // As the session does: the vocals only after the instrumental is listed, so the
        // stems get ids 2 and 3 in that order.
        wait_tracks("the instrumental listed and selected", &|tracks| {
            audio(tracks, 2) == Some(true)
        });
        mpv.command_async_with_userdata(
            &["audio-add", &path(&vocals), "auto", "Karaoke vocals"],
            0,
        )
        .unwrap();
        wait_tracks("both stems listed, the instrumental selected", &|tracks| {
            audio(tracks, 2) == Some(true) && audio(tracks, 3) == Some(false)
        });
        // A graph naming a filter the engine's FFmpeg lacks (the macOS runtime has no `amix`)
        // is reported, and the instrumental that played before keeps playing (the graph never
        // took over), as karaoke's first blend on such an engine.
        mpv.take_lifecycle_events();
        mpv.command_async_with_userdata(
            &[
                "set",
                "file-local-options/lavfi-complex",
                "[aid2][aid3]okpnosuchmix=inputs=2[ao]",
            ],
            0,
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let message = loop {
            let failed = mpv
                .take_lifecycle_events()
                .into_iter()
                .find_map(|event| match event {
                    MpvEvent::AudioGraphFailed { message } => Some(message),
                    _ => None,
                });
            if let Some(message) = failed {
                break message;
            }
            assert!(Instant::now() < deadline, "no AudioGraphFailed event");
            std::thread::sleep(Duration::from_millis(20));
        };
        eprintln!("audio graph failure reported as: {message}");
        let tracks = mpv.observed_tracks();
        assert_eq!(audio(&tracks, 2), Some(true), "{tracks:?}");
        // The player then says that the vocal blend is not available in this build.
        let missing = missing_filter(&mpv, &[c"amix", c"volume", c"anull"]);
        if leaves_out(
            "the tracks of a graph that works",
            &format!("this FFmpeg has no filter {}", missing.unwrap_or_default()),
            missing.is_some(),
        ) {
            return;
        }
        let blend =
            "[aid3]volume=0.50[vocals];[aid2][vocals]amix=inputs=2:normalize=0:duration=first[ao]";
        mpv.command_async_with_userdata(&["set", "file-local-options/lavfi-complex", blend], 0)
            .unwrap();
        wait_tracks("the graph's inputs are observed as selected", &|tracks| {
            audio(tracks, 1) == Some(false)
                && audio(tracks, 2) == Some(true)
                && audio(tracks, 3) == Some(true)
        });
        mpv.command_async_with_userdata(
            &["set", "file-local-options/lavfi-complex", "[aid1]anull[ao]"],
            0,
        )
        .unwrap();
        wait_tracks("a one-input graph of the file's own track", &|tracks| {
            audio(tracks, 1) == Some(true)
                && audio(tracks, 2) == Some(false)
                && audio(tracks, 3) == Some(false)
        });
    }

    /// A phone video stored landscape and flagged for a quarter turn. Before #996 the
    /// software renderer cropped the stored frame with the turned rectangle and aborted
    /// the process in `mp_image_crop`; now the picture plays upright at its own aspect.
    #[test]
    fn software_playback_turns_a_rotated_video_upright_instead_of_aborting() {
        if !enter_real_mpv_case(
            "software-rotation",
            "player::tests::software_playback_turns_a_rotated_video_upright_instead_of_aborting",
        ) {
            return;
        }
        let missing = missing_filter(&test_mpv(), &[c"transpose", c"hflip", c"vflip"]);
        if leaves_out(
            "upright video from the software renderer",
            &format!(
                "this FFmpeg has no filter {}. The macOS player draws video with OpenGL, which \
                 turns it without one",
                missing.unwrap_or_default()
            ),
            missing.is_some(),
        ) {
            return;
        }
        let root = unique_temp_dir("okp-software-rotation");
        let plain = root.path().join("plain.mp4");
        let rotated = root.path().join("rotated.mp4");
        // Stored 64x36: left half white, right half black.
        let encode = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg("color=c=white:s=64x36:r=10:d=8,drawbox=x=32:y=0:w=32:h=36:color=black:t=fill")
            .args(["-pix_fmt", "yuv420p", "-c:v", "mpeg4", "-q:v", "2"])
            .arg(&plain)
            .status()
            .expect("ffmpeg is required for this test");
        assert!(encode.success());
        // A display matrix of -90, as ffprobe reports for a portrait phone clip: mpv
        // turns it 90 degrees clockwise.
        let flagged = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-display_rotation:v:0", "-90", "-i"])
            .arg(&plain)
            .args(["-c", "copy"])
            .arg(&rotated)
            .status()
            .expect("ffmpeg is required for this test");
        assert!(flagged.success());

        let options = [
            ("ao".to_owned(), "null".to_owned()),
            ("loop-file".to_owned(), "inf".to_owned()),
        ];
        let mut mpv = Mpv::new_with_options("no", &options).expect("libmpv");
        mpv.create_software_playback_render_context()
            .expect("software render context");
        mpv.start_event_pump_without_audio_devices();
        mpv.load_file(&rotated).expect("load the rotated clip");

        const SIDE: usize = 64;
        let mut pixels = vec![0u8; SIDE * SIDE * 4];
        // Mean brightness of a rectangle of the rendered frame.
        let mean = |pixels: &[u8], x: std::ops::Range<usize>, y: std::ops::Range<usize>| {
            let mut sum = 0u64;
            let mut count = 0u64;
            for row in y {
                for column in x.clone() {
                    let at = (row * SIDE + column) * 4;
                    sum += pixels[at..at + 3]
                        .iter()
                        .map(|&value| u64::from(value))
                        .sum::<u64>();
                    count += 3;
                }
            }
            sum as f64 / count as f64
        };
        let mut render_until = |mpv: &mut Mpv, what: &str, done: &dyn Fn(&[u8]) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(4);
            loop {
                mpv.render_software(SIDE as i32, SIDE as i32, SIDE * 4, &mut pixels)
                    .expect("software frame");
                if done(&pixels) {
                    return;
                }
                assert!(
                    Instant::now() < deadline,
                    "{what}: top {:.0}, bottom {:.0}, left {:.0}, right {:.0}, side bars {:.0}, \
                     top bar {:.0}",
                    mean(&pixels, 20..44, 0..16),
                    mean(&pixels, 20..44, 48..64),
                    mean(&pixels, 0..32, 24..40),
                    mean(&pixels, 32..64, 24..40),
                    mean(&pixels, 0..8, 0..64).max(mean(&pixels, 56..64, 0..64)),
                    mean(&pixels, 0..64, 0..8),
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        };

        // Upright the picture is 36x64, so in a square it is a centred portrait: the
        // stored white half on top, black below, and black bars at the sides rather than
        // a stretched frame.
        render_until(&mut mpv, "upright portrait", &|pixels| {
            mean(pixels, 20..44, 0..16) > 200.0
                && mean(pixels, 20..44, 48..64) < 60.0
                && mean(pixels, 0..8, 0..64) < 40.0
                && mean(pixels, 56..64, 0..64) < 40.0
        });

        // A user quarter turn on top makes a half turn: a landscape picture with the
        // white half on the right and black bars above and below.
        mpv.set_video_rotation(90).expect("user rotation");
        render_until(&mut mpv, "user-rotated landscape", &|pixels| {
            mean(pixels, 32..64, 24..40) > 200.0
                && mean(pixels, 0..32, 24..40) < 60.0
                && mean(pixels, 0..64, 0..8) < 40.0
        });
        assert_eq!(
            mpv.reader()
                .get_string("video-rotate")
                .expect("video-rotate")
                .as_deref(),
            Some("no"),
            "the software session keeps libmpv's own rotation off"
        );
    }

    #[test]
    fn video_geometry_commands_are_accepted_by_real_libmpv() {
        if !enter_real_mpv_case(
            "video-geometry",
            "player::tests::video_geometry_commands_are_accepted_by_real_libmpv",
        ) {
            return;
        }
        let mpv = test_mpv();
        mpv.set_video_rotation(90).expect("rotation");
        mpv.set_video_zoom(0.5).expect("zoom");
        mpv.set_video_pan(-0.2, 0.3).expect("pan");
        mpv.set_video_fill_screen(true).expect("fill");
        mpv.set_video_deinterlace(true).expect("deinterlace");

        let reader = mpv.reader();
        assert_eq!(reader.get_i64("video-rotate").expect("rotation"), Some(90));
        assert_eq!(reader.get_double("video-zoom").expect("zoom"), Some(0.5));
        let pan_x = reader
            .get_double("video-pan-x")
            .expect("pan x")
            .expect("pan x value");
        let pan_y = reader
            .get_double("video-pan-y")
            .expect("pan y")
            .expect("pan y value");
        assert!((pan_x + 0.2).abs() < 1e-6, "pan x = {pan_x}");
        assert!((pan_y - 0.3).abs() < 1e-6, "pan y = {pan_y}");
        assert_eq!(reader.get_double("panscan").expect("fill"), Some(1.0));
        assert_eq!(
            reader.get_flag("deinterlace").expect("deinterlace"),
            Some(true)
        );

        mpv.reset_video_transform().expect("reset geometry");
        assert_eq!(reader.get_i64("video-rotate").expect("rotation"), Some(0));
        assert_eq!(reader.get_double("video-zoom").expect("zoom"), Some(0.0));
        assert_eq!(reader.get_double("video-pan-x").expect("pan x"), Some(0.0));
        assert_eq!(reader.get_double("video-pan-y").expect("pan y"), Some(0.0));
        assert_eq!(reader.get_double("panscan").expect("fill"), Some(0.0));
        assert_eq!(
            reader.get_flag("deinterlace").expect("deinterlace"),
            Some(false)
        );
    }

    #[test]
    fn parses_ab_loop_points() {
        assert_eq!(parse_ab_loop_point("no"), None);
        assert_eq!(parse_ab_loop_point(""), None);
        assert_eq!(parse_ab_loop_point("-1"), None);
        assert_eq!(parse_ab_loop_point("12.5"), Some(12.5));
        assert_eq!(parse_ab_loop_point("nan"), None);
    }

    #[test]
    fn audio_normalization_filter_is_labelled() {
        assert_eq!(AUDIO_NORMALIZATION_FILTER_LABEL, "@okpnorm");
        assert_eq!(AUDIO_NORMALIZATION_FILTER, "@okpnorm:dynaudnorm");
    }

    #[test]
    fn surround_downmix_uses_mpv_stereo_and_auto_safe_layouts() {
        assert_eq!(downmix_audio_channels(true), "stereo");
        assert_eq!(downmix_audio_channels(false), "auto-safe");
    }

    #[test]
    fn surround_downmix_is_accepted_by_real_libmpv() {
        if !enter_real_mpv_case(
            "surround-downmix",
            "player::tests::surround_downmix_is_accepted_by_real_libmpv",
        ) {
            return;
        }
        let mpv = test_mpv();
        mpv.set_downmix_surround_to_stereo(true)
            .expect("stereo layout should be accepted");
        assert_eq!(
            mpv.reader()
                .get_string("audio-channels")
                .unwrap()
                .as_deref(),
            Some("stereo")
        );
        mpv.set_downmix_surround_to_stereo(false)
            .expect("automatic layout should be restored");
        assert_eq!(
            mpv.reader()
                .get_string("audio-channels")
                .unwrap()
                .as_deref(),
            Some("auto-safe")
        );
    }

    #[test]
    fn screenshot_modes_keep_clean_and_subtitled_captures_distinct() {
        assert_eq!(screenshot_mode(false), "video");
        assert_eq!(screenshot_mode(true), "subtitles");
    }

    #[test]
    fn screenshot_command_writes_a_non_empty_image() {
        if !enter_real_mpv_case(
            "screenshot-command",
            "player::tests::screenshot_command_writes_a_non_empty_image",
        ) {
            return;
        }
        let options = [
            ("vo".to_owned(), "null".to_owned()),
            ("ao".to_owned(), "null".to_owned()),
            ("pause".to_owned(), "yes".to_owned()),
        ];
        let mut mpv = Mpv::new_with_options("no", &options)
            .expect("libmpv must be loadable for okp-mpv tests");
        mpv.start_event_pump_without_audio_devices();
        let root = unique_temp_dir("okp-mpv-screenshot");
        let media = root.path().join("frame.ppm");
        write_codec_neutral_media_fixture(&media);
        mpv.load_file(&media).expect("video fixture should load");

        let loaded_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < loaded_deadline && mpv.observed_video_dimensions().is_none() {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            mpv.observed_video_dimensions().is_some(),
            "video fixture should publish dimensions before capture"
        );

        // What the players use: the pixels, without an encoder of FFmpeg.
        for (request_id, include_subtitles) in [(71, false), (72, true)] {
            mpv.screenshot_raw_async_with_userdata(include_subtitles, request_id)
                .expect("raw screenshot should dispatch");
            let deadline = Instant::now() + Duration::from_secs(5);
            let frame = loop {
                let frame = mpv
                    .take_lifecycle_events()
                    .into_iter()
                    .find_map(|event| match event {
                        MpvEvent::ScreenshotRawReply {
                            request_id: id,
                            frame,
                        } if id == request_id => Some(frame),
                        _ => None,
                    });
                if let Some(frame) = frame {
                    break frame;
                }
                assert!(Instant::now() < deadline, "no pixels arrived");
                std::thread::sleep(Duration::from_millis(10));
            };
            assert_eq!((frame.width, frame.height), (16, 9));
            assert!(frame.stride >= 16 * 4 && frame.bgr0.len() >= frame.stride * 9);
        }

        let encoders = mpv.reader().get_string("encoder-list").unwrap();
        let written: &[(&str, bool)] = if leaves_out(
            "a screenshot that libmpv writes to a file",
            "this FFmpeg has no PNG encoder. The player encodes its screenshots itself",
            !encoders.unwrap_or_default().contains("\"png\""),
        ) {
            &[]
        } else {
            &[("frame.png", false), ("frame-with-subtitles.png", true)]
        };
        for &(name, include_subtitles) in written {
            let output = root.path().join(name);
            let request_id = mpv
                .screenshot_to_file_async(&output, include_subtitles)
                .expect("screenshot command should dispatch");
            assert_eq!(
                wait_for_command_reply(&mpv, request_id),
                Some(0),
                "screenshot command should succeed for {name}"
            );
            assert!(
                fs::metadata(&output).is_ok_and(|metadata| metadata.len() > 0),
                "screenshot output should exist and be non-empty for {name}"
            );
        }

        let invalid_output = root.path().join("missing-parent/frame.png");
        let failed_request_id = mpv
            .screenshot_to_file_async(&invalid_output, true)
            .expect("invalid screenshot command should still dispatch asynchronously");
        let error = wait_for_command_reply(&mpv, failed_request_id)
            .expect("invalid screenshot command should return a reply");
        assert!(error < 0, "libmpv failure must propagate through the reply");
        assert!(!error_description(error).is_empty());
        assert!(!invalid_output.exists());
    }

    #[test]
    fn normalizes_audio_device_names() {
        assert_eq!(normalized_audio_device_name(""), "auto");
        assert_eq!(normalized_audio_device_name("  "), "auto");
        assert_eq!(
            normalized_audio_device_name("pulse/alsa_output"),
            "pulse/alsa_output"
        );
    }

    #[test]
    fn formats_audio_device_labels() {
        assert_eq!(audio_device_label("auto", None), "Automatic");
        assert_eq!(
            audio_device_label("auto", Some("System default".to_owned())),
            "System default"
        );
        assert_eq!(
            audio_device_label("pulse/device", Some(" Speakers ".to_owned())),
            "Speakers"
        );
        assert_eq!(audio_device_label("pulse/device", None), "pulse/device");
    }

    #[test]
    fn audio_device_payload_entries_add_auto_and_select_the_current_device() {
        let devices = audio_devices_from_entries(
            vec![
                ("pulse/speakers".to_owned(), Some(" Speakers ".to_owned())),
                ("pulse/headphones".to_owned(), None),
            ],
            "pulse/headphones",
        );

        assert_eq!(devices[0].name, "auto");
        assert_eq!(devices[0].label, "Automatic");
        assert!(!devices[0].selected);
        assert_eq!(devices[1].label, "Speakers");
        assert!(!devices[1].selected);
        assert!(devices[2].selected);
    }

    #[test]
    fn resolves_hidpi_logical_resize_to_scaled_widget_size() {
        let target = resolve_render_target_size(
            None,
            Some(RenderTargetSize {
                width: 1024,
                height: 576,
            }),
            1024,
            576,
            2,
        );

        assert_eq!(
            target,
            RenderTargetSize {
                width: 2048,
                height: 1152,
            }
        );
    }

    #[test]
    fn keeps_physical_resize_size_when_it_matches_scaled_widget() {
        let target = resolve_render_target_size(
            None,
            Some(RenderTargetSize {
                width: 2048,
                height: 1152,
            }),
            1024,
            576,
            2,
        );

        assert_eq!(
            target,
            RenderTargetSize {
                width: 2048,
                height: 1152,
            }
        );
    }

    #[test]
    fn prefers_larger_gl_viewport_for_fractional_or_backend_scaling() {
        let target = resolve_render_target_size(
            Some(RenderTargetSize {
                width: 1536,
                height: 864,
            }),
            Some(RenderTargetSize {
                width: 1024,
                height: 576,
            }),
            1024,
            576,
            1,
        );

        assert_eq!(
            target,
            RenderTargetSize {
                width: 1536,
                height: 864,
            }
        );
    }

    #[test]
    fn ignores_too_small_gl_viewport_snapshot() {
        let target = resolve_render_target_size(
            Some(RenderTargetSize {
                width: 640,
                height: 360,
            }),
            Some(RenderTargetSize {
                width: 1024,
                height: 576,
            }),
            1024,
            576,
            2,
        );

        assert_eq!(
            target,
            RenderTargetSize {
                width: 2048,
                height: 1152,
            }
        );
    }

    #[test]
    fn expands_common_codec_names() {
        assert_eq!(friendly_codec("h264"), "H.264 / AVC");
        assert_eq!(friendly_codec("eac3"), "E-AC-3");
        assert_eq!(friendly_codec("subrip"), "SRT");
        // Image subtitle codecs get the curated name, not the raw ffmpeg id.
        assert_eq!(friendly_codec("hdmv_pgs_subtitle"), "PGS");
        assert_eq!(friendly_codec("dvd_subtitle"), "VobSub");
    }

    #[test]
    fn reports_pixel_layout_and_decoder_surface_separately() {
        let assert_rows = |format, hardware_format, expected: &[(&str, &str)]| {
            let mut video = InfoSection::new("Video");
            add_video_pixel_format(&mut video, format, hardware_format);
            let rows: Vec<_> = video
                .rows
                .iter()
                .map(|row| (row.label.as_str(), row.value.as_str()))
                .collect();
            assert_eq!(rows, expected);
        };

        assert_rows(
            Some("videotoolbox"),
            Some("p010"),
            &[
                ("Pixel Format", "p010"),
                ("Bit Depth", "10-bit"),
                ("Decoder Surface", "VideoToolbox"),
            ],
        );
        assert_rows(
            Some("yuv420p10le"),
            None,
            &[("Pixel Format", "yuv420p10le"), ("Bit Depth", "10-bit")],
        );
        assert_rows(
            Some("videotoolbox"),
            None,
            &[("Decoder Surface", "VideoToolbox")],
        );
        assert_rows(None, None, &[]);
    }

    #[test]
    fn extracts_bit_depth_from_common_pixel_formats() {
        assert_eq!(bit_depth_from_pixel_format("yuv420p"), Some(8));
        assert_eq!(bit_depth_from_pixel_format("nv12"), Some(8));
        assert_eq!(bit_depth_from_pixel_format("p010"), Some(10));
        assert_eq!(bit_depth_from_pixel_format("yuv420p10"), Some(10));
        assert_eq!(bit_depth_from_pixel_format("yuv420p10le"), Some(10));
        assert_eq!(bit_depth_from_pixel_format("yuv444p12le"), Some(12));
        assert_eq!(bit_depth_from_pixel_format("p016"), Some(16));
        assert_eq!(bit_depth_from_pixel_format("vaapi"), None);
    }

    #[test]
    fn summarizes_dynamic_range_from_hdr_metadata() {
        assert_eq!(
            dynamic_range_summary(Some("pq"), Some("bt.2020"), Some(10.0), Some(1000.0)),
            Some("HDR (PQ / ST 2084, BT.2020)".to_owned())
        );
        assert_eq!(
            dynamic_range_summary(Some("hlg"), Some("bt.2020"), None, None),
            Some("HDR (HLG, BT.2020)".to_owned())
        );
        assert_eq!(
            dynamic_range_summary(Some("bt.1886"), Some("bt.709"), Some(1.0), Some(100.0)),
            Some("SDR".to_owned())
        );
        assert_eq!(dynamic_range_summary(None, None, None, None), None);
    }

    #[test]
    fn formats_container_aliases_reported_by_libmpv() {
        for container in ["matroska,webm", "matroska", "mkv"] {
            assert_eq!(friendly_container(container), "Matroska / WebM");
        }
        for container in ["mov,mp4,m4a,3gp,3g2,mj2", "mov", "mp4"] {
            assert_eq!(friendly_container(container), "MP4 / QuickTime");
        }
    }

    #[test]
    fn formats_color_metadata_for_media_info() {
        assert_eq!(friendly_transfer("pq"), "PQ / ST 2084");
        assert_eq!(friendly_primaries("bt.2020"), "BT.2020");
        assert_eq!(
            friendly_color_matrix("bt.2020-ncl"),
            "BT.2020 non-constant luminance"
        );
        assert_eq!(friendly_color_levels("limited"), "Limited / TV");
    }

    #[test]
    fn media_info_with_source_preserves_embedded_title_and_falls_back_to_filename() {
        let source = Path::new("/videos/job-1703810-1797788324163213229-ac911207979076d6.mp4");
        let with_embedded = media_info_with_source(
            Some(MediaInfo {
                title: "Quarterly Architecture Review".to_owned(),
                path: None,
                sections: Vec::new(),
                tracks: Vec::new(),
            }),
            source,
        );
        assert_eq!(with_embedded.title, "Quarterly Architecture Review");
        assert_eq!(
            with_embedded.path.as_deref(),
            Some("/videos/job-1703810-1797788324163213229-ac911207979076d6.mp4")
        );

        let fallback_none = media_info_with_source(None, source);
        assert_eq!(
            fallback_none.title,
            "job-1703810-1797788324163213229-ac911207979076d6.mp4"
        );

        let fallback_untitled = media_info_with_source(
            Some(MediaInfo {
                title: "Untitled media".to_owned(),
                path: None,
                sections: Vec::new(),
                tracks: Vec::new(),
            }),
            source,
        );
        assert_eq!(
            fallback_untitled.title,
            "job-1703810-1797788324163213229-ac911207979076d6.mp4"
        );
    }

    #[test]
    fn embedded_playback_hands_window_dragging_to_the_host_shell() {
        // mpv would otherwise start a toplevel move on a press over the video
        // surface; embedded playback has no toplevel, so that call crashes the
        // process (#627). The option must therefore be part of the embedded
        // contract, not a caller's optional extra.
        // SAFETY: the pointers are never dereferenced here - the policy under
        // test only formats them into option values.
        let target = unsafe {
            WaylandDmabufTarget::new(
                NonNull::new(0x1000 as *mut c_void).expect("non-null test display"),
                NonNull::new(0x2000 as *mut c_void).expect("non-null test surface"),
                (),
            )
        };
        let options = embedded_pre_init_options(
            &target,
            RenderTargetSize {
                width: 1920,
                height: 1080,
            },
            2,
            false,
        );

        assert!(
            options
                .iter()
                .any(|(name, value)| *name == "window-dragging" && value == "no"),
            "embedded playback must disable mpv's own window dragging, got {options:?}"
        );
        // The rest of the embedded contract must survive alongside it.
        for required in [
            "wayland-embed-parent",
            "wayland-embed-size",
            "wayland-embed-scale",
            "wayland-embed-presentation-log",
        ] {
            assert!(
                options.iter().any(|(name, _)| *name == required),
                "embedded option {required} disappeared: {options:?}"
            );
        }
        assert_eq!(
            options
                .iter()
                .find(|(name, _)| *name == "wayland-embed-scale")
                .map(|(_, value)| value.as_str()),
            Some("2"),
            "scale must be forwarded unchanged"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pipewire_socket_paths_follow_env_precedence_and_system_fallback() {
        use std::ffi::OsStr;
        use std::path::PathBuf;

        assert_eq!(
            pipewire_socket_paths(None, None, Some(OsStr::new("/run/user/1000"))),
            vec![
                PathBuf::from("/run/user/1000/pipewire-0"),
                PathBuf::from("/run/pipewire/pipewire-0"),
            ]
        );
        assert_eq!(
            pipewire_socket_paths(
                Some(OsStr::new("pipewire-custom")),
                Some(OsStr::new("/run/pw-runtime")),
                Some(OsStr::new("/run/user/1000")),
            ),
            vec![
                PathBuf::from("/run/pw-runtime/pipewire-custom"),
                PathBuf::from("/run/pipewire/pipewire-custom"),
            ]
        );
        assert_eq!(
            pipewire_socket_paths(
                Some(OsStr::new("/custom/abs/pipewire-0")),
                Some(OsStr::new("/run/pw-runtime")),
                Some(OsStr::new("/run/user/1000")),
            ),
            vec![PathBuf::from("/custom/abs/pipewire-0")]
        );
        assert_eq!(
            pipewire_socket_paths(Some(OsStr::new("")), Some(OsStr::new("")), None),
            vec![PathBuf::from("/run/pipewire/pipewire-0")]
        );
        assert_eq!(
            pipewire_socket_paths(None, Some(OsStr::new("/run/pipewire")), None),
            vec![PathBuf::from("/run/pipewire/pipewire-0")]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unix_socket_reachability_distinguishes_live_listener_from_missing_and_stale_socket() {
        use std::os::unix::net::UnixListener;

        let dir = socket_test_dir(
            &[std::env::temp_dir(), std::path::PathBuf::from("/tmp")],
            "stale-pipewire-0",
        );
        std::fs::create_dir_all(&dir).expect("create temp dir for socket reachability test");

        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());

        let missing = dir.join("pipewire-0");
        assert!(!any_unix_socket_reachable(std::slice::from_ref(&missing)));

        let live_path = dir.join("live-pipewire-0");
        let listener = UnixListener::bind(&live_path).expect("bind test unix socket");
        assert!(any_unix_socket_reachable(&[
            missing.clone(),
            live_path.clone()
        ]));

        drop(listener);

        // A stale socket file: a socket inode with no listener behind it. It is
        // created by binding a socket that never calls listen(), rather than by
        // dropping a listener: other tests in this binary spawn child processes
        // concurrently, and a child forked before exec holds a copy of the
        // listener fd, keeping it accepting connections after drop (#1348).
        let stale_path = dir.join("stale-pipewire-0");
        bind_unix_socket_without_listening(&stale_path);
        assert!(stale_path.exists());
        assert!(!any_unix_socket_reachable(&[missing, stale_path]));
    }

    /// `sockaddr_un.sun_path` on Linux, the terminating NUL included.
    #[cfg(target_os = "linux")]
    const SUN_PATH_LEN: usize = 108;

    /// A fresh, not yet created directory under the first of `bases` in which
    /// `<dir>/<longest_name>` still fits `sun_path`. A build sandbox's long
    /// `TMPDIR` plus a 7-digit process id and a timestamp can reach 108 bytes,
    /// and bind() then fails for a reason unrelated to the code under test.
    #[cfg(target_os = "linux")]
    fn socket_test_dir(bases: &[std::path::PathBuf], longest_name: &str) -> std::path::PathBuf {
        use std::time::{SystemTime, UNIX_EPOCH};

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock after unix epoch")
            .as_nanos();
        let leaf = format!("okp-sock-{}-{:08x}", std::process::id(), nanos as u32);
        bases
            .iter()
            .map(|base| base.join(&leaf))
            .find(|dir| dir.join(longest_name).as_os_str().len() < SUN_PATH_LEN)
            .unwrap_or_else(|| panic!("no socket directory short enough among {bases:?}"))
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn socket_test_dir_skips_a_base_that_leaves_no_room_for_the_socket_name() {
        let long_base = std::env::temp_dir().join("b".repeat(SUN_PATH_LEN));
        let dir = socket_test_dir(
            &[long_base, std::path::PathBuf::from("/tmp")],
            "stale-pipewire-0",
        );
        assert!(dir.starts_with("/tmp"), "{}", dir.display());
        std::fs::create_dir_all(&dir).expect("create short socket test dir");
        let stale_path = dir.join("stale-pipewire-0");
        bind_unix_socket_without_listening(&stale_path);
        let reachable = any_unix_socket_reachable(std::slice::from_ref(&stale_path));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!reachable);
    }

    /// Creates a Unix stream socket file at `path` that never accepts connections.
    #[cfg(target_os = "linux")]
    fn bind_unix_socket_without_listening(path: &std::path::Path) {
        use std::os::unix::ffi::OsStrExt;

        let bytes = path.as_os_str().as_bytes();
        // SAFETY: plain libc socket calls on a zero-initialised sockaddr_un; the
        // path length is checked against sun_path (leaving the NUL terminator)
        // and the fd is closed before returning.
        unsafe {
            let mut addr: libc::sockaddr_un = std::mem::zeroed();
            assert!(bytes.len() < addr.sun_path.len(), "socket path too long");
            addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
            for (dst, src) in addr.sun_path.iter_mut().zip(bytes) {
                *dst = *src as libc::c_char;
            }
            let fd = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
            assert!(fd >= 0, "socket: {}", std::io::Error::last_os_error());
            let rc = libc::bind(
                fd,
                &addr as *const libc::sockaddr_un as *const libc::sockaddr,
                std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
            );
            let bind_error = std::io::Error::last_os_error();
            libc::close(fd);
            assert_eq!(rc, 0, "bind {}: {bind_error}", path.display());
        }
    }

    #[test]
    fn set_subtitle_scale_async_updates_observed_scale() {
        let mut mpv = Mpv::new().expect("libmpv must be loadable");
        mpv.start_event_pump_without_audio_devices();
        mpv.set_subtitle_scale_async(1.35)
            .expect("async subtitle scale update should queue");

        let deadline = Instant::now() + LOAD_LIMIT;
        while (mpv.observed_subtitle_scale() - 1.35).abs() >= 0.005
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            (mpv.observed_subtitle_scale() - 1.35).abs() < 0.005,
            "expected observed subtitle scale near 1.35, got {}",
            mpv.observed_subtitle_scale()
        );
    }

    #[test]
    fn subtitle_position_arg_formats_integers_without_decimal_and_clamps() {
        assert_eq!(subtitle_position_arg(65.0), "65");
        assert_eq!(subtitle_position_arg(100.0), "100");
        assert_eq!(subtitle_position_arg(82.5), "82.5");
        assert_eq!(subtitle_position_arg(125.0), "100");
        assert_eq!(subtitle_position_arg(-10.0), "0");
        assert_eq!(subtitle_position_arg(-0.0), "0");
        assert_eq!(subtitle_position_arg(f64::NAN), "100");
    }

    #[test]
    fn set_subtitle_position_async_updates_and_clamps_sub_pos() {
        let mut mpv = Mpv::new().expect("libmpv must be loadable");
        mpv.start_event_pump_without_audio_devices();
        mpv.set_subtitle_position_async(65.0)
            .expect("async integer subtitle position update should queue");

        let deadline = Instant::now() + LOAD_LIMIT;
        while mpv
            .subtitle_position()
            .ok()
            .flatten()
            .is_none_or(|pos| (pos - 65.0).abs() >= 0.01)
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let observed_int = mpv.subtitle_position().ok().flatten();
        assert!(
            observed_int.is_some_and(|pos| (pos - 65.0).abs() < 0.01),
            "expected integer subtitle position near 65.0, got {observed_int:?}"
        );

        let kind = mpv.reader().get_string("option-info/sub-pos/type").unwrap();
        let version = mpv.reader().get_string("mpv-version").unwrap();
        if !leaves_out(
            "a subtitle position between two percent",
            &format!(
                "sub-pos takes whole numbers before mpv 0.37, and this is {}. The macOS \
                 player sends only those",
                version.unwrap_or_default()
            ),
            kind.as_deref() == Some("Integer"),
        ) {
            mpv.set_subtitle_position_async(82.5)
                .expect("async subtitle position update should queue");

            let deadline = Instant::now() + LOAD_LIMIT;
            while mpv
                .subtitle_position()
                .ok()
                .flatten()
                .is_none_or(|pos| (pos - 82.5).abs() >= 0.01)
                && std::time::Instant::now() < deadline
            {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let observed = mpv.subtitle_position().ok().flatten();
            assert!(
                observed.is_some_and(|pos| (pos - 82.5).abs() < 0.01),
                "expected subtitle position near 82.5, got {observed:?}"
            );
        }

        mpv.set_subtitle_position_async(125.0)
            .expect("async clamped subtitle position update should queue");
        let deadline = Instant::now() + LOAD_LIMIT;
        while mpv
            .subtitle_position()
            .ok()
            .flatten()
            .is_none_or(|pos| (pos - 100.0).abs() >= 0.01)
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let clamped = mpv.subtitle_position().ok().flatten();
        assert!(
            clamped.is_some_and(|pos| (pos - 100.0).abs() < 0.01),
            "expected out-of-range subtitle position to clamp to 100.0, got {clamped:?}"
        );
    }

    /// When a test gives up on a queued load. A wait ends as soon as the file is
    /// loaded; the first one on a loaded build host took more than 5 s.
    const LOAD_LIMIT: Duration = Duration::from_secs(60);

    #[test]
    fn load_file_async_loads_local_fixture_and_rejects_nul_path() {
        let root = unique_temp_dir("okp-mpv-load-file-async");
        let media = root.path().join("movie.ppm");
        write_codec_neutral_media_fixture(&media);

        let options = [
            ("vo".to_owned(), "null".to_owned()),
            ("ao".to_owned(), "null".to_owned()),
            ("pause".to_owned(), "yes".to_owned()),
        ];
        let mut mpv = Mpv::new_with_options("no", &options)
            .expect("libmpv must be loadable for async load test");
        mpv.start_event_pump_without_audio_devices();

        // Negative control: a path containing an interior NUL is rejected synchronously.
        assert!(
            mpv.load_file_async(Path::new("bad\0clip.mkv")).is_err(),
            "interior NUL path must fail validation"
        );

        mpv.load_file_async(&media)
            .expect("async loadfile should queue for a valid local path");

        let deadline = Instant::now() + LOAD_LIMIT;
        let mut saw_file_loaded = false;
        while Instant::now() < deadline {
            for event in mpv.take_lifecycle_events() {
                if matches!(event, MpvEvent::FileLoaded { .. }) {
                    saw_file_loaded = true;
                }
            }
            if saw_file_loaded {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            saw_file_loaded,
            "expected FileLoaded event after load_file_async"
        );
    }

    #[test]
    fn last_load_wins_on_a_busy_engine() {
        if !enter_real_mpv_case(
            "ordered-loads",
            "player::tests::last_load_wins_on_a_busy_engine",
        ) {
            return;
        }
        let root = unique_temp_dir("okp-mpv-ordered-loads");
        let first = root.path().join("first.wav");
        let second = root.path().join("second.wav");
        write_silent_wav(&first);
        write_silent_wav(&second);
        let target = second.to_str().unwrap();
        let url = format!("file://{target}");
        let mut mpv = test_mpv();
        mpv.start_event_pump_without_audio_devices();
        for round in 0..64 {
            // Leave work ahead of the first load on the core's command queue.
            for _ in 0..128 {
                mpv.command_async(&["set", "pause", "yes"]).unwrap();
            }
            let first_id = mpv.load_file_async(&first).unwrap().unwrap();
            let reserved = if round % 2 == 0 {
                mpv.load_url(&url).unwrap();
                None
            } else {
                mpv.load_with_file_options(target, &[("start", "0.2".into())])
                    .unwrap()
            };
            // Both commands must have run. The first FileLoaded alone can be transient.
            let deadline = Instant::now() + LOAD_LIMIT;
            loop {
                let loaded = mpv
                    .take_lifecycle_events_with_entries()
                    .iter()
                    .any(|event| {
                        matches!(event.event, MpvEvent::FileLoaded { .. })
                            && event.playlist_entry_id == Some(first_id + 1)
                    });
                if loaded {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "round {round}: second entry never loaded"
                );
                std::thread::sleep(Duration::from_millis(2));
            }
            // Some versions of mpv strip the file scheme from the path.
            let path = mpv.reader().get_string("path").unwrap().unwrap();
            assert_eq!(
                path.strip_prefix("file://").unwrap_or(&path),
                target,
                "round {round}"
            );
            if round % 2 == 1 {
                assert_eq!(reserved, Some(first_id + 1));
                while !mpv
                    .reader()
                    .get_double("time-pos")
                    .unwrap()
                    .is_some_and(|t| (t - 0.2).abs() < 0.01)
                {
                    assert!(
                        Instant::now() < deadline,
                        "round {round}: did not resume at 0.2 s"
                    );
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        }
    }

    #[test]
    fn load_file_async_reserves_entry_ids_below_the_ids_libmpv_assigns() {
        let root = unique_temp_dir("okp-mpv-load-file-async-entry");
        let clip_a = root.path().join("a.avi");
        let clip_b = root.path().join("b.avi");
        write_codec_neutral_media_fixture(&clip_a);
        write_codec_neutral_media_fixture(&clip_b);

        let options = [
            ("vo".to_owned(), "null".to_owned()),
            ("ao".to_owned(), "null".to_owned()),
            ("pause".to_owned(), "yes".to_owned()),
        ];
        let mut mpv = Mpv::new_with_options("no", &options)
            .expect("libmpv must be loadable for async entry test");
        mpv.start_event_pump_without_audio_devices();

        let wait_for = |mpv: &Mpv, what: &str, mut done: Box<dyn FnMut(&EntryEvent) -> bool>| {
            let deadline = Instant::now() + LOAD_LIMIT;
            loop {
                if mpv
                    .take_lifecycle_events_with_entries()
                    .iter()
                    .any(&mut done)
                {
                    return;
                }
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                std::thread::sleep(Duration::from_millis(10));
            }
        };

        let entry_a = mpv
            .load_file_entry(&clip_a)
            .expect("load_file_entry for clip A should succeed")
            .expect("libmpv should assign a playlist_entry_id for clip A");
        wait_for(
            &mpv,
            "clip A to load",
            Box::new(move |e| {
                matches!(e.event, MpvEvent::FileLoaded { .. })
                    && e.playlist_entry_id == Some(entry_a)
            }),
        );

        // The queued load never waits for libmpv, and its reservation is above
        // every earlier entry, so A's events compare as superseded (#769, #1162).
        let reserved_b = mpv
            .load_file_async(&clip_b)
            .expect("async load should queue")
            .expect("a pumped engine reserves an entry id");
        assert!(entry_a < reserved_b, "{entry_a} < {reserved_b}");
        let loaded_b = std::rc::Rc::new(std::cell::Cell::new(None));
        let seen = std::rc::Rc::clone(&loaded_b);
        wait_for(
            &mpv,
            "clip B to load",
            Box::new(move |e| {
                if matches!(e.event, MpvEvent::FileLoaded { .. })
                    && e.playlist_entry_id != Some(entry_a)
                {
                    seen.set(e.playlist_entry_id);
                    return true;
                }
                false
            }),
        );
        let loaded_b = loaded_b.get().expect("libmpv reports B's entry id");
        assert!(
            loaded_b >= reserved_b,
            "reservation {reserved_b} must not exceed the id libmpv assigned ({loaded_b})"
        );

        // The pump learned B's id from StartFile: the next reservation is above it.
        let reserved_c = mpv
            .load_file_async(&clip_a)
            .expect("async load should queue")
            .expect("a pumped engine reserves an entry id");
        assert!(loaded_b < reserved_c, "{loaded_b} < {reserved_c}");
    }

    /// The caller can lose the CPU right after it queued a load. libmpv then
    /// starts the entry first, and the reservation must still not be above it:
    /// the shell drops events below the reservation as those of an older file.
    #[test]
    fn load_file_async_reservation_holds_when_libmpv_starts_the_entry_first() {
        let root = unique_temp_dir("okp-mpv-load-file-async-late-caller");
        let clip = root.path().join("a.avi");
        write_codec_neutral_media_fixture(&clip);
        let options = [
            ("vo".to_owned(), "null".to_owned()),
            ("ao".to_owned(), "null".to_owned()),
            ("pause".to_owned(), "yes".to_owned()),
        ];
        let mut mpv = Mpv::new_with_options("no", &options)
            .expect("libmpv must be loadable for async entry test");
        mpv.start_event_pump_without_audio_devices();
        let give_up = Instant::now() + LOAD_LIMIT;

        let mut loaded = None;
        let reserved = mpv
            .reserve_and_queue_load(&clip, |args| {
                check(unsafe { ffi::mpv_command_async(mpv.handle.as_ptr(), 0, args.as_ptr()) })?;
                while loaded.is_none() {
                    assert!(Instant::now() < give_up, "the queued clip never loaded");
                    loaded = mpv
                        .take_lifecycle_events_with_entries()
                        .iter()
                        .find(|e| matches!(e.event, MpvEvent::FileLoaded { .. }))
                        .and_then(|e| e.playlist_entry_id);
                    std::thread::sleep(Duration::from_millis(2));
                }
                Ok(())
            })
            .expect("the load should queue")
            .expect("a pumped engine reserves an entry id");
        let loaded = loaded.expect("libmpv reports the clip's entry id");
        assert!(
            loaded >= reserved,
            "reservation {reserved} must not exceed the id libmpv assigned ({loaded})"
        );

        // The next load is still above this one, and one that cannot be queued
        // leaves no gap for the load after it.
        assert!(mpv.reserve_and_queue_load(&clip, |_| check(-1)).is_err());
        let next = mpv
            .load_file_async(&clip)
            .expect("the next load should queue")
            .expect("a pumped engine reserves an entry id");
        assert_eq!(next, loaded + 1);
    }

    #[test]
    fn the_observed_clock_and_cache_pause_come_from_the_same_pass() {
        let mut mpv = Mpv::new_with_options("no", &[]).expect("libmpv must be loadable");
        mpv.start_event_pump_without_audio_devices();
        let pump = mpv.pump.as_ref().expect("the event pump is running");
        let publish = pump.publisher();
        let done = &std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            // The clock stands at zero while the cache fills, and runs afterwards.
            scope.spawn(move || {
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    for filling in [true, false] {
                        publish(
                            PlaybackState {
                                time_pos: Some(if filling { 0.0 } else { 1.0 }),
                                ..Default::default()
                            },
                            PlaybackDiagnostics {
                                paused_for_cache: filling,
                                ..Default::default()
                            },
                        );
                    }
                }
            });
            let torn = (0..200_000)
                .filter(|_| {
                    let (playback, diagnostics) = pump.playback_with_diagnostics();
                    diagnostics.paused_for_cache && playback.time_pos == Some(1.0)
                })
                .count();
            done.store(true, std::sync::atomic::Ordering::Relaxed);
            assert_eq!(torn, 0, "a running clock was paired with a cache pause");
        });
    }

    /// A web address of two seconds of silence, asked for as often as you like.
    fn two_seconds() -> String {
        use std::io::{Read, Write};
        let data = vec![0u8; 32_000];
        let mut body = b"RIFF".to_vec();
        body.extend((36 + data.len() as u32).to_le_bytes());
        body.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
        body.extend(8_000u32.to_le_bytes());
        body.extend(16_000u32.to_le_bytes());
        body.extend(b"\x02\0\x10\0data");
        body.extend((data.len() as u32).to_le_bytes());
        body.extend(data);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/short.wav", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let _ = stream.read(&mut [0; 4096]);
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
        url
    }

    /// The end of a web address is held for one look. It is let go in the same pass, and when that does
    /// not work it is stopped soon after, as an honest end. Nothing of the hold is left for the next file.
    #[test]
    fn a_held_end_never_stays() {
        if !enter_real_mpv_case("held-end", "player::tests::a_held_end_never_stays") {
            return;
        }
        let url = two_seconds();
        // No hold, release on the first attempt, release on retry, and forced stop
        // after both release attempts fail.
        for (held, stuck, attempts, stops) in [
            (false, 0, 0, 0),
            (true, 0, 1, 0),
            (true, 1, 2, 0),
            (true, 2, 2, 1),
        ] {
            let case = format!("held {held}, stuck {stuck}");
            let mut mpv =
                Mpv::new_headless_with_options(&[("ao".to_owned(), "null".to_owned())]).unwrap();
            mpv.start_event_pump();
            let mut options = mpv.held_end(&url);
            // An engine that pauses there would show that to everybody.
            let names = [("keep-open", "always"), ("keep-open-pause", "no")];
            assert_eq!(options, names.map(|(name, value)| (name, value.to_owned())));
            assert!(mpv.held_end("/media/film.mkv").is_empty());
            if !held {
                options.clear();
            }
            let pump = mpv.pump.as_ref().unwrap();
            pump.keep_its_end(stuck);
            let deadline = Instant::now() + LOAD_LIMIT;
            mpv.load_with_file_options_sync(&url, &options).unwrap();
            let reason = 'end: loop {
                assert!(Instant::now() < deadline, "{case}: it stays");
                for event in mpv.take_lifecycle_events() {
                    if let MpvEvent::EndFile { reason, .. } = event {
                        break 'end reason;
                    }
                }
                assert!(!mpv.observed_playback_state().paused, "{case}");
                std::thread::sleep(Duration::from_millis(1));
            };
            assert!(reason.is_eof(), "{case}: {reason:?}");
            assert_eq!(pump.let_go_attempts(), attempts, "{case}: release attempts");
            // A forced stop is reported as EOF too.
            assert_eq!(pump.held_end_stops(), stops, "{case}: forced stops");
            assert_eq!(mpv.web_end(), okp_core::web_stream::WebEnd::Whole);
            let option = mpv.reader().get_string("options/keep-open").unwrap();
            assert_eq!(option.as_deref(), Some("no"), "{case}");
        }
        // A viewer who keeps files open has that.
        let own = [("keep-open".to_owned(), "yes".to_owned())];
        let mut mpv = Mpv::new_headless_with_options(&own).unwrap();
        mpv.start_event_pump();
        assert!(mpv.held_end(&url).is_empty());
    }

    /// A film that repeats holds every end. Its viewer opens a web address, which brings a hold of its own,
    /// and then a file. Each of them ends.
    #[test]
    fn a_held_end_leaves_nothing_of_a_repeat_behind() {
        if !enter_real_mpv_case(
            "held-end-repeat",
            "player::tests::a_held_end_leaves_nothing_of_a_repeat_behind",
        ) {
            return;
        }
        let root = unique_temp_dir("okp-mpv-held-end-repeat");
        let song = root.path().join("song.wav");
        write_silent_wav(&song);
        let song = song.to_str().unwrap();
        let url = two_seconds();
        // `late`: the shell lets go of the repeat only when the address plays, as the one with a window.
        for (sync, late) in [(false, true), (false, false), (true, true), (true, false)] {
            let case = format!("sync {sync}, late {late}");
            let mut mpv =
                Mpv::new_headless_with_options(&[("ao".to_owned(), "null".to_owned())]).unwrap();
            mpv.start_event_pump();
            let load = |target: &str, options: &[(&'static str, String)]| {
                let loaded = if sync {
                    mpv.load_with_file_options_sync(target, options)
                } else {
                    mpv.load_with_file_options(target, options)
                };
                loaded.unwrap();
            };
            let option = || mpv.reader().get_string("options/keep-open").unwrap();
            let until = |what: &str, done: &dyn Fn() -> bool| {
                let since = Instant::now();
                while !done() {
                    assert!(since.elapsed() < Duration::from_secs(10), "{case}: {what}");
                    std::thread::sleep(Duration::from_millis(5));
                }
            };
            let ends = || {
                let events = mpv.take_lifecycle_events();
                events.iter().any(
                    |event| matches!(event, MpvEvent::EndFile { reason, .. } if reason.is_eof()),
                )
            };
            load(song, &[]);
            mpv.hold_at_end(true).unwrap();
            until("the repeated one stands at its end", &|| {
                mpv.observed_end().is_some()
            });
            mpv.set_paused(true).unwrap();
            until("it is paused", &|| mpv.observed_playback_state().paused);
            mpv.take_lifecycle_events();
            load(&url, &mpv.held_end(&url));
            if !late {
                mpv.hold_at_end(false).unwrap();
            }
            mpv.set_paused(false).unwrap();
            until("the address plays", &|| {
                // The song is shorter than that.
                mpv.observed_engine_position()
                    .is_some_and(|at| (1.1..2.0).contains(&at))
            });
            if late {
                mpv.hold_at_end(false).unwrap();
                std::thread::sleep(Duration::from_millis(100));
            }
            assert_eq!(option().as_deref(), Some("always"), "{case}: it is held");
            mpv.take_lifecycle_events();
            until("the address ends", &ends);
            until("nothing is held", &|| option().as_deref() == Some("no"));
            load(song, &[]);
            until("the file ends", &ends);
            // A hold that came too late for its file goes to the next one, and is taken from it.
            mpv.command(&["set", "keep-open", "always"]).unwrap();
            load(song, &[]);
            until("the file after a late hold ends", &ends);
            // And a repeat after all that is held.
            mpv.hold_at_end(true).unwrap();
            load(song, &[]);
            until("the next repeated one stands at its end", &|| {
                mpv.observed_end().is_some()
            });
            std::thread::sleep(Duration::from_millis(300));
            assert!(!ends(), "{case}: it repeats");
        }
        root.close().unwrap();
    }

    #[test]
    fn new_headless_with_options_uses_null_vo_and_disables_supported_scripting() {
        let options = [
            ("ao".to_owned(), "null".to_owned()),
            ("pause".to_owned(), "yes".to_owned()),
            ("audio-display".to_owned(), "no".to_owned()),
            ("idle".to_owned(), "yes".to_owned()),
        ];
        let mpv = Mpv::new_headless_with_options(&options)
            .expect("headless handle must initialize even when scripting options are absent");
        let reader = RawReader::new(mpv.handle);
        assert_eq!(
            reader.get_string("vo").ok().flatten().as_deref(),
            Some("null")
        );
        assert_eq!(
            reader.get_string("ao").ok().flatten().as_deref(),
            Some("null")
        );
        assert_eq!(
            reader.get_string("hwdec").ok().flatten().as_deref(),
            Some("no")
        );
        // When this libmpv build includes Lua scripting, both hooks are turned off.
        if let Ok(Some(ytdl)) = reader.get_string("ytdl") {
            assert_eq!(ytdl, "no");
        }
        if let Ok(Some(load_scripts)) = reader.get_string("load-scripts") {
            assert_eq!(load_scripts, "no");
        }
    }
}
