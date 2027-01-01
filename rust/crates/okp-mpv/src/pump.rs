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

use std::collections::{HashMap, VecDeque};
use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};
use std::ptr::{self, NonNull};
#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use libc::{c_char, c_void};
use okp_core::web_stream::{LastSeen, WebEnd, is_http_refusal, is_lost_connection, is_web_address};

use crate::ffi;
use crate::ffmpeg_log;
use crate::player::jellyfin::{LOAD_HOOK, LoadHook};
use crate::player::{
    AbLoopState, AudioDevice, AudioMetadata, Chapter, EndFileReason, EntryEvent, MediaInfo,
    MpvEvent, PlaybackDiagnostics, PlaybackState, RawReader, SoftwareRotation, Track,
    VideoDimensions, WaylandPresentationFeedback, audio_device_selected,
    audio_devices_from_entries, end_file_reason, media_info_with_source, played_end_reason,
};
use crate::sidecar_subtitles::Held;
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
    /// The entry whose playback has begun: its first picture is out, if it has any.
    begun: Option<i64>,
    album_art_ready: bool,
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
    /// An unattributed status during the current seek. It counts only if the media ends
    /// before landing, since FFmpeg also logs failures from subtitles and other engines.
    seek_http_refusal: bool,
    /// How the file that ended last did it, when it was one.
    web_end: WebEnd,
    /// That file has been closed at what libmpv calls its end, and no other one has started.
    web_closed: bool,
    /// The hold at the end of a web address: see [`Hold`].
    hold: Hold,
    /// The playlist entry of the file that is held.
    held_entry: Option<i64>,
}

/// Where a `seek` that starts `from` there goes to. None for any other command, and when that cannot be
/// said.
fn seek_target(command: &[&str], from: Option<f64>) -> Option<f64> {
    let (amount, how) = match command {
        ["seek", amount] => (amount, "relative"),
        ["seek", amount, how, ..] => (amount, *how),
        _ => return None,
    };
    let amount = amount.parse::<f64>().ok()?;
    match how.split('+').next()? {
        "absolute" => Some(amount),
        "relative" => Some((from? + amount).max(0.0)),
        _ => None,
    }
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

    /// What libmpv says on this pass. `bytes`: how far a web address was read, and its size. Returns whether
    /// a file that was let go plays again, and has to be held again.
    fn follow_clock(
        &mut self,
        playback: PlaybackState,
        bytes: Option<[Option<i64>; 2]>,
        at_end: Option<&str>,
        settled: bool,
        restarted: bool,
        now: Instant,
    ) -> bool {
        // At the end libmpv looks for a last picture, and its clock and place are those of that.
        let (at, duration) = (playback.time_pos, playback.duration);
        let searches = self.hold != Hold::None && self.web.searches(at, duration);
        // And after a refused seek it can play the last seconds, which nobody has asked for.
        let tail = if self.hold.stopped() {
            self.web.is_tail(at, duration)
        } else {
            self.hold != Hold::None && self.web.is_led_to_tail(at, duration)
        };
        let astray = searches || tail;
        if let Some([read, size]) = bytes.filter(|_| at_end != Some("yes") && !astray) {
            let seen = &mut self.web;
            seen.position = playback.time_pos.or(seen.position);
            seen.read = read.or(seen.read);
            seen.size = size.or(seen.size);
        }
        // The server refused the seek, and libmpv knew of that only after the look at the end.
        if let (Hold::LetGo { end, .. }, Some([read, None]), true) = (&mut self.hold, bytes, astray)
        {
            let mut web = self.web;
            web.held(read, None, duration, true);
            if *end == WebEnd::Whole && web.end() == WebEnd::Stopped {
                (*end, self.web) = (WebEnd::Stopped, web);
            }
        }
        let shown = self.playback.time_pos;
        let paused = self.playback.paused || playback.paused;
        self.playback = playback;
        if let Hold::LetGo { since, .. } = &mut self.hold
            && paused
        {
            *since = now; // the time it has to go begins with Play
        }
        if searches || self.hold.stopped() {
            self.playback.time_pos = shown; // nobody has been where libmpv is now
        }
        // PlaybackRestart distinguishes a decoded landing from the target that time-pos can
        // report while a seek is still waiting. For HTTP, a packet must have arrived too.
        // A restart on the tail that libmpv plays after an interruption is not a landing.
        // libmpv can report a packet from the old position after a failed seek, but
        // by then it no longer reports the size of a stream that had one.
        let landing = &self.web.landing;
        let confirmed = restarted
            && !landing.is_asked()
            && at.zip(landing.target()).is_some_and(|(at, target)| {
                self.is_near(at, target)
                    && self.location.as_deref().is_some_and(|location| {
                        if is_web_address(location) {
                            bytes.is_some_and(|[read, size]| {
                                read.is_some() && (size.is_some() || self.web.size.is_none())
                            })
                        } else {
                            okp_core::jellyfin::is_direct_play(location)
                                && (!self.broke_off()
                                    || !self.is_in_tail(at)
                                        && okp_core::jellyfin::arrived_before_break(
                                            location,
                                            self.sought,
                                        ))
                        }
                    })
            });
        self.moves_to(playback.time_pos, settled && !astray, confirmed, now);
        let again = self.hold.is_over() && settled && self.run.is_some();
        if again {
            self.hold = Hold::Waits;
        }
        again
    }

    /// The file has been closed. `eof`: libmpv calls that its end.
    fn ends_web(&mut self, eof: bool, duration: Option<f64>) {
        self.web.duration = duration.or(self.web.duration);
        let web = eof && self.location.as_deref().is_some_and(is_web_address);
        self.web_end = match self.hold {
            _ if !web => WebEnd::Whole,
            Hold::LetGo { end, .. } | Hold::Stopped { end } if end != WebEnd::Whole => end,
            // The line of a lost connection may have come since the look.
            Hold::LetGo { .. } | Hold::Stopped { .. } if self.web_end_at_eof() != WebEnd::Lost => {
                WebEnd::Whole
            }
            _ => self.web_end_at_eof(),
        };
        (self.hold, self.web_closed) = (Hold::None, web);
        self.leaves_target();
    }

    /// libmpv has called the target of a seek a place, and nothing has played there.
    fn leaves_target(&mut self) {
        if self.web_end != WebEnd::Whole
            && let Some(before) = self.web.landing.before()
        {
            self.place = Some(before);
        }
    }

    /// The log says that the connection was lost. libmpv gives its log after everything else, so the file
    /// may have been closed in this very pass. Nobody has been told of that yet: a pass tells of its
    /// events when it has read all of them.
    fn loses_connection(&mut self) {
        self.web.lost = true;
        self.recheck_web_end();
    }

    fn web_end_at_eof(&self) -> WebEnd {
        let mut web = self.web;
        web.lost |= self.seek_http_refusal && web.landing.target().is_some();
        web.end()
    }

    fn recheck_web_end(&mut self) {
        if self.web_closed && self.web_end == WebEnd::Whole && self.web_end_at_eof() == WebEnd::Lost
        {
            self.web_end = WebEnd::Lost;
            self.leaves_target();
        }
    }

    fn reads_network_log(&mut self, message: &str) {
        if is_http_refusal(message) {
            self.web.refused = true;
            self.seek_http_refusal |= self.web.landing.target().is_some();
            self.recheck_web_end();
        } else if is_lost_connection(message) {
            self.loses_connection();
        }
    }

    /// The viewer asks for a seek with this command. `last`: nothing else was loaded since. Returns
    /// whether the open file had been let go at its end, and has to be held again: that seek leaves it.
    fn seeks(&mut self, command: &[&str], last: bool, now: Instant) -> bool {
        self.heads(command, now);
        // Two in a row add up, also when nothing has played between them.
        let from = self.web.landing.heads_from(self.playback.time_pos);
        self.seek_http_refusal = false;
        self.web.landing.asks(seek_target(command, from));
        let again = last && self.hold.is_over();
        if again {
            self.hold = Hold::Waits;
        }
        again
    }

    /// Whether the end that shows is one to look at. A seek that is about to begin leaves it.
    fn is_to_look(&self, now: Instant) -> bool {
        self.hold == Hold::Waits && !self.seek_waits(now)
    }

    /// The time of a try to let go is over. `last`: nothing else was loaded since. Returns whether the
    /// file has to be stopped. How it ended stays as it was seen.
    fn gives_up(&mut self, at_end: bool, last: bool) -> bool {
        let Hold::LetGo { since, end, tries } = self.hold else {
            return false;
        };
        let tries = tries + 1;
        let stop = at_end && last && tries == LET_GO.len();
        self.hold = if stop {
            Hold::Stopped { end }
        } else {
            Hold::LetGo { since, end, tries }
        };
        stop
    }

    /// The viewer has asked for a seek that libmpv has not begun. It can refuse one.
    fn seek_waits(&self, now: Instant) -> bool {
        let new = |at| now.saturating_duration_since(at) < Duration::from_secs(1);
        self.web.landing.is_asked() && self.sought.is_some_and(new)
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
        self.is_near(at, self.course.unwrap_or(0.0))
            || match self.headed {
                Some(Heading::To(target)) => self.is_near(at, target),
                Some(Heading::Somewhere) => !self.is_in_tail(at),
                None => false,
            }
    }

    fn is_near(&self, at: f64, target: f64) -> bool {
        let short = self.length() / 10.0;
        (-short.min(15.0)..=short.min(5.0)).contains(&(at - target))
    }

    /// Whether `at` is so near the end that libmpv can have gone there by itself.
    fn is_in_tail(&self, at: f64) -> bool {
        at > self.length() - (self.length() / 10.0).min(15.0)
    }

    /// The viewer asks for a seek now. `args` are those of libmpv: `seek`, how far, and from where.
    fn heads(&mut self, args: &[&str], now: Instant) {
        self.sought = Some(now);
        // Several in a row add up.
        let from = match self.headed {
            Some(Heading::To(target)) => Some(target),
            _ => self.course,
        };
        let target = seek_target(args, from).map(Heading::To);
        self.headed = target.or(Some(Heading::Somewhere));
    }

    /// Where the playhead is on this pass. `settled`: it is neither on its way nor at the end.
    /// From a stream that broke only a film that plays counts: what was read before still does.
    fn moves_to(&mut self, at: Option<f64>, settled: bool, confirmed: bool, now: Instant) {
        let Some(at) = at.filter(|_| settled) else {
            (self.clock, self.run) = (None, None);
            // The target of a seek. The end is none: libmpv goes there by itself.
            if let Some(target) = at.filter(|at| self.seeks_now && *at < self.length() - 1.0) {
                self.course = Some(target);
            }
            return;
        };
        self.web.landing.is_at(at);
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
        if confirmed || !doubtful || on_course && self.run.is_some_and(|(_, _, steps)| steps > 1) {
            self.place = Some(at);
            if confirmed {
                self.web.landing.confirm();
            }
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
            begun: None,
            album_art_ready: false,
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
            seek_http_refusal: false,
            web_end: WebEnd::Whole,
            web_closed: false,
            hold: Hold::None,
            held_entry: None,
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

struct SubtitleImport {
    request: u64,
    owner: i64,
    path: String,
    title: String,
    language: String,
    copy: std::io::Result<Option<(String, std::fs::File)>>,
    cancelled: Option<Arc<AtomicBool>>,
}

struct SubmittedSubtitle {
    owner: i64,
    source: String,
    cancelled: Option<Arc<AtomicBool>>,
    // A converted file must stay open even across a source change until mpv
    // answers. Otherwise the descriptor number could refer to another file.
    copy: Option<(String, std::fs::File)>,
}

#[derive(Default)]
struct SubtitleImports {
    pending: HashMap<u64, SubmittedSubtitle>,
    // Keep each copy for the life of the loaded entry and report its
    // original path for selection, history and reloads.
    copies: HashMap<u64, (String, std::fs::File)>,
}

/// State shared between the shell (main thread), the mpv wakeup callback (a
/// foreign mpv thread), and the pump thread. `RawReader` is a bare handle
/// pointer, so the whole struct is only `Send`/`Sync` by our own guarantee that
/// the libmpv client API is thread-safe.
struct PumpShared {
    presentation_log: bool,
    reader: RawReader,
    snapshot: Mutex<Snapshot>,
    events: Mutex<Vec<EntryEvent>>,
    wayland_presentation_feedback: Mutex<Vec<WaylandPresentationFeedback>>,
    diagnostic_messages: Mutex<VecDeque<String>>,
    /// Lines of ffmpeg that this pump has not looked at, with their level.
    ffmpeg_lines: Mutex<Vec<(libc::c_int, String)>>,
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
    prepared_subtitles: Mutex<Vec<SubtitleImport>>,
    /// The threads that look at those files once more. They use the handle.
    subtitle_loaders: Mutex<Vec<JoinHandle<()>>>,
    /// The engine has not answered [`EventPump::ask`] yet.
    asking: AtomicBool,
    /// The last load asked for a [`Hold`].
    holds: AtomicBool,
    /// One of the loads so far did.
    has_held: AtomicBool,
    /// The end is held for a film that repeats: see `Mpv::hold_at_end`.
    repeats: AtomicBool,
    /// Taken while a load is sent, and while a file is stopped at its end.
    loads: Mutex<()>,
    /// So many times nothing lets go of the end.
    #[cfg(test)]
    keeps_its_end: AtomicUsize,
    #[cfg(test)]
    let_go_attempts: AtomicUsize,
    #[cfg(test)]
    held_end_stops: AtomicUsize,
    is_utf_16: Mutex<fn(&Path) -> bool>,
    /// A-B loop writes this client has finished. See [`EventPump::note_ab_loop_write`].
    ab_loop_writes: AtomicU64,
    /// Opt-in open trace only: when picture and sound start moving after the
    /// latest playback restart.
    onset: Mutex<OnsetTrace>,
}

impl PumpShared {
    fn wake(&self) {
        *lock(&self.wake) = true;
        self.condvar.notify_one();
    }
}

impl ffmpeg_log::Listener for PumpShared {
    fn hears(&self, level: libc::c_int, line: &str) {
        lock(&self.ffmpeg_lines).push((level, line.to_owned()));
    }

    fn wakes(&self) {
        self.wake();
    }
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
            snapshot: Mutex::new(Snapshot::default()),
            events: Mutex::new(Vec::new()),
            wayland_presentation_feedback: Mutex::new(Vec::new()),
            diagnostic_messages: Mutex::new(VecDeque::new()),
            ffmpeg_lines: Mutex::new(Vec::new()),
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
            prepared_subtitles: Mutex::default(),
            subtitle_loaders: Mutex::new(Vec::new()),
            asking: AtomicBool::new(false),
            holds: AtomicBool::new(false),
            has_held: AtomicBool::new(false),
            repeats: AtomicBool::new(false),
            loads: Mutex::new(()),
            #[cfg(test)]
            keeps_its_end: AtomicUsize::new(0),
            #[cfg(test)]
            let_go_attempts: AtomicUsize::new(0),
            #[cfg(test)]
            held_end_stops: AtomicUsize::new(0),
            is_utf_16: Mutex::new(crate::subtitle_charset::is_utf_16),
            ab_loop_writes: AtomicU64::new(0),
            onset: Mutex::new(OnsetTrace::default()),
        });

        // FileLoaded and VideoReconfig carry no dimensions. Keep the tracks alive
        // until the pump has read those events, even if a short video has already
        // finished. After teardown a retained frame could just be album art.
        // Zero requests no sidecar work: handle_hook only continues the hook.
        let result = unsafe { ffi::mpv_hook_add(handle.as_ptr(), 0, c"on_unload".as_ptr(), 0) };
        if result < 0 {
            eprintln!("[okp-mpv] could not register unload hook ({result})");
        }

        let listener: Weak<PumpShared> = Arc::downgrade(&shared);
        ffmpeg_log::listen(listener);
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

    /// Whether the picture that is out is of `entry`, or of what it led to: the engine puts the parts
    /// of a playlist in its place, with later numbers. A song may have cover art.
    pub(crate) fn shows_picture_since(&self, entry: Option<i64>) -> bool {
        let snapshot = lock(&self.shared.snapshot);
        snapshot
            .begun
            .is_some_and(|begun| entry.is_none_or(|entry| begun >= entry))
            && (snapshot.video_dimensions.is_some() || snapshot.album_art_ready)
    }

    /// Where the engine itself is, whatever [`Self::playback_state`] tells.
    pub(crate) fn engine_position(&self) -> Option<f64> {
        lock(&self.shared.snapshot).playback.time_pos
    }

    /// The viewer asks for a seek now, with this command. Returns whether the file has to be held at its
    /// end again.
    pub(crate) fn seeks(&self, command: &[&str]) -> bool {
        let mut snapshot = lock(&self.shared.snapshot);
        let last = is_last_load(&self.shared, snapshot.held_entry);
        snapshot.seeks(command, last, Instant::now())
    }

    /// So many times the end of the open file is not let go.
    #[cfg(test)]
    pub(crate) fn keep_its_end(&self, times: usize) {
        self.shared.keeps_its_end.store(times, Ordering::Release);
    }

    #[cfg(test)]
    pub(crate) fn let_go_attempts(&self) -> usize {
        self.shared.let_go_attempts.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn held_end_stops(&self) -> usize {
        self.shared.held_end_stops.load(Ordering::Acquire)
    }

    /// No file is stopped at its end while a load is on its way.
    pub(crate) fn loads(&self) -> MutexGuard<'_, ()> {
        lock(&self.shared.loads)
    }

    /// The end is held for a film that repeats, or is not any more.
    pub(crate) fn repeats(&self, holds: bool) {
        self.shared.repeats.store(holds, Ordering::Release);
    }

    /// The next load asks for a hold at the end, or not.
    pub(crate) fn holds(&self, holds: bool) {
        self.shared.holds.store(holds, Ordering::Release);
        self.shared.has_held.fetch_or(holds, Ordering::AcqRel);
    }

    /// Where the open file, or the one that has just ended, was last played or put.
    pub(crate) fn place(&self) -> Option<f64> {
        lock(&self.shared.snapshot).place
    }

    /// How the file that has just ended did it, when it is a web address.
    pub(crate) fn web_end(&self) -> WebEnd {
        lock(&self.shared.snapshot).web_end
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

    /// Capture the owner before any disk access. The worker owns no engine
    /// handle, so even an offline volume cannot hold up shutdown.
    pub(crate) fn prepare_subtitle(
        &self,
        request: u64,
        path: &str,
        title: String,
        language: &str,
        cancelled: Option<Arc<AtomicBool>>,
    ) -> impl FnOnce() + Send + use<> {
        let shared = Arc::downgrade(&self.shared);
        let owner = self.shared.entry_floor.load(Ordering::Acquire);
        let (path, language) = (path.to_owned(), language.to_owned());
        move || {
            #[cfg(target_os = "linux")]
            let copy = crate::subtitle_charset::utf8_copy(Path::new(&path));
            #[cfg(not(target_os = "linux"))]
            let copy = Ok(None);
            if let Some(shared) = shared.upgrade() {
                lock(&shared.prepared_subtitles).push(SubtitleImport {
                    request,
                    owner,
                    path,
                    title,
                    language,
                    copy,
                    cancelled,
                });
                shared.wake();
            }
        }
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
        ffmpeg_log::leave(Arc::as_ptr(&self.shared).cast());
        unsafe {
            ffi::mpv_set_wakeup_callback(self.handle.as_ptr(), None, ptr::null_mut());
        }
        self.shared.running.store(false, Ordering::Release);
        self.shared.wake();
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
    shared.wake();
}

fn pump_loop(shared: &Arc<PumpShared>) {
    // Populate the snapshot once so observed reads return real data promptly.
    let mut imports = SubtitleImports::default();
    let mut looks_again = !recompute(shared, RecomputeFlags::all(), None, &imports);

    // The playlist entry libmpv started most recently. Its `FileLoaded` can
    // arrive in a later pass than its `StartFile`.
    let mut started = None;
    let mut loaded = None;
    let mut renderer = RendererSize::default();
    let mut load_hook: Option<LoadHook> = None;
    while shared.running.load(Ordering::Acquire) {
        {
            let mut pending = lock(&shared.wake);
            while !*pending && shared.running.load(Ordering::Acquire) {
                let wait = match (held_for(shared), load_hook.as_ref().map(LoadHook::wait)) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
                let Some(wait) = wait else {
                    pending = shared
                        .condvar
                        .wait(pending)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    continue;
                };
                let (again, waited) = shared
                    .condvar
                    .wait_timeout(pending, wait)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                pending = again;
                if waited.timed_out() {
                    break;
                }
            }
            *pending = false;
        }
        if !shared.running.load(Ordering::Acquire) {
            break;
        }

        let_go_at_last(shared);
        let (lifecycle, mut flags) = drain_events(
            shared,
            started,
            loaded,
            renderer,
            &mut imports,
            &mut load_hook,
        );
        if !shared.running.load(Ordering::Acquire)
            || load_hook.as_ref().is_some_and(LoadHook::finished)
        {
            load_hook = None;
        }
        started = lifecycle.started;
        loaded = lifecycle.loaded;
        renderer = lifecycle.renderer;
        // Refresh the snapshot *before* the lifecycle events become visible, so
        // a shell handler that reacts to `FileLoaded` already sees fresh tracks.
        flags.tracks |= looks_again;
        looks_again = !recompute(shared, flags, loaded, &imports);
        if looks_again {
            *lock(&shared.wake) = true; // no event needs to come for the next look
        }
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

pub(crate) const KEEP_OPEN: &str = "keep-open";
pub(crate) const HOLDS: &str = "always";
/// How often a file that will be held is looked at while it stands still.
const LOOKS: Duration = Duration::from_millis(250);
/// How long a file may stand at its end after it was let go, before it is let go once more, and
/// before it is stopped. libmpv tells of the end while its last sound is still to be heard, and a
/// slow output holds much of it.
const LET_GO: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(3)];

/// A web address that libmpv reads by itself stays open at its end for one look at it, and is let go
/// in the same pass: see [`okp_core::web_stream`]. Its load asks for that with options of the file, so
/// they go with it. libmpv never waits for the pump: a viewer who leaves meanwhile leaves at once.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Hold {
    /// This file ends as any other.
    #[default]
    None,
    /// It plays, and will be held.
    Waits,
    /// It was looked at and let go. A pause can keep it there, as it does without a hold.
    LetGo {
        since: Instant,
        end: WebEnd,
        tries: usize,
    },
    /// It would not go, and was stopped. It ended as the look at it had said.
    Stopped { end: WebEnd },
}

impl Hold {
    fn is_over(self) -> bool {
        matches!(self, Self::LetGo { .. })
    }

    /// Its clock is at a place that nobody has been to.
    fn stopped(self) -> bool {
        matches!(self, Self::LetGo { end, .. } | Self::Stopped { end } if end != WebEnd::Whole)
    }
}

/// The file has loaded. Its load may have asked for a hold, and it may turn out to have no such end.
fn begin_hold(shared: &PumpShared, entry: Option<i64>) {
    let reader = shared.reader;
    let text = |name: &str| reader.get_string(name).ok().flatten();
    let web = lock(&shared.snapshot)
        .location
        .as_deref()
        .is_some_and(is_web_address);
    if text(KEEP_OPEN).as_deref() != Some(HOLDS) {
        return;
    }
    if !web || !shared.holds.load(Ordering::Acquire) {
        // A hold that was asked for again just as its file closed is left for this one.
        if shared.has_held.load(Ordering::Acquire) && !shared.repeats.load(Ordering::Acquire) {
            let _ = reader.set_string_property(KEEP_OPEN, "no");
        }
        return;
    }
    // A playlist of parts, a broadcast, and a server that cannot seek.
    let parts = text("file-format").is_none_or(|it| it.contains("hls") || it.contains("dash"));
    let seekable = reader.get_flag("seekable").ok().flatten() == Some(true);
    if parts || !seekable {
        let _ = reader.set_string_property(KEEP_OPEN, "no");
        return;
    }
    let mut snapshot = lock(&shared.snapshot);
    (snapshot.hold, snapshot.held_entry) = (Hold::Waits, entry);
}

/// Whether nothing was loaded after this entry.
fn is_last_load(shared: &PumpShared, entry: Option<i64>) -> bool {
    entry.is_none_or(|id| shared.entry_floor.load(Ordering::Acquire) <= id)
}

/// How long the server says the open file is, in bytes. The only place that asks libmpv for it.
fn file_size(reader: &RawReader) -> Option<i64> {
    named_size(reader.get_i64("file-size").ok().flatten())
}

/// A size that was lost with the connection, or never named, is none. libmpv 0.41 calls it 0.
fn named_size(size: Option<i64>) -> Option<i64> {
    size.filter(|bytes| *bytes > 0)
}

/// Whether the file that the snapshot tells of has not been closed.
fn is_still_open(shared: &PumpShared, duration: Option<f64>) -> bool {
    let reader = shared.reader;
    let playback = reader.playback_state().unwrap_or_default();
    duration.is_some()
        && playback.duration == duration
        && reader.path() == lock(&shared.snapshot).location
}

/// The file stands at its end: look at it once, and let it go.
fn look_at_held_end(shared: &PumpShared) {
    if !lock(&shared.snapshot).is_to_look(Instant::now()) {
        return;
    }
    let reader = shared.reader;
    let number = |name: &str| reader.get_i64(name).ok().flatten();
    // The size last: a file that is still open has one.
    let read = number("stream-pos");
    let playback = reader.playback_state().unwrap_or_default();
    let (clock, duration) = (playback.time_pos, playback.duration);
    let size = file_size(&reader);
    // The pass that is under way may have read the log before the connection was lost.
    ffmpeg_log::read();
    {
        let lines = lock(&shared.ffmpeg_lines);
        let mut snapshot = lock(&shared.snapshot);
        for (_, line) in lines.iter() {
            snapshot.reads_network_log(line);
        }
        let searched = snapshot.web.searches(clock, duration);
        snapshot.web.held(read, size, duration, searched);
        snapshot.hold = Hold::LetGo {
            since: Instant::now(),
            end: snapshot.web_end_at_eof(),
            tries: 0,
        };
    }
    let_go(shared);
}

fn let_go(shared: &PumpShared) {
    #[cfg(test)]
    {
        shared.let_go_attempts.fetch_add(1, Ordering::AcqRel);
        let less = |times: usize| times.checked_sub(1);
        let kept = &shared.keeps_its_end;
        if kept
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, less)
            .is_ok()
        {
            return;
        }
    }
    if let Err(error) = shared.reader.set_string_property(KEEP_OPEN, "no") {
        eprintln!("[okp-mpv] the end of a web address could not be let go: {error}");
    }
    // The viewer left that end meanwhile.
    if lock(&shared.snapshot).hold == Hold::Waits {
        let _ = shared.reader.set_string_property(KEEP_OPEN, HOLDS);
    }
}

/// How long the pump may sleep: until a file that was let go has to end, or to the next look at one that
/// stands still. None when there is nothing to wait for.
fn held_for(shared: &PumpShared) -> Option<Duration> {
    let snapshot = lock(&shared.snapshot);
    let Hold::LetGo { since, tries, .. } = snapshot.hold else {
        // Nothing may wake the pump at an end that a pause or a seek comes to.
        let stands = snapshot.playback.paused || snapshot.playback_diagnostics.core_idle;
        return (snapshot.hold == Hold::Waits && stands).then_some(LOOKS);
    };
    if snapshot.playback.paused {
        return None; // the viewer keeps it there
    }
    Some(LET_GO.get(tries)?.saturating_sub(since.elapsed()))
}

/// A file that was let go and still stands at its end: once more, and then it is stopped.
fn let_go_at_last(shared: &PumpShared) {
    if held_for(shared) != Some(Duration::ZERO) {
        return;
    }
    let at_end = shared.reader.get_flag("eof-reached").ok().flatten() == Some(true);
    // `stop` takes whatever is open, so no load may come between.
    let _loads = lock(&shared.loads);
    let stop = {
        let mut snapshot = lock(&shared.snapshot);
        let last = is_last_load(shared, snapshot.held_entry);
        snapshot.gives_up(at_end, last)
    };
    if stop {
        #[cfg(test)]
        shared.held_end_stops.fetch_add(1, Ordering::AcqRel);
        eprintln!("[okp-mpv] a web address kept its end, and was stopped");
        let _ = shared.reader.command(&["stop"]);
    } else if at_end {
        let_go(shared);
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

/// A line of the log, of this engine or of ffmpeg.
fn tells(shared: &PumpShared, level: libc::c_int, message: String, lifecycle: &mut Lifecycle) {
    if okp_core::open_trace::enabled() {
        okp_core::open_trace::mark(&format!("mpv log[{level}] {message}"));
        // Below warnings only the trace wants the line.
        if level > MPV_LOG_LEVEL_WARN {
            return;
        }
    }
    lock(&shared.snapshot).reads_network_log(&message);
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
            diagnostic_messages: lock(&shared.diagnostic_messages).iter().cloned().collect(),
        });
    }
    if okp_core::playback_failure::is_audio_graph_failure(&message) {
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
            diagnostic_messages: lock(&shared.diagnostic_messages).iter().cloned().collect(),
        });
    }
}

/// What ffmpeg has said up to now.
fn read_ffmpeg(shared: &PumpShared, lifecycle: &mut Lifecycle) {
    ffmpeg_log::read();
    let lines = std::mem::take(&mut *lock(&shared.ffmpeg_lines));
    for (level, line) in lines {
        tells(shared, level, line, lifecycle);
    }
}

/// Check ownership both after preparing the subtitle and when sub-add
/// answers. A source change can happen on either side of submission.
fn submit_subtitles(shared: &PumpShared, lifecycle: &mut Lifecycle, imports: &mut SubtitleImports) {
    let ready = std::mem::take(&mut *lock(&shared.prepared_subtitles));
    for SubtitleImport {
        request,
        owner,
        path,
        title,
        language,
        copy,
        cancelled,
    } in ready
    {
        if lifecycle.loaded == Some(owner)
            && !cancelled
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::Acquire))
            && let Ok(copy) = copy
        {
            let source = copy
                .as_ref()
                .map_or(path.as_str(), |(source, _)| source.as_str());
            if shared
                .reader
                .command_async(&["sub-add", source, "auto", &title, &language], request)
                .is_ok()
            {
                imports.pending.insert(
                    request,
                    SubmittedSubtitle {
                        owner,
                        source: source.to_owned(),
                        cancelled,
                        copy: copy.map(|(_, file)| (path, file)),
                    },
                );
                continue;
            }
        }
        lifecycle.push_for(
            MpvEvent::CommandReply {
                request_id: request,
                error: ffi::MPV_ERROR_LOADING_FAILED,
            },
            Some(owner),
        );
    }
}

/// on_unload keeps this entry alive until the pump has handled the reply.
/// Match both the request and file before using a track ID: the next entry
/// can reuse IDs, and another request can import the very same path.
fn remove_late_subtitle(reader: &RawReader, request: u64, path: &str) {
    let mut leaked = Vec::new();
    if let Err(error) = reader.tracks_with_imports(|id, track| {
        if id == request && track.external_filename.as_deref() == Some(path) {
            leaked.push(track.id);
        }
        false
    }) {
        eprintln!("[okp-mpv] could not identify a late subtitle: {error}");
    }
    for id in leaked {
        if let Err(error) = reader.command(&["sub-remove", &id.to_string()]) {
            eprintln!("[okp-mpv] could not remove a late subtitle: {error}");
        }
    }
}

fn drain_events(
    shared: &Arc<PumpShared>,
    started: Option<i64>,
    loaded: Option<i64>,
    renderer: RendererSize,
    imports: &mut SubtitleImports,
    load_hook: &mut Option<LoadHook>,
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
            ffi::MPV_EVENT_NONE => {
                read_ffmpeg(shared, &mut lifecycle);
                break;
            }
            ffi::MPV_EVENT_HOOK if event.reply_userdata == LOAD_HOOK => {
                if let Some(hook) = unsafe { event.data.cast::<ffi::mpv_event_hook>().as_ref() } {
                    let held = Held(shared.reader, hook.id);
                    if shared.running.load(Ordering::Acquire) {
                        *load_hook = LoadHook::start(held, lifecycle.started);
                    }
                }
            }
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
                if let Some((level, message)) = log_message(event) {
                    tells(shared, level, message, &mut lifecycle);
                }
            }
            ffi::MPV_EVENT_START_FILE => {
                flags.restarted = false;
                // That is of the file before.
                read_ffmpeg(shared, &mut lifecycle);
                lifecycle.loaded = None;
                imports.copies.clear();
                lifecycle.renderer.left_on_screen = lifecycle.renderer.now;
                {
                    let mut snapshot = lock(&shared.snapshot);
                    snapshot.media_info_entry = None;
                    snapshot.begun = None;
                    snapshot.album_art_ready = false;
                    snapshot.location = None;
                    snapshot.place = None;
                    snapshot.clock = None;
                    snapshot.run = None;
                    snapshot.sought = None;
                    (snapshot.course, snapshot.headed) = (None, None);
                    snapshot.false_end = None;
                    snapshot.web = LastSeen::default();
                    snapshot.seek_http_refusal = false;
                    (snapshot.web_end, snapshot.web_closed) = (WebEnd::Whole, false);
                    snapshot.hold = Hold::None;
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
                lifecycle.loaded = lifecycle.started;
                shared.software_rotation.refresh_source(&shared.reader);
                let video_dimensions = shared
                    .reader
                    .video_dimensions(lifecycle.renderer.left_on_screen)
                    .ok()
                    .flatten();
                lifecycle.renderer.now = shared.reader.size_on_screen();
                let location = shared.reader.path();
                {
                    let mut snapshot = lock(&shared.snapshot);
                    snapshot.video_dimensions = video_dimensions;
                    snapshot.location = location;
                }
                begin_hold(shared, lifecycle.loaded);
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
            ffi::MPV_EVENT_SEEK => {
                flags.restarted = false;
                let mut snapshot = lock(&shared.snapshot);
                let place = snapshot.place;
                snapshot.web.landing.seeks(place);
            }
            ffi::MPV_EVENT_PLAYBACK_RESTART => {
                flags.restarted = true;
                if okp_core::open_trace::enabled() {
                    // Timestamp event receipt before the path lookup. The values
                    // are from the last published pass, not a synchronous poll.
                    let previous = {
                        let snapshot = lock(&shared.snapshot);
                        CacheTrace::new(&snapshot.playback, &snapshot.playback_diagnostics)
                    };
                    previous.mark("mpv restart-previous");
                }
                let album_art_ready = shared.reader.album_art_ready();
                {
                    let mut snapshot = lock(&shared.snapshot);
                    snapshot.begun = lifecycle.loaded;
                    snapshot.album_art_ready = album_art_ready;
                }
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
                let album_art_ready = shared.reader.album_art_ready();
                {
                    let mut snapshot = lock(&shared.snapshot);
                    if video_dimensions.is_some() {
                        snapshot.video_dimensions = video_dimensions;
                    }
                    snapshot.album_art_ready = album_art_ready;
                }
                lifecycle.push(MpvEvent::VideoReconfig { video_dimensions });
                flags.media_info = true;
            }
            ffi::MPV_EVENT_END_FILE => {
                flags.restarted = false;
                read_ffmpeg(shared, &mut lifecycle);
                let end_file = unsafe { event.data.cast::<ffi::mpv_event_end_file>().as_ref() };
                let reason = end_file.map_or(EndFileReason::Unknown(event.error), |end_file| {
                    end_file_reason(end_file.reason, end_file.error)
                });
                // It would not let go of its end, so the pump has stopped it.
                let reason = if matches!(lock(&shared.snapshot).hold, Hold::Stopped { .. }) {
                    EndFileReason::Eof
                } else {
                    reason
                };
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
                    imports.copies.clear();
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
                    snapshot.ends_web(reason.is_eof(), last_duration);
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
                            if end {
                                look_at_held_end(shared);
                            }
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
                if let Some(import) = imports.pending.remove(&event.reply_userdata)
                    && event.error >= 0
                {
                    if lifecycle.loaded != Some(import.owner)
                        || import
                            .cancelled
                            .as_ref()
                            .is_some_and(|flag| flag.load(Ordering::Acquire))
                    {
                        remove_late_subtitle(&shared.reader, event.reply_userdata, &import.source);
                    } else if let Some(copy) = import.copy {
                        imports.copies.insert(event.reply_userdata, copy);
                    }
                    flags.tracks = true;
                    flags.media_info = true;
                }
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

    submit_subtitles(shared, &mut lifecycle, imports);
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

/// The level of a line, and the line.
pub(crate) fn log_message(event: &ffi::mpv_event) -> Option<(libc::c_int, String)> {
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
    let line = combined.trim().chars().take(512).collect();
    Some((message.log_level, line))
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
/// when a change flagged them, so playback ticks stay lightweight. False when the tracks
/// are to be read again.
fn recompute(
    shared: &Arc<PumpShared>,
    flags: RecomputeFlags,
    loaded: Option<i64>,
    imports: &SubtitleImports,
) -> bool {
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
    let read = web.then(|| reader.get_i64("stream-pos").ok().flatten());
    let (read, size) = (read.flatten(), web.then(|| file_size(&reader)).flatten());
    // A file that has just been closed has no size either, and that says nothing.
    let sized = web && (size.is_some() || is_still_open(shared, playback.duration));
    let subtitle_scale = reader.subtitle_scale().unwrap_or(1.0);
    let speed = reader.speed().unwrap_or(1.0);

    // track-list can change before the command reply arrives. A pending
    // track must not become a candidate for a new file's explicit selection.
    let read_tracks = || {
        reader
            .tracks_with_imports(|id, track| {
                if let Some((path, _)) = imports.copies.get(&id) {
                    track.external_filename = Some(path.clone());
                }
                !imports.pending.contains_key(&id)
            })
            .unwrap_or_default()
    };
    let subtitles = of_one_moment(
        flags.tracks,
        || reader.secondary_subtitle_id().unwrap_or_default(),
        read_tracks,
    );
    let is_whole = subtitles.is_some() || !flags.tracks;
    let audio_metadata = flags
        .audio_metadata
        .then(|| reader.audio_metadata().ok().flatten());
    let mut trace = None;
    let hold_again;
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
        snapshot.seeks_now = playback_diagnostics.seeking;
        hold_again = snapshot.follow_clock(
            playback,
            sized.then_some([read, size]),
            at_end.as_deref(),
            settled,
            flags.restarted,
            Instant::now(),
        );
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
        // Never one without the other.
        if let Some((second, tracks)) = subtitles {
            snapshot.secondary_subtitle_id = second;
            snapshot.tracks = tracks;
        }
        if let Some(audio_metadata) = audio_metadata {
            snapshot.audio_metadata = audio_metadata;
        }
    }

    // The event of the end does not come while the file is paused, or still waits for a seek.
    if at_end.as_deref() == Some("yes") {
        look_at_held_end(shared);
    }
    // The viewer went back from an end that a pause had kept, and it plays.
    if hold_again {
        let _ = reader.set_string_property(KEEP_OPEN, HOLDS);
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
    is_whole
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

/// The second subtitle and the tracks as they were together. libmpv marks both subtitles as selected, so with the
/// number of another moment a second one would pass for the first, and a delay that the viewer moves right then
/// would be written down for the wrong one (#1880).
///
/// None leaves both as they were known: nothing has been said of the tracks (`told`), or the engine has changed
/// them at every look, and then the pump looks again at once.
fn of_one_moment<T>(
    told: bool,
    second: impl Fn() -> Option<i64>,
    tracks: impl Fn() -> T,
) -> Option<(Option<i64>, T)> {
    if !told {
        return None;
    }
    let mut before = second();
    for _ in 0..4 {
        let read = tracks();
        let after = second();
        if after == before {
            return Some((after, read));
        }
        before = after;
    }
    None
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;
    use crate::player::SeekUnderWay;

    /// #1880. The engine changes the second subtitle between two looks.
    #[test]
    fn the_second_subtitle_never_passes_for_the_first() {
        let looks = std::cell::Cell::new(0);
        for changes_at in 0..8 {
            looks.set(0);
            // What the engine has at each look.
            let now = || {
                let look = looks.replace(looks.get() + 1);
                if look < changes_at { Some(1) } else { Some(2) }
            };
            let (second, selected) = of_one_moment(true, now, now).unwrap();
            assert_eq!(second, selected, "changed at look {changes_at}");
        }
        // It changes at every look. That ends, and what was known stays as a whole.
        looks.set(0);
        let now = || Some(looks.replace(looks.get() + 1));
        assert_eq!(of_one_moment(true, now, now), None);
        assert_eq!(looks.get(), 9);
    }

    /// The clock moves on after the engine has changed the second subtitle and before it tells of the tracks. The
    /// new number does not come beside the old list.
    #[test]
    fn an_event_of_something_else_takes_no_half_of_the_subtitles() {
        let asked = std::cell::Cell::new(false);
        let now = || {
            asked.set(true);
            Some(2)
        };
        assert_eq!(of_one_moment(false, now, now), None);
        assert!(!asked.get(), "nor is the engine asked");
        assert_eq!(of_one_moment(true, now, now), Some((Some(2), Some(2))));
    }

    #[test]
    fn the_search_for_a_last_picture_is_nobodys_place() {
        let at = |seconds: f64| PlaybackState {
            time_pos: Some(seconds),
            duration: Some(600.0),
            ..PlaybackState::default()
        };
        let mut snapshot = Snapshot {
            location: Some("http://a/b.mp4".to_owned()),
            hold: Hold::Waits,
            ..Snapshot::default()
        };
        let now = Instant::now();
        let bytes = |read: i64| Some([Some(read), Some(1_000)]);
        let look = |snapshot: &mut Snapshot, seconds, read, end| {
            snapshot.follow_clock(at(seconds), bytes(read), Some(end), end == "no", false, now);
            let web = snapshot.web;
            (
                snapshot.playback.time_pos,
                snapshot.place,
                web.position,
                web.read,
            )
        };
        let played = (Some(240.0), Some(240.0), Some(240.0), Some(400));
        assert_eq!(look(&mut snapshot, 240.0, 400, "no"), played);
        // The connection broke there. The clock goes to the end before anything says so, and after.
        assert_eq!(look(&mut snapshot, 599.9, 990, "no"), played);
        snapshot.hold = Hold::LetGo {
            since: now,
            end: WebEnd::Lost,
            tries: 0,
        };
        assert_eq!(look(&mut snapshot, 599.9, 990, "yes"), played);
        // A film that plays to its end is there.
        snapshot.hold = Hold::Waits;
        look(&mut snapshot, 597.0, 980, "no");
        let shown = look(&mut snapshot, 599.9, 990, "no");
        assert_eq!(shown, (Some(599.9), Some(599.9), Some(599.9), Some(990)));
    }

    #[test]
    fn the_last_seconds_that_play_after_a_refused_seek_change_nothing() {
        let start = Instant::now();
        for (end, from, again) in [
            (WebEnd::Stopped, 598.0, false),
            (WebEnd::Whole, 100.0, true),
            (WebEnd::Stopped, 100.0, true),
        ] {
            let hold = Hold::LetGo {
                since: start,
                end,
                tries: 0,
            };
            let mut snapshot = Snapshot {
                location: Some("http://a/b.mp4".to_owned()),
                place: Some(60.0),
                hold,
                ..Snapshot::default()
            };
            snapshot.playback.time_pos = Some(240.0);
            snapshot.web.landing.asks(Some(240.0));
            snapshot.web.landing.seeks(Some(60.0));
            let mut held = false;
            for step in 0..6_u32 {
                let playback = PlaybackState {
                    time_pos: Some(from + f64::from(step) * 0.2),
                    duration: Some(600.0),
                    ..PlaybackState::default()
                };
                let now = start + Duration::from_millis(200) * step;
                held |= snapshot.follow_clock(playback, None, Some("no"), true, false, now);
            }
            assert_eq!(held, again, "{end:?} {from}");
            if !again {
                assert_eq!((snapshot.hold, snapshot.place), (hold, Some(60.0)));
                assert_eq!(snapshot.playback.time_pos, Some(240.0));
                snapshot.ends_web(true, Some(600.0));
                assert_eq!((snapshot.web_end, snapshot.place), (end, Some(60.0)));
            }
        }
    }

    /// The same when no pass has seen the end that libmpv came to first. What the held end says decides.
    #[test]
    fn the_last_seconds_after_an_end_that_nobody_saw_are_not_what_was_asked_for() {
        let start = Instant::now();
        let size = Some(100_000_000);
        for (now_size, end, place) in [
            (None, WebEnd::Stopped, Some(60.0)),
            (size, WebEnd::Whole, Some(60.0)),
        ] {
            let mut snapshot = Snapshot {
                location: Some("http://a/b.mp4".to_owned()),
                place: Some(60.0),
                hold: Hold::Waits,
                ..Snapshot::default()
            };
            snapshot.web = LastSeen {
                position: Some(599.9),
                duration: Some(600.0),
                read: size,
                size,
                ..LastSeen::default()
            };
            snapshot.web.landing.asks(Some(240.0));
            snapshot.web.landing.seeks(Some(60.0));
            for step in 0..6_u32 {
                let playback = PlaybackState {
                    time_pos: Some(598.0 + f64::from(step) * 0.2),
                    duration: Some(600.0),
                    ..PlaybackState::default()
                };
                let now = start + Duration::from_millis(200) * step;
                let bytes = Some([size, now_size]);
                assert!(!snapshot.follow_clock(playback, bytes, Some("no"), true, false, now));
            }
            assert_eq!(snapshot.web.landing.target(), Some(240.0));
            let searched = snapshot.web.searches(Some(600.0), Some(600.0));
            snapshot.web.held(size, now_size, Some(600.0), searched);
            assert_eq!(snapshot.web.end(), end);
            snapshot.ends_web(true, Some(600.0));
            assert_eq!((snapshot.web_end, snapshot.place), (end, place));
        }
    }

    #[test]
    fn a_size_of_nothing_is_no_size() {
        for (told, size) in [
            (None, None),
            (Some(0), None),
            (Some(-1), None),
            (Some(9), Some(9)),
        ] {
            assert_eq!(named_size(told), size, "{told:?}");
        }
    }

    /// A web address whose connection broke at 60 of 200 seconds, looked at when libmpv said that it was at
    /// its end. Nobody knew of the break then.
    fn looked_at_too_early() -> Snapshot {
        let mut snapshot = Snapshot {
            location: Some("http://a/b.wav".to_owned()),
            place: Some(60.0),
            hold: Hold::Waits,
            ..Snapshot::default()
        };
        snapshot.web = LastSeen {
            position: Some(60.0),
            duration: Some(200.0),
            read: Some(30_000_000),
            size: Some(100_000_000),
            ..LastSeen::default()
        };
        let web = &mut snapshot.web;
        web.held(Some(30_000_000), Some(100_000_000), Some(200.0), false);
        let end = web.end();
        assert_eq!(end, WebEnd::Whole, "nothing says otherwise yet");
        snapshot.hold = Hold::LetGo {
            since: Instant::now(),
            end,
            tries: 0,
        };
        snapshot
    }

    /// libmpv gives its log after everything else, so the line of the lost connection can come after the
    /// look at the end.
    #[test]
    fn a_break_that_is_told_after_the_look_is_one() {
        let mut snapshot = looked_at_too_early();
        snapshot.web.lost = true;
        snapshot.ends_web(true, None);
        assert_eq!(snapshot.web_end, WebEnd::Lost);
    }

    /// Or even after the event of the file that is closed, in the same pass.
    #[test]
    fn a_break_that_is_told_after_the_file_is_closed_is_one_too() {
        let mut snapshot = looked_at_too_early();
        snapshot.ends_web(true, None);
        assert_eq!(snapshot.web_end, WebEnd::Whole);
        snapshot.loses_connection();
        assert_eq!(snapshot.web_end, WebEnd::Lost);

        // The viewer has left it, or all of it had come: the line changes nothing.
        let mut left = looked_at_too_early();
        left.ends_web(false, None);
        left.loses_connection();
        assert_eq!(left.web_end, WebEnd::Whole);
        let mut whole = looked_at_too_early();
        (whole.web.read, whole.web.position) = (whole.web.size, Some(200.0));
        whole.web.lost = true;
        whole.ends_web(true, None);
        whole.loses_connection();
        assert_eq!(whole.web_end, WebEnd::Whole);
    }

    #[test]
    fn an_http_status_does_not_hold_back_the_place_on_a_healthy_stream() {
        let now = Instant::now();
        let mut snapshot = Snapshot {
            location: Some("http://localhost/film.mp4".into()),
            ..Snapshot::default()
        };
        snapshot.moves_to(Some(60.0), true, false, now);
        snapshot.reads_network_log("ffmpeg: http: HTTP error 404 Not Found");
        snapshot.moves_to(Some(199.5), true, false, now + Duration::from_millis(50));
        assert_eq!(snapshot.place, Some(199.5));
    }

    #[test]
    fn issue_1975_http_refusal_after_end_file_preserves_the_place() {
        let mut snapshot = looked_at_too_early();
        snapshot.web.landing.asks(Some(140.0));
        snapshot.web.landing.seeks(Some(60.0));
        snapshot.ends_web(true, None);
        snapshot.reads_network_log("[ffmpeg] http: HTTP error 404 Not Found");
        assert_eq!(snapshot.web_end, WebEnd::Lost);
        assert_eq!(snapshot.place, Some(60.0));
    }

    /// Nobody has sought. The line can come before the file is closed, or after it.
    #[test]
    fn issue_2038_a_refused_next_part_is_no_end() {
        const LINE: &str = "ffmpeg: http: HTTP error 404 Not Found";
        for early in [true, false] {
            let mut film = looked_at_too_early();
            if early {
                film.reads_network_log(LINE);
            }
            film.ends_web(true, None);
            film.reads_network_log(LINE);
            assert_eq!(film.web_end, WebEnd::Lost, "{early}");
            assert_eq!(film.place, Some(60.0));
        }
        // A cover was refused. The film had come as a whole, and the clock was at its end.
        let mut whole = looked_at_too_early();
        (whole.web.read, whole.web.position) = (whole.web.size, Some(200.0));
        whole.reads_network_log(LINE);
        whole.ends_web(true, None);
        whole.reads_network_log(LINE);
        assert_eq!(whole.web_end, WebEnd::Whole);
        // The viewer has left the film.
        let mut left = looked_at_too_early();
        left.reads_network_log(LINE);
        left.ends_web(false, None);
        left.reads_network_log(LINE);
        assert_eq!(left.web_end, WebEnd::Whole);
    }

    /// The demuxer reads ahead and is refused while the film plays what it has. That counts at the end.
    #[test]
    fn a_film_plays_on_for_a_while_after_its_next_part_was_refused() {
        let start = Instant::now();
        let mut film = Snapshot {
            location: Some("http://a/b.mp4".to_owned()),
            hold: Hold::Waits,
            ..Snapshot::default()
        };
        film.reads_network_log("ffmpeg: http: HTTP error 404 Not Found");
        for step in 1..5_u32 {
            let playback = PlaybackState {
                time_pos: Some(f64::from(step)),
                duration: Some(600.0),
                ..PlaybackState::default()
            };
            let bytes = Some([Some(i64::from(step) * 1_000_000), Some(100_000_000)]);
            let now = start + Duration::from_secs(1) * step;
            film.follow_clock(playback, bytes, Some("no"), true, false, now);
        }
        film.ends_web(true, Some(600.0));
        assert_eq!((film.web_end, film.place), (WebEnd::Lost, Some(4.0)));
    }

    /// The look came so early that the file still had its size.
    #[test]
    fn a_refusal_that_is_known_only_after_the_look_counts() {
        let start = Instant::now();
        let size = Some(100_000_000);
        let read = Some(99_000_000);
        for (bytes, end, place) in [
            (Some([read, None]), WebEnd::Stopped, Some(60.0)),
            (Some([read, size]), WebEnd::Whole, Some(60.0)),
            // It is being closed, as after any end.
            (None, WebEnd::Whole, Some(60.0)),
        ] {
            let mut snapshot = Snapshot {
                location: Some("http://a/b.mp4".to_owned()),
                place: Some(60.0),
                ..Snapshot::default()
            };
            snapshot.web = LastSeen {
                position: Some(240.0),
                duration: Some(600.0),
                read,
                size,
                ..LastSeen::default()
            };
            snapshot.web.landing.asks(Some(240.0));
            snapshot.web.landing.seeks(Some(60.0));
            snapshot.web.held(read, size, Some(600.0), true);
            assert_eq!(snapshot.web.end(), WebEnd::Whole);
            snapshot.hold = Hold::LetGo {
                since: start,
                end: WebEnd::Whole,
                tries: 0,
            };
            for step in 0..6_u32 {
                let playback = PlaybackState {
                    time_pos: Some(598.0 + f64::from(step) * 0.2),
                    duration: Some(600.0),
                    ..PlaybackState::default()
                };
                let now = start + Duration::from_millis(200) * step;
                assert!(!snapshot.follow_clock(playback, bytes, Some("no"), true, false, now));
            }
            snapshot.ends_web(true, Some(600.0));
            assert_eq!((snapshot.web_end, snapshot.place), (end, place));
        }
    }

    #[test]
    fn a_refused_seek_leaves_the_file_where_it_was_played() {
        let let_go = |end| Hold::LetGo {
            since: Instant::now(),
            end,
            tries: 0,
        };
        for (location, hold, eof, end, place) in [
            (
                "http://a/b.mp4",
                let_go(WebEnd::Stopped),
                true,
                WebEnd::Stopped,
                60.0,
            ),
            (
                "http://a/b.mp4",
                let_go(WebEnd::Lost),
                true,
                WebEnd::Lost,
                60.0,
            ),
            (
                "http://a/b.mp4",
                let_go(WebEnd::Whole),
                true,
                WebEnd::Whole,
                240.0,
            ),
            // The pump had to stop it, which says nothing of how it ended.
            (
                "http://a/b.mp4",
                Hold::Stopped { end: WebEnd::Lost },
                true,
                WebEnd::Lost,
                60.0,
            ),
            (
                "http://a/b.mp4",
                Hold::Stopped { end: WebEnd::Whole },
                true,
                WebEnd::Whole,
                240.0,
            ),
            // The viewer has left.
            (
                "http://a/b.mp4",
                let_go(WebEnd::Stopped),
                false,
                WebEnd::Whole,
                240.0,
            ),
            ("/media/b.mp4", Hold::None, true, WebEnd::Whole, 240.0),
        ] {
            let mut snapshot = Snapshot {
                location: Some(location.to_owned()),
                place: Some(240.0), // libmpv says that the seek has arrived
                hold,
                ..Snapshot::default()
            };
            snapshot.web.landing.asks(Some(240.0));
            assert!(snapshot.web.landing.seeks(Some(60.0)));
            snapshot.ends_web(eof, Some(600.0));
            let what = format!("{location} {hold:?} {eof}");
            assert_eq!(
                (snapshot.web_end, snapshot.place),
                (end, Some(place)),
                "{what}"
            );
            assert_eq!(snapshot.hold, Hold::None);
        }
    }

    #[test]
    fn a_confirmed_jellyfin_seek_survives_a_server_drop() {
        let location = "okpjellyfin://pump-confirmed-before-drop/Jellyfin.mkv";
        let mut snapshot = Snapshot {
            location: Some(location.to_owned()),
            ..Snapshot::default()
        };
        let start = Instant::now();
        let sample = |snapshot: &mut Snapshot, seconds, seeking, restarted, millis| {
            let playback = PlaybackState {
                time_pos: Some(seconds),
                duration: Some(1800.0),
                ..PlaybackState::default()
            };
            snapshot.seeks_now = seeking;
            snapshot.follow_clock(
                playback,
                None,
                Some("no"),
                !seeking,
                restarted,
                start + Duration::from_millis(millis),
            );
        };
        sample(&mut snapshot, 0.32, false, false, 0);
        snapshot.seeks(&["seek", "20", "absolute+exact"], true, start);
        snapshot.web.landing.seeks(snapshot.place);
        sample(&mut snapshot, 20.0, true, false, 50);
        assert_eq!(snapshot.told().time_pos, Some(20.0));

        // The read fails before the pump can publish the pass with PlaybackRestart.
        okp_core::jellyfin::stream_read(location, start, 4000, Some(1000));
        okp_core::jellyfin::stream_read(location, start, 5000, None);
        sample(&mut snapshot, 20.0, false, true, 100);
        assert!(snapshot.broke_off());
        assert_eq!(snapshot.place, Some(20.0));
    }

    /// libmpv says that the seek has arrived when the server has refused the first read of it too.
    #[test]
    fn a_jellyfin_seek_that_got_nothing_is_no_place() {
        // What was on its way from the old place can still come after the press.
        for late in [None, Some(3000)] {
            let location = format!("okpjellyfin://pump-got-nothing-{late:?}/Jellyfin.mkv");
            let start = Instant::now();
            let mut snapshot = Snapshot {
                location: Some(location.clone()),
                ..Snapshot::default()
            };
            let sample = |snapshot: &mut Snapshot, seconds, restarted, millis| {
                let playback = PlaybackState {
                    time_pos: Some(seconds),
                    duration: Some(1800.0),
                    ..PlaybackState::default()
                };
                let now = start + Duration::from_millis(millis);
                snapshot.follow_clock(playback, None, Some("no"), true, restarted, now);
            };
            okp_core::jellyfin::stream_read(&location, start, 2000, Some(1000));
            sample(&mut snapshot, 40.0, false, 0);
            assert_eq!(snapshot.place, Some(40.0));
            snapshot.seeks(&["seek", "1500", "absolute+exact"], true, Instant::now());
            snapshot.web.landing.seeks(snapshot.place);
            if let Some(offset) = late {
                okp_core::jellyfin::stream_read(&location, start, offset, Some(1000));
            }
            okp_core::jellyfin::stream_read(&location, start, 900_000, None);
            sample(&mut snapshot, 1500.0, true, 100);
            assert_eq!(snapshot.place, Some(40.0), "{late:?}");
        }
    }

    #[test]
    fn a_web_seek_after_a_connection_loss_keeps_the_decoded_landing_for_retry() {
        let mut snapshot = Snapshot {
            location: Some("http://127.0.0.1/film".to_owned()),
            hold: Hold::Waits,
            ..Snapshot::default()
        };
        let start = Instant::now();
        let sample = |snapshot: &mut Snapshot, seconds, read, restarted, millis| {
            snapshot.follow_clock(
                PlaybackState {
                    time_pos: Some(seconds),
                    duration: Some(900.0),
                    ..PlaybackState::default()
                },
                Some([Some(read), Some(100_000_000)]),
                Some("no"),
                true,
                restarted,
                start + Duration::from_millis(millis),
            );
        };
        sample(&mut snapshot, 30.0, 3_000_000, false, 0);
        snapshot.loses_connection();
        assert!(snapshot.web.lost);
        assert_eq!(snapshot.place, Some(30.0));

        snapshot.seeks(&["seek", "120", "absolute+exact"], true, start);
        assert!(snapshot.web.landing.seeks(snapshot.place));
        sample(&mut snapshot, 120.0, 12_000_000, true, 50);

        // The decoded picture is the last one. The clock never advances after the seek.
        snapshot.ends_web(true, Some(900.0));
        assert_eq!(snapshot.web_end, WebEnd::Lost);
        assert_eq!(snapshot.place, Some(120.0));
    }

    /// The viewer seeks once more before the picture of the seek before is out. That picture says nothing
    /// about the place that libmpv has not begun to look for.
    #[test]
    fn the_landing_of_an_earlier_seek_does_not_confirm_the_next_one() {
        let mut snapshot = Snapshot {
            location: Some("http://127.0.0.1/film".to_owned()),
            hold: Hold::Waits,
            ..Snapshot::default()
        };
        let start = Instant::now();
        let sample = |snapshot: &mut Snapshot, seconds, read, restarted, millis| {
            snapshot.follow_clock(
                PlaybackState {
                    time_pos: Some(seconds),
                    duration: Some(900.0),
                    ..PlaybackState::default()
                },
                Some([Some(read), Some(100_000_000)]),
                Some("no"),
                true,
                restarted,
                start + Duration::from_millis(millis),
            );
        };
        sample(&mut snapshot, 30.0, 3_000_000, false, 0);
        snapshot.loses_connection();
        snapshot.seeks(&["seek", "120", "absolute+exact"], true, start);
        assert!(snapshot.web.landing.seeks(snapshot.place));
        snapshot.seeks(&["seek", "120", "absolute+exact"], true, start);
        sample(&mut snapshot, 120.0, 12_000_000, true, 50);
        assert_eq!(snapshot.place, Some(30.0));

        // And then that one arrives.
        assert!(snapshot.web.landing.seeks(snapshot.place));
        sample(&mut snapshot, 120.0, 12_000_000, true, 100);
        assert_eq!(snapshot.place, Some(120.0));
    }

    #[test]
    fn a_failed_web_seek_keeps_the_previous_confirmed_landing_for_history() {
        let mut snapshot = Snapshot {
            location: Some("http://127.0.0.1/film".to_owned()),
            hold: Hold::Waits,
            ..Snapshot::default()
        };
        let start = Instant::now();
        let sample = |snapshot: &mut Snapshot, seconds, seeking, read, restarted, millis| {
            let playback = PlaybackState {
                time_pos: Some(seconds),
                duration: Some(900.0),
                ..PlaybackState::default()
            };
            snapshot.seeks_now = seeking;
            snapshot.follow_clock(
                playback,
                Some([read, Some(100_000_000)]),
                Some("no"),
                !seeking,
                restarted,
                start + Duration::from_millis(millis),
            );
        };
        sample(&mut snapshot, 0.0, false, Some(100), false, 0);
        snapshot.seeks(&["seek", "57", "absolute+exact"], true, start);
        snapshot.web.landing.seeks(snapshot.place);
        sample(&mut snapshot, 57.5, false, Some(6_000_000), true, 100);
        assert_eq!(snapshot.told().time_pos, Some(57.5));
        assert_eq!(snapshot.place, Some(57.5));

        // There is no second clock tick between the restart and the next seek.
        snapshot.seeks(
            &["seek", "800", "absolute+exact"],
            true,
            start + Duration::from_millis(105),
        );
        snapshot.web.landing.seeks(snapshot.place);
        // A failed seek can restart with a packet left over from the old position
        // after the demuxer has stopped reporting the size.
        let mut lost = snapshot.clone();
        lost.loses_connection();
        lost.follow_clock(
            PlaybackState {
                time_pos: Some(800.0),
                duration: Some(900.0),
                ..PlaybackState::default()
            },
            Some([Some(6_500_000), None]),
            Some("no"),
            true,
            true,
            start + Duration::from_millis(110),
        );
        lost.ends_web(true, Some(900.0));
        assert_eq!(lost.web_end, WebEnd::Lost);
        assert_eq!(lost.place, Some(57.5));

        // Even a restart without a packet from the new place cannot confirm the seek.
        sample(&mut snapshot, 800.0, false, None, true, 110);
        snapshot
            .web
            .held(None, Some(100_000_000), Some(900.0), false);
        snapshot.ends_web(true, Some(900.0));
        assert_eq!(snapshot.web_end, WebEnd::Stopped);
        // Session uses this position for History on a premature end.
        assert_eq!(snapshot.place, Some(57.5));
    }

    #[test]
    fn a_seek_says_where_it_goes() {
        for (command, from, target) in [
            (
                &["seek", "240.5", "absolute+exact"][..],
                Some(60.0),
                Some(240.5),
            ),
            (&["seek", "-5", "relative+exact"], Some(60.0), Some(55.0)),
            (&["seek", "-5", "relative+exact"], Some(2.0), Some(0.0)),
            (&["seek", "5"], Some(60.0), Some(65.0)),
            (&["seek", "5", "relative+exact"], None, None),
            (&["seek", "100", "absolute-percent"], Some(60.0), None),
            (&["sub-seek", "1"], Some(60.0), None),
        ] {
            assert_eq!(seek_target(command, from), target, "{command:?}");
        }
        // Two in a row add up, whether libmpv has begun with the first or not.
        for begun in [false, true] {
            let mut snapshot = Snapshot::default();
            snapshot.playback.time_pos = Some(500.0);
            snapshot.course = Some(500.0);
            for _ in 0..2 {
                snapshot.seeks(&["seek", "60", "relative+exact"], true, Instant::now());
                if begun {
                    snapshot.web.landing.seeks(Some(500.0));
                }
            }
            snapshot.web.landing.seeks(Some(500.0));
            assert_eq!(snapshot.web.landing.target(), Some(620.0), "{begun}");
            // The rule for a broken film of the library hears of the same seeks.
            assert_eq!(snapshot.headed, Some(Heading::To(620.0)), "{begun}");
        }
    }

    /// The film stands at its end, paused, and the viewer goes back.
    #[test]
    fn a_seek_from_an_end_that_a_pause_keeps_is_looked_at_again() {
        let now = Instant::now();
        let let_go = |end| Hold::LetGo {
            since: now,
            end,
            tries: 0,
        };
        let stands = |hold| Snapshot {
            location: Some("http://a/b.mp4".to_owned()),
            place: Some(60.0),
            hold,
            ..Snapshot::default()
        };
        let back = &["seek", "240", "absolute+exact"][..];
        for end in [WebEnd::Whole, WebEnd::Lost, WebEnd::Stopped] {
            let mut snapshot = stands(let_go(end));
            assert!(snapshot.seeks(back, true, now), "{end:?}");
            assert_eq!(snapshot.hold, Hold::Waits, "{end:?}");
            // The old end still shows, and is not the one after the seek. A seek can also be refused.
            assert!(!snapshot.is_to_look(now), "{end:?}");
            assert!(snapshot.is_to_look(now + Duration::from_secs(1)));
            // The clock is told again at once.
            let playback = PlaybackState {
                time_pos: Some(240.0),
                duration: Some(600.0),
                paused: true,
                ..PlaybackState::default()
            };
            snapshot.web.landing.seeks(Some(60.0));
            assert!(snapshot.is_to_look(now), "{end:?}");
            snapshot.follow_clock(playback, None, Some("no"), true, false, now);
            assert_eq!(snapshot.playback.time_pos, Some(240.0), "{end:?}");
        }
        // Something else was loaded, it was stopped, or it plays: nothing to hold again.
        assert!(!stands(let_go(WebEnd::Whole)).seeks(back, false, now));
        let end = WebEnd::Lost;
        for hold in [Hold::Stopped { end }, Hold::Waits, Hold::None] {
            let mut snapshot = stands(hold);
            assert!(!snapshot.seeks(back, true, now));
            assert_eq!(snapshot.hold, hold);
        }
    }

    #[test]
    fn only_the_file_that_was_looked_at_is_stopped_and_as_it_ended() {
        for end in [WebEnd::Whole, WebEnd::Lost, WebEnd::Stopped] {
            for (at_end, last) in [(true, true), (false, true), (true, false)] {
                let mut snapshot = Snapshot {
                    hold: Hold::LetGo {
                        since: Instant::now(),
                        end,
                        tries: 0,
                    },
                    ..Snapshot::default()
                };
                assert!(!snapshot.gives_up(at_end, last), "once more first");
                let stops = snapshot.gives_up(at_end, last);
                assert_eq!(stops, at_end && last, "{at_end} {last}");
                assert_eq!(snapshot.hold == Hold::Stopped { end }, stops);
                assert!(!snapshot.gives_up(true, true), "not twice");
            }
        }
    }

    #[test]
    fn the_time_to_let_go_begins_with_play() {
        let now = Instant::now();
        let mut snapshot = Snapshot {
            hold: Hold::LetGo {
                since: now,
                end: WebEnd::Whole,
                tries: 0,
            },
            ..Snapshot::default()
        };
        for (after, paused, begins) in [(5, true, 5), (9, false, 9), (10, false, 9)] {
            let at = now + Duration::from_secs(after);
            let playback = PlaybackState {
                paused,
                ..PlaybackState::default()
            };
            snapshot.follow_clock(playback, None, Some("yes"), false, false, at);
            let Hold::LetGo { since, .. } = snapshot.hold else {
                panic!("{:?}", snapshot.hold);
            };
            assert_eq!(since, now + Duration::from_secs(begins), "{after}");
        }
    }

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
        snapshot.moves_to(Some(3.0), true, false, at(0));
        snapshot.sought = Some(at(0));
        stream_read(location, at(1), 5000, None);
        snapshot.ends(true, at(10));
        snapshot.ends(false, at(16));
        stream_read(location, Instant::now(), 5000, Some(100));
        for step in 0..10_u64 {
            snapshot.moves_to(
                Some(44.0 + step as f64 * 0.1),
                true,
                false,
                at(100 + step * 100),
            );
        }
        assert!(snapshot.broke_off());
        assert_eq!(snapshot.place, Some(3.0));
        // The viewer seeks again, and that leads on.
        std::thread::sleep(Duration::from_millis(20));
        snapshot.sought = Some(Instant::now());
        std::thread::sleep(Duration::from_millis(5));
        stream_read(location, Instant::now(), 6000, Some(100));
        snapshot.moves_to(Some(20.0), true, false, at(1200));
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
                snapshot.moves_to(
                    Some(at),
                    settled,
                    false,
                    start + Duration::from_millis(millis),
                );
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
            snapshot.moves_to(
                Some(at),
                settled,
                false,
                start + Duration::from_millis(millis),
            );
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
        snapshot.moves_to(Some(40.0), false, false, Instant::now());
        stream_read(location, Instant::now(), 5000, None);
        stream_read(location, Instant::now(), 5000, Some(100));
        let read = Instant::now();
        let mut pass = |position: f64, millis: u64| {
            snapshot.moves_to(
                Some(position),
                true,
                false,
                read + Duration::from_millis(millis),
            );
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
                false,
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
