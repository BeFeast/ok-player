//! Core player state machine and the typed command/event contract that a shell — or
//! a future C-ABI consumer through `okp-ffi` — drives it with. This is the seam the
//! core-extraction epic (#134) calls C10: **commands** are the intents a consumer
//! sends, **events** are the facts an engine (libmpv, behind `okp-mpv`) reports, and
//! [`PlaybackSnapshot`] is the reduced, observable state both sides agree on. Engine-
//! and UI-free — no `okp-mpv` dependency, no I/O.
//!
//! The types are idiomatic Rust but deliberately *C-ABI-shaped*: every variant carries
//! only scalars, a single owned path/string, or a homogeneous list, so the `#[repr(C)]`
//! projection in `okp-ffi` is a mechanical flattening. Discriminant-only enums are
//! `#[repr(i32)]` so a C consumer can cast straight through, the same convention
//! [`crate::aspect_resize::ResizeEdge`] follows.
//!
//! # Flow
//!
//! ```text
//! consumer ──PlayerCommand──▶ PlayerMachine::apply_command ─▶ CommandOutcome ─▶ engine
//!                                     │  (gates + optimistic transition)
//! engine   ──PlayerEvent────▶ PlayerMachine::apply_event    ─▶ PlaybackSnapshot ─▶ consumer
//! ```
//!
//! `apply_command` validates a command against the current lifecycle state, applies the
//! optimistic transition (e.g. flipping paused), and hands back a monotonic
//! `request_id` so the eventual asynchronous [`CommandReply`] can be correlated — the
//! shape `mpv_command_async` reply userdata needs. `apply_event` folds engine facts
//! back into the snapshot.

use crate::playlist::PlaylistItem;

/// The lifecycle state of the player, observable by the consumer. Discriminants are
/// stable for the C ABI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(i32)]
pub enum PlaybackStatus {
    /// No media loaded (the initial state, and the state after [`PlayerCommand::Close`]).
    #[default]
    Idle = 0,
    /// [`PlayerCommand::Open`] issued; awaiting the engine's [`PlayerEvent::Loaded`].
    Opening = 1,
    /// Media loaded and playing.
    Playing = 2,
    /// Media loaded and paused.
    Paused = 3,
    /// Playback reached the end; the media context stays current until the next
    /// `Open`/`Close`.
    Ended = 4,
}

impl PlaybackStatus {
    /// Whether media is loaded and interactive (`Playing` or `Paused`) — the states
    /// in which seeking, track selection, and pause toggling make sense.
    #[must_use]
    pub fn is_active(self) -> bool {
        matches!(self, Self::Playing | Self::Paused)
    }
}

/// Whether a track is an audio or a subtitle stream. Discriminants are stable for the
/// C ABI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(i32)]
pub enum TrackKind {
    Audio = 0,
    Subtitle = 1,
}

/// One track as the engine lists it, stems and other external files included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineTrack {
    pub id: i64,
    pub kind: TrackKind,
    pub selected: bool,
    pub external: bool,
    pub external_filename: Option<String>,
    pub default: bool,
    /// Only what is foreign in the film: by its flag, or by its title.
    pub forced: bool,
    /// By its flag, or by its title.
    pub hearing_impaired: bool,
    /// By its flag: it also tells what is to be seen.
    pub visual_impaired: bool,
    pub title: Option<String>,
    pub lang: Option<String>,
    pub codec: Option<String>,
    pub audio_channels: Option<String>,
}

/// Whether a seek target is absolute (from the start) or relative to the current
/// position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum SeekMode {
    Absolute = 0,
    Relative = 1,
}

/// Why the current media stopped playing. Mirrors libmpv's `MPV_END_FILE_REASON_*`
/// intent at the core level; discriminants are stable for the C ABI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum EndReason {
    /// Reached the natural end of the stream.
    Eof = 0,
    /// Stopped by request (`Close` / a `stop` command).
    Stopped = 1,
    /// The engine is quitting.
    Quit = 2,
    /// Ended because of a playback error.
    Error = 3,
    /// The stream redirected to another source.
    Redirect = 4,
}

/// Parameters for opening a media source. `resume_from` and the initial track ids carry
/// the companion-library launch-with-resume handoff (PRD §13.1).
#[derive(Debug, Clone, PartialEq)]
pub struct OpenRequest {
    /// The media to load (a local path or a stream URL).
    pub source: PlaylistItem,
    /// Seek here once loaded, overriding any remembered position (seconds).
    pub resume_from: Option<f64>,
    /// Audio track id to select on load, if any.
    pub initial_audio: Option<i64>,
    /// Subtitle track id to select on load, if any.
    pub initial_subtitle: Option<i64>,
}

impl OpenRequest {
    /// A bare open with no resume point and no track preselection.
    #[must_use]
    pub fn new(source: PlaylistItem) -> Self {
        Self {
            source,
            resume_from: None,
            initial_audio: None,
            initial_subtitle: None,
        }
    }
}

/// A seek target.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SeekRequest {
    pub mode: SeekMode,
    pub seconds: f64,
}

/// An intent the consumer sends to the player. [`PlayerMachine::apply_command`]
/// validates each against the current state before it should reach the engine.
#[derive(Debug, Clone, PartialEq)]
pub enum PlayerCommand {
    /// Load a media source, replacing any current one.
    Open(OpenRequest),
    /// Stop playback and unload the current media, returning to [`PlaybackStatus::Idle`].
    Close,
    /// Seek within the current media.
    Seek(SeekRequest),
    /// Set the paused flag explicitly (`true` = pause, `false` = resume).
    SetPaused(bool),
    /// Toggle the paused flag. The core resolves the toggle against its own status;
    /// an engine should be told the resolved flag
    /// ([`PlayerMachine::pause_request`]) rather than a relative toggle, so the
    /// engine ends where the core says it is.
    TogglePause,
    /// Select an audio or subtitle track (`None` deselects / turns it off).
    SelectTrack { kind: TrackKind, id: Option<i64> },
    /// Set the subtitle delay, in seconds.
    SetSubtitleDelay(f64),
    /// Set the playback speed multiplier.
    SetSpeed(f64),
    /// Set the output volume, as a percentage.
    SetVolume(f64),
    /// Mute (`true`) or unmute (`false`) the audio output without changing the volume.
    SetMute(bool),
    /// Request a screenshot (optionally with subtitles burned in).
    RequestScreenshot { include_subtitles: bool },
}

/// A single observed playback property changing. Mirrors the properties `okp-mpv`
/// observes; the state machine folds each into the snapshot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PropertyChange {
    /// Current playback position (seconds); `None` when unknown.
    TimePos(Option<f64>),
    /// Media duration (seconds); `None` when unknown.
    Duration(Option<f64>),
    /// The paused flag.
    Paused(bool),
    /// Output volume (percentage); `None` when unknown.
    Volume(Option<f64>),
    /// Playback speed multiplier; `None` when unknown.
    Speed(Option<f64>),
    /// Subtitle delay (seconds).
    SubtitleDelay(f64),
    /// The audio mute flag.
    Mute(bool),
}

/// A media track as reported by the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackInfo {
    pub id: i64,
    pub kind: TrackKind,
    pub selected: bool,
    pub external: bool,
    pub default: bool,
    /// Only what is foreign in the film: by its flag, or by its title.
    pub forced: bool,
    /// By its flag, or by its title.
    pub hearing_impaired: bool,
    /// By its flag: it also tells what is to be seen.
    pub visual_impaired: bool,
    pub title: Option<String>,
    pub lang: Option<String>,
}

/// A chapter marker as reported by the engine.
#[derive(Debug, Clone, PartialEq)]
pub struct ChapterInfo {
    pub index: i64,
    pub time: f64,
    pub title: Option<String>,
}

/// A category for an engine-reported error, stable for the C ABI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum PlayerErrorKind {
    /// The media failed to load.
    LoadFailed = 1,
    /// A command failed at the engine.
    CommandFailed = 2,
    /// An otherwise-uncategorized engine error.
    Engine = 3,
}

/// An error surfaced by the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerError {
    pub kind: PlayerErrorKind,
    pub message: String,
}

/// Whether a previously issued command was carried out by the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandResult {
    /// The command succeeded.
    Ok,
    /// The command failed, with an engine message.
    Failed(String),
}

/// The outcome of a previously issued command, correlated by its request id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandReply {
    /// The id [`PlayerMachine::apply_command`] handed out for the command.
    pub request_id: u64,
    /// Whether the engine carried the command out.
    pub result: CommandResult,
}

/// A fact the engine reports. [`PlayerMachine::apply_event`] folds each into the
/// snapshot.
#[derive(Debug, Clone, PartialEq)]
pub enum PlayerEvent {
    /// The current media finished loading.
    Loaded { duration: Option<f64> },
    /// Playback of the current media ended.
    Ended(EndReason),
    /// An observed property changed.
    Property(PropertyChange),
    /// The track list changed.
    Tracks(Vec<TrackInfo>),
    /// The chapter list changed.
    Chapters(Vec<ChapterInfo>),
    /// The engine reported an error.
    Error(PlayerError),
    /// A reply to a previously issued command.
    Reply(CommandReply),
}

/// Why the state machine refused a command in the current state. Stable for the C ABI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum RejectReason {
    /// The command needs interactive media, but none is active.
    NoActiveMedia = 1,
    /// The value the command carries is not finite (NaN or infinity).
    NotFinite = 2,
}

/// The result of feeding a command to [`PlayerMachine::apply_command`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum CommandOutcome {
    /// The command is valid; forward it to the engine and use `request_id` to correlate
    /// the eventual [`PlayerEvent::Reply`].
    Accepted { request_id: u64 },
    /// The command is valid but has no effect in the current state; do not forward it.
    NoOp,
    /// The command is not valid in the current state; do not forward it.
    Rejected(RejectReason),
}

/// The reduced, observable player state. The consumer renders from this; the engine
/// reconciles it through [`PlayerEvent`]s.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PlaybackSnapshot {
    pub status: PlaybackStatus,
    /// The current media source; `None` when [`PlaybackStatus::Idle`].
    pub source: Option<PlaylistItem>,
    pub time_pos: Option<f64>,
    pub duration: Option<f64>,
    pub volume: Option<f64>,
    /// Whether audio output is muted. Engine-global like volume.
    pub mute: bool,
    pub speed: Option<f64>,
    pub subtitle_delay: f64,
    pub tracks: Vec<TrackInfo>,
    pub chapters: Vec<ChapterInfo>,
    /// Why playback ended; set while `status == Ended`.
    pub end_reason: Option<EndReason>,
    /// The most recent engine error, if any.
    pub last_error: Option<PlayerError>,
}

/// The core player state machine. It gates commands against the current lifecycle
/// state, hands out a request id per accepted command (for asynchronous reply
/// correlation), and folds engine events back into an observable [`PlaybackSnapshot`].
///
/// It holds no engine handle and performs no I/O: a consumer pairs it with an engine
/// adapter (`okp-mpv`) that turns [`CommandOutcome::Accepted`] into real libmpv calls
/// and libmpv wake-ups back into [`PlayerEvent`]s.
#[derive(Debug, Clone, Default)]
pub struct PlayerMachine {
    snapshot: PlaybackSnapshot,
    next_request_id: u64,
    /// The newest pause/resume command the engine has not settled yet.
    pause_request: Option<PauseRequest>,
    opening_paused: Option<bool>,
}

/// A pause or resume the core asked the engine for, still in flight: the engine
/// has neither replied to it nor reported the paused flag it asked for.
///
/// Until then a paused report that contradicts it is stale. Consider a quick
/// pause then resume: the engine may report `paused` for the first command after
/// the core already shows the second one's `Playing`. Folding that report in
/// would show `Paused` until the second report arrives, and a toggle in that
/// window would decide from the wrong state (#1300). Only the newest request is
/// kept; it supersedes older ones, whose replies are then ignored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PauseRequest {
    /// The id [`PlayerMachine::apply_command`] handed out for the command.
    pub request_id: u64,
    /// The paused flag the command asked for.
    pub paused: bool,
}

impl PlayerMachine {
    /// A fresh machine in [`PlaybackStatus::Idle`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The current observable state.
    #[must_use]
    pub fn snapshot(&self) -> &PlaybackSnapshot {
        &self.snapshot
    }

    /// The current lifecycle status.
    #[must_use]
    pub fn status(&self) -> PlaybackStatus {
        self.snapshot.status
    }

    /// The newest pause/resume command still in flight, if any. While one is,
    /// [`PropertyChange::Paused`] reports that contradict it are ignored; once it
    /// settles, the engine's paused report is authoritative again.
    #[must_use]
    pub fn pause_request(&self) -> Option<PauseRequest> {
        self.pause_request
    }

    /// The last explicit Pause or Play accepted during the current opening.
    pub fn opening_paused(&self) -> Option<bool> {
        self.opening_paused
    }

    /// Validate `command` against the current state, apply the optimistic lifecycle
    /// transition, and report whether it should be forwarded to the engine. Only an
    /// [`CommandOutcome::Accepted`] consumes a request id.
    pub fn apply_command(&mut self, command: &PlayerCommand) -> CommandOutcome {
        match command {
            PlayerCommand::Open(request) => {
                // A resume point, if given, must be finite before it becomes the seek
                // target: reject NaN/infinity here rather than record it in the snapshot.
                if request
                    .resume_from
                    .is_some_and(|resume| !resume.is_finite())
                {
                    return CommandOutcome::Rejected(RejectReason::NotFinite);
                }
                // Volume, mute and speed are engine-global and persist across loads;
                // keep them.
                let volume = self.snapshot.volume;
                let mute = self.snapshot.mute;
                let speed = self.snapshot.speed;
                self.pause_request = None;
                self.opening_paused = None;
                self.snapshot = PlaybackSnapshot {
                    status: PlaybackStatus::Opening,
                    source: Some(request.source.clone()),
                    time_pos: request.resume_from,
                    volume,
                    mute,
                    speed,
                    ..PlaybackSnapshot::default()
                };
                self.accept()
            }
            PlayerCommand::Close => {
                if self.snapshot.status == PlaybackStatus::Idle {
                    return CommandOutcome::NoOp;
                }
                let volume = self.snapshot.volume;
                let mute = self.snapshot.mute;
                let speed = self.snapshot.speed;
                self.pause_request = None;
                self.opening_paused = None;
                self.snapshot = PlaybackSnapshot {
                    volume,
                    mute,
                    speed,
                    ..PlaybackSnapshot::default()
                };
                self.accept()
            }
            PlayerCommand::Seek(request) => self.gate_active_finite(request.seconds),
            PlayerCommand::SetPaused(paused) => self.set_paused(*paused),
            PlayerCommand::TogglePause => match self.snapshot.status {
                PlaybackStatus::Playing => self.set_paused(true),
                PlaybackStatus::Paused => self.set_paused(false),
                _ => CommandOutcome::Rejected(RejectReason::NoActiveMedia),
            },
            PlayerCommand::SelectTrack { .. } | PlayerCommand::RequestScreenshot { .. } => {
                if self.snapshot.status.is_active() {
                    self.accept()
                } else {
                    CommandOutcome::Rejected(RejectReason::NoActiveMedia)
                }
            }
            PlayerCommand::SetSubtitleDelay(seconds) => self.gate_active_finite(*seconds),
            // Speed and volume are engine-global: settable before a media load, and
            // they persist across loads. Only the value must be finite.
            PlayerCommand::SetSpeed(value) | PlayerCommand::SetVolume(value) => {
                if value.is_finite() {
                    self.accept()
                } else {
                    CommandOutcome::Rejected(RejectReason::NotFinite)
                }
            }
            // Mute is engine-global like volume. The transition is applied here at
            // once; the engine's own report (a mute it started with, or this
            // change landing) arrives as `PropertyChange::Mute`.
            PlayerCommand::SetMute(muted) => {
                self.snapshot.mute = *muted;
                self.accept()
            }
        }
    }

    /// Fold an engine event into the observable snapshot.
    pub fn apply_event(&mut self, event: PlayerEvent) {
        match event {
            PlayerEvent::Loaded { duration } => {
                self.opening_paused = None;
                // A load completes an `Opening` transition (or replaces current media);
                // a stray load with nothing in flight is ignored.
                if self.snapshot.status != PlaybackStatus::Idle {
                    self.snapshot.status = PlaybackStatus::Playing;
                    self.snapshot.end_reason = None;
                    if duration.is_some() {
                        self.snapshot.duration = duration;
                    }
                }
            }
            PlayerEvent::Ended(reason) => {
                if self.snapshot.status != PlaybackStatus::Idle {
                    // Nothing is left to pause; a late reply changes nothing.
                    self.pause_request = None;
                    self.opening_paused = None;
                    self.snapshot.status = PlaybackStatus::Ended;
                    self.snapshot.end_reason = Some(reason);
                }
            }
            PlayerEvent::Property(change) => self.apply_property(change),
            PlayerEvent::Tracks(tracks) => self.snapshot.tracks = tracks,
            PlayerEvent::Chapters(chapters) => self.snapshot.chapters = chapters,
            PlayerEvent::Error(error) => self.snapshot.last_error = Some(error),
            PlayerEvent::Reply(reply) => {
                // The engine has carried out (or refused) the newest pause request:
                // its next paused report describes the result, so trust it again.
                if self
                    .pause_request
                    .is_some_and(|request| request.request_id == reply.request_id)
                {
                    self.pause_request = None;
                }
                if let CommandResult::Failed(message) = reply.result {
                    self.snapshot.last_error = Some(PlayerError {
                        kind: PlayerErrorKind::CommandFailed,
                        message,
                    });
                }
            }
        }
    }

    fn apply_property(&mut self, change: PropertyChange) {
        match change {
            PropertyChange::TimePos(value) => self.snapshot.time_pos = value,
            PropertyChange::Duration(value) => self.snapshot.duration = value,
            PropertyChange::Paused(paused) => {
                // A report that contradicts the newest in-flight request is stale:
                // the engine has not caught up with it yet. A matching report
                // confirms the request, so later reports (EOF, media keys, the
                // engine pausing on its own) apply at once again.
                if let Some(request) = self.pause_request {
                    if request.paused != paused {
                        return;
                    }
                    self.pause_request = None;
                }
                // Reconcile the lifecycle only while media is interactive; ignore stray
                // pause echoes while Idle/Opening/Ended.
                if self.snapshot.status.is_active() {
                    self.snapshot.status = if paused {
                        PlaybackStatus::Paused
                    } else {
                        PlaybackStatus::Playing
                    };
                }
            }
            PropertyChange::Volume(value) => self.snapshot.volume = value,
            PropertyChange::Speed(value) => self.snapshot.speed = value,
            PropertyChange::SubtitleDelay(value) => self.snapshot.subtitle_delay = value,
            PropertyChange::Mute(muted) => self.snapshot.mute = muted,
        }
    }

    /// Accept a command that requires interactive media and a finite value.
    fn gate_active_finite(&mut self, value: f64) -> CommandOutcome {
        if !value.is_finite() {
            CommandOutcome::Rejected(RejectReason::NotFinite)
        } else if self.snapshot.status.is_active() {
            self.accept()
        } else {
            CommandOutcome::Rejected(RejectReason::NoActiveMedia)
        }
    }

    fn set_paused(&mut self, paused: bool) -> CommandOutcome {
        if self.snapshot.status.is_active() {
            self.snapshot.status = if paused {
                PlaybackStatus::Paused
            } else {
                PlaybackStatus::Playing
            };
        } else if self.snapshot.status == PlaybackStatus::Opening
            && (paused || self.opening_paused.is_some())
        {
            self.opening_paused = Some(paused);
        } else {
            return CommandOutcome::Rejected(RejectReason::NoActiveMedia);
        }
        // An explicit Pause can reach the engine during a load. The media is
        // still opening until the engine reports it loaded.
        let outcome = self.accept();
        if let CommandOutcome::Accepted { request_id } = outcome {
            self.pause_request = Some(PauseRequest { request_id, paused });
        }
        outcome
    }

    fn accept(&mut self) -> CommandOutcome {
        self.next_request_id += 1;
        CommandOutcome::Accepted {
            request_id: self.next_request_id,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn local(path: &str) -> PlaylistItem {
        PlaylistItem::Local(PathBuf::from(path))
    }

    fn request_id(outcome: CommandOutcome) -> u64 {
        match outcome {
            CommandOutcome::Accepted { request_id } => request_id,
            other => panic!("expected Accepted, got {other:?}"),
        }
    }

    /// Open a machine straight to `Playing` with a loaded local file.
    fn playing() -> PlayerMachine {
        let mut machine = PlayerMachine::new();
        let _ = machine.apply_command(&PlayerCommand::Open(OpenRequest::new(local(
            "/media/a.mkv",
        ))));
        machine.apply_event(PlayerEvent::Loaded {
            duration: Some(120.0),
        });
        assert_eq!(machine.status(), PlaybackStatus::Playing);
        machine
    }

    #[test]
    fn new_machine_starts_idle_and_empty() {
        let machine = PlayerMachine::new();
        assert_eq!(machine.status(), PlaybackStatus::Idle);
        assert_eq!(machine.snapshot(), &PlaybackSnapshot::default());
    }

    #[test]
    fn open_transitions_to_opening_and_records_resume_point() {
        let mut machine = PlayerMachine::new();
        let outcome = machine.apply_command(&PlayerCommand::Open(OpenRequest {
            source: local("/media/a.mkv"),
            resume_from: Some(42.5),
            initial_audio: Some(2),
            initial_subtitle: None,
        }));

        assert_eq!(request_id(outcome), 1);
        assert_eq!(machine.status(), PlaybackStatus::Opening);
        assert_eq!(machine.snapshot().source, Some(local("/media/a.mkv")));
        assert_eq!(machine.snapshot().time_pos, Some(42.5));
    }

    #[test]
    fn open_rejects_a_non_finite_resume_point() {
        for resume in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut machine = PlayerMachine::new();
            assert_eq!(
                machine.apply_command(&PlayerCommand::Open(OpenRequest {
                    source: local("/media/a.mkv"),
                    resume_from: Some(resume),
                    initial_audio: None,
                    initial_subtitle: None,
                })),
                CommandOutcome::Rejected(RejectReason::NotFinite)
            );
            // A rejected open records nothing and burns no request id: the machine is
            // untouched, exactly as it was fresh.
            assert_eq!(machine.snapshot(), &PlaybackSnapshot::default());

            // The very next accepted command still takes request id 1.
            assert_eq!(
                request_id(
                    machine.apply_command(&PlayerCommand::Open(OpenRequest::new(local(
                        "/media/a.mkv",
                    ))))
                ),
                1
            );
        }
    }

    #[test]
    fn loaded_event_starts_playing_and_sets_duration() {
        let mut machine = PlayerMachine::new();
        let _ = machine.apply_command(&PlayerCommand::Open(OpenRequest::new(local(
            "/media/a.mkv",
        ))));
        assert_eq!(machine.snapshot().time_pos, None);

        machine.apply_event(PlayerEvent::Loaded {
            duration: Some(90.0),
        });
        assert_eq!(machine.status(), PlaybackStatus::Playing);
        assert_eq!(machine.snapshot().duration, Some(90.0));
    }

    #[test]
    fn stray_loaded_while_idle_is_ignored() {
        let mut machine = PlayerMachine::new();
        machine.apply_event(PlayerEvent::Loaded {
            duration: Some(10.0),
        });
        assert_eq!(machine.status(), PlaybackStatus::Idle);
        assert_eq!(machine.snapshot().duration, None);
    }

    #[test]
    fn pause_toggles_between_playing_and_paused() {
        let mut machine = playing();

        assert!(matches!(
            machine.apply_command(&PlayerCommand::SetPaused(true)),
            CommandOutcome::Accepted { .. }
        ));
        assert_eq!(machine.status(), PlaybackStatus::Paused);

        assert!(matches!(
            machine.apply_command(&PlayerCommand::TogglePause),
            CommandOutcome::Accepted { .. }
        ));
        assert_eq!(machine.status(), PlaybackStatus::Playing);

        assert!(matches!(
            machine.apply_command(&PlayerCommand::TogglePause),
            CommandOutcome::Accepted { .. }
        ));
        assert_eq!(machine.status(), PlaybackStatus::Paused);
    }

    fn reply(request_id: u64) -> PlayerEvent {
        PlayerEvent::Reply(CommandReply {
            request_id,
            result: CommandResult::Ok,
        })
    }

    fn paused_report(paused: bool) -> PlayerEvent {
        PlayerEvent::Property(PropertyChange::Paused(paused))
    }

    /// #1300: pause then resume before the engine reports the first one. The
    /// late `paused` report from the pause must not flip the status back.
    #[test]
    fn a_late_paused_report_from_an_earlier_toggle_does_not_revert_the_status() {
        let mut machine = playing();
        let pause = request_id(machine.apply_command(&PlayerCommand::TogglePause));
        assert_eq!(machine.status(), PlaybackStatus::Paused);
        let resume = request_id(machine.apply_command(&PlayerCommand::TogglePause));
        assert_eq!(machine.status(), PlaybackStatus::Playing);
        assert_eq!(
            machine.pause_request(),
            Some(PauseRequest {
                request_id: resume,
                paused: false,
            })
        );

        // The engine reports the first toggle's result, then replies to it.
        machine.apply_event(paused_report(true));
        assert_eq!(machine.status(), PlaybackStatus::Playing);
        machine.apply_event(reply(pause));
        assert_eq!(machine.status(), PlaybackStatus::Playing);
        machine.apply_event(paused_report(true));
        assert_eq!(machine.status(), PlaybackStatus::Playing);

        // The second toggle lands: confirmed, nothing in flight any more.
        machine.apply_event(paused_report(false));
        assert_eq!(machine.status(), PlaybackStatus::Playing);
        assert_eq!(machine.pause_request(), None);
        machine.apply_event(reply(resume));
        assert_eq!(machine.status(), PlaybackStatus::Playing);

        // An engine-initiated pause afterwards applies at once.
        machine.apply_event(paused_report(true));
        assert_eq!(machine.status(), PlaybackStatus::Paused);
    }

    #[test]
    fn a_toggle_inside_the_stale_window_decides_from_the_requested_state() {
        let mut machine = playing();
        let _ = machine.apply_command(&PlayerCommand::TogglePause);
        let _ = machine.apply_command(&PlayerCommand::TogglePause);
        machine.apply_event(paused_report(true));

        // The core still shows Playing, so a third toggle pauses.
        let third = request_id(machine.apply_command(&PlayerCommand::TogglePause));
        assert_eq!(machine.status(), PlaybackStatus::Paused);
        assert_eq!(
            machine.pause_request(),
            Some(PauseRequest {
                request_id: third,
                paused: true,
            })
        );
        // The second toggle's `playing` report is now the stale one.
        machine.apply_event(paused_report(false));
        assert_eq!(machine.status(), PlaybackStatus::Paused);
        machine.apply_event(paused_report(true));
        assert_eq!(machine.status(), PlaybackStatus::Paused);
        assert_eq!(machine.pause_request(), None);
    }

    #[test]
    fn engine_pause_and_resume_apply_at_once_with_nothing_in_flight() {
        let mut machine = playing();
        assert_eq!(machine.pause_request(), None);
        machine.apply_event(paused_report(true));
        assert_eq!(machine.status(), PlaybackStatus::Paused);
        machine.apply_event(paused_report(false));
        assert_eq!(machine.status(), PlaybackStatus::Playing);
    }

    #[test]
    fn the_reply_settles_a_request_the_engine_never_echoes() {
        // Pausing while already paused changes nothing in the engine, so no
        // paused report follows; the reply alone must settle the request.
        let mut machine = playing();
        let _ = machine.apply_command(&PlayerCommand::SetPaused(true));
        machine.apply_event(paused_report(true));
        let again = request_id(machine.apply_command(&PlayerCommand::SetPaused(true)));
        assert!(machine.pause_request().is_some());
        machine.apply_event(reply(again));
        assert_eq!(machine.pause_request(), None);

        // A media key resuming in the engine then applies at once.
        machine.apply_event(paused_report(false));
        assert_eq!(machine.status(), PlaybackStatus::Playing);
    }

    #[test]
    fn an_engine_pause_after_the_reply_applies_even_without_a_matching_report() {
        // The engine resumed, then paused on its own before the pump read the flag:
        // only the reply and a `paused` report arrive. The report is the truth.
        let mut machine = playing();
        let _ = machine.apply_command(&PlayerCommand::SetPaused(true));
        let resume = request_id(machine.apply_command(&PlayerCommand::TogglePause));
        assert_eq!(machine.status(), PlaybackStatus::Playing);
        machine.apply_event(reply(resume));
        machine.apply_event(paused_report(true));
        assert_eq!(machine.status(), PlaybackStatus::Paused);
    }

    #[test]
    fn only_the_newest_request_settles_and_a_failed_reply_releases_it() {
        let mut machine = playing();
        let first = request_id(machine.apply_command(&PlayerCommand::TogglePause));
        let second = request_id(machine.apply_command(&PlayerCommand::TogglePause));

        // The superseded request's reply leaves the newest one in flight.
        machine.apply_event(reply(first));
        assert_eq!(
            machine.pause_request().map(|request| request.request_id),
            Some(second)
        );

        machine.apply_event(PlayerEvent::Reply(CommandReply {
            request_id: second,
            result: CommandResult::Failed("refused".to_owned()),
        }));
        assert_eq!(machine.pause_request(), None);
        assert_eq!(
            machine.snapshot().last_error.as_ref().map(|e| e.kind),
            Some(PlayerErrorKind::CommandFailed)
        );
        // The engine's report is authoritative again.
        machine.apply_event(paused_report(true));
        assert_eq!(machine.status(), PlaybackStatus::Paused);
    }

    #[test]
    fn end_of_file_and_a_new_open_drop_the_request_in_flight() {
        let mut machine = playing();
        let _ = machine.apply_command(&PlayerCommand::TogglePause);
        machine.apply_event(PlayerEvent::Ended(EndReason::Eof));
        assert_eq!(machine.status(), PlaybackStatus::Ended);
        assert_eq!(machine.pause_request(), None);

        let mut machine = playing();
        let _ = machine.apply_command(&PlayerCommand::TogglePause);
        let _ = machine.apply_command(&PlayerCommand::Open(OpenRequest::new(local(
            "/media/b.mkv",
        ))));
        assert_eq!(machine.pause_request(), None);
        machine.apply_event(PlayerEvent::Loaded { duration: None });
        // The engine kept the pause across the load and reports it: it applies.
        machine.apply_event(paused_report(true));
        assert_eq!(machine.status(), PlaybackStatus::Paused);
    }

    #[test]
    fn pause_and_toggle_require_active_media() {
        let mut machine = PlayerMachine::new();
        assert_eq!(
            machine.apply_command(&PlayerCommand::SetPaused(true)),
            CommandOutcome::Rejected(RejectReason::NoActiveMedia)
        );
        assert_eq!(
            machine.apply_command(&PlayerCommand::TogglePause),
            CommandOutcome::Rejected(RejectReason::NoActiveMedia)
        );
        // Still Idle: a rejected command changed nothing.
        assert_eq!(machine.status(), PlaybackStatus::Idle);
    }

    #[test]
    fn seek_requires_active_media_and_a_finite_target() {
        let mut idle = PlayerMachine::new();
        assert_eq!(
            idle.apply_command(&PlayerCommand::Seek(SeekRequest {
                mode: SeekMode::Absolute,
                seconds: 10.0,
            })),
            CommandOutcome::Rejected(RejectReason::NoActiveMedia)
        );
        // The finiteness guard fires before the state guard.
        assert_eq!(
            idle.apply_command(&PlayerCommand::Seek(SeekRequest {
                mode: SeekMode::Relative,
                seconds: f64::NAN,
            })),
            CommandOutcome::Rejected(RejectReason::NotFinite)
        );

        let mut machine = playing();
        assert!(matches!(
            machine.apply_command(&PlayerCommand::Seek(SeekRequest {
                mode: SeekMode::Absolute,
                seconds: 30.0,
            })),
            CommandOutcome::Accepted { .. }
        ));
        assert_eq!(
            machine.apply_command(&PlayerCommand::Seek(SeekRequest {
                mode: SeekMode::Relative,
                seconds: f64::INFINITY,
            })),
            CommandOutcome::Rejected(RejectReason::NotFinite)
        );
    }

    #[test]
    fn track_select_and_screenshot_require_active_media() {
        let mut idle = PlayerMachine::new();
        assert_eq!(
            idle.apply_command(&PlayerCommand::SelectTrack {
                kind: TrackKind::Subtitle,
                id: Some(3),
            }),
            CommandOutcome::Rejected(RejectReason::NoActiveMedia)
        );
        assert_eq!(
            idle.apply_command(&PlayerCommand::RequestScreenshot {
                include_subtitles: true,
            }),
            CommandOutcome::Rejected(RejectReason::NoActiveMedia)
        );

        let mut machine = playing();
        assert!(matches!(
            machine.apply_command(&PlayerCommand::SelectTrack {
                kind: TrackKind::Audio,
                id: None,
            }),
            CommandOutcome::Accepted { .. }
        ));
        assert!(matches!(
            machine.apply_command(&PlayerCommand::RequestScreenshot {
                include_subtitles: false,
            }),
            CommandOutcome::Accepted { .. }
        ));
    }

    #[test]
    fn subtitle_delay_needs_active_media_and_finite_value() {
        let mut idle = PlayerMachine::new();
        assert_eq!(
            idle.apply_command(&PlayerCommand::SetSubtitleDelay(1.5)),
            CommandOutcome::Rejected(RejectReason::NoActiveMedia)
        );

        let mut machine = playing();
        assert!(matches!(
            machine.apply_command(&PlayerCommand::SetSubtitleDelay(-0.75)),
            CommandOutcome::Accepted { .. }
        ));
        assert_eq!(
            machine.apply_command(&PlayerCommand::SetSubtitleDelay(f64::NAN)),
            CommandOutcome::Rejected(RejectReason::NotFinite)
        );
    }

    #[test]
    fn speed_and_volume_are_settable_without_media() {
        let mut machine = PlayerMachine::new();
        assert!(matches!(
            machine.apply_command(&PlayerCommand::SetVolume(80.0)),
            CommandOutcome::Accepted { .. }
        ));
        assert!(matches!(
            machine.apply_command(&PlayerCommand::SetSpeed(1.25)),
            CommandOutcome::Accepted { .. }
        ));
        assert_eq!(
            machine.apply_command(&PlayerCommand::SetVolume(f64::INFINITY)),
            CommandOutcome::Rejected(RejectReason::NotFinite)
        );
        // No media loaded, so setting them optimistically changed no status.
        assert_eq!(machine.status(), PlaybackStatus::Idle);
    }

    #[test]
    fn close_is_a_noop_while_idle_and_unloads_otherwise() {
        let mut machine = PlayerMachine::new();
        assert_eq!(
            machine.apply_command(&PlayerCommand::Close),
            CommandOutcome::NoOp
        );

        let mut machine = playing();
        machine.apply_event(PlayerEvent::Property(PropertyChange::Volume(Some(64.0))));
        machine.apply_event(PlayerEvent::Property(PropertyChange::Speed(Some(1.5))));
        assert!(matches!(
            machine.apply_command(&PlayerCommand::Close),
            CommandOutcome::Accepted { .. }
        ));
        assert_eq!(machine.status(), PlaybackStatus::Idle);
        assert_eq!(machine.snapshot().source, None);
        // Volume and speed are engine-global and survive the unload.
        assert_eq!(machine.snapshot().volume, Some(64.0));
        assert_eq!(machine.snapshot().speed, Some(1.5));
    }

    #[test]
    fn property_changes_fold_into_the_snapshot() {
        let mut machine = playing();
        machine.apply_event(PlayerEvent::Property(PropertyChange::TimePos(Some(12.0))));
        machine.apply_event(PlayerEvent::Property(PropertyChange::Duration(Some(200.0))));
        machine.apply_event(PlayerEvent::Property(PropertyChange::Volume(Some(55.0))));
        machine.apply_event(PlayerEvent::Property(PropertyChange::Speed(Some(2.0))));
        machine.apply_event(PlayerEvent::Property(PropertyChange::SubtitleDelay(0.5)));

        let snapshot = machine.snapshot();
        assert_eq!(snapshot.time_pos, Some(12.0));
        assert_eq!(snapshot.duration, Some(200.0));
        assert_eq!(snapshot.volume, Some(55.0));
        assert_eq!(snapshot.speed, Some(2.0));
        assert_eq!(snapshot.subtitle_delay, 0.5);
    }

    #[test]
    fn paused_property_reconciles_status_only_while_active() {
        let mut machine = playing();
        machine.apply_event(PlayerEvent::Property(PropertyChange::Paused(true)));
        assert_eq!(machine.status(), PlaybackStatus::Paused);
        machine.apply_event(PlayerEvent::Property(PropertyChange::Paused(false)));
        assert_eq!(machine.status(), PlaybackStatus::Playing);

        // A stray pause echo while Idle must not manufacture a lifecycle transition.
        let mut idle = PlayerMachine::new();
        idle.apply_event(PlayerEvent::Property(PropertyChange::Paused(true)));
        assert_eq!(idle.status(), PlaybackStatus::Idle);
    }

    #[test]
    fn end_event_records_reason_and_reload_clears_it() {
        let mut machine = playing();
        machine.apply_event(PlayerEvent::Ended(EndReason::Eof));
        assert_eq!(machine.status(), PlaybackStatus::Ended);
        assert_eq!(machine.snapshot().end_reason, Some(EndReason::Eof));

        let _ = machine.apply_command(&PlayerCommand::Open(OpenRequest::new(local(
            "/media/b.mkv",
        ))));
        machine.apply_event(PlayerEvent::Loaded { duration: None });
        assert_eq!(machine.status(), PlaybackStatus::Playing);
        assert_eq!(machine.snapshot().end_reason, None);
    }

    #[test]
    fn failed_open_ends_from_opening() {
        let mut machine = PlayerMachine::new();
        let _ = machine.apply_command(&PlayerCommand::Open(OpenRequest::new(local(
            "/media/gone.mkv",
        ))));
        machine.apply_event(PlayerEvent::Ended(EndReason::Error));
        assert_eq!(machine.status(), PlaybackStatus::Ended);
        assert_eq!(machine.snapshot().end_reason, Some(EndReason::Error));
    }

    /// The engine's lists, each with the one entry `n`.
    fn report_track_and_chapter(machine: &mut PlayerMachine, n: u8) {
        machine.apply_event(PlayerEvent::Tracks(vec![TrackInfo {
            id: n.into(),
            kind: TrackKind::Audio,
            selected: true,
            external: false,
            default: true,
            forced: false,
            hearing_impaired: false,
            visual_impaired: false,
            title: Some("English".to_owned()),
            lang: Some("eng".to_owned()),
        }]));
        machine.apply_event(PlayerEvent::Chapters(vec![ChapterInfo {
            index: n.into(),
            time: 0.0,
            title: Some("Intro".to_owned()),
        }]));
    }

    #[test]
    fn tracks_and_chapters_events_replace_the_lists() {
        let mut machine = playing();
        report_track_and_chapter(&mut machine, 1);
        report_track_and_chapter(&mut machine, 2);

        let snapshot = machine.snapshot();
        assert_eq!(
            snapshot.tracks.iter().map(|t| t.id).collect::<Vec<_>>(),
            [2]
        );
        let chapters: Vec<_> = snapshot.chapters.iter().map(|c| c.index).collect();
        assert_eq!(chapters, [2]);
    }

    #[test]
    fn error_event_and_failed_reply_record_last_error() {
        let mut machine = playing();
        machine.apply_event(PlayerEvent::Error(PlayerError {
            kind: PlayerErrorKind::LoadFailed,
            message: "no such file".to_owned(),
        }));
        assert_eq!(
            machine.snapshot().last_error,
            Some(PlayerError {
                kind: PlayerErrorKind::LoadFailed,
                message: "no such file".to_owned(),
            })
        );

        machine.apply_event(PlayerEvent::Reply(CommandReply {
            request_id: 7,
            result: CommandResult::Failed("busy".to_owned()),
        }));
        assert_eq!(
            machine.snapshot().last_error,
            Some(PlayerError {
                kind: PlayerErrorKind::CommandFailed,
                message: "busy".to_owned(),
            })
        );
    }

    #[test]
    fn ok_reply_does_not_touch_last_error() {
        let mut machine = playing();
        let ok = PlayerEvent::Reply(CommandReply {
            request_id: 1,
            result: CommandResult::Ok,
        });
        machine.apply_event(ok.clone());
        assert_eq!(machine.snapshot().last_error, None);

        let error = PlayerError {
            kind: PlayerErrorKind::LoadFailed,
            message: "no such file".to_owned(),
        };
        machine.apply_event(PlayerEvent::Error(error.clone()));
        machine.apply_event(ok);
        assert_eq!(machine.snapshot().last_error, Some(error));
    }

    #[test]
    fn request_ids_are_monotonic_and_only_accepted_commands_consume_them() {
        let mut machine = PlayerMachine::new();
        // Open consumes id 1, the pause below consumes id 2.
        let open = request_id(machine.apply_command(&PlayerCommand::Open(OpenRequest::new(
            local("/media/a.mkv"),
        ))));
        machine.apply_event(PlayerEvent::Loaded {
            duration: Some(10.0),
        });
        let pause = request_id(machine.apply_command(&PlayerCommand::SetPaused(true)));

        // A rejected command (seek needs a finite target) must not burn an id...
        assert_eq!(
            machine.apply_command(&PlayerCommand::Seek(SeekRequest {
                mode: SeekMode::Absolute,
                seconds: f64::NAN,
            })),
            CommandOutcome::Rejected(RejectReason::NotFinite)
        );
        // ...and neither must a no-op (Close after the unload below).
        let _ = machine.apply_command(&PlayerCommand::Close); // consumes id 3, unloads
        assert_eq!(
            machine.apply_command(&PlayerCommand::Close),
            CommandOutcome::NoOp
        );

        // The next accepted command is id 4: the rejected and no-op commands consumed
        // none, and ids never repeat or go backwards.
        let reopen = request_id(machine.apply_command(&PlayerCommand::Open(OpenRequest::new(
            local("/media/b.mkv"),
        ))));

        assert_eq!(open, 1);
        assert_eq!(pause, 2);
        assert_eq!(reopen, 4);
    }

    #[test]
    fn open_preserves_engine_global_volume_and_speed() {
        let mut machine = PlayerMachine::new();
        let _ = machine.apply_command(&PlayerCommand::SetVolume(70.0));
        machine.apply_event(PlayerEvent::Property(PropertyChange::Volume(Some(70.0))));
        machine.apply_event(PlayerEvent::Property(PropertyChange::Speed(Some(1.5))));

        let _ = machine.apply_command(&PlayerCommand::Open(OpenRequest::new(local(
            "/media/a.mkv",
        ))));
        assert_eq!(machine.snapshot().volume, Some(70.0));
        assert_eq!(machine.snapshot().speed, Some(1.5));

        // The next open clears what belonged to the file before it.
        machine.apply_event(PlayerEvent::Loaded { duration: None });
        machine.apply_event(PlayerEvent::Property(PropertyChange::SubtitleDelay(0.5)));
        report_track_and_chapter(&mut machine, 1);
        let _ = machine.apply_command(&PlayerCommand::Open(OpenRequest::new(local(
            "/media/b.mkv",
        ))));
        assert_eq!(machine.snapshot().subtitle_delay, 0.0);
        assert!(machine.snapshot().tracks.is_empty());
        assert!(machine.snapshot().chapters.is_empty());
    }

    #[test]
    fn mute_is_settable_without_media_and_survives_open_and_close() {
        let mut machine = PlayerMachine::new();
        assert!(matches!(
            machine.apply_command(&PlayerCommand::SetMute(true)),
            CommandOutcome::Accepted { .. }
        ));
        assert!(machine.snapshot().mute);
        assert_eq!(machine.status(), PlaybackStatus::Idle);

        let _ = machine.apply_command(&PlayerCommand::Open(OpenRequest::new(local(
            "/media/a.mkv",
        ))));
        assert!(machine.snapshot().mute, "open keeps the engine-global mute");
        machine.apply_event(PlayerEvent::Loaded {
            duration: Some(10.0),
        });
        let _ = machine.apply_command(&PlayerCommand::Close);
        assert!(
            machine.snapshot().mute,
            "close keeps the engine-global mute"
        );

        machine.apply_event(PlayerEvent::Property(PropertyChange::Mute(false)));
        assert!(!machine.snapshot().mute);
    }
}
