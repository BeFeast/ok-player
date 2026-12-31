//! Transient subtitle playback. Only a user selection goes through history.
//! The engine renders its own track, including embedded and image subtitles.

use std::time::Duration;

use okp_core::subtitle_search::{
    SubtitleSearchTrack, dialogue_replay, select_subtitle_search_source,
};

use super::{
    Command, DispatchResult, Engine, Event, Instant, MediaSource, SeekMode, SeekPrecision, Session,
    SessionSnapshot, State, Status, SubtitleAction, SubtitleActionResult, SubtitleSearchSource,
    TrackKind, lock, subtitles,
};

#[derive(Default)]
pub(super) struct Dialogue {
    pub(super) secondary_on_pause: bool,
    secondary_hidden: bool,
    previous_primary: Option<i64>,
    replay: Option<Replay>,
}

struct Replay {
    /// None when we kept the user's existing selection.
    temporary_track: Option<i64>,
    origin: f64,
    until: f64,
    restore_pause: bool,
    seek_id: u64,
    play_id: Option<u64>,
    seek_deadline: Option<Instant>,
    failed: bool,
}

impl Dialogue {
    pub(super) fn failed(&mut self, request: u64) {
        if let Some(replay) = &mut self.replay
            && (replay.seek_id == request || replay.play_id == Some(request))
        {
            replay.failed = true;
        }
    }

    pub(super) fn source_changed(&mut self) {
        self.previous_primary = None;
        self.replay = None;
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.replay.as_ref()?.seek_deadline
    }

    fn secondary_visibility(&mut self, engine: &dyn Engine, hidden: bool) -> Result<(), String> {
        // A single trusted mpv option, supported on the older Mac runtime too.
        engine.set_subtitle_style(&[(
            "secondary-sub-visibility",
            if hidden { "no" } else { "yes" },
        )])?;
        self.secondary_hidden = hidden;
        Ok(())
    }
}

impl Session {
    pub(super) fn dispatch_dialogue(&self, action: &SubtitleAction) -> SubtitleActionResult {
        let engine = &*self.shared.engine;
        let mut state = lock(&self.shared.state);
        state.refresh(engine, Instant::now());
        let status = state.queue.published().status;
        if !matches!(status, Status::Playing | Status::Paused) {
            return SubtitleActionResult::Unavailable {
                message: "Open media before using dialogue controls.".to_owned(),
            };
        }
        let message = match action {
            SubtitleAction::DriftAnchor {
                cue_index,
                context,
                first,
            } => {
                let position = state.machine.machine().snapshot().time_pos;
                let current = state.cue_sync.as_ref().is_some_and(|sync| {
                    sync.is_current(
                        *context,
                        &state.tracks,
                        state.queue.published(),
                        state.source_generation,
                    )
                });
                let Some(sync) = state.cue_sync.as_mut().filter(|_| current) else {
                    return SubtitleActionResult::Unavailable {
                        message: "Track changed. Search the current track again.".to_owned(),
                    };
                };
                match sync.drift_anchor(*cue_index, position, *first) {
                    Ok(Some(text)) => return SubtitleActionResult::RetimedSrt { text },
                    Ok(None) if sync.is_styled() => {
                        "A marked. Pause on a later line, then choose B to save a plain SRT copy, \
                         without the colours, fonts and places of this track."
                    }
                    Ok(None) => {
                        "A marked. Pause on a later line, then choose B to save a plain SRT copy."
                    }
                    Err(message) => return SubtitleActionResult::Unavailable { message },
                }
            }
            SubtitleAction::ReplayDialogue {} => match state.start_dialogue(engine) {
                Ok(message) => message,
                Err(error) => return error,
            },
            SubtitleAction::SecondaryOnPause { enabled } => {
                let hidden =
                    *enabled && status == Status::Playing && state.dialogue.replay.is_none();
                if let Err(message) = state.dialogue.secondary_visibility(engine, hidden) {
                    return SubtitleActionResult::Failed { message };
                }
                state.dialogue.secondary_on_pause = *enabled;
                if *enabled {
                    "Second language on pause and replay"
                } else {
                    "Second language always visible"
                }
            }
            _ => unreachable!("only dialogue actions are routed here"),
        };
        state.queue.push_once(Event::SubtitlesChanged {});
        SubtitleActionResult::Done {
            message: message.to_owned(),
            settings: Box::new(subtitles::project_settings_view(
                lock(&self.settings).as_ref(),
                &state.tracks,
                state.queue.published(),
                state.history.is_private(),
                state.dialogue.secondary_on_pause,
            )),
        }
    }
}

fn request_id(result: DispatchResult) -> Result<u64, String> {
    match result {
        DispatchResult::Accepted { request_id } => Ok(request_id),
        DispatchResult::Failed { message, .. } | DispatchResult::Rejected { message, .. } => {
            Err(message)
        }
        _ => Err("Could not start replay.".to_owned()),
    }
}

impl State {
    fn start_dialogue(
        &mut self,
        engine: &dyn Engine,
    ) -> Result<&'static str, SubtitleActionResult> {
        let unavailable = |message: &str| SubtitleActionResult::Unavailable {
            message: message.to_owned(),
        };
        if self.ab_loop.is_looping() {
            return Err(unavailable("Clear the A–B loop before replaying dialogue."));
        }
        if self.is_unseekable_live(&engine.observe().playback) {
            return Err(unavailable("This stream does not support replay."));
        }
        if self.dialogue.replay.is_some() {
            return Ok("Already replaying dialogue");
        }
        let snapshot = self.queue.published();
        let paused = snapshot.status == Status::Paused;
        let origin = self
            .machine
            .machine()
            .snapshot()
            .time_pos
            .ok_or_else(|| unavailable("Playback position is unavailable."))?;
        let primary = subtitles::primary_track_id(&self.tracks, snapshot);
        let secondary = self.tracks.effective_secondary_subtitle_id(snapshot);
        let media = snapshot.source.as_ref().and_then(MediaSource::local_path);
        let track = snapshot
            .tracks
            .iter()
            .filter(|t| t.kind == TrackKind::Subtitle && Some(t.id) != secondary)
            .min_by_key(|t| {
                if Some(t.id) == primary {
                    0
                } else if Some(t.id) == self.dialogue.previous_primary {
                    1
                } else if t.external
                    && self.tracks.external_filename(t.id).is_some_and(|name| {
                        okp_core::subtitle_search::is_supported_subtitle_path(name.as_ref())
                    })
                {
                    2
                } else if t.default {
                    3
                } else {
                    4
                }
            });
        let index = track.and_then(|track| {
            let source = select_subtitle_search_source(
                [SubtitleSearchTrack {
                    id: track.id,
                    selected: true,
                    external: track.external,
                    external_filename: self.tracks.external_filename(track.id),
                }],
                secondary,
                media.as_deref(),
            );
            match source {
                SubtitleSearchSource::Available(path) => subtitles::load_cue_index(&path).ok(),
                _ => None,
            }
        });
        let temporary_track = track.map(|t| t.id).filter(|_| primary.is_none());
        // One that was off comes on with a delay of its own.
        let delay = match temporary_track {
            Some(id) => self.shown_delays.1.get(&id).copied().unwrap_or_default(),
            None => self.tracks.delay(snapshot.subtitle_delay),
        };
        let plan = dialogue_replay(index.as_ref(), origin, delay, paused)
            .ok_or_else(|| unavailable("Play a little more before replaying."))?;
        let has_captions = track.is_some() || secondary.is_some();
        if let Some(id) = temporary_track {
            // Don't route a temporary selection through the user's settings or history.
            engine
                .forward(
                    &Command::SelectTrack {
                        kind: TrackKind::Subtitle,
                        id: Some(id),
                    },
                    0,
                )
                .map_err(|message| SubtitleActionResult::Failed { message })?;
        }
        let seek_id = match request_id(self.forward(
            engine,
            &Command::Seek {
                seconds: plan.seek_to,
                mode: SeekMode::Absolute,
                precision: SeekPrecision::Exact,
            },
        )) {
            Ok(request) => request,
            Err(message) => {
                if temporary_track.is_some() {
                    self.restore_subtitles_off(engine);
                }
                return Err(SubtitleActionResult::Failed { message });
            }
        };
        self.dialogue.replay = Some(Replay {
            temporary_track,
            origin,
            until: plan.until,
            restore_pause: paused,
            seek_id,
            play_id: None,
            seek_deadline: Some(Instant::now() + Duration::from_secs(8)),
            failed: false,
        });
        Ok(if plan.matched_cue {
            "Replaying the line"
        } else if has_captions {
            "Replaying recent dialogue"
        } else {
            "Replaying audio · no subtitles"
        })
    }

    fn restore_subtitles_off(&mut self, engine: &dyn Engine) {
        if let Err(message) = engine.forward(
            &Command::SelectTrack {
                kind: TrackKind::Subtitle,
                id: None,
            },
            0,
        ) {
            self.queue.push(Event::Notice { text: message });
        }
        self.queue.push_once(Event::SubtitlesChanged {});
    }

    /// Called after an explicit user command was accepted. A new track replaces
    /// our temporary one. A manual pause, seek or timing edit owns the clock.
    pub(super) fn dialogue_command(&mut self, engine: &dyn Engine, command: &Command) {
        match command {
            Command::SelectTrack {
                kind: TrackKind::Subtitle,
                id,
            } => {
                self.dialogue.previous_primary = id
                    .or_else(|| subtitles::primary_track_id(&self.tracks, self.queue.published()))
                    .or(self.dialogue.previous_primary);
                self.dialogue.replay = None;
            }
            Command::AddSubtitle { .. } => self.dialogue.replay = None,
            Command::Seek { .. }
            | Command::SetPaused { .. }
            | Command::TogglePause {}
            | Command::SetSubtitleDelay { .. } => self.interrupt_dialogue(engine),
            _ => {}
        }
    }

    pub(super) fn interrupt_dialogue(&mut self, engine: &dyn Engine) {
        if self
            .dialogue
            .replay
            .take()
            .is_some_and(|replay| replay.temporary_track.is_some())
        {
            self.restore_subtitles_off(engine);
        }
    }

    pub(super) fn observe_dialogue(
        &mut self,
        engine: &dyn Engine,
        current: &SessionSnapshot,
        now: Instant,
    ) {
        if !matches!(current.status, Status::Playing | Status::Paused) {
            self.dialogue.source_changed();
        } else if let Some(mut replay) = self.dialogue.replay.take() {
            let primary = subtitles::primary_track_id(&self.tracks, current);
            let replaced = replay.temporary_track.is_some()
                && primary.is_some()
                && primary != replay.temporary_track;
            let expired = replay.seek_deadline.is_some_and(|deadline| now >= deadline);
            if replaced {
                // An independently selected track must survive even if the menu did not send it.
            } else if replay.failed || expired {
                if replay.temporary_track.is_some() {
                    self.restore_subtitles_off(engine);
                }
                if expired {
                    self.queue.push(Event::Notice {
                        text: "Replay seek did not complete.".to_owned(),
                    });
                }
            } else if replay.seek_deadline.is_some() {
                // The playhead can still report the pre-seek value on the first pump pass.
                // Resume a paused movie only after observing the backwards seek.
                if current
                    .time_pos
                    .is_some_and(|position| position < replay.origin - 0.05)
                {
                    replay.seek_deadline = None;
                    if replay.restore_pause {
                        match request_id(
                            self.forward(engine, &Command::SetPaused { paused: false }),
                        ) {
                            Ok(request) => replay.play_id = Some(request),
                            Err(message) => {
                                replay.failed = true;
                                self.queue.push(Event::Notice { text: message });
                            }
                        }
                    }
                }
                // A rejected resume can leave the engine idle indefinitely.
                // Release the temporary selection in this same observation.
                if !replay.failed {
                    self.dialogue.replay = Some(replay);
                } else if replay.temporary_track.is_some() {
                    self.restore_subtitles_off(engine);
                }
            } else if current
                .time_pos
                .is_some_and(|position| position >= replay.until)
                || self.ab_loop.is_looping()
            {
                if replay.temporary_track.is_some() {
                    self.restore_subtitles_off(engine);
                }
                if replay.restore_pause
                    && current.status == Status::Playing
                    && let Err(message) =
                        request_id(self.forward(engine, &Command::SetPaused { paused: true }))
                {
                    self.queue.push(Event::Notice { text: message });
                }
            } else {
                self.dialogue.replay = Some(replay);
            }
        }
        let hide = self.dialogue.secondary_on_pause
            && current.status == Status::Playing
            && self.dialogue.replay.is_none();
        if hide != self.dialogue.secondary_hidden
            && let Err(message) = self.dialogue.secondary_visibility(engine, hide)
        {
            self.dialogue.secondary_on_pause = false;
            self.dialogue.secondary_hidden = false;
            self.queue.push(Event::Notice { text: message });
            self.queue.push_once(Event::SubtitlesChanged {});
        }
    }
}
