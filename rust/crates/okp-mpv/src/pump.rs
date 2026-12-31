//! Background event pump for the libmpv client API.
//!
//! The GTK shell used to poll mpv from the GLib main context every 200 ms —
//! a synchronous `mpv_get_property` burst on the thread that drives the UI, the
//! exact deadlock class the #133 tripwire was built to catch. This module
//! retires that poll: a dedicated background thread owns event reception
//! (`mpv_set_wakeup_callback` wakes it, `mpv_wait_event` drains it) and reads
//! every observed property off the render/UI thread, publishing the result into
//! a lock-guarded [`Snapshot`]. The shell then projects that snapshot onto its
//! widgets without ever touching mpv from the main context — the reads become
//! plain in-memory lookups, so the guard stays green.
//!
//! Lifecycle and requested async-command events are queued for the shell to
//! drain in order; property changes only ever mutate the snapshot.

use okp_core::feedback::{LogEvent, record_engine_warning, record_event};
use std::collections::VecDeque;
use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use libc::{c_char, c_void};
use okp_core::web_stream::{LastSeen, is_lost_connection, is_web_address};

use crate::ffi;
use crate::player::{
    AbLoopState, AudioDevice, AudioMetadata, Chapter, EndFileReason, EntryEvent, MediaInfo,
    MpvEvent, PlaybackDiagnostics, PlaybackState, RawReader, SoftwareRotation, Track,
    VideoDimensions, WaylandPresentationFeedback, audio_device_selected,
    audio_devices_from_entries, end_file_reason, media_info_with_source, played_end_reason,
};
use crate::subtitle_layout::LayoutRecord;

/// Properties the pump observes so mpv wakes it (and refreshes the snapshot)
/// whenever any of them changes. Most use `MPV_FORMAT_NONE` and are re-read on
/// the background thread. Audio devices deliberately consume typed event
/// payloads: querying that backend synchronously can block during PipeWire
/// teardown and must never hold the main event pump hostage.
const OBSERVED_PROPERTIES: &[(&str, libc::c_int)] = &[
    // Playback scalars projected onto the transport bar.
    ("time-pos", ffi::MPV_FORMAT_NONE),
    ("duration", ffi::MPV_FORMAT_NONE),
    ("seekable", ffi::MPV_FORMAT_NONE),
    ("pause", ffi::MPV_FORMAT_NONE),
    ("volume", ffi::MPV_FORMAT_NONE),
    ("mute", ffi::MPV_FORMAT_NONE),
    ("speed", ffi::MPV_FORMAT_NONE),
    ("demuxer-cache-duration", ffi::MPV_FORMAT_NONE),
    // Container frame rate for the seek/frame-step readout; changes on load.
    ("container-fps", ffi::MPV_FORMAT_NONE),
    // Live acceptance diagnostics. Reads remain on the pump thread; the GTK
    // main context only consumes the published snapshot.
    ("hwdec-current", ffi::MPV_FORMAT_NONE),
    ("decoder-frame-drop-count", ffi::MPV_FORMAT_NONE),
    ("frame-drop-count", ffi::MPV_FORMAT_NONE),
    // Buffering state, so a network cache stall is never mistaken for a stalled
    // decoder by the hardware-decoding guard.
    ("core-idle", ffi::MPV_FORMAT_NONE),
    ("paused-for-cache", ffi::MPV_FORMAT_NONE),
    ("seeking", ffi::MPV_FORMAT_NONE),
    // How far the cache has refilled towards resuming, for a buffering readout.
    ("cache-buffering-state", ffi::MPV_FORMAT_NONE),
    // Subtitle state surfaced in the subtitle popover / saved preferences.
    ("sub-delay", ffi::MPV_FORMAT_NONE),
    ("sub-scale", ffi::MPV_FORMAT_NONE),
    ("secondary-sid", ffi::MPV_FORMAT_NONE),
    // Audio sync offset surfaced in the audio popover / saved preferences.
    ("audio-delay", ffi::MPV_FORMAT_NONE),
    // A-B loop endpoints surfaced on the timeline.
    ("eof-reached", ffi::MPV_FORMAT_FLAG),
    ("ab-loop-a", ffi::MPV_FORMAT_NONE),
    ("ab-loop-b", ffi::MPV_FORMAT_NONE),
    // Lists that only change on load / track or device selection.
    ("track-list", ffi::MPV_FORMAT_NONE),
    // An audio graph selects its input tracks; older engines (mpv 0.36) do not report that
    // as a track-list change, so a graph change refreshes the tracks too.
    ("lavfi-complex", ffi::MPV_FORMAT_NONE),
    ("chapter-list", ffi::MPV_FORMAT_NONE),
    ("audio-device-list", ffi::MPV_FORMAT_NODE),
    ("audio-device", ffi::MPV_FORMAT_STRING),
    ("af", ffi::MPV_FORMAT_NODE),
    ("replaygain", ffi::MPV_FORMAT_STRING),
    ("audio-channels", ffi::MPV_FORMAT_STRING),
    ("audio-out-params", ffi::MPV_FORMAT_NONE),
];

/// Called on the pump thread after each pass has published fresh observations
/// and queued its lifecycle events. See [`crate::Mpv::set_observation_listener`].
pub(crate) type ObservationListener = Arc<dyn Fn() + Send + Sync>;

const SHUTDOWN_JOIN_TIMEOUT: Duration = Duration::from_millis(250);
const SHUTDOWN_JOIN_POLL_INTERVAL: Duration = Duration::from_millis(5);

/// The observed state the shell projects onto its widgets. Cloned out of the
/// pump under a short lock; never holds an mpv handle.
#[derive(Clone)]
pub(crate) struct Snapshot {
    pub(crate) playback: PlaybackState,
    pub(crate) playback_diagnostics: PlaybackDiagnostics,
    avsync: Option<f64>,
    pub(crate) ab_loop: AbLoopState,
    /// How many A-B loop writes had finished before `ab_loop` was read.
    ab_loop_writes: u64,
    pub(crate) subtitle_delay: f64,
    pub(crate) subtitle_scale: f64,
    pub(crate) audio_delay: f64,
    pub(crate) speed: f64,
    pub(crate) secondary_subtitle_id: Option<i64>,
    pub(crate) video_dimensions: Option<VideoDimensions>,
    pub(crate) chapters: Vec<Chapter>,
    pub(crate) tracks: Vec<Track>,
    audio_output: crate::AudioOutput,
    pub(crate) media_info: Option<MediaInfo>,
    media_info_entry: Option<i64>,
    audio_metadata: Option<AudioMetadata>,
    /// Since when the file stands still at its end: see `Mpv::hold_at_end`.
    end: Option<Instant>,
    /// What libmpv calls the open file, from the time it is loaded, also after its end.
    location: Option<String>,
    /// Where the playhead was last played or put: not the target of a seek that never arrived and
    /// not the end of the file. Stays after the end.
    place: Option<f64>,
    /// The settled playhead: since when it is there, and where.
    clock: Option<(Instant, f64)>,
    /// Since when it goes forward by small steps, the last of them, and how many there were.
    run: Option<(Instant, Instant, u32)>,
    /// The last seek that was asked for.
    sought: Option<Instant>,
    /// Since when a seek is under way to this target. Also one that nobody asked for with a seek, such as
    /// a chapter.
    under_way: Option<(Instant, Option<f64>)>,
    /// Where the playhead belongs: where it was last played, or the target of the last seek or open.
    course: Option<f64>,
    /// The target of the last seek as it was asked for, until it must have arrived. It can be over, or
    /// refused, before a pass has seen it.
    headed: Option<Heading>,
    /// A seek is under way on this pass.
    seeks_now: bool,
    /// When libmpv last came to an end that was none, because the stream had broken.
    false_end: Option<Instant>,
    /// The last of a web address that libmpv reads by itself, until the next file starts.
    web: LastSeen,
    /// The file that ended last was one, and its connection was lost before the end.
    cut_short: bool,
}

/// Where a seek goes.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Heading {
    To(f64),
    /// To the next line of a subtitle: only libmpv knows where that is.
    Somewhere,
}

/// A clock that shows the same for longer stands still.
const STANDS: Duration = Duration::from_millis(500);

impl Snapshot {
    /// libmpv says whether the file stands at its end.
    fn ends(&mut self, end: bool, now: Instant) {
        self.end = end.then_some(now);
        if end && self.broke_off() {
            self.false_end = Some(now);
        }
    }

    /// The clock as it may be told. When the stream breaks, libmpv puts itself at the target of a
    /// seek or at the end of the file, and neither has been played. A film that never came to play
    /// is nowhere.
    fn told(&self) -> PlaybackState {
        let mut playback = self.playback;
        if self.broke_off() {
            playback.time_pos = playback.time_pos.and(self.place);
        }
        playback
    }

    /// `waits`: a seek is under way on this pass.
    fn follow_seek(&mut self, waits: bool, now: Instant) {
        let target = self.playback.time_pos;
        let same = |(_, last): &(Instant, Option<f64>)| target.is_none() || *last == target;
        self.under_way = waits.then(|| self.under_way.filter(same).unwrap_or((now, target)));
    }

    /// A seek of the viewer counts from the moment it was asked for, before a pass has seen it.
    fn diagnostics(&self) -> PlaybackDiagnostics {
        let mut diagnostics = self.playback_diagnostics.clone();
        let seen = self.under_way.map(|(since, _)| since);
        diagnostics.seek_since = seen.map(|since| self.sought.map_or(since, |at| at.max(since)));
        diagnostics
    }

    fn broke_off(&self) -> bool {
        self.location
            .as_deref()
            .is_some_and(okp_core::jellyfin::broke_off)
    }

    fn length(&self) -> f64 {
        self.playback.duration.unwrap_or(f64::INFINITY)
    }

    /// Whether a playhead at `at` is where the film was, or where it was sent. After a break libmpv puts
    /// itself at the end of the file, looks for a last picture and can play the tail from there. It says
    /// that this is the end, but takes that back, and a busy machine does not hear of it.
    fn is_on_course(&self, at: f64) -> bool {
        // A seek goes to a key picture, mostly the one before its target. In a short file that is near.
        let short = self.length() / 10.0;
        let near = |from| (-short.min(15.0)..=short.min(5.0)).contains(&(at - from));
        near(self.course.unwrap_or(0.0))
            || match self.headed {
                Some(Heading::To(target)) => near(target),
                Some(Heading::Somewhere) => !self.is_in_tail(at),
                None => false,
            }
    }

    /// Whether `at` is so near the end that libmpv can have gone there by itself.
    fn is_in_tail(&self, at: f64) -> bool {
        at > self.length() - (self.length() / 10.0).min(15.0)
    }

    /// The viewer asks for a seek now. `args` are those of libmpv: `seek`, how far, and from where.
    fn heads(&mut self, args: &[&str], now: Instant) {
        self.sought = Some(now);
        let far = args.get(1).and_then(|far| far.parse::<f64>().ok());
        self.headed = match (args.first(), args.get(2).copied().unwrap_or("relative")) {
            (Some(&"seek"), how) if how.starts_with("absolute") && !how.contains("percent") => far,
            // Several in a row add up.
            (Some(&"seek"), how) if how.starts_with("relative") && !how.contains("percent") => {
                let from = match self.headed {
                    Some(Heading::To(target)) => Some(target),
                    _ => self.course,
                };
                from.zip(far).map(|(from, far)| (from + far).max(0.0))
            }
            _ => None,
        }
        .map(Heading::To)
        .or(Some(Heading::Somewhere));
    }

    /// Where the playhead is on this pass. `settled`: it is neither on its way nor at the end.
    /// From a stream that broke only a film that plays counts: what was read before still does.
    fn moves_to(&mut self, at: Option<f64>, settled: bool, now: Instant) {
        let Some(at) = at.filter(|_| settled) else {
            (self.clock, self.run) = (None, None);
            // The target of a seek. The end is none: libmpv goes there by itself.
            if let Some(target) = at.filter(|at| self.seeks_now && *at < self.length() - 1.0) {
                self.course = Some(target);
            }
            return;
        };
        // Most passes are not about the clock, and find it where it was.
        let same = |(then, last)| at == last && now.saturating_duration_since(then) <= STANDS;
        if !self.clock.is_some_and(same) {
            let before = self.clock.replace((now, at));
            let from = before.filter(|(then, last)| {
                let most = now.saturating_duration_since(*then).as_secs_f64().min(1.0) * 4.0 + 0.5;
                at > *last && at - last <= most
            });
            self.run = from.map(|(then, _)| {
                let (since, _, steps) = self.run.unwrap_or((then, then, 0));
                (since, now, steps + 1)
            });
        }
        // After a false end libmpv looks for a last picture, and can play the tail of the file from
        // there. Nobody wanted that, so only a seek of the viewer leads on.
        if self.false_end.is_some_and(|end| self.sought <= Some(end)) && self.broke_off() {
            return;
        }
        let on_course = !self.broke_off() || self.is_on_course(at);
        if on_course {
            self.course = Some(at);
        }
        let arrived = |sought| now.saturating_duration_since(sought) >= Duration::from_secs(1);
        if self.sought.is_some_and(arrived) {
            self.headed = None;
        }
        if let Some(location) = &self.location {
            // It can also have been sent somewhere unseen, and the server is back. That it plays on from
            // what had failed tells it then, but not in the tail, which libmpv plays by itself.
            let plays = self.run.filter(|_| on_course || !self.is_in_tail(at));
            let plays = plays.map(|(since, last, _)| (since, last));
            okp_core::jellyfin::goes_on(location, self.sought, plays);
        }
        // One step can also be the last picture that libmpv looks for at a false end. A web server that
        // was lost once can be so again, and then a seek arrives where nothing ever plays.
        let doubtful = self.broke_off() || self.web.lost;
        if !doubtful || on_course && self.run.is_some_and(|(_, _, steps)| steps > 1) {
            self.place = Some(at);
            if let Some(location) = &self.location {
                let second = self.secondary_subtitle_id;
                okp_core::jellyfin::played(location, at, &self.tracks, second);
            }
        }
    }
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            playback: PlaybackState::default(),
            playback_diagnostics: PlaybackDiagnostics::default(),
            avsync: None,
            ab_loop: AbLoopState::default(),
            ab_loop_writes: 0,
            subtitle_delay: 0.0,
            audio_delay: 0.0,
            // Scale and speed report as 1.0 (100 % / normal) before mpv has a
            // value, matching the shell's historical `unwrap_or(1.0)` fallbacks.
            subtitle_scale: 1.0,
            speed: 1.0,
            secondary_subtitle_id: None,
            video_dimensions: None,
            chapters: Vec::new(),
            tracks: Vec::new(),
            audio_output: crate::AudioOutput::default(),
            media_info: None,
            media_info_entry: None,
            audio_metadata: None,
            end: None,
            location: None,
            place: None,
            clock: None,
            run: None,
            sought: None,
            under_way: None,
            course: None,
            headed: None,
            seeks_now: false,
            false_end: None,
            web: LastSeen::default(),
            cut_short: false,
        }
    }
}

#[derive(Default, Clone, Copy)]
struct RecomputeFlags {
    restarted: bool,
    tracks: bool,
    chapters: bool,
    media_info: bool,
    audio_metadata: bool,
}

impl RecomputeFlags {
    fn all() -> Self {
        Self {
            restarted: false,
            tracks: true,
            chapters: true,
            // No media is loaded at startup, so a full metadata walk here only
            // adds dozens of blocking reads before the first useful event.
            media_info: false,
            audio_metadata: false,
        }
    }
}

/// State shared between the shell (main thread), the mpv wakeup callback (a
/// foreign mpv thread), and the pump thread. `RawReader` is a bare handle
/// pointer, so the whole struct is only `Send`/`Sync` by our own guarantee that
/// the libmpv client API is thread-safe.
struct PumpShared {
    presentation_log: bool,
    reader: RawReader,
    runtime_versions: Mutex<(Option<String>, Option<String>)>,
    snapshot: Mutex<Snapshot>,
    events: Mutex<Vec<EntryEvent>>,
    wayland_presentation_feedback: Mutex<Vec<WaylandPresentationFeedback>>,
    diagnostic_messages: Mutex<VecDeque<String>>,
    media_source: Mutex<Option<PathBuf>>,
    /// Set from the request until the sample is there: another request meanwhile adds none.
    inspect_statistics: AtomicBool,
    /// The last finite duration observed for the current entry, so `EndFile` can
    /// report how long the ended source was even though mpv has already unloaded
    /// it by then (#768). Cleared on `FileLoaded`, taken by `EndFile`.
    last_duration: Mutex<Option<f64>>,
    listener: Mutex<Option<ObservationListener>>,
    wake: Mutex<bool>,
    condvar: Condvar,
    running: AtomicBool,
    decoder_warning_reported: AtomicBool,
    auto_load_external_subtitles: Arc<AtomicBool>,
    software_rotation: Arc<SoftwareRotation>,
    subtitle_layout: LayoutRecord,
    /// The highest playlist entry id known or reserved for this engine. libmpv
    /// allocates entry ids in increasing order, so the next queued load gets at
    /// least `entry_floor + 1` (#769, #1162).
    entry_floor: AtomicI64,
    /// Subtitle files that libmpv was asked for in the background, by the request.
    subtitles_asked: Mutex<Vec<(u64, PathBuf)>>,
    /// The threads that look at those files once more. They use the handle.
    subtitle_loaders: Mutex<Vec<JoinHandle<()>>>,
    /// The engine has not answered [`EventPump::ask`] yet.
    asking: AtomicBool,
    is_utf_16: Mutex<fn(&Path) -> bool>,
    /// A-B loop writes this client has finished. See [`EventPump::note_ab_loop_write`].
    ab_loop_writes: AtomicU64,
    /// Opt-in open trace only: when picture and sound start moving after the
    /// latest playback restart.
    onset: Mutex<OnsetTrace>,
}

/// The engine owes an answer until this is dropped, also when the question panics.
struct Asking(Arc<PumpShared>);

impl Drop for Asking {
    fn drop(&mut self) {
        self.0.asking.store(false, Ordering::Release);
    }
}

pub(crate) struct EventPump {
    handle: NonNull<ffi::mpv_handle>,
    shared: Arc<PumpShared>,
    join: Option<JoinHandle<()>>,
}

impl EventPump {
    /// Register the observed properties and the wakeup callback, then spawn the
    /// background pump. Must be called on the thread that owns `handle` (the UI
    /// thread) after `mpv_initialize`.
    pub(crate) fn start(
        handle: NonNull<ffi::mpv_handle>,
        auto_load_external_subtitles: Arc<AtomicBool>,
        software_rotation: Arc<SoftwareRotation>,
        subtitle_layout: LayoutRecord,
    ) -> Self {
        Self::start_with_audio_devices(
            handle,
            true,
            auto_load_external_subtitles,
            software_rotation,
            subtitle_layout,
        )
    }

    pub(crate) fn start_without_audio_devices(
        handle: NonNull<ffi::mpv_handle>,
        auto_load_external_subtitles: Arc<AtomicBool>,
        software_rotation: Arc<SoftwareRotation>,
        subtitle_layout: LayoutRecord,
    ) -> Self {
        Self::start_with_audio_devices(
            handle,
            false,
            auto_load_external_subtitles,
            software_rotation,
            subtitle_layout,
        )
    }

    fn start_with_audio_devices(
        handle: NonNull<ffi::mpv_handle>,
        observe_audio_devices: bool,
        auto_load_external_subtitles: Arc<AtomicBool>,
        software_rotation: Arc<SoftwareRotation>,
        subtitle_layout: LayoutRecord,
    ) -> Self {
        let shared = Arc::new(PumpShared {
            presentation_log: std::env::var_os("OKP_PRESENT_LOG").is_some(),
            reader: RawReader::new(handle),
            runtime_versions: Mutex::default(),
            snapshot: Mutex::new(Snapshot::default()),
            events: Mutex::new(Vec::new()),
            wayland_presentation_feedback: Mutex::new(Vec::new()),
            diagnostic_messages: Mutex::new(VecDeque::new()),
            media_source: Mutex::new(None),
            inspect_statistics: AtomicBool::new(false),
            last_duration: Mutex::new(None),
            listener: Mutex::new(None),
            // Start "pending" so the pump populates the snapshot immediately.
            wake: Mutex::new(true),
            condvar: Condvar::new(),
            running: AtomicBool::new(true),
            decoder_warning_reported: AtomicBool::new(false),
            auto_load_external_subtitles,
            software_rotation,
            subtitle_layout,
            entry_floor: AtomicI64::new(0),
            subtitles_asked: Mutex::new(Vec::new()),
            subtitle_loaders: Mutex::new(Vec::new()),
            asking: AtomicBool::new(false),
            is_utf_16: Mutex::new(crate::subtitle_charset::is_utf_16),
            ab_loop_writes: AtomicU64::new(0),
            onset: Mutex::new(OnsetTrace::default()),
        });

        for (name, format) in OBSERVED_PROPERTIES {
            if !observe_audio_devices && matches!(*name, "audio-device-list" | "audio-device") {
                continue;
            }
            let cname = CString::new(*name).expect("observed property names never contain nul");
            unsafe {
                ffi::mpv_observe_property(handle.as_ptr(), 0, cname.as_ptr(), *format);
            }
        }

        // The callback ctx borrows the Arc allocation; it stays valid because
        // `self.shared` outlives the callback (we unset it before dropping).
        unsafe {
            ffi::mpv_set_wakeup_callback(
                handle.as_ptr(),
                Some(wakeup_trampoline),
                Arc::as_ptr(&shared) as *mut c_void,
            );
        }

        let thread_shared = Arc::clone(&shared);
        let join = thread::Builder::new()
            .name("okp-mpv-pump".to_owned())
            .spawn(move || pump_loop(&thread_shared))
            .expect("spawning the mpv event pump thread must succeed");

        Self {
            handle,
            shared,
            join: Some(join),
        }
    }

    pub(crate) fn end(&self) -> Option<Instant> {
        lock(&self.shared.snapshot).end
    }

    /// Where the engine itself is, whatever [`Self::playback_state`] tells.
    pub(crate) fn engine_position(&self) -> Option<f64> {
        lock(&self.shared.snapshot).playback.time_pos
    }

    /// The viewer asks for a seek now, with these arguments of libmpv.
    pub(crate) fn seeks(&self, args: &[&str]) {
        lock(&self.shared.snapshot).heads(args, Instant::now());
    }

    /// Where the open file, or the one that has just ended, was last played or put.
    pub(crate) fn place(&self) -> Option<f64> {
        lock(&self.shared.snapshot).place
    }

    /// Whether the file that has just ended is a web address whose connection was lost.
    pub(crate) fn cut_short(&self) -> bool {
        lock(&self.shared.snapshot).cut_short
    }

    /// The open film goes back to its beginning.
    pub(crate) fn starts_over(&self) {
        if let Some(location) = &lock(&self.shared.snapshot).location {
            okp_core::jellyfin::starts_over(location);
        }
    }

    pub(crate) fn playback_state(&self) -> PlaybackState {
        lock(&self.shared.snapshot).told()
    }

    pub(crate) fn avsync(&self) -> Option<f64> {
        lock(&self.shared.snapshot).avsync
    }

    pub(crate) fn runtime_versions(&self) -> (Option<String>, Option<String>) {
        lock(&self.shared.runtime_versions).clone()
    }

    pub(crate) fn playback_diagnostics(&self) -> PlaybackDiagnostics {
        lock(&self.shared.snapshot).diagnostics()
    }

    /// The clock and the diagnostics of one pass. Read one after the other, they can come
    /// from two passes and pair a finished cache pause with a clock that already runs.
    pub(crate) fn playback_with_diagnostics(&self) -> (PlaybackState, PlaybackDiagnostics) {
        let snapshot = lock(&self.shared.snapshot);
        (snapshot.told(), snapshot.diagnostics())
    }

    /// Publishes a pass the way the pump thread does, from any thread.
    #[cfg(test)]
    pub(crate) fn publisher(&self) -> impl Fn(PlaybackState, PlaybackDiagnostics) + Send + use<> {
        let shared = Arc::clone(&self.shared);
        move |playback, diagnostics| {
            let mut snapshot = lock(&shared.snapshot);
            snapshot.playback = playback;
            snapshot.playback_diagnostics = diagnostics;
        }
    }

    pub(crate) fn take_wayland_presentation_feedback(&self) -> Vec<WaylandPresentationFeedback> {
        std::mem::take(&mut *lock(&self.shared.wayland_presentation_feedback))
    }

    pub(crate) fn ab_loop_state(&self) -> AbLoopState {
        lock(&self.shared.snapshot).ab_loop
    }

    /// The reported endpoints and how many A-B loop writes they include.
    pub(crate) fn ab_loop_with_writes(&self) -> (AbLoopState, u64) {
        let snapshot = lock(&self.shared.snapshot);
        (snapshot.ab_loop, snapshot.ab_loop_writes)
    }

    /// Count an A-B loop write. Call it only after libmpv has carried the write
    /// out: a pass that sees the new count then also reads the new endpoints.
    pub(crate) fn note_ab_loop_write(&self) {
        self.shared.ab_loop_writes.fetch_add(1, Ordering::AcqRel);
    }

    pub(crate) fn ab_loop_writes(&self) -> u64 {
        self.shared.ab_loop_writes.load(Ordering::Acquire)
    }

    pub(crate) fn subtitle_delay(&self) -> f64 {
        lock(&self.shared.snapshot).subtitle_delay
    }

    pub(crate) fn audio_delay(&self) -> f64 {
        lock(&self.shared.snapshot).audio_delay
    }

    pub(crate) fn subtitle_scale(&self) -> f64 {
        lock(&self.shared.snapshot).subtitle_scale
    }

    pub(crate) fn speed(&self) -> f64 {
        lock(&self.shared.snapshot).speed
    }

    pub(crate) fn secondary_subtitle_id(&self) -> Option<i64> {
        lock(&self.shared.snapshot).secondary_subtitle_id
    }

    pub(crate) fn audio_metadata(&self) -> Option<AudioMetadata> {
        lock(&self.shared.snapshot).audio_metadata.clone()
    }

    pub(crate) fn video_dimensions(&self) -> Option<VideoDimensions> {
        lock(&self.shared.snapshot).video_dimensions
    }

    pub(crate) fn chapters(&self) -> Vec<Chapter> {
        lock(&self.shared.snapshot).chapters.clone()
    }

    pub(crate) fn tracks(&self) -> Vec<Track> {
        lock(&self.shared.snapshot).tracks.clone()
    }

    pub(crate) fn tracks_and_secondary_subtitle(&self) -> (Vec<Track>, Option<i64>) {
        let snapshot = lock(&self.shared.snapshot);
        (snapshot.tracks.clone(), snapshot.secondary_subtitle_id)
    }

    pub(crate) fn audio_devices(&self) -> Vec<AudioDevice> {
        lock(&self.shared.snapshot).audio_output.devices.clone()
    }

    pub(crate) fn audio_output(&self) -> crate::AudioOutput {
        lock(&self.shared.snapshot).audio_output.clone()
    }

    pub(crate) fn media_info(&self) -> Option<MediaInfo> {
        lock(&self.shared.snapshot).media_info.clone()
    }

    pub(crate) fn inspect_media_info(&self) -> Option<(i64, MediaInfo)> {
        if !self.shared.inspect_statistics.swap(true, Ordering::Relaxed) {
            *lock(&self.shared.wake) = true;
            self.shared.condvar.notify_one();
        }
        self.inspected_media_info()
    }

    /// The last sample, with the entry that it is of. Asks for none.
    pub(crate) fn inspected_media_info(&self) -> Option<(i64, MediaInfo)> {
        let snapshot = lock(&self.shared.snapshot);
        snapshot.media_info_entry.zip(snapshot.media_info.clone())
    }

    /// Whether the sample that was asked for is still being taken.
    pub(crate) fn is_inspecting(&self) -> bool {
        self.shared.inspect_statistics.load(Ordering::Acquire)
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn read_subtitles_with(&self, is_utf_16: fn(&Path) -> bool) {
        *lock(&self.shared.is_utf_16) = is_utf_16;
    }

    /// Ask the engine itself, for what the snapshot shows only later, but wait no longer than
    /// `patience`: its core can be busy, and the caller draws the window. None when it does not
    /// answer in time, also while it still owes the answer before. The thread uses the handle, so
    /// a shutdown leaves the handle until that is over.
    pub(crate) fn ask<T: Send + 'static>(
        &self,
        patience: Duration,
        ask: impl FnOnce(&RawReader) -> T + Send + 'static,
    ) -> Option<T> {
        if self.shared.asking.swap(true, Ordering::AcqRel) {
            return None;
        }
        // Without a thread it is dropped with the question.
        let asking = Asking(Arc::clone(&self.shared));
        let (tell, answer) = std::sync::mpsc::sync_channel(1);
        let asks = thread::Builder::new()
            .name("okp-mpv-ask".to_owned())
            .spawn(move || {
                let reply = ask(&asking.0.reader);
                drop(asking);
                let _ = tell.send(reply); // nobody may wait for it any more
            });
        let asks = asks.ok()?;
        let mut threads = lock(&self.shared.subtitle_loaders);
        threads.retain(|thread| !thread.is_finished());
        threads.push(asks);
        drop(threads);
        answer.recv_timeout(patience).ok()
    }

    /// `path` is being added by the command `request_id`.
    pub(crate) fn note_subtitle(&self, request_id: u64, path: PathBuf) {
        lock(&self.shared.subtitles_asked).push((request_id, path));
    }

    /// Record a playlist entry id libmpv reported for this engine.
    pub(crate) fn note_entry(&self, id: i64) {
        self.shared.entry_floor.fetch_max(id, Ordering::AcqRel);
    }

    /// The lowest entry id a load queued now can receive: one above every id
    /// known or reserved so far. libmpv only ever hands out larger ids, so
    /// events of earlier entries compare below it (#769) while the queued load
    /// never waits for libmpv's core thread (#1162).
    ///
    /// Read it before queuing the load and [`Self::note_entry`] it after: libmpv
    /// can start the entry as soon as it is queued, and once the pump has seen
    /// that, this is one above the load's own id.
    pub(crate) fn next_entry(&self) -> i64 {
        self.shared.entry_floor.load(Ordering::Acquire) + 1
    }

    /// `path` is the local file that loads. One that repeats keeps its performer and album.
    pub(crate) fn begin_media_load(&self, path: Option<&Path>) {
        let repeats = path.is_some() && lock(&self.shared.media_source).as_deref() == path;
        let mut snapshot = lock(&self.shared.snapshot);
        snapshot.video_dimensions = None;
        snapshot.media_info = None;
        snapshot.media_info_entry = None;
        if !repeats {
            snapshot.audio_metadata = None;
        }
        drop(snapshot);
        lock(&self.shared.diagnostic_messages).clear();
        self.shared
            .decoder_warning_reported
            .store(false, Ordering::Release);
    }

    /// The performer and the album go with the song, before another title stands beside them.
    pub(crate) fn forget_audio_metadata(&self) {
        lock(&self.shared.snapshot).audio_metadata = None;
    }

    /// Drain the lifecycle events queued since the last call, oldest first.
    pub(crate) fn take_lifecycle_events(&self) -> Vec<MpvEvent> {
        self.take_lifecycle_events_with_entries()
            .into_iter()
            .map(|entry| entry.event)
            .collect()
    }

    /// [`Self::take_lifecycle_events`] with the playlist entry of each event.
    pub(crate) fn take_lifecycle_events_with_entries(&self) -> Vec<EntryEvent> {
        std::mem::take(&mut *lock(&self.shared.events))
    }

    pub(crate) fn set_observation_listener(&self, listener: Option<ObservationListener>) {
        *lock(&self.shared.listener) = listener;
    }

    /// Record the local path backing the current media so `media-info` reports
    /// the same title/path the shell would have passed synchronously. Source
    /// identity is a local projection, so update it without another libmpv
    /// metadata walk; the next `FileLoaded` refresh fills the engine fields.
    pub(crate) fn set_media_source(&self, source: Option<PathBuf>) {
        let mut stored_source = lock(&self.shared.media_source);
        *stored_source = source;
        let mut snapshot = lock(&self.shared.snapshot);
        snapshot.media_info = stored_source.as_deref().map(|source| {
            let source_path = source.display().to_string();
            let existing = snapshot
                .media_info
                .take()
                .filter(|info| info.path.as_deref() == Some(source_path.as_str()));
            media_info_with_source(existing, source)
        });
    }

    /// Stop the wakeup callback and wake the pump so it observes the shutdown
    /// flag. A prompt worker is joined here; a worker blocked inside libmpv is
    /// returned to the owner so handle destruction can be deferred without
    /// blocking the caller or racing the in-flight API call.
    pub(crate) fn shutdown(mut self) -> Option<JoinHandle<()>> {
        unsafe {
            ffi::mpv_set_wakeup_callback(self.handle.as_ptr(), None, ptr::null_mut());
        }
        self.shared.running.store(false, Ordering::Release);
        self.shared.condvar.notify_all();
        let blocked = self
            .join
            .take()
            .and_then(|join| join_with_timeout(join, SHUTDOWN_JOIN_TIMEOUT).err());
        if blocked.is_some() {
            eprintln!("[okp-mpv] event pump exceeded the shutdown deadline; deferring teardown");
        }
        let loaders = std::mem::take(&mut *lock(&self.shared.subtitle_loaders));
        with_loaders(blocked, loaders)
    }
}

/// The handle stays until the last loader is done with it.
fn with_loaders(
    pump: Option<JoinHandle<()>>,
    loaders: Vec<JoinHandle<()>>,
) -> Option<JoinHandle<()>> {
    let busy: Vec<_> = loaders
        .into_iter()
        .filter(|loader| !loader.is_finished())
        .collect();
    if busy.is_empty() {
        return pump;
    }
    let all = thread::spawn(move || {
        for worker in pump.into_iter().chain(busy) {
            let _ = worker.join();
        }
    });
    Some(all)
}

fn load_again(shared: &Arc<PumpShared>, path: PathBuf) {
    // After a shutdown nobody would wait for the thread any more.
    if !shared.running.load(Ordering::Acquire) {
        return;
    }
    let (reader, is_utf_16) = (shared.reader, *lock(&shared.is_utf_16));
    let mut loaders = lock(&shared.subtitle_loaders);
    loaders.retain(|loader| !loader.is_finished());
    let loader = thread::Builder::new()
        .name("okp-mpv-subtitle".to_owned())
        .spawn(move || crate::subtitle_charset::load_again(&reader, &path, is_utf_16));
    loaders.extend(loader.ok());
}

fn join_with_timeout(join: JoinHandle<()>, timeout: Duration) -> Result<(), JoinHandle<()>> {
    let deadline = Instant::now() + timeout;
    while !join.is_finished() {
        let now = Instant::now();
        if now >= deadline {
            return Err(join);
        }
        thread::sleep((deadline - now).min(SHUTDOWN_JOIN_POLL_INTERVAL));
    }
    let _ = join.join();
    Ok(())
}

/// Wakeup callback invoked by mpv on a foreign thread whenever events are
/// pending. It only flips the pending flag and signals the pump — no client API
/// calls, per the mpv contract.
unsafe extern "C" fn wakeup_trampoline(ctx: *mut c_void) {
    let Some(shared) = (unsafe { (ctx as *const PumpShared).as_ref() }) else {
        return;
    };
    *lock(&shared.wake) = true;
    shared.condvar.notify_one();
}

fn pump_loop(shared: &Arc<PumpShared>) {
    let reader = &shared.reader;
    let versions = (
        reader.get_string("mpv-version").ok().flatten(),
        reader.get_string("ffmpeg-version").ok().flatten(),
    );
    *lock(&shared.runtime_versions) = versions;
    // Populate the snapshot once so observed reads return real data promptly.
    recompute(shared, RecomputeFlags::all(), None);

    // The playlist entry libmpv started most recently. Its `FileLoaded` can
    // arrive in a later pass than its `StartFile`.
    let mut started = None;
    let mut loaded = None;
    let mut renderer = RendererSize::default();
    while shared.running.load(Ordering::Acquire) {
        {
            let mut pending = lock(&shared.wake);
            while !*pending && shared.running.load(Ordering::Acquire) {
                pending = shared
                    .condvar
                    .wait(pending)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            *pending = false;
        }
        if !shared.running.load(Ordering::Acquire) {
            break;
        }

        let (lifecycle, flags) = drain_events(shared, started, loaded, renderer);
        started = lifecycle.started;
        loaded = lifecycle.loaded;
        renderer = lifecycle.renderer;
        // Refresh the snapshot *before* the lifecycle events become visible, so
        // a shell handler that reacts to `FileLoaded` already sees fresh tracks.
        recompute(shared, flags, loaded);
        if !lifecycle.events.is_empty() {
            lock(&shared.events).extend(lifecycle.events);
        }
        // Clone out of the lock so a listener that reads the pump snapshot (or
        // replaces itself) cannot deadlock against this thread.
        let listener = lock(&shared.listener).clone();
        if let Some(listener) = listener {
            listener();
        }
    }
}

/// The lifecycle events of one pass, each stamped with its playlist entry.
struct Lifecycle {
    events: Vec<EntryEvent>,
    started: Option<i64>,
    loaded: Option<i64>,
    renderer: RendererSize,
}

/// The size of the renderer's picture, which outlives the file it came from. It is noted at
/// the events that change it, so a starting file needs no engine read of its own.
#[derive(Clone, Copy, Default)]
struct RendererSize {
    now: Option<VideoDimensions>,
    /// What the file before the current one left there.
    left_on_screen: Option<VideoDimensions>,
}

impl Lifecycle {
    /// An event about the entry started most recently.
    fn push(&mut self, event: MpvEvent) {
        self.push_for(event, self.started);
    }

    fn push_for(&mut self, event: MpvEvent, playlist_entry_id: Option<i64>) {
        self.events.push(EntryEvent {
            event,
            playlist_entry_id,
        });
    }
}

/// libmpv numbers playlist entries from 1; 0 means it reported none.
fn entry_id(id: i64) -> Option<i64> {
    (id > 0).then_some(id)
}

fn drain_events(
    shared: &Arc<PumpShared>,
    started: Option<i64>,
    loaded: Option<i64>,
    renderer: RendererSize,
) -> (Lifecycle, RecomputeFlags) {
    let mut lifecycle = Lifecycle {
        events: Vec::new(),
        started,
        loaded,
        renderer,
    };
    let mut flags = RecomputeFlags::default();
    let handle = shared.reader.handle().as_ptr();

    loop {
        let event = unsafe { ffi::mpv_wait_event(handle, 0.0) };
        let Some(event) = (unsafe { event.as_ref() }) else {
            break;
        };

        match event.event_id {
            ffi::MPV_EVENT_NONE => break,
            ffi::MPV_EVENT_HOOK => crate::sidecar_subtitles::handle_hook(
                &shared.reader,
                event,
                shared.auto_load_external_subtitles.load(Ordering::Acquire),
                &shared.subtitle_layout,
            ),
            ffi::MPV_EVENT_SHUTDOWN => {
                lifecycle.push(MpvEvent::Shutdown);
                shared.running.store(false, Ordering::Release);
            }
            ffi::MPV_EVENT_LOG_MESSAGE => {
                if let Some(feedback) = wayland_presentation_feedback(event) {
                    lock(&shared.wayland_presentation_feedback).push(feedback);
                    continue;
                }
                if okp_core::open_trace::enabled()
                    && let Some(message) = log_message(event)
                {
                    let level = unsafe { event.data.cast::<ffi::mpv_event_log_message>().as_ref() }
                        .map_or(0, |entry| entry.log_level);
                    okp_core::open_trace::mark(&format!("mpv log[{level}] {message}"));
                    // Below warnings only the trace wants the line.
                    if level > MPV_LOG_LEVEL_WARN {
                        continue;
                    }
                }
                if let Some(message) = log_message(event) {
                    if is_lost_connection(&message) {
                        lock(&shared.snapshot).web.lost = true;
                    }
                    {
                        let mut messages = lock(&shared.diagnostic_messages);
                        if messages.len() == 24 {
                            messages.pop_front();
                        }
                        messages.push_back(message.clone());
                    }
                    if okp_core::playback_failure::is_mpv_external_file_failure(&message) {
                        lifecycle.push(MpvEvent::ExternalFileFailed {
                            path: shared.reader.path(),
                            diagnostic_messages: lock(&shared.diagnostic_messages)
                                .iter()
                                .cloned()
                                .collect(),
                        });
                    }
                    let audio_graph = okp_core::playback_failure::is_audio_graph_failure(&message);
                    record_engine_warning(&message, audio_graph);
                    if audio_graph {
                        lifecycle.push(MpvEvent::AudioGraphFailed {
                            message: message.clone(),
                        });
                    }
                    if okp_core::playback_failure::is_mpv_codec_failure(&message)
                        && !shared.decoder_warning_reported.swap(true, Ordering::AcqRel)
                    {
                        // Diagnostic only - the engine has not reported a
                        // failed source here, so the shell must not stop
                        // playback on it. Bind the warning to the engine source
                        // while still on the pump thread: the GTK drain may run
                        // after the user has already opened another source.
                        let path = shared.reader.path();
                        lifecycle.push(MpvEvent::DecoderWarning {
                            path,
                            diagnostic_messages: lock(&shared.diagnostic_messages)
                                .iter()
                                .cloned()
                                .collect(),
                        });
                    }
                }
            }
            ffi::MPV_EVENT_START_FILE => {
                record_event(LogEvent::Opening);
                lifecycle.loaded = None;
                lifecycle.renderer.left_on_screen = lifecycle.renderer.now;
                {
                    let mut snapshot = lock(&shared.snapshot);
                    snapshot.media_info_entry = None;
                    snapshot.location = None;
                    snapshot.place = None;
                    snapshot.clock = None;
                    snapshot.run = None;
                    snapshot.sought = None;
                    (snapshot.course, snapshot.headed) = (None, None);
                    snapshot.false_end = None;
                    snapshot.web = LastSeen::default();
                    snapshot.cut_short = false;
                }
                if let Some(start_file) =
                    unsafe { event.data.cast::<ffi::mpv_event_start_file>().as_ref() }
                {
                    lifecycle.started = entry_id(start_file.playlist_entry_id);
                    if let Some(id) = lifecycle.started {
                        shared.entry_floor.fetch_max(id, Ordering::AcqRel);
                    }
                }
            }
            ffi::MPV_EVENT_FILE_LOADED => {
                record_event(LogEvent::Loaded);
                lifecycle.loaded = lifecycle.started;
                shared.software_rotation.refresh_source(&shared.reader);
                let video_dimensions = shared
                    .reader
                    .video_dimensions(lifecycle.renderer.left_on_screen)
                    .ok()
                    .flatten();
                lifecycle.renderer.now = shared.reader.size_on_screen();
                // Asked for after the size: a file can be so short that a read before it costs the
                // size, and with it the answer whether a picture was seen.
                let location = shared.reader.path();
                {
                    let mut snapshot = lock(&shared.snapshot);
                    snapshot.video_dimensions = video_dimensions;
                    snapshot.location = location;
                }
                // A successful load finalizes the previous source; discard any
                // stale log messages so they cannot be misattributed to a later
                // failure. Logs from the currently ending source are captured
                // when `EndFile` drains the buffer.
                lock(&shared.diagnostic_messages).clear();
                // A duration observed for the previous source must never be
                // reported for this one, so replace it with the loaded source's
                // own — read live rather than left for the next recompute pass,
                // because an ultra-short clip can queue its `EndFile` into this
                // same drain batch, before any recompute runs (#768).
                *lock(&shared.last_duration) = shared
                    .reader
                    .playback_state()
                    .ok()
                    .and_then(|playback| playback.duration)
                    .filter(|duration| duration.is_finite() && *duration > 0.0);
                lifecycle.push(MpvEvent::FileLoaded { video_dimensions });
                flags.audio_metadata = true;
                flags.tracks = true;
                flags.chapters = true;
                flags.media_info = true;
            }
            ffi::MPV_EVENT_PLAYBACK_RESTART => {
                if okp_core::open_trace::enabled() {
                    // Timestamp event receipt before the path lookup. The values
                    // are from the last published pass, not a synchronous poll.
                    let previous = {
                        let snapshot = lock(&shared.snapshot);
                        CacheTrace::new(&snapshot.playback, &snapshot.playback_diagnostics)
                    };
                    previous.mark("mpv restart-previous");
                    flags.restarted = true;
                }
                record_event(LogEvent::PlaybackRestarted);
                lifecycle.push(MpvEvent::PlaybackRestart {
                    path: shared.reader.path(),
                });
            }
            ffi::MPV_EVENT_VIDEO_RECONFIG => {
                // A track switch can change the display rotation; the filter's own
                // reconfiguration finds the turn already applied.
                shared.software_rotation.refresh_source(&shared.reader);
                let video_dimensions = shared
                    .reader
                    .video_dimensions(lifecycle.renderer.left_on_screen)
                    .ok()
                    .flatten();
                lifecycle.renderer.now = shared.reader.size_on_screen();
                if video_dimensions.is_some() {
                    lock(&shared.snapshot).video_dimensions = video_dimensions;
                }
                lifecycle.push(MpvEvent::VideoReconfig { video_dimensions });
                flags.media_info = true;
            }
            ffi::MPV_EVENT_END_FILE => {
                let end_file = unsafe { event.data.cast::<ffi::mpv_event_end_file>().as_ref() };
                let reason = end_file.map_or(EndFileReason::Unknown(event.error), |end_file| {
                    end_file_reason(end_file.reason, end_file.error)
                });
                record_event(if matches!(reason, EndFileReason::Error(_)) {
                    LogEvent::PlaybackFailed
                } else {
                    LogEvent::Stopped
                });
                let ended_entry =
                    end_file.and_then(|end_file| entry_id(end_file.playlist_entry_id));
                if let Some(id) = ended_entry {
                    shared.entry_floor.fetch_max(id, Ordering::AcqRel);
                }
                let picture_played = lifecycle.loaded.is_some()
                    && lifecycle.loaded == ended_entry
                    && lock(&shared.snapshot).video_dimensions.is_some();
                let reason = played_end_reason(reason, picture_played);
                if !reason.is_eof() {
                    // It was stopped or replaced. A read that was under way then may have put
                    // its tags back since. One that has ended is still the media that is shown.
                    flags.audio_metadata = false;
                    lock(&shared.snapshot).audio_metadata = None;
                }
                if lifecycle.loaded == ended_entry {
                    lifecycle.loaded = None;
                    lock(&shared.snapshot).media_info_entry = None;
                }
                // Snapshot the ended source's path/URL while the pump is on the reader
                // thread (a blocking mpv read here is allowed). The shell compares it to
                // the current source when draining, so a stale `EndFile::Error` whose
                // source was superseded between the engine firing the event and the next
                // poll is dropped instead of failing the new source.
                let path = shared.reader.path();
                let diagnostic_messages = lock(&shared.diagnostic_messages).drain(..).collect();
                // How long the ended source was. mpv has usually cleared
                // `duration` along with `path` by now, so fall back to the last
                // value the recompute pass observed while the source was still
                // loaded; taken, so it cannot leak onto a later event (#768).
                let last_duration = shared
                    .reader
                    .playback_state()
                    .ok()
                    .and_then(|playback| playback.duration)
                    .filter(|duration| duration.is_finite() && *duration > 0.0)
                    .or_else(|| lock(&shared.last_duration).take());
                {
                    let mut snapshot = lock(&shared.snapshot);
                    snapshot.web.duration = last_duration;
                    snapshot.cut_short = reason.is_eof()
                        && snapshot.location.as_deref().is_some_and(is_web_address)
                        && snapshot.web.cut_short();
                }
                lifecycle.push_for(
                    MpvEvent::EndFile {
                        reason,
                        path,
                        diagnostic_messages,
                        last_duration,
                    },
                    ended_entry,
                );
            }
            ffi::MPV_EVENT_PROPERTY_CHANGE => {
                if let Some(property) =
                    unsafe { event.data.cast::<ffi::mpv_event_property>().as_ref() }
                    && !property.name.is_null()
                {
                    match unsafe { CStr::from_ptr(property.name) }.to_bytes() {
                        b"track-list" | b"secondary-sid" | b"lavfi-complex" => {
                            flags.tracks = true;
                            flags.media_info = true;
                        }
                        b"chapter-list" => {
                            flags.chapters = true;
                            flags.media_info = true;
                        }
                        b"eof-reached" => {
                            let end = unsafe { property_flag(property) } == Some(true);
                            lock(&shared.snapshot).ends(end, Instant::now());
                        }
                        b"audio-device-list" => {
                            if let Some(entries) = unsafe { audio_device_entries(property) } {
                                let mut snapshot = lock(&shared.snapshot);
                                let output = &mut snapshot.audio_output;
                                output.devices = audio_devices_from_entries(
                                    entries,
                                    output.device.as_deref().unwrap_or("auto"),
                                );
                            }
                        }
                        b"audio-device" => {
                            let mut snapshot = lock(&shared.snapshot);
                            let output = &mut snapshot.audio_output;
                            output.device = unsafe { property_string(property) };
                            for device in &mut output.devices {
                                device.selected = output.device.as_deref().is_some_and(|current| {
                                    audio_device_selected(&device.name, current)
                                });
                            }
                        }
                        b"af" => {
                            lock(&shared.snapshot).audio_output.normalization =
                                unsafe { audio_normalization(property) };
                        }
                        b"replaygain" => {
                            lock(&shared.snapshot).audio_output.replaygain =
                                unsafe { property_string(property) }.map(|value| value != "no");
                        }
                        b"audio-channels" => {
                            lock(&shared.snapshot).audio_output.downmix =
                                unsafe { property_string(property) }.map(|value| value == "stereo");
                        }
                        b"audio-out-params" => {
                            let channels = shared
                                .reader
                                .get_i64("audio-out-params/channel-count")
                                .ok()
                                .flatten();
                            lock(&shared.snapshot).audio_output.channels = channels;
                        }
                        _ => {}
                    }
                }
            }
            ffi::MPV_EVENT_COMMAND_REPLY if event.reply_userdata != 0 => {
                let asked = {
                    let mut asked = lock(&shared.subtitles_asked);
                    asked
                        .iter()
                        .position(|(id, _)| *id == event.reply_userdata)
                        .map(|place| asked.swap_remove(place).1)
                };
                if let Some(path) = asked.filter(|_| event.error >= 0) {
                    load_again(shared, path);
                }
                if event.error >= 0
                    && let Some(frame) = unsafe { extract_raw_screenshot(event) }
                {
                    lifecycle.push(MpvEvent::ScreenshotRawReply {
                        request_id: event.reply_userdata,
                        frame,
                    });
                } else {
                    lifecycle.push(MpvEvent::CommandReply {
                        request_id: event.reply_userdata,
                        error: event.error,
                    });
                }
            }
            ffi::MPV_EVENT_COMMAND_REPLY if event.error < 0 => {
                eprintln!("[okp-mpv] async command failed with code {}", event.error);
            }
            _ => {}
        }
    }

    (lifecycle, flags)
}

fn wayland_presentation_feedback(event: &ffi::mpv_event) -> Option<WaylandPresentationFeedback> {
    let message = unsafe { event.data.cast::<ffi::mpv_event_log_message>().as_ref() }?;
    let text = c_string(message.text);
    let payload = text.trim().strip_prefix("okp-wayland-embed-feedback ")?;
    if payload == "discarded" {
        return Some(WaylandPresentationFeedback::Discarded {
            observed_monotonic_ns: monotonic_absolute_ns(),
        });
    }
    let payload = payload.strip_prefix("presented ")?;
    let mut presented_ns = None;
    let mut refresh_ns = None;
    let mut sequence = None;
    let mut flags = None;
    let mut width = None;
    let mut height = None;
    for field in payload.split_whitespace() {
        let (name, value) = field.split_once('=')?;
        match name {
            "presented_ns" => presented_ns = value.parse().ok(),
            "refresh_ns" => refresh_ns = value.parse().ok(),
            "sequence" => sequence = value.parse().ok(),
            "flags" => flags = value.parse().ok(),
            "width" => width = value.parse().ok(),
            "height" => height = value.parse().ok(),
            _ => return None,
        }
    }
    Some(WaylandPresentationFeedback::Presented {
        observed_monotonic_ns: monotonic_absolute_ns(),
        presented_ns: presented_ns?,
        refresh_ns: refresh_ns?,
        sequence: sequence?,
        flags: flags?,
        width: width?,
        height: height?,
    })
}

/// The performance counter, which is also the clock libmpv uses on Windows.
#[cfg(windows)]
fn monotonic_absolute_ns() -> u64 {
    use crate::ffi;

    let (mut count, mut frequency) = (0_i64, 0_i64);
    let read = unsafe {
        ffi::QueryPerformanceFrequency(&mut frequency) != 0
            && ffi::QueryPerformanceCounter(&mut count) != 0
    };
    if !read || frequency <= 0 {
        return 0;
    }
    let nanoseconds = i128::from(count) * 1_000_000_000 / i128::from(frequency);
    u64::try_from(nanoseconds).unwrap_or_default()
}

#[cfg(not(windows))]
fn monotonic_absolute_ns() -> u64 {
    let mut timestamp = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut timestamp) } != 0 {
        return 0;
    }
    u64::try_from(timestamp.tv_sec)
        .unwrap_or_default()
        .saturating_mul(1_000_000_000)
        .saturating_add(u64::try_from(timestamp.tv_nsec).unwrap_or_default())
}

/// libmpv's `MPV_LOG_LEVEL_WARN`; larger numbers are less severe.
const MPV_LOG_LEVEL_WARN: libc::c_int = 30;

fn log_message(event: &ffi::mpv_event) -> Option<String> {
    let message = unsafe { event.data.cast::<ffi::mpv_event_log_message>().as_ref() }?;
    let prefix = c_string(message.prefix);
    let text = c_string(message.text);
    if text.is_empty() {
        return None;
    }
    let combined = if prefix.is_empty() {
        text
    } else {
        format!("{prefix}: {text}")
    };
    Some(combined.trim().chars().take(512).collect())
}

fn c_string(pointer: *const libc::c_char) -> String {
    if pointer.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(pointer) }
            .to_string_lossy()
            .into_owned()
    }
}

/// The first movement of the picture clock (`time-pos`) and of the audio
/// output clock (`audio-pts`) after a playback restart. `audio-pts` only
/// advances once decoded samples are being consumed by the audio device, so
/// its first step is the app-side audio onset of an open or a seek: an
/// external audio monitor cannot always attribute the app's sound to it.
/// Positions themselves are never logged.
#[derive(Default)]
struct OnsetTrace {
    video: Onset,
    audio: Onset,
}

#[derive(Default)]
enum Onset {
    #[default]
    Idle,
    Armed,
    From(f64),
}

/// The clock must move by more than this from its first post-restart value;
/// it rules out float noise and a single re-read of the restart position.
const ONSET_STEP_SECONDS: f64 = 0.02;

impl Onset {
    fn observe(&mut self, value: Option<f64>) -> bool {
        let Some(value) = value.filter(|value| value.is_finite()) else {
            return false;
        };
        match *self {
            Self::Idle => false,
            Self::Armed => {
                *self = Self::From(value);
                false
            }
            Self::From(base) => {
                let moved = (value - base).abs() > ONSET_STEP_SECONDS;
                if moved {
                    *self = Self::Idle;
                }
                moved
            }
        }
    }
}

impl OnsetTrace {
    fn arm(&mut self) {
        self.video = Onset::Armed;
        self.audio = Onset::Armed;
    }

    fn observe(&mut self, time_pos: Option<f64>, audio_pts: Option<f64>) -> Vec<&'static str> {
        let mut labels = Vec::new();
        if self.video.observe(time_pos) {
            labels.push("mpv picture-clock onset");
        }
        if self.audio.observe(audio_pts) {
            labels.push("mpv audio onset");
        }
        labels
    }
}

// Never include a position, locator or log message in a cache sample.
// Distinguish missing values (-1) from an empty cache (0).
struct CacheTrace {
    paused: bool,
    seeking: bool,
    idle: bool,
    ahead_ms: i64,
    percent: i64,
}

impl CacheTrace {
    fn new(playback: &PlaybackState, diagnostics: &PlaybackDiagnostics) -> Self {
        Self {
            paused: diagnostics.paused_for_cache,
            seeking: diagnostics.seeking,
            idle: diagnostics.core_idle,
            ahead_ms: playback
                .cache_duration
                .map_or(-1, |s| (s * 1000.0).round() as i64),
            percent: diagnostics
                .cache_buffering_state
                .map_or(-1, |p| p.clamp(0, 100)),
        }
    }

    fn changed(&self, previous: &Self) -> bool {
        // Log every wait transition. While waiting, also show the cache
        // approaching its restart threshold without logging every packet.
        self.paused != previous.paused
            || self.seeking != previous.seeking
            || self.idle != previous.idle
            || ((self.paused || self.seeking || self.idle)
                && (self.ahead_ms.min(2000).div_euclid(250)
                    != previous.ahead_ms.min(2000).div_euclid(250)
                    || self.percent.div_euclid(25) != previous.percent.div_euclid(25)))
    }

    fn mark(&self, label: &'static str) {
        okp_core::open_trace::mark(&format!(
            "{label} paused_for_cache={} seeking={} core_idle={} cache_ahead_ms={} cache_percent={}",
            u8::from(self.paused),
            u8::from(self.seeking),
            u8::from(self.idle),
            self.ahead_ms,
            self.percent,
        ));
    }
}

/// Whether the clock says where the file is. While the file is being closed there is no answer to
/// `eof-reached`, and the clock can still name the target of a seek.
fn is_settled(seeking: bool, eof_reached: Option<&str>) -> bool {
    !seeking && eof_reached == Some("no")
}

/// Whether libmpv reads this file from the computer itself. Its own protocols are not taken apart: what
/// they lead to can be on a server.
fn is_on_disk(location: &str) -> bool {
    location
        .split_once("://")
        .is_none_or(|(scheme, _)| scheme.eq_ignore_ascii_case("file"))
}

/// Whether the file closes before its last seek has arrived. `arriving`: the seek was under way at the
/// look before this one. A seek that had arrived by then leaves the clock at a real place, and so does
/// a file that is closed while it plays. No seek at all is left once a file answers again.
fn never_arrived(arriving: bool, eof_reached: Option<&str>) -> bool {
    arriving && eof_reached.is_none()
}

/// Read the current values off the background thread and publish them. Scalars
/// are cheap and refreshed on every wakeup; the heavier lists are only re-read
/// when a change flagged them, so playback ticks stay lightweight.
fn recompute(shared: &Arc<PumpShared>, flags: RecomputeFlags, loaded: Option<i64>) {
    let reader = shared.reader;

    // Read the `reset-on-next-file` options before `time-pos`/`duration`.
    // libmpv unloads the demuxer and only then restores those options, so if
    // the file ends between these reads the report shows either untouched
    // options or no loaded file, never cleared options beside a live position.
    // Count the finished A-B loop writes before reading the endpoints. A write that
    // lands in between makes the report look older than it is, never newer.
    let ab_loop_writes = shared.ab_loop_writes.load(Ordering::Acquire);
    let ab_loop = reader.ab_loop_state().unwrap_or_default();
    let subtitle_delay = reader.subtitle_delay().unwrap_or(0.0);
    let audio_delay = reader.audio_delay().unwrap_or(0.0);
    let playback = reader.playback_state().unwrap_or_default();
    if let Some(duration) = playback
        .duration
        .filter(|duration| duration.is_finite() && *duration > 0.0)
    {
        *lock(&shared.last_duration) = Some(duration);
    }
    let avsync = shared.presentation_log.then(|| reader.avsync()).flatten();
    let mut playback_diagnostics = reader.playback_diagnostics().unwrap_or_default();
    // Read after the clock: one that has jumped to the end is already seeking or at the end then.
    let at_end = reader.get_string("eof-reached").ok().flatten();
    let settled = is_settled(playback_diagnostics.seeking, at_end.as_deref());
    // Only here is anybody interested: libmpv unloads the file before it says that it has ended.
    let web = {
        let snapshot = lock(&shared.snapshot);
        let location = snapshot.location.as_deref();
        playback_diagnostics.on_disk = location.is_some_and(is_on_disk);
        location.is_some_and(is_web_address)
    };
    let [read, size] = ["stream-pos", "file-size"]
        .map(|name| web.then(|| reader.get_i64(name).ok().flatten()).flatten());
    let subtitle_scale = reader.subtitle_scale().unwrap_or(1.0);
    let speed = reader.speed().unwrap_or(1.0);
    let secondary_subtitle_id = reader.secondary_subtitle_id().unwrap_or_default();

    let tracks = flags.tracks.then(|| reader.tracks().unwrap_or_default());
    let audio_metadata = flags
        .audio_metadata
        .then(|| reader.audio_metadata().ok().flatten());
    let mut trace = None;
    {
        let mut snapshot = lock(&shared.snapshot);
        if okp_core::open_trace::enabled() {
            let sample = CacheTrace::new(&playback, &playback_diagnostics);
            if flags.restarted
                || sample.changed(&CacheTrace::new(
                    &snapshot.playback,
                    &snapshot.playback_diagnostics,
                ))
            {
                trace = Some(sample);
            }
        }
        if web {
            let seen = &mut snapshot.web;
            seen.position = playback.time_pos.or(seen.position);
            seen.read = read.or(seen.read);
            seen.size = size.or(seen.size);
        }
        snapshot.playback = playback;
        snapshot.seeks_now = playback_diagnostics.seeking;
        snapshot.moves_to(playback.time_pos, settled, Instant::now());
        let before = snapshot.playback_diagnostics.arriving().is_some();
        snapshot.playback_diagnostics = playback_diagnostics;
        snapshot.playback_diagnostics.never_arrived = never_arrived(before, at_end.as_deref());
        let waits = snapshot.playback_diagnostics.arriving().is_some();
        snapshot.follow_seek(waits, Instant::now());
        snapshot.avsync = avsync;
        snapshot.ab_loop = ab_loop;
        snapshot.ab_loop_writes = ab_loop_writes;
        snapshot.subtitle_delay = subtitle_delay;
        snapshot.audio_delay = audio_delay;
        snapshot.subtitle_scale = subtitle_scale;
        snapshot.speed = speed;
        snapshot.secondary_subtitle_id = secondary_subtitle_id;
        if let Some(tracks) = tracks {
            snapshot.tracks = tracks;
        }
        if let Some(audio_metadata) = audio_metadata {
            snapshot.audio_metadata = audio_metadata;
        }
    }

    if let Some(sample) = trace {
        sample.mark(if flags.restarted {
            "mpv restart-current"
        } else {
            "mpv cache-state"
        });
    }
    if okp_core::open_trace::enabled() {
        let audio_pts = reader.audio_pts();
        let onsets = {
            let mut onset = lock(&shared.onset);
            if flags.restarted {
                onset.arm();
            }
            onset.observe(playback.time_pos, audio_pts)
        };
        for label in onsets {
            okp_core::open_trace::mark(label);
        }
    }

    // Publish track changes before the larger chapter/media-info walks. A
    // slower optional metadata field must not hide a subtitle list the pump has
    // already read from the loaded file.
    if flags.chapters {
        let chapters = reader.chapters().unwrap_or_default();
        lock(&shared.snapshot).chapters = chapters;
    }
    let inspect = shared.inspect_statistics.load(Ordering::Relaxed);
    let entry = if flags.media_info || inspect {
        loaded.filter(|id| reader.playing_entry_id() == Some(*id))
    } else {
        None
    };
    let missing_snapshot = entry.is_some() && lock(&shared.snapshot).media_info_entry != entry;
    if flags.media_info || missing_snapshot {
        let media_info = reader.media_info(None).ok();
        let entry = entry.filter(|id| reader.playing_entry_id() == Some(*id));
        let source = lock(&shared.media_source);
        let mut snapshot = lock(&shared.snapshot);
        snapshot.media_info_entry = entry;
        snapshot.media_info = match source.as_deref() {
            Some(source) => Some(media_info_with_source(media_info, source)),
            None => media_info,
        };
    } else if inspect
        && let Some(entry) = entry
        && let Ok(statistics) = reader.playback_info()
        && reader.playing_entry_id() == Some(entry)
    {
        let mut snapshot = lock(&shared.snapshot);
        if snapshot.media_info_entry == Some(entry)
            && let Some(info) = &mut snapshot.media_info
        {
            info.sections.retain(|section| section.title != "Playback");
            if !statistics.rows.is_empty() {
                info.sections.push(statistics);
            }
        }
    }
    if inspect {
        shared.inspect_statistics.store(false, Ordering::Release);
    }
}

unsafe fn audio_device_entries(
    property: &ffi::mpv_event_property,
) -> Option<Vec<(String, Option<String>)>> {
    let values = unsafe { property_node_array(property) }?;
    Some(
        values
            .iter()
            .filter_map(|entry| {
                let name = unsafe { node_map_string(entry, b"name") }?;
                let description = unsafe { node_map_string(entry, b"description") };
                Some((name, description))
            })
            .collect(),
    )
}

unsafe fn audio_normalization(property: &ffi::mpv_event_property) -> Option<bool> {
    let values = unsafe { property_node_array(property) }?;
    let label = crate::player::AUDIO_NORMALIZATION_FILTER_LABEL.trim_start_matches('@');
    Some(
        values
            .iter()
            .any(|entry| unsafe { node_map_string(entry, b"label") }.as_deref() == Some(label)),
    )
}

unsafe fn property_node_array(property: &ffi::mpv_event_property) -> Option<&[ffi::mpv_node]> {
    if property.format != ffi::MPV_FORMAT_NODE || property.data.is_null() {
        return None;
    }
    let node = unsafe { property.data.cast::<ffi::mpv_node>().as_ref() }?;
    if node.format != ffi::MPV_FORMAT_NODE_ARRAY {
        return None;
    }
    let list = unsafe { node.value.list.as_ref() }?;
    if list.num < 0 || (list.num > 0 && list.values.is_null()) {
        return None;
    }
    if list.num == 0 {
        return Some(&[]);
    }

    Some(unsafe { std::slice::from_raw_parts(list.values, list.num as usize) })
}

unsafe fn node_map_string(node: &ffi::mpv_node, wanted: &[u8]) -> Option<String> {
    if node.format != ffi::MPV_FORMAT_NODE_MAP {
        return None;
    }
    let list = unsafe { node.value.list.as_ref() }?;
    if list.num < 0 || (list.num > 0 && (list.values.is_null() || list.keys.is_null())) {
        return None;
    }
    if list.num == 0 {
        return None;
    }

    let values = unsafe { std::slice::from_raw_parts(list.values, list.num as usize) };
    let keys = unsafe { std::slice::from_raw_parts(list.keys, list.num as usize) };
    for (key, value) in keys.iter().zip(values) {
        if key.is_null() || value.format != ffi::MPV_FORMAT_STRING {
            continue;
        }
        if unsafe { CStr::from_ptr(*key) }.to_bytes() == wanted {
            let string = unsafe { value.value.string };
            if string.is_null() {
                return None;
            }
            return Some(
                unsafe { CStr::from_ptr(string) }
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }
    None
}

unsafe fn extract_raw_screenshot(event: &ffi::mpv_event) -> Option<super::player::RawScreenshot> {
    if event.data.is_null() {
        return None;
    }
    let command = unsafe { event.data.cast::<ffi::mpv_event_command>().as_ref() }?;
    let result = &command.result;
    if result.format != ffi::MPV_FORMAT_NODE_MAP {
        return None;
    }
    let format = unsafe { node_map_string(result, b"format") }?;
    if format != "bgr0" && format != "bgra" {
        return None;
    }
    let width = u32::try_from(unsafe { node_map_int64(result, b"w") }?).ok()?;
    let height = u32::try_from(unsafe { node_map_int64(result, b"h") }?).ok()?;
    let stride = usize::try_from(unsafe { node_map_int64(result, b"stride") }?).ok()?;
    if width == 0 || height == 0 || stride < (width as usize).checked_mul(4)? {
        return None;
    }
    let required = stride.checked_mul(height as usize)?;
    let bytes = unsafe { node_map_byte_array(result, b"data") }?;
    if bytes.len() < required {
        return None;
    }
    Some(super::player::RawScreenshot {
        width,
        height,
        stride,
        bgr0: bytes[..required].to_vec(),
    })
}

unsafe fn node_map_int64(node: &ffi::mpv_node, wanted: &[u8]) -> Option<i64> {
    if node.format != ffi::MPV_FORMAT_NODE_MAP {
        return None;
    }
    let list = unsafe { node.value.list.as_ref() }?;
    if list.num <= 0 || list.values.is_null() || list.keys.is_null() {
        return None;
    }
    let values = unsafe { std::slice::from_raw_parts(list.values, list.num as usize) };
    let keys = unsafe { std::slice::from_raw_parts(list.keys, list.num as usize) };
    for (key, value) in keys.iter().zip(values) {
        if key.is_null() || value.format != ffi::MPV_FORMAT_INT64 {
            continue;
        }
        if unsafe { CStr::from_ptr(*key) }.to_bytes() == wanted {
            return Some(unsafe { value.value.int64 });
        }
    }
    None
}

unsafe fn node_map_byte_array<'a>(node: &'a ffi::mpv_node, wanted: &[u8]) -> Option<&'a [u8]> {
    if node.format != ffi::MPV_FORMAT_NODE_MAP {
        return None;
    }
    let list = unsafe { node.value.list.as_ref() }?;
    if list.num <= 0 || list.values.is_null() || list.keys.is_null() {
        return None;
    }
    let values = unsafe { std::slice::from_raw_parts(list.values, list.num as usize) };
    let keys = unsafe { std::slice::from_raw_parts(list.keys, list.num as usize) };
    for (key, value) in keys.iter().zip(values) {
        if key.is_null() || value.format != ffi::MPV_FORMAT_BYTE_ARRAY {
            continue;
        }
        if unsafe { CStr::from_ptr(*key) }.to_bytes() == wanted {
            let arr = unsafe {
                value
                    .value
                    .byte_array
                    .cast::<ffi::mpv_byte_array>()
                    .as_ref()
            }?;
            if arr.size == 0 || arr.data.is_null() {
                return None;
            }
            return Some(unsafe { std::slice::from_raw_parts(arr.data.cast::<u8>(), arr.size) });
        }
    }
    None
}

unsafe fn property_flag(property: &ffi::mpv_event_property) -> Option<bool> {
    if property.format != ffi::MPV_FORMAT_FLAG || property.data.is_null() {
        return None;
    }
    Some(unsafe { *property.data.cast::<libc::c_int>() } != 0)
}

unsafe fn property_string(property: &ffi::mpv_event_property) -> Option<String> {
    if property.format != ffi::MPV_FORMAT_STRING || property.data.is_null() {
        return None;
    }
    let string = unsafe { *property.data.cast::<*const c_char>() };
    if string.is_null() {
        return None;
    }
    Some(
        unsafe { CStr::from_ptr(string) }
            .to_string_lossy()
            .into_owned(),
    )
}

/// Lock a mutex, recovering the guard if the pump thread poisoned it — a busy
/// core must never turn a pump panic into a cascade of UI-thread panics.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;
    use crate::player::SeekUnderWay;

    #[test]
    fn onset_trace_reports_each_clock_once_after_every_restart() {
        let mut onset = OnsetTrace::default();
        // Nothing is reported before a restart has armed the trace.
        assert!(onset.observe(Some(0.0), Some(0.0)).is_empty());
        assert!(onset.observe(Some(5.0), Some(5.0)).is_empty());

        onset.arm();
        // The first readings after a restart are the baseline, even far into
        // the file (a History resume or a seek).
        assert!(onset.observe(Some(120.0), None).is_empty());
        // The picture clock moves; audio has not started yet.
        assert_eq!(
            onset.observe(Some(120.04), None),
            ["mpv picture-clock onset"]
        );
        assert!(onset.observe(Some(120.08), Some(119.9)).is_empty());
        // Re-reading the restart value is not an onset.
        assert!(onset.observe(Some(120.1), Some(119.91)).is_empty());
        assert_eq!(onset.observe(Some(120.2), Some(120.0)), ["mpv audio onset"]);
        // Each clock is reported once per restart.
        assert!(onset.observe(Some(121.0), Some(121.0)).is_empty());

        // A seek re-arms both clocks, also backwards.
        onset.arm();
        assert!(onset.observe(Some(30.0), Some(f64::NAN)).is_empty());
        assert!(onset.observe(Some(30.0), Some(30.0)).is_empty());
        assert_eq!(
            onset.observe(Some(30.1), Some(29.9)),
            ["mpv picture-clock onset", "mpv audio onset"]
        );
    }

    #[test]
    fn cache_trace_distinguishes_a_seek_from_a_refill_and_skips_playback_ticks() {
        let mut state = PlaybackState::default();
        let mut diagnostics = PlaybackDiagnostics::default();
        let playing = CacheTrace::new(&state, &diagnostics);
        state.cache_duration = Some(1.0);
        assert!(!CacheTrace::new(&state, &diagnostics).changed(&playing));
        diagnostics.seeking = true;
        let seek = CacheTrace::new(&state, &diagnostics);
        assert!(seek.changed(&playing));
        diagnostics.paused_for_cache = true;
        let refill = CacheTrace::new(&state, &diagnostics);
        assert!(refill.changed(&seek));
        state.cache_duration = Some(1.02);
        assert!(!CacheTrace::new(&state, &diagnostics).changed(&refill));
        state.cache_duration = Some(1.25);
        let filled = CacheTrace::new(&state, &diagnostics);
        assert!(filled.changed(&refill));
        diagnostics.core_idle = true;
        assert!(CacheTrace::new(&state, &diagnostics).changed(&filled));
        assert!(playing.changed(&refill));
    }

    fn log_event(text: &CString) -> (ffi::mpv_event_log_message, ffi::mpv_event) {
        let message = ffi::mpv_event_log_message {
            prefix: c"wayland".as_ptr(),
            level: c"warn".as_ptr(),
            text: text.as_ptr(),
            log_level: 2,
        };
        let event = ffi::mpv_event {
            event_id: ffi::MPV_EVENT_LOG_MESSAGE,
            error: 0,
            reply_userdata: 0,
            data: ptr::null_mut(),
        };
        (message, event)
    }

    #[test]
    fn parses_patched_wayland_compositor_feedback_without_treating_it_as_failure_text() {
        let text = CString::new(
            "okp-wayland-embed-feedback presented presented_ns=123456 refresh_ns=16666667 sequence=42 flags=3 width=1920 height=1037\n",
        )
        .unwrap();
        let (mut message, mut event) = log_event(&text);
        event.data = std::ptr::from_mut(&mut message).cast();
        let Some(WaylandPresentationFeedback::Presented {
            observed_monotonic_ns,
            presented_ns,
            refresh_ns,
            sequence,
            flags,
            width,
            height,
        }) = wayland_presentation_feedback(&event)
        else {
            panic!("presented feedback should parse");
        };
        assert!(observed_monotonic_ns > 0);
        assert_eq!(presented_ns, 123456);
        assert_eq!(refresh_ns, 16_666_667);
        assert_eq!(sequence, 42);
        assert_eq!(flags, 3);
        assert_eq!((width, height), (1920, 1037));

        let discarded = CString::new("okp-wayland-embed-feedback discarded\n").unwrap();
        let (mut message, mut event) = log_event(&discarded);
        event.data = std::ptr::from_mut(&mut message).cast();
        let Some(WaylandPresentationFeedback::Discarded {
            observed_monotonic_ns,
        }) = wayland_presentation_feedback(&event)
        else {
            panic!("discarded feedback should parse");
        };
        assert!(observed_monotonic_ns > 0);
    }

    #[test]
    fn typed_audio_device_payloads_are_copied_from_the_event() {
        let name_key = CString::new("name").unwrap();
        let description_key = CString::new("description").unwrap();
        let name = CString::new("pulse/speakers").unwrap();
        let description = CString::new("Speakers").unwrap();
        let mut map_values = [
            ffi::mpv_node {
                value: ffi::mpv_node_value {
                    string: name.as_ptr().cast_mut(),
                },
                format: ffi::MPV_FORMAT_STRING,
            },
            ffi::mpv_node {
                value: ffi::mpv_node_value {
                    string: description.as_ptr().cast_mut(),
                },
                format: ffi::MPV_FORMAT_STRING,
            },
        ];
        let mut map_keys = [
            name_key.as_ptr().cast_mut(),
            description_key.as_ptr().cast_mut(),
        ];
        let mut map = ffi::mpv_node_list {
            num: 2,
            values: map_values.as_mut_ptr(),
            keys: map_keys.as_mut_ptr(),
        };
        let mut array_values = [ffi::mpv_node {
            value: ffi::mpv_node_value {
                list: std::ptr::from_mut(&mut map),
            },
            format: ffi::MPV_FORMAT_NODE_MAP,
        }];
        let mut array = ffi::mpv_node_list {
            num: 1,
            values: array_values.as_mut_ptr(),
            keys: ptr::null_mut(),
        };
        let mut root = ffi::mpv_node {
            value: ffi::mpv_node_value {
                list: std::ptr::from_mut(&mut array),
            },
            format: ffi::MPV_FORMAT_NODE_ARRAY,
        };
        let property = ffi::mpv_event_property {
            name: ptr::null(),
            format: ffi::MPV_FORMAT_NODE,
            data: std::ptr::from_mut(&mut root).cast(),
        };

        assert_eq!(
            unsafe { audio_device_entries(&property) },
            Some(vec![(
                "pulse/speakers".to_owned(),
                Some("Speakers".to_owned())
            )])
        );

        let current = CString::new("pulse/speakers").unwrap();
        let mut current_ptr = current.as_ptr();
        let current_property = ffi::mpv_event_property {
            name: ptr::null(),
            format: ffi::MPV_FORMAT_STRING,
            data: std::ptr::from_mut(&mut current_ptr).cast(),
        };
        assert_eq!(
            unsafe { property_string(&current_property) }.as_deref(),
            Some("pulse/speakers")
        );
    }

    #[test]
    fn the_handle_waits_for_a_loader_that_is_still_busy() {
        let (release, released) = mpsc::channel::<()>();
        let busy = thread::spawn(move || {
            let _ = released.recv();
        });
        let done = thread::spawn(|| ());
        while !done.is_finished() {
            thread::yield_now();
        }
        assert!(with_loaders(None, vec![done]).is_none());
        let all = with_loaders(None, vec![busy]).expect("somebody has to wait");
        assert!(join_with_timeout(all, Duration::from_millis(50)).is_err());
        drop(release);
    }

    #[test]
    fn blocked_worker_is_returned_before_the_candidate_stall_guard() {
        let (ready_tx, ready_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let join = thread::spawn(move || {
            ready_tx.send(()).expect("test worker should report ready");
            release_rx.recv().expect("test worker should be released");
        });
        ready_rx.recv().expect("test worker should start");

        let started = Instant::now();
        let join = join_with_timeout(join, Duration::from_millis(25))
            .expect_err("a blocked worker must be handed back to the caller");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "bounded shutdown must fail fast instead of reaching the candidate watchdog"
        );

        release_tx.send(()).expect("test worker should be released");
        join.join().expect("test worker should finish cleanly");
    }

    #[test]
    fn a_file_that_is_being_closed_has_no_place() {
        assert!(is_settled(false, Some("no")));
        assert!(!is_settled(true, Some("no")));
        assert!(!is_settled(false, Some("yes")));
        assert!(!is_settled(false, None));
    }

    /// While it closes, the engine is not seeking any more and its clock is still at the target.
    #[test]
    fn a_file_that_closes_in_the_middle_of_a_seek_never_got_there() {
        let mut arriving = false;
        let mut look = |seeking: bool, eof: Option<&str>| {
            let now = PlaybackDiagnostics {
                seeking,
                never_arrived: never_arrived(arriving, eof),
                ..PlaybackDiagnostics::default()
            };
            arriving = now.arriving().is_some();
            arriving
        };
        assert!(!look(false, Some("no")), "it plays");
        assert!(look(true, Some("no")), "the seek waits");
        assert!(look(false, None), "and the file closes");
        assert!(look(false, None), "however often one looks");
        assert!(!look(false, Some("no")), "the next file plays");
        assert!(!look(false, None), "closed while it plays");
        look(false, Some("no"));
        assert!(look(true, Some("no")));
        assert!(!look(false, Some("no")), "this one arrives");
        assert!(!look(false, None), "and is closed at once");
        look(false, Some("no"));
        look(true, Some("no"));
        assert!(!look(false, Some("yes")), "a seek to the end arrives there");
        assert!(!look(false, None));
    }

    #[test]
    fn a_seek_counts_from_the_last_one() {
        let start = Instant::now();
        let at = |millis: u64| start + Duration::from_millis(millis);
        let mut snapshot = Snapshot::default();
        snapshot.playback_diagnostics.seeking = true;
        let mut look = |target: Option<f64>, sought: Option<u64>, now: u64| {
            snapshot.playback.time_pos = target;
            snapshot.sought = sought.map(at);
            snapshot.follow_seek(true, at(now));
            snapshot.diagnostics().arriving().unwrap()
        };
        // A chapter: nobody has said that this is a seek.
        assert_eq!(look(Some(50.0), None, 10), SeekUnderWay::since(at(10)));
        assert_eq!(look(Some(50.0), None, 900), SeekUnderWay::since(at(10)));
        assert_eq!(look(Some(70.0), None, 1000), SeekUnderWay::since(at(1000)));
        // The clock is gone while the file closes.
        assert_eq!(look(None, None, 1100), SeekUnderWay::since(at(1000)));
        // The viewer moves on, or asks for the same place again.
        assert_eq!(
            look(Some(90.0), Some(2000), 2010),
            SeekUnderWay::since(at(2010))
        );
        assert_eq!(
            look(Some(90.0), Some(2500), 2600),
            SeekUnderWay::since(at(2500))
        );
        snapshot.follow_seek(false, at(3000));
        assert_eq!(snapshot.under_way, None);
    }

    #[test]
    fn a_seek_in_a_file_on_this_computer_is_a_place_at_once() {
        for (location, on_disk) in [
            ("/films/a.mkv", true),
            ("C:\\films\\a.mkv", true),
            ("FILE:///films/a.mkv", true),
            ("/mnt/nas/films/a.mkv", true),
            ("\\\\nas\\films\\a.mkv", true),
            ("https://example.org/a.mkv", false),
            ("okpjellyfin://film/Jellyfin.mkv", false),
            ("edl://!new_stream;https://example.org/a", false),
        ] {
            assert_eq!(is_on_disk(location), on_disk, "{location}");
            let seeks = PlaybackDiagnostics {
                seeking: true,
                on_disk,
                ..PlaybackDiagnostics::default()
            };
            assert_eq!(seeks.arriving().is_some(), !on_disk, "{location}");
        }
    }

    /// The server refuses a seek and is back at once. libmpv says that this is the end, takes it
    /// back, and plays the last second of the file.
    #[test]
    fn the_tail_after_a_false_end_is_not_the_film_going_on() {
        use okp_core::jellyfin::stream_read;
        let location = "okpjellyfin://pump-tail/Jellyfin.mkv";
        let mut snapshot = Snapshot {
            location: Some(location.to_owned()),
            ..Snapshot::default()
        };
        let start = Instant::now();
        let at = |millis: u64| start + Duration::from_millis(millis);
        snapshot.moves_to(Some(3.0), true, at(0));
        snapshot.sought = Some(at(0));
        stream_read(location, at(1), 5000, None);
        snapshot.ends(true, at(10));
        snapshot.ends(false, at(16));
        stream_read(location, Instant::now(), 5000, Some(100));
        for step in 0..10_u64 {
            snapshot.moves_to(Some(44.0 + step as f64 * 0.1), true, at(100 + step * 100));
        }
        assert!(snapshot.broke_off());
        assert_eq!(snapshot.place, Some(3.0));
        // The viewer seeks again, and that leads on.
        std::thread::sleep(Duration::from_millis(20));
        snapshot.sought = Some(Instant::now());
        std::thread::sleep(Duration::from_millis(5));
        stream_read(location, Instant::now(), 6000, Some(100));
        snapshot.moves_to(Some(20.0), true, at(1200));
        assert!(!snapshot.broke_off());
        assert_eq!(snapshot.place, Some(20.0));
    }

    /// #1843: the same on a busy machine. That it was the end and is none any more comes to the pump as no
    /// change at all.
    #[test]
    fn the_tail_after_an_end_that_nobody_saw_is_not_the_film_going_on() {
        use okp_core::jellyfin::stream_read;
        let start = Instant::now();
        // The length that the file names, where the film was, where the tail begins, and whether the
        // film had come to play.
        for (length, was, tail, played) in [
            (600.0, 300.0, 598.1, false),
            (600.0, 180.0, 598.1, true),
            (9.5, 4.0, 5.625, false),
            (9.5, 2.0, 5.625, true),
        ] {
            let what = format!("{length} {was} {played}");
            let location = format!("okpjellyfin://pump-unseen-{length}-{played}/Jellyfin.mkv");
            let mut snapshot = Snapshot {
                location: Some(location.clone()),
                ..Snapshot::default()
            };
            snapshot.playback.duration = Some(length);
            let mut millis = 0;
            let mut look = |snapshot: &mut Snapshot, at: f64, settled: bool| {
                millis += 100;
                snapshot.playback.time_pos = Some(at);
                snapshot.seeks_now = !settled;
                snapshot.moves_to(Some(at), settled, start + Duration::from_millis(millis));
                snapshot.told().time_pos
            };
            look(&mut snapshot, was, false);
            if played {
                look(&mut snapshot, was, true);
            }
            stream_read(&location, Instant::now(), 5000, None);
            let place = played.then_some(was);
            // The clock is at the end for a moment, or no pass sees that either.
            assert_eq!(look(&mut snapshot, length, false), place, "{what}");
            stream_read(&location, Instant::now(), 9900, Some(100));
            for step in 0..15_u32 {
                let at = tail + f64::from(step) * 0.08;
                assert_eq!(look(&mut snapshot, at, true), place, "{what}: {at}");
            }
            assert!(snapshot.broke_off(), "{what}");
            assert_eq!(snapshot.place, place, "{what}");

            // The viewer seeks, the server answers, and the picture comes out a little before.
            std::thread::sleep(Duration::from_millis(5));
            snapshot.sought = Some(Instant::now());
            std::thread::sleep(Duration::from_millis(5));
            look(&mut snapshot, length / 2.0, false);
            stream_read(&location, Instant::now(), 3000, Some(100));
            let there = length / 2.0 - length / 25.0;
            assert_eq!(look(&mut snapshot, there, true), Some(there), "{what}");
            // The honest end is one, and its last pictures are places.
            assert_eq!(look(&mut snapshot, tail, true), Some(tail), "{what}");
        }
    }

    /// A film whose connection broke at 180 of 600 seconds, and what was read of it still plays.
    fn broken_at_180(
        name: &str,
    ) -> (
        Snapshot,
        impl FnMut(&mut Snapshot, f64, bool, u64) -> f64 + use<>,
    ) {
        let location = format!("okpjellyfin://pump-{name}/Jellyfin.mkv");
        let mut snapshot = Snapshot {
            location: Some(location.clone()),
            ..Snapshot::default()
        };
        snapshot.playback.duration = Some(600.0);
        let start = Instant::now();
        let mut millis = 0;
        let mut look = move |snapshot: &mut Snapshot, at: f64, settled: bool, after: u64| {
            millis += after;
            snapshot.seeks_now = !settled;
            snapshot.moves_to(Some(at), settled, start + Duration::from_millis(millis));
            snapshot.place.unwrap()
        };
        assert_eq!(look(&mut snapshot, 180.0, true, 100), 180.0);
        okp_core::jellyfin::stream_read(&location, Instant::now(), 5000, None);
        (snapshot, look)
    }

    #[test]
    fn what_was_read_before_a_break_plays_on_at_any_speed_and_after_a_pause() {
        for speed in [1.0, 2.0, 4.0] {
            let (mut snapshot, mut look) = broken_at_180(&format!("speed-{speed}"));
            let mut at = 180.0;
            for _ in 0..20 {
                at += 0.1 * speed;
                look(&mut snapshot, at, true, 100);
            }
            assert_eq!(snapshot.place, Some(at), "{speed}");
            // A pause of five seconds.
            for _ in 0..50 {
                assert_eq!(look(&mut snapshot, at, true, 100), at, "{speed}");
            }
            for _ in 0..5 {
                at += 0.1 * speed;
                look(&mut snapshot, at, true, 100);
            }
            assert_eq!(snapshot.place, Some(at), "{speed}");
        }
    }

    #[test]
    fn a_seek_within_what_was_read_is_a_place_also_when_its_target_was_not_seen() {
        for seen in [false, true] {
            let (mut snapshot, mut look) = broken_at_180(&format!("within-{seen}"));
            snapshot.heads(&["seek", "150", "absolute+exact"], Instant::now());
            if seen {
                look(&mut snapshot, 150.0, false, 1);
            }
            // The key picture before the target.
            for step in 0..4_u32 {
                look(&mut snapshot, 144.0 + f64::from(step) * 0.1, true, 50);
            }
            assert!((144.2..144.4).contains(&snapshot.place.unwrap()), "{seen}");
            // Later the end comes and goes, and nobody sees it.
            look(&mut snapshot, 144.4, true, 1500);
            for step in 0..15_u32 {
                look(&mut snapshot, 598.1 + f64::from(step) * 0.1, true, 100);
            }
            assert!((144.0..145.0).contains(&snapshot.place.unwrap()), "{seen}");
        }
    }

    /// The seek itself runs into the server that is gone, and nobody sees its target, nor the end that
    /// comes and goes. The tail that follows at once is not where the viewer went.
    #[test]
    fn the_tail_is_not_taken_for_a_seek_that_was_refused_unseen() {
        for (name, seeks, seen) in [
            ("exact", &[["seek", "300", "absolute+exact"]][..], false),
            ("keys", &[["seek", "300", "absolute+keyframes"]], false),
            ("relative", &[["seek", "120", "relative+keyframes"]], false),
            ("several", &[["seek", "60", "relative+exact"]; 2], false),
            ("seen", &[["seek", "300", "absolute+exact"]], true),
        ] {
            let (mut snapshot, mut look) = broken_at_180(&format!("refused-{name}"));
            for args in seeks {
                snapshot.heads(args, Instant::now());
            }
            assert_eq!(snapshot.headed, Some(Heading::To(300.0)), "{name}");
            if seen {
                look(&mut snapshot, 300.0, false, 1);
            }
            for step in 0..20_u32 {
                look(&mut snapshot, 598.1 + f64::from(step) * 0.1, true, 100);
            }
            assert_eq!(snapshot.place, Some(180.0), "{name}");
        }
    }

    /// The next line of a subtitle can be far off in what was read. Nobody knows its place before.
    #[test]
    fn the_next_line_of_a_subtitle_is_a_place_but_not_in_the_tail() {
        for (to, place) in [(210.0, 210.4), (598.1, 180.0)] {
            let (mut snapshot, mut look) = broken_at_180(&format!("line-{to}"));
            snapshot.heads(&["sub-seek", "1"], Instant::now());
            for step in 0..5_u32 {
                look(&mut snapshot, to + f64::from(step) * 0.1, true, 100);
            }
            let kept = snapshot.place.unwrap();
            assert!((kept - place).abs() < 0.001, "{to}: {kept}");
        }
    }

    /// A chapter that nobody saw, and then the server is back by itself: the film plays on from what had
    /// failed, and after half a second that counts. The tail does not, however long it plays.
    #[test]
    fn a_film_that_plays_on_ends_the_break_wherever_that_is_but_not_in_its_tail() {
        for (to, ends) in [(300.0, true), (590.0, false)] {
            let name = format!("back-{to}");
            let (mut snapshot, mut look) = broken_at_180(&name);
            let location = format!("okpjellyfin://pump-{name}/Jellyfin.mkv");
            okp_core::jellyfin::stream_read(&location, Instant::now(), 5000, Some(100));
            for step in 0..20_u32 {
                look(&mut snapshot, to + f64::from(step) * 0.1, true, 100);
                if step == 2 {
                    assert_eq!(snapshot.place, Some(180.0), "{to}: too early");
                }
            }
            assert_eq!(snapshot.broke_off(), !ends, "{to}");
            let kept = snapshot.place.unwrap();
            let place = if ends { to + 1.9 } else { 180.0 };
            assert!((kept - place).abs() < 0.001, "{to}: {kept}");
        }
    }

    /// A chapter and the loop between two points are no seeks that anybody names. One whose target is seen
    /// is followed. The place stays for another, until the film plays on from what had failed.
    #[test]
    fn a_jump_that_is_no_seek_is_followed_when_its_target_is_seen() {
        for seen in [false, true] {
            let (mut snapshot, mut look) = broken_at_180(&format!("chapter-{seen}"));
            if seen {
                look(&mut snapshot, 100.0, false, 1);
            }
            for step in 0..5_u32 {
                look(&mut snapshot, 100.0 + f64::from(step) * 0.1, true, 100);
            }
            let place = snapshot.place.unwrap();
            assert_eq!(place < 101.0, seen, "{place}");
        }
    }

    /// Opened near its end, the film loses no place that matters to the tail.
    #[test]
    fn a_film_opened_near_its_end_keeps_its_place_when_it_breaks() {
        for (was, most) in [(536.0, 536.0), (590.0, 590.0), (596.0, 600.0)] {
            let (mut snapshot, mut look) = broken_at_180(&format!("near-{was}"));
            snapshot.place = Some(was);
            look(&mut snapshot, was, false, 1);
            for step in 0..15_u32 {
                look(&mut snapshot, 598.1 + f64::from(step) * 0.1, true, 100);
            }
            let place = snapshot.place.unwrap();
            assert!((was..=most).contains(&place), "{was}: {place}");
        }
    }

    /// The pump passes several times between two steps of the clock, and a pause is no playing.
    #[test]
    fn a_film_plays_on_however_often_the_pump_looks() {
        use okp_core::jellyfin::stream_read;
        let location = "okpjellyfin://pump-steps/Jellyfin.mkv";
        let mut snapshot = Snapshot {
            location: Some(location.to_owned()),
            ..Snapshot::default()
        };
        snapshot.seeks_now = true;
        snapshot.moves_to(Some(40.0), false, Instant::now());
        stream_read(location, Instant::now(), 5000, None);
        stream_read(location, Instant::now(), 5000, Some(100));
        let read = Instant::now();
        let mut pass = |position: f64, millis: u64| {
            snapshot.moves_to(Some(position), true, read + Duration::from_millis(millis));
            snapshot.broke_off()
        };
        // It plays for 0.4 s, looked at every 25 ms, and then stands still.
        for look in 0..=16_u64 {
            assert!(pass(40.0 + (look / 4) as f64 * 0.1, look * 25));
        }
        for look in 17..60_u64 {
            assert!(pass(40.4, look * 25), "standing still is no playing");
        }
        // It goes on, and only that counts.
        for look in 0..20_u64 {
            assert!(pass(40.4 + (look / 4) as f64 * 0.1, 1500 + look * 25));
        }
        assert!(!pass(40.9, 2000), "half a second");
    }

    /// A seek that a broken stream refuses leaves the clock at its target, also where nothing says
    /// that this is the end, as in a paused song.
    #[test]
    fn a_broken_stream_tells_only_what_was_played() {
        use okp_core::jellyfin::stream_read;
        let now = Instant::now();
        let mut step = 0;
        let mut seen = |snapshot: &mut Snapshot, position: f64, settled: bool| {
            step += 1;
            snapshot.playback.time_pos = Some(position);
            snapshot.seeks_now = !settled;
            snapshot.moves_to(
                Some(position),
                settled,
                now + Duration::from_millis(step * 100),
            );
            (snapshot.told().time_pos, snapshot.place)
        };
        let location = "okpjellyfin://pump-test/Jellyfin.mkv";
        let open = || Snapshot {
            location: Some(location.to_owned()),
            playback: PlaybackState {
                duration: Some(100.0),
                ..PlaybackState::default()
            },
            ..Snapshot::default()
        };
        let mut snapshot = open();
        assert_eq!(seen(&mut snapshot, 40.0, true), (Some(40.0), Some(40.0)));
        // A seek on its way shows its target, and is not a place yet.
        assert_eq!(seen(&mut snapshot, 50.0, false), (Some(50.0), Some(40.0)));
        stream_read(location, Instant::now(), 5000, None);
        assert_eq!(seen(&mut snapshot, 50.0, false), (Some(40.0), Some(40.0)));
        for _ in 0..3 {
            assert_eq!(seen(&mut snapshot, 50.0, true).0, Some(40.0));
        }
        // What was read before the break still plays, from where a seek put it.
        assert_eq!(seen(&mut snapshot, 20.0, false).0, Some(40.0));
        assert_eq!(seen(&mut snapshot, 20.0, true).0, Some(40.0));
        assert_eq!(seen(&mut snapshot, 20.1, true).0, Some(40.0));
        assert_eq!(seen(&mut snapshot, 20.2, true).0, Some(20.2));
        assert_eq!(seen(&mut snapshot, 100.0, false).0, Some(20.2));
        // At the false end libmpv reads the tail of the file, and that goes well.
        stream_read(location, Instant::now(), 9900, Some(100));
        assert_eq!(seen(&mut snapshot, 99.0, true).0, Some(20.2));
        assert_eq!(seen(&mut snapshot, 99.1, true).0, Some(20.2));
        assert_eq!(seen(&mut snapshot, 100.0, false).0, Some(20.2));
        assert!(snapshot.broke_off(), "this is no end of the film");
        // The viewer goes elsewhere, and the server answers: a place at once, paused too.
        std::thread::sleep(Duration::from_millis(5));
        snapshot.sought = Some(Instant::now());
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(seen(&mut snapshot, 60.0, false).0, Some(20.2));
        stream_read(location, Instant::now(), 6000, Some(100));
        assert_eq!(seen(&mut snapshot, 60.0, true), (Some(60.0), Some(60.0)));
        assert!(!snapshot.broke_off());

        // It broke before the first picture, and libmpv stands at the end.
        let mut snapshot = open();
        assert_eq!(seen(&mut snapshot, 40.0, false), (Some(40.0), None));
        stream_read(location, Instant::now(), 4000, None);
        assert_eq!(seen(&mut snapshot, 100.0, false), (None, None));
        stream_read(location, Instant::now(), 9900, Some(100));
        assert_eq!(seen(&mut snapshot, 99.0, true), (None, None));
        assert!(snapshot.broke_off());
    }
}
