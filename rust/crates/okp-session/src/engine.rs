//! The engine seam: what the session needs from libmpv, and the libmpv adapter.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use okp_core::playlist::PlaylistItem;
use okp_core::replay_handoff::{
    SelectedTrackIntent, match_preserved_track_excluding, open_regular_nofollow,
};
use okp_core::settings_store::{AudioSettingsEdit, PictureAdjustment};
use okp_core::url_resolver::{ResolvedChapter, ResolvedUrlStream};
use okp_core::video_geometry::VideoGeometry;
use okp_core::web_stream::WebEnd;
use okp_mpv::{
    AbLoopState, Chapter, EntryEvent, Mpv, OpenGlRenderer, PlaybackState, RenderUpdate,
    SubtitleLayout, Track, VideoDimensions,
};

pub(crate) use crate::local_handoff::LocalHandoffLoad;
use crate::local_handoff::{PreservedPlaybackState, track_descriptors};
use crate::presentation::{LogContext, PresentationMeter};
use crate::protocol::{
    Command, EngineDiagnostics, MediaSource, RenderApi, SeekMode, SeekPrecision, SessionConfig,
    TrackKind, media_position, seek_seconds,
};

/// Called by the engine, on an engine thread, whenever its observed state or
/// lifecycle queue may have changed.
pub(crate) type ChangeListener = Arc<dyn Fn() + Send + Sync>;

/// What the engine currently reports. Plain data, read without blocking.
#[derive(Debug, Clone, Default)]
pub(crate) struct Observation {
    pub(crate) playback: PlaybackState,
    /// Where the engine itself is when `playback` already shows the start of the next round.
    pub(crate) engine_position: Option<f64>,
    /// Since when the file stands still at its end.
    pub(crate) end: Option<Instant>,
    pub(crate) subtitle_delay: f64,
    /// `sub-scale`, which holds across files; `None` before the engine reports it.
    pub(crate) subtitle_scale: Option<f64>,
    /// Active secondary subtitle track id (`secondary-sid`), if any.
    pub(crate) secondary_subtitle_id: Option<i64>,
    pub(crate) buffering: bool,
    /// Whether libmpv currently reports an active demuxer/seek transition.
    pub(crate) seeking: bool,
    /// The position is no place yet: the target of a seek that has not arrived, or never did.
    pub(crate) arriving: Option<okp_mpv::SeekUnderWay>,
    /// Playback can be pending without a cache pause during a demuxer seek.
    pub(crate) waiting_for_playback: bool,
    /// How far the cache has refilled towards resuming, in percent, when the
    /// engine reports it.
    pub(crate) buffering_percent: Option<i64>,
    pub(crate) tracks: Vec<Track>,
    pub(crate) chapters: Vec<Chapter>,
    pub(crate) title: Option<String>,
    pub(crate) video: Option<VideoDimensions>,
    pub(crate) video_codec: Option<String>,
    pub(crate) video_decoder: Option<String>,
    pub(crate) video_transfer: Option<String>,
    pub(crate) audio_metadata: Option<okp_mpv::AudioMetadata>,
    pub(crate) audio_output: okp_mpv::AudioOutput,
    pub(crate) audio_delay: f64,
    pub(crate) ab_loop: AbLoopState,
    /// How many A-B loop writes `ab_loop` includes. See [`Engine::ab_loop_writes`].
    pub(crate) ab_loop_writes: u64,
}

/// Snapshot of an isolated headless staging engine loading a candidate local target.
#[derive(Debug, Clone, Default)]
pub(crate) struct StagedHandoffSnapshot {
    pub(crate) entry_loaded: bool,
    pub(crate) playback_restarted: bool,
    pub(crate) ended: Option<Result<(), String>>,
    pub(crate) duration: Option<f64>,
    pub(crate) video_height: Option<i64>,
    pub(crate) video_codec: Option<String>,
    pub(crate) container_fps: Option<f64>,
    pub(crate) tracks: Vec<Track>,
}

/// Non-blocking state machine result for staged target track and subtitle checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StagedSelectionPoll {
    Pending,
    Ready,
    Failed(String),
}

pub(crate) trait Engine: Send + Sync {
    /// Carry out a command the core state machine has already accepted. For an
    /// open, returns the engine's id for the new load when it reports one; the
    /// load's events carry the same id.
    ///
    /// An open's track choices are not applied here: the session selects them
    /// once the file has loaded and shows it has those tracks.
    fn forward(&self, command: &Command, request_id: u64) -> Result<Option<i64>, String>;

    /// A restore must be silent from the first sample. Never fall back to an
    /// ordinary load followed by a separately queued pause or seek.
    fn open_paused(&self, _source: &MediaSource, _seconds: f64) -> Result<Option<i64>, String> {
        Err("Paused loading is unavailable.".to_owned())
    }

    /// Load a resolved stream produced by `yt-dlp`, keeping file-local title,
    /// separate audio track, and HTTP headers isolated to this entry. Return
    /// the exact engine path too, for end events without a playlist entry id.
    fn forward_resolved_url(
        &self,
        resolved: &ResolvedUrlStream,
        resume_from: Option<f64>,
        _private: bool,
    ) -> Result<(Option<i64>, String), String> {
        self.forward(
            &Command::Open {
                source: MediaSource {
                    kind: crate::protocol::SourceKind::Url,
                    location: resolved.media_url.clone(),
                    path_bytes: None,
                },
                resume_from,
                audio_track: None,
                subtitle_track: None,
            },
            0,
        )
        .map(|entry| (entry, resolved.media_url.clone()))
    }

    /// Variant of [`Engine::forward_resolved_url`] handing off validated one-shot
    /// open HTTP responses captured during public VOD pre-open checks.
    fn forward_resolved_url_with_probe(
        &self,
        resolved: &ResolvedUrlStream,
        resume_from: Option<f64>,
        private: bool,
        probed: Option<okp_core::youtube_stream::ProbedVodTracks>,
    ) -> Result<(Option<i64>, String), String> {
        self.start_resolved_url(resolved, resume_from, private, probed, false, false)
            .map(|(entry, target, _)| (entry, target))
    }

    /// Return whether this load is held silently for a transport check.
    fn start_resolved_url(
        &self,
        resolved: &ResolvedUrlStream,
        resume_from: Option<f64>,
        private: bool,
        _probed: Option<okp_core::youtube_stream::ProbedVodTracks>,
        _check_guest: bool,
        _audio_off: bool,
    ) -> Result<(Option<i64>, String, bool), String> {
        self.forward_resolved_url(resolved, resume_from, private)
            .map(|(entry, target)| (entry, target, false))
    }

    fn youtube_handoff_refusal(&self) -> Option<u16> {
        None
    }

    /// Set pause in load order, so a replaced load cannot leave a queued pause behind.
    fn set_opening_pause(&self, paused: bool, request_id: u64) -> Result<bool, String> {
        let previous = self.observe().playback.paused;
        self.forward(&Command::SetPaused { paused }, request_id)?;
        Ok(previous)
    }

    fn release_guest_start(&self) -> Result<(), String> {
        self.forward(&Command::SetPaused { paused: false }, 0)
            .map(|_| ())
    }

    /// Stop any previously loaded engine media while `yt-dlp` resolves a new URL.
    fn stop_for_resolution(&self) {}

    /// Keep the file open at its end, or let it end. See [`crate::repeat_round`].
    fn hold_at_end(&self, _hold: bool) {}

    /// Whether the last read of `source` failed.
    fn broke_off(&self, source: &PlaylistItem) -> bool {
        crate::repeat_round::broke_off(source)
    }

    /// How the file that has just ended did it, when it is a web address.
    fn web_end(&self) -> WebEnd {
        WebEnd::Whole
    }

    /// Where the open file, or the one that has just ended, was last played.
    fn last_place(&self) -> Option<f64> {
        None
    }

    /// See [`okp_mpv::Mpv::place_before_seek`].
    fn place_before_seek(&self) -> Option<f64> {
        None
    }

    /// From the end that is held to the start.
    fn start_again(&self) -> Result<(), String> {
        Err("this engine cannot start a file again".to_owned())
    }

    /// The next round plays.
    fn started_again(&self) {}

    fn apply_resolved_chapters(&self, _chapters: &[ResolvedChapter]) {}

    /// Load a local replay-cache file on behalf of an original online URL while
    /// the session preserves the canonical URL as the logical source.
    fn forward_cached_replay(
        &self,
        local_path: &std::path::Path,
        resume_from: Option<f64>,
    ) -> Result<Option<i64>, String> {
        self.forward(
            &Command::Open {
                source: MediaSource::local(local_path),
                resume_from,
                audio_track: None,
                subtitle_track: None,
            },
            0,
        )
    }

    /// True when this engine plays a copy that is still downloading: the growing video
    /// with its finished audio beside it, up to a fixed end.
    fn supports_partial_replay(&self) -> bool {
        false
    }

    /// Load a copy that is still downloading on behalf of its page. `end` is the time
    /// up to which the video is on disk; the engine reports an end of file there.
    /// That end stays where it is: the engine does not see what a download appends to
    /// a file it has open, and plays on without a picture if it is told otherwise.
    fn forward_partial_replay(
        &self,
        _video: &Path,
        _audio: &Path,
        _resume_from: Option<f64>,
        _end: Option<f64>,
    ) -> Result<Option<i64>, String> {
        Err("partial replay is not supported by this engine".to_owned())
    }

    fn supports_local_handoff(&self) -> bool {
        false
    }

    fn supports_local_preprobe(&self) -> bool {
        false
    }

    fn youtube_foreground_demand(&self) -> bool {
        false
    }

    fn live_handoff_position(&self) -> Option<f64> {
        None
    }

    fn forward_local_handoff(&self, _req: &LocalHandoffLoad) -> Result<Option<i64>, String> {
        Err("local handoff is not supported by this engine".to_owned())
    }

    fn commit_local_handoff(&self) {}

    fn abandon_retiring_handoff(&self) {}

    fn active_okpyt_targets(&self) -> Vec<(String, Option<String>)> {
        Vec::new()
    }

    fn commit_in_place_local_backings(
        &self,
        _backings: Vec<okp_core::youtube_stream::VerifiedLocalStreamBacking>,
        _local_path: &Path,
    ) -> okp_core::youtube_stream::CommitBackingsOutcome {
        okp_core::youtube_stream::CommitBackingsOutcome::Ineligible
    }

    fn stage_local_handoff(&self, _req: &LocalHandoffLoad) -> Result<(), String> {
        Err("staged local handoff is not supported by this engine".to_owned())
    }

    fn poll_staged_handoff(&self) -> Option<StagedHandoffSnapshot> {
        None
    }

    fn poll_staged_selection(&self, _preserved: &PreservedPlaybackState) -> StagedSelectionPoll {
        StagedSelectionPoll::Ready
    }

    fn abort_staged_handoff(&self) {}

    fn commit_staged_cutover(&self, req: &LocalHandoffLoad) -> Result<Option<i64>, String> {
        self.forward_local_handoff(req)
    }

    /// Add `path` as an external audio track of the current file, titled `title`; select it
    /// when `select`, otherwise leave the current selection alone.
    fn add_external_audio(&self, _path: &str, _title: &str, _select: bool) -> Result<(), String> {
        Err("external audio tracks are not supported by this engine".to_owned())
    }

    fn select_jellyfin_audio(
        &self,
        _track: &okp_core::jellyfin::AudioChoice,
        _request_id: u64,
    ) -> Result<(), String> {
        Err("External Jellyfin audio is unavailable.".to_owned())
    }

    /// Hold the audio device through seeks, or release it
    /// ([`okp_core::audio_device_hold`]). An engine whose output does not
    /// restart on a seek has nothing to hold.
    fn set_audio_device_hold(&self, _held: bool) -> Result<(), String> {
        Ok(())
    }

    /// Route the current file's audio through an mpv `lavfi-complex` graph for this file only
    /// (`file-local-options`, so the next file starts with the engine's own track choice).
    fn set_audio_graph(&self, _graph: &str) -> Result<(), String> {
        Err("audio filter graphs are not supported by this engine".to_owned())
    }

    fn frame_step(&self, _forward: bool, _request_id: u64) -> Result<(), String> {
        Err("frame stepping is unavailable on this engine".to_owned())
    }

    /// Cycle A–B loop (`ab-loop`) and return the resulting endpoints.
    fn toggle_ab_loop(&self) -> Result<AbLoopState, String> {
        Err("A-B loop is unavailable on this engine".to_owned())
    }

    fn set_ab_loop(&self, _start: f64, _end: f64) -> Result<(), String> {
        Err("A-B loop is unavailable on this engine".to_owned())
    }

    fn set_ab_loop_points(&self, a: Option<f64>, b: Option<f64>) -> Result<(), String> {
        match (a, b) {
            (Some(start), Some(end)) => self.set_ab_loop(start, end),
            (None, None) => self.clear_ab_loop().map(|_| ()),
            _ => Err("partial A-B loop is unavailable on this engine".to_owned()),
        }
    }

    /// How many A–B loop writes the engine has finished. An observation that
    /// includes fewer of them was read before the latest one and is stale.
    fn ab_loop_writes(&self) -> u64 {
        0
    }

    /// Clear both A–B loop endpoints and return the cleared state.
    fn clear_ab_loop(&self) -> Result<AbLoopState, String> {
        Err("A-B loop is unavailable on this engine".to_owned())
    }

    /// Capture the current video frame (clean or with subtitles) as raw pixels asynchronously.
    fn screenshot_raw(&self, _include_subtitles: bool, _request_id: u64) -> Result<(), String> {
        Err("screenshots are unavailable on this engine".to_owned())
    }

    fn preload_jellyfin_subtitle(
        &self,
        _path: &str,
        _title: &str,
        _language: &str,
    ) -> Result<(), String> {
        Err("Subtitle preloading is unavailable.".to_owned())
    }

    /// The first subtitle that is on and the subtitle delay, asked of the engine itself. None when
    /// it does not answer at once.
    fn subtitle_and_delay_now(&self) -> Option<(Option<i64>, f64)> {
        None
    }

    /// Both subtitle slots and their delay from the same engine response.
    fn subtitles_and_delay_now(&self) -> Option<([Option<i64>; 2], f64)> {
        None
    }

    /// Select or turn off the secondary subtitle track (`secondary-sid`).
    fn select_secondary_subtitle(&self, _id: Option<i64>) -> Result<(), String> {
        Ok(())
    }

    /// Apply curated subtitle appearance preset options live.
    fn set_subtitle_style(&self, _options: &[(&str, &str)]) -> Result<(), String> {
        Ok(())
    }

    /// What the next film gets of its subtitles once it has loaded, for the layout that is there
    /// before that. See [`okp_mpv::Mpv::expect_subtitles`].
    fn expect_subtitles(&self, _given: Option<okp_mpv::AskGiven>) {}

    /// Whether `set_subtitle_layout` changes anything. No file is read otherwise.
    fn offers_subtitle_text_direction(&self) -> bool {
        false
    }

    /// The same while another subtitle is on the screen and stays there, see
    /// [`okp_mpv::Mpv::set_subtitle_layout_beside`].
    fn set_subtitle_layout_beside(
        &self,
        layout: SubtitleLayout,
        _staying: okp_mpv::SubtitlePlace,
        _choosing: Option<i64>,
    ) -> Result<(), String> {
        self.set_subtitle_layout(layout)
    }

    /// Which way the lines of the subtitles on the screen are laid out.
    fn set_subtitle_layout(&self, _layout: SubtitleLayout) -> Result<(), String> {
        Ok(())
    }

    /// The layout it has now. It also sets one by itself, when a film loads.
    fn subtitle_layout(&self) -> SubtitleLayout {
        SubtitleLayout::FollowText
    }

    /// Update the configured subtitle baseline vertical position (`sub-pos`, 0..=100)
    /// and re-apply any active OSC lift on top of it.
    fn set_subtitle_position(&self, _position: f64) -> Result<(), String> {
        Ok(())
    }

    /// Update the preferred subtitle language list (`slang`) used on subsequent opens.
    fn set_subtitle_language_preference(&self, _languages: &str) -> Result<(), String> {
        Ok(())
    }

    /// Enable or disable automatic loading of external sidecar subtitle files on subsequent opens.
    fn set_external_subtitle_autoload(&self, _enabled: bool) -> Result<(), String> {
        Ok(())
    }

    /// Step to the previous (`step < 0`) or next (`step > 0`) subtitle cue via libmpv `sub-seek`.
    fn seek_subtitle_cue(&self, _step: i32, _request_id: u64) -> Result<(), String> {
        Ok(())
    }

    fn deband_option(&self) -> Option<String> {
        None
    }

    fn set_deband_option(&self, _value: &str) -> Result<(), String> {
        Err("Live debanding is unavailable on this engine.".to_owned())
    }

    fn set_hardware_decoder(&self, _value: &str) -> Result<(), String> {
        Err("hardware decode settings are unavailable on this engine".to_owned())
    }

    fn set_picture_adjustment(
        &self,
        _adjustment: PictureAdjustment,
        _value: f64,
    ) -> Result<(), String> {
        Err("picture adjustments are unavailable on this engine".to_owned())
    }

    fn set_video_geometry(&self, _geometry: VideoGeometry) -> Result<(), String> {
        Err("video geometry is unavailable on this engine".to_owned())
    }

    fn observe(&self) -> Observation;

    fn inspect_media_info(&self) -> Option<(i64, okp_mpv::MediaInfo)> {
        None
    }

    fn apply_audio_setting(&self, _edit: &AudioSettingsEdit) -> Result<(), String> {
        Err("Audio settings are unavailable on this engine.".to_owned())
    }
    fn normalization_requires_tags(&self) -> bool {
        false
    }
    /// Lifecycle events since the previous call, oldest first.
    fn take_events(&self) -> Vec<EntryEvent>;
    fn set_listener(&self, listener: Option<ChangeListener>);

    fn diagnostics(&self) -> EngineDiagnostics {
        EngineDiagnostics::default()
    }

    /// Keep captions above the controls that overlap the bottom of the video surface.
    fn set_subtitle_clearance(&self, _surface_height: f64, _obscured_bottom: f64) -> bool {
        false
    }

    /// Reserve space for title chrome above a secondary text subtitle.
    fn set_secondary_subtitle_clearance(&self, _reference_height: f64, _obscured_top: f64) -> bool {
        false
    }

    /// Create the OpenGL render context with advanced control and `on_update`
    /// installed; the caller's OpenGL context is current.
    fn render_create(&self, _on_update: RenderUpdate) -> Result<(), String> {
        Err(NO_RENDERING.to_owned())
    }
    /// Serve the render thread's share of the engine's work after `on_update`
    /// fired; true when a new frame is due.
    fn render_update(&self) -> bool {
        false
    }
    /// Draw the due (or current) frame into the bound framebuffer.
    fn render(&self, _width: i32, _height: i32) -> Result<(), String> {
        Err(NO_RENDERING.to_owned())
    }
    /// The frame drawn last has been presented. Returns the swaps reported to
    /// the render context so far, 0 without one.
    fn render_report_swap(&self) -> u64 {
        0
    }
    /// Free the render context, if there is one.
    fn render_destroy(&self) {}
}

const NO_RENDERING: &str = "this engine does not render";

enum StagedVerifyStep {
    NotStarted,
    WaitingAudio {
        target_audio: Option<i64>,
        deadline: Instant,
    },
    WaitingExternalSubs {
        added_paths: Vec<String>,
        deadline: Instant,
    },
    WaitingSubtitleSelection {
        primary_target: Option<Option<i64>>,
        secondary_target: Option<Option<i64>>,
        deadline: Instant,
    },
    Verified,
}

struct StagedLocalEngine {
    mpv: Mpv,
    entry_loaded: bool,
    playback_restarted: bool,
    ended: Option<Result<(), String>>,
    loaded_video: Option<VideoDimensions>,
    verify_step: StagedVerifyStep,
}

fn drain_staged_lifecycle_events(staged: &mut StagedLocalEngine) -> Result<(), String> {
    for event in staged.mpv.take_lifecycle_events() {
        match event {
            okp_mpv::MpvEvent::FileLoaded { video_dimensions } => {
                staged.entry_loaded = true;
                if staged.loaded_video.is_none() {
                    staged.loaded_video = video_dimensions;
                }
            }
            okp_mpv::MpvEvent::VideoReconfig { video_dimensions } => {
                if video_dimensions.is_some() {
                    staged.loaded_video = video_dimensions;
                }
            }
            okp_mpv::MpvEvent::PlaybackRestart { .. } => {
                staged.playback_restarted = true;
            }
            okp_mpv::MpvEvent::DecoderWarning { .. } => {
                if staged.ended.is_none() {
                    staged.ended =
                        Some(Err("staged local target emitted decoder warning".to_owned()));
                }
            }
            okp_mpv::MpvEvent::EndFile {
                reason,
                diagnostic_messages,
                ..
            } => {
                if !staged.entry_loaded
                    || matches!(
                        reason,
                        okp_mpv::EndFileReason::Error(_) | okp_mpv::EndFileReason::Eof
                    )
                {
                    let detail = crate::reconcile::endfile_error(reason, &diagnostic_messages)
                        .unwrap_or_else(|| format!("staged local target ended ({reason:?})"));
                    if staged.ended.is_none() {
                        staged.ended = Some(Err(detail));
                    }
                }
            }
            okp_mpv::MpvEvent::Shutdown if staged.ended.is_none() => {
                staged.ended = Some(Err("staged headless engine shut down".to_owned()));
            }
            _ => {}
        }
    }
    if let Some(Err(err)) = staged.ended.as_ref() {
        return Err(err.clone());
    }
    Ok(())
}

fn start_staged_external_subs(
    mpv: &Mpv,
    preserved: &PreservedPlaybackState,
) -> Result<StagedVerifyStep, String> {
    let mut added_paths = Vec::new();
    for path in &preserved.external_subtitles {
        let current = mpv.observed_tracks();
        let already_present = current.iter().any(|t| {
            t.kind == okp_mpv::TrackKind::Subtitle
                && t.external
                && t.external_filename.as_deref() == Some(path.as_str())
        });
        if !already_present {
            mpv.add_subtitle_file(Path::new(path))
                .map_err(|error| format!("staged add_subtitle failed for {path}: {error}"))?;
            added_paths.push(path.clone());
        }
    }
    if !added_paths.is_empty() {
        Ok(StagedVerifyStep::WaitingExternalSubs {
            added_paths,
            deadline: Instant::now() + Duration::from_secs(2),
        })
    } else {
        start_staged_subtitle_selection(mpv, preserved)
    }
}

fn start_staged_subtitle_selection(
    mpv: &Mpv,
    preserved: &PreservedPlaybackState,
) -> Result<StagedVerifyStep, String> {
    let (sub_tracks, observed_sec) = mpv.observed_tracks_and_secondary_subtitle();
    let sub_candidates = track_descriptors(&sub_tracks, okp_mpv::TrackKind::Subtitle);
    let primary_target =
        match match_preserved_track_excluding(&preserved.subtitle_intent, &sub_candidates, &[]) {
            Some(target_sub) => {
                mpv.select_subtitle(target_sub)
                    .map_err(|error| format!("staged select_subtitle failed: {error}"))?;
                Some(target_sub)
            }
            None if matches!(preserved.subtitle_intent, SelectedTrackIntent::Match(_)) => {
                return Err("staged primary subtitle track missing".to_owned());
            }
            None => None,
        };
    let exclude_primary: Vec<i64> = primary_target.flatten().into_iter().collect();
    let secondary_target = match match_preserved_track_excluding(
        &preserved.secondary_subtitle_intent,
        &sub_candidates,
        &exclude_primary,
    ) {
        Some(target_sec) => {
            if observed_sec != target_sec {
                mpv.select_secondary_subtitle(target_sec)
                    .map_err(|error| format!("staged select_secondary_subtitle failed: {error}"))?;
            }
            Some(target_sec)
        }
        None if matches!(
            preserved.secondary_subtitle_intent,
            SelectedTrackIntent::Match(_)
        ) =>
        {
            return Err("staged secondary subtitle track missing".to_owned());
        }
        None => None,
    };
    if primary_target.is_some() || secondary_target.is_some() {
        Ok(StagedVerifyStep::WaitingSubtitleSelection {
            primary_target,
            secondary_target,
            deadline: Instant::now() + Duration::from_millis(400),
        })
    } else {
        Ok(StagedVerifyStep::Verified)
    }
}

/// libmpv through `okp-mpv`.
pub(crate) struct MpvEngine {
    /// The render context, behind its own lock so render calls never overlap.
    /// Declared before `mpv` so it is dropped first, as libmpv requires.
    renderer: Mutex<Option<OpenGlRenderer>>,
    mpv: Mpv,
    jellyfin_options: Vec<(&'static str, String)>,
    youtube_options: Vec<(&'static str, String)>,
    youtube_stream_options: Vec<(&'static str, String)>,
    mpv_version: Option<String>,
    ffmpeg_version: Option<String>,
    normalization_requires_tags: bool,
    allow_loopback_okpyt: bool,
    base_subtitle_position: Mutex<f64>,
    last_clearance: Mutex<Option<(f64, f64)>>,
    base_subtitle_margin: i64,
    subtitle_margin: Mutex<i64>,
    /// New video frames that reached the screen, from the render context's
    /// count after each swap. Separate from `renderer` so a query never waits
    /// for a draw.
    presentation: Mutex<PresentationMeter>,
    cache_scope: String,
    observation_listener: Mutex<Option<ChangeListener>>,
    active_youtube_uris: Mutex<Vec<String>>,
    active_youtube_stream_urls: Mutex<Vec<String>>,
    retiring_youtube_uris: Mutex<Vec<String>>,
    last_media_source: Mutex<Option<PathBuf>>,
    staged_handoff: Mutex<Option<StagedLocalEngine>>,
    /// Whether the session manages `audio-stream-silence` (#1187).
    holds_audio_device: bool,
}

impl Drop for MpvEngine {
    fn drop(&mut self) {
        self.abort_staged_handoff();
        self.cancel_active_youtube_streams(false);
    }
}

// SAFETY: the libmpv client API is thread-safe, and `Mpv` serialises its own
// shared state (the event pump publishes behind mutexes). Across threads the
// session uses only `&self` methods: commands and `observed_*` reads, which
// libmpv allows from any thread, and the render context, which lives in
// `renderer` behind its own mutex so its calls never overlap and which libmpv
// lets run alongside client API calls. The `&mut Mpv` render methods are not
// reachable through this adapter. The render context is freed before the handle,
// and the handle is destroyed by `Drop` once no thread can use it.
unsafe impl Send for MpvEngine {}
unsafe impl Sync for MpvEngine {}

impl MpvEngine {
    pub(crate) fn new(
        config: &SessionConfig,
        hwdec: &str,
        startup_options: &[(String, String)],
    ) -> Result<Self, String> {
        Self::new_inner(config, hwdec, startup_options, cfg!(test))
    }

    #[cfg(feature = "loopback-fixtures")]
    #[doc(hidden)]
    pub(crate) fn new_with_loopback_okpyt(
        config: &SessionConfig,
        hwdec: &str,
        startup_options: &[(String, String)],
    ) -> Result<Self, String> {
        Self::new_inner(config, hwdec, startup_options, true)
    }

    fn new_inner(
        config: &SessionConfig,
        hwdec: &str,
        startup_options: &[(String, String)],
        allow_loopback_okpyt: bool,
    ) -> Result<Self, String> {
        let mut options = engine_options(config);
        options.extend_from_slice(startup_options);
        let holds_audio_device = holds_audio_device(config, startup_options);
        let mut mpv = Mpv::new_with_options(hwdec, &options)
            .map_err(|error| format!("libmpv could not start: {error}"))?;
        let (mpv_version, ffmpeg_version) = mpv.runtime_versions();
        #[cfg(target_os = "macos")]
        let normalization_requires_tags = !mpv.supports_dynamic_audio_normalization();
        #[cfg(not(target_os = "macos"))]
        let normalization_requires_tags = false;
        let base_subtitle_position = mpv.subtitle_position().ok().flatten().unwrap_or(100.0);
        let base_subtitle_margin = mpv.subtitle_margin_y().ok().flatten().unwrap_or(22);
        // CoreAudio supplies the inventory to the macOS shell. Headless
        // sessions skip desktop device discovery.
        if cfg!(target_os = "macos") && config.app.platform == okp_core::app::Platform::MacOs {
            mpv.start_event_pump();
        } else {
            mpv.start_event_pump_without_audio_devices();
        }
        let cache_scope_seed = format!(
            "{}\0{}",
            config.data_dir.to_string_lossy(),
            config.cache_dir.to_string_lossy()
        );
        Ok(Self {
            renderer: Mutex::new(None),
            jellyfin_options: jellyfin_cache_options(&options),
            youtube_options: youtube_cache_options(&options),
            youtube_stream_options: youtube_stream_options(&options),
            mpv,
            mpv_version,
            ffmpeg_version,
            normalization_requires_tags,
            allow_loopback_okpyt,
            base_subtitle_position: Mutex::new(base_subtitle_position),
            last_clearance: Mutex::new(None),
            base_subtitle_margin,
            subtitle_margin: Mutex::new(base_subtitle_margin),
            presentation: Mutex::new(PresentationMeter::from_env(Instant::now())),
            cache_scope: okp_core::sha256sums::sha256_hex(cache_scope_seed.as_bytes()),
            observation_listener: Mutex::new(None),
            active_youtube_uris: Mutex::new(Vec::new()),
            active_youtube_stream_urls: Mutex::new(Vec::new()),
            retiring_youtube_uris: Mutex::new(Vec::new()),
            last_media_source: Mutex::new(None),
            staged_handoff: Mutex::new(None),
            holds_audio_device,
        })
    }

    fn apply_effective_subtitle_position(&self) -> Result<(), String> {
        use okp_core::subtitle_lift;

        let base = *self
            .base_subtitle_position
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let clearance = *self
            .last_clearance
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let position = match clearance {
            Some((surface_height, obscured_bottom)) => {
                let lift = subtitle_lift::for_surface(surface_height, obscured_bottom, 0.0);
                if lift == 0.0 {
                    base
                } else {
                    // mpv 0.36 accepts only integer sub-pos values. Round towards more clearance.
                    subtitle_lift::apply_to_position(base, lift).floor()
                }
            }
            None => base,
        };
        self.mpv
            .set_subtitle_position_async(position)
            .map_err(|error| error.to_string())
    }

    fn open(
        &self,
        source: &MediaSource,
        resume_from: Option<f64>,
        paused: bool,
    ) -> Result<Option<i64>, String> {
        // The start position is file-local, so libmpv applies it as this file
        // loads, not to whatever is loaded when a later seek would arrive.
        let mut options: Vec<(&str, String)> = resume_from
            .map(|seconds| ("start", media_position(seconds).to_string()))
            .into_iter()
            .collect();
        if paused {
            options.push(("pause", "yes".to_owned()));
        }
        let target = match source.to_item() {
            PlaylistItem::Local(path) => {
                self.set_tracked_media_source(Some(path.clone()));
                path.to_string_lossy().into_owned()
            }
            PlaylistItem::Url(url) => {
                self.set_tracked_media_source(None);
                if okp_core::jellyfin::is_direct_play(&url) {
                    // A missing edition has no trusted title until the stream
                    // callback rechecks it. Only a live retry ticket may reach
                    // that callback without a title.
                    if let Some(title) = okp_core::jellyfin::direct_play_title(&url) {
                        options.push(("force-media-title", title));
                    } else if !okp_core::jellyfin::is_unavailable_playlist_stream(&url)
                        && !okp_core::jellyfin::is_saved_playlist_stream(&url)
                        && !okp_core::jellyfin::opens_again(&url)
                    {
                        return Err("Open this video again from the Jellyfin library.".into());
                    }
                    options.extend_from_slice(&self.jellyfin_options);
                    options.extend(okp_core::jellyfin::cached_load_options(&url, resume_from));
                } else if crate::repeat_round::is_plain_address(&PlaylistItem::Url(url.clone())) {
                    options.extend(self.mpv.held_end(&url));
                }
                url
            }
        };
        self.cancel_active_youtube_streams(true);
        self.mpv
            .load_with_file_options_sync(&target, &options)
            .map_err(|error| error.to_string())
    }

    fn set_tracked_media_source(&self, source: Option<PathBuf>) {
        *self
            .last_media_source
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = source.clone();
        self.mpv.set_media_source(source);
    }

    fn drain_retiring_youtube_streams(&self) {
        let retiring = {
            let mut guard = self
                .retiring_youtube_uris
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };
        if !retiring.is_empty() {
            okp_core::youtube_stream::cancel_handoffs(&retiring);
        }
    }

    fn current_playback_fraction(&self) -> Option<f64> {
        let playback = self.mpv.observed_playback_state();
        let pos = playback.time_pos?;
        let dur = playback.duration?;
        (pos.is_finite() && dur.is_finite() && dur > 0.0 && pos > 0.5)
            .then(|| (pos / dur).clamp(0.0, 0.995))
    }

    fn cancel_active_youtube_streams(&self, save_position: bool) {
        self.active_youtube_stream_urls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        let uris = {
            let mut guard = self
                .active_youtube_uris
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };
        if !uris.is_empty() {
            if save_position {
                okp_core::youtube_stream::cancel_handoffs_with_position(
                    &uris,
                    self.current_playback_fraction(),
                );
            } else {
                okp_core::youtube_stream::cancel_handoffs(&uris);
            }
        }
        self.drain_retiring_youtube_streams();
    }

    fn replace_active_youtube_streams(&self, uris: Vec<String>, stream_urls: Vec<String>) {
        *self
            .active_youtube_stream_urls
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = stream_urls;
        let previous = {
            let mut guard = self
                .active_youtube_uris
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            std::mem::replace(&mut *guard, uris)
        };
        if !previous.is_empty() {
            okp_core::youtube_stream::cancel_handoffs(&previous);
        }
        self.drain_retiring_youtube_streams();
    }

    fn presentation(&self) -> std::sync::MutexGuard<'_, PresentationMeter> {
        self.presentation
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn renderer(&self) -> std::sync::MutexGuard<'_, Option<OpenGlRenderer>> {
        self.renderer.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// libmpv's custom stream callback does not identify the source as a network
/// stream. Keep a seekable packet cache for arrows in both directions, scoped
/// to this load. No disk spool or initial wait to fill the buffer.
fn jellyfin_cache_options(startup: &[(String, String)]) -> Vec<(&'static str, String)> {
    [
        ("cache", "yes"),
        ("cache-secs", "20"),
        ("demuxer-max-bytes", "134217728"),     // 128 MiB ahead
        ("demuxer-max-back-bytes", "67108864"), // 64 MiB behind
        ("cache-pause-initial", "no"),
        ("cache-on-disk", "no"),
    ]
    .into_iter()
    .filter(|(name, _)| *name == "cache-on-disk" || !startup.iter().any(|(key, _)| key == name))
    .map(|(name, value)| (name, value.to_owned()))
    .collect()
}

/// Let mpv buffer before the clock begins and when it restarts after a
/// seek. The threshold is media time, so a warm seek incurs no fixed wait.
/// Keep the demuxer's read-ahead and back buffer, including user limits.
pub(crate) fn youtube_cache_options(startup: &[(String, String)]) -> Vec<(&'static str, String)> {
    let configured = |name: &str| {
        startup
            .iter()
            .rev()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    };
    if configured("cache") == Some("no") {
        return Vec::new();
    }
    let mut options = Vec::new();
    if configured("cache").is_none() {
        options.push(("cache", "yes".to_owned()));
    }
    if configured("cache-pause") != Some("no") {
        if configured("cache-pause-initial").is_none() {
            options.push(("cache-pause-initial", "yes".to_owned()));
        }
        if configured("cache-pause-wait").is_none() {
            options.push(("cache-pause-wait", "1".to_owned()));
        }
    }
    options
}

pub(crate) fn youtube_stream_options(startup: &[(String, String)]) -> Vec<(&'static str, String)> {
    [
        ("demuxer-max-bytes", "134217728"),     // 128 MiB ahead
        ("demuxer-max-back-bytes", "67108864"), // 64 MiB behind
        ("cache-on-disk", "no"),
    ]
    .into_iter()
    .filter(|(name, _)| *name == "cache-on-disk" || !startup.iter().any(|(key, _)| key == name))
    .map(|(name, value)| (name, value.to_owned()))
    .collect()
}

fn is_okpyt_allowed_url(url: &str, allow_loopback_okpyt: bool) -> bool {
    okp_core::youtube_stream::is_eligible_stream_url(url)
        || (allow_loopback_okpyt && okp_core::youtube_stream::is_test_loopback_stream_url(url))
}

#[allow(clippy::too_many_arguments)]
fn resolved_engine_target(
    resolved: &ResolvedUrlStream,
    youtube_options: &[(&'static str, String)],
    youtube_stream_options: &[(&'static str, String)],
    options: &mut Vec<(&'static str, String)>,
    resume_from: Option<f64>,
    cache_scope: Option<&str>,
    mpv_version: Option<&str>,
    probed: Option<okp_core::youtube_stream::ProbedVodTracks>,
    allow_loopback_okpyt: bool,
) -> (String, Vec<String>) {
    let eligible_video = resolved.is_youtube_vod()
        && is_okpyt_allowed_url(&resolved.media_url, allow_loopback_okpyt);
    let eligible_audio = resolved
        .audio_url
        .as_deref()
        .is_none_or(|url| is_okpyt_allowed_url(url, allow_loopback_okpyt));
    if eligible_video && eligible_audio {
        options.extend_from_slice(youtube_options);
        options.extend_from_slice(youtube_stream_options);
        let private = cache_scope.is_none();
        let (probed_video, probed_audio) = probed
            .filter(|tracks| !private || tracks.is_isolated())
            .map_or((None, None), |tracks| (tracks.video, tracks.audio));
        let spec_cache_scope = cache_scope.map(str::to_owned);
        let resume_fraction = cache_scope
            .and(resume_from)
            .zip(resolved.duration)
            .and_then(|(pos, dur)| {
                (pos.is_finite() && dur.is_finite() && dur > 0.0 && pos > 0.5)
                    .then(|| (pos / dur).clamp(0.0, 0.995))
            });
        let video_uri = okp_core::youtube_stream::register_handoff_with_probe(
            okp_core::youtube_stream::StreamSpec {
                url: resolved.media_url.clone(),
                user_agent: resolved.user_agent.clone(),
                referrer: resolved.referrer.clone(),
                content_length: resolved.media_content_length,
                is_audio: false,
                private,
                ext_hint: resolved.media_ext.clone(),
                cache_scope: spec_cache_scope.clone(),
                resume_fraction,
                allow_test_loopback: allow_loopback_okpyt,
            },
            probed_video,
        );
        if let Some(audio) = &resolved.audio_url {
            okp_core::open_trace::mark("route okpyt split");
            if resolved.title.is_none() {
                options.push(("force-media-title", "YouTube".to_owned()));
            }
            // Only the generated EDL on runtimes that restrict callbacks needs
            // this per-file override. Keep nested lavf protocols disabled.
            if okp_mpv::edl_restricts_callbacks(mpv_version) {
                options.push(("load-unsafe-playlists", "yes".to_owned()));
            }
            options.push(("demuxer-lavf-o", "protocol_whitelist=okp_none".to_owned()));
            let audio_uri = okp_core::youtube_stream::register_handoff_with_probe(
                okp_core::youtube_stream::StreamSpec {
                    url: audio.clone(),
                    user_agent: resolved.user_agent.clone(),
                    referrer: resolved.referrer.clone(),
                    content_length: resolved.audio_content_length,
                    is_audio: true,
                    private,
                    ext_hint: resolved.audio_ext.clone(),
                    cache_scope: spec_cache_scope,
                    resume_fraction,
                    allow_test_loopback: allow_loopback_okpyt,
                },
                probed_audio,
            );
            let target = format!(
                "edl://!no_clip;!no_chapters;%{}%{video_uri};!new_stream;!no_clip;!no_chapters;%{}%{audio_uri}",
                video_uri.len(),
                audio_uri.len()
            );
            return (target, vec![video_uri, audio_uri]);
        }
        okp_core::open_trace::mark("route okpyt single");
        if resolved.title.is_none() {
            options.push(("force-media-title", "YouTube".to_owned()));
        }
        return (video_uri.clone(), vec![video_uri]);
    }
    okp_core::open_trace::mark("route direct");
    if resolved.is_youtube_vod() {
        options.extend_from_slice(youtube_stream_options);
    }
    (
        resolved_target(resolved, youtube_options, options),
        Vec::new(),
    )
}

fn resolved_target(
    resolved: &ResolvedUrlStream,
    youtube_options: &[(&'static str, String)],
    options: &mut Vec<(&'static str, String)>,
) -> String {
    if resolved.is_youtube_vod() {
        options.extend_from_slice(youtube_options);
        if let Some(audio) = &resolved.audio_url {
            // Never let mpv use the EDL with both signed URLs as a title.
            if resolved.title.is_none() {
                options.push(("force-media-title", "YouTube".to_owned()));
            }
            // mpv bases cache pauses on the main demuxer. With audio-file
            // the video cache can be full while the separate audio stalls.
            // Parallel EDL streams share one timeline demuxer. Byte-length
            // quoting keeps URL punctuation out of the EDL grammar.
            let video = &resolved.media_url;
            return format!(
                "edl://!no_clip;!no_chapters;%{}%{video};!new_stream;!no_clip;!no_chapters;%{}%{audio}",
                video.len(),
                audio.len()
            );
        }
    } else if let Some(audio) = &resolved.audio_url {
        options.push(("audio-file", audio.clone()));
    }
    resolved.media_url.clone()
}

pub(crate) struct ResolvedLoad {
    pub(crate) target: String,
    pub(crate) uris: Vec<String>,
    pub(crate) held: bool,
    pub(crate) options: Vec<(&'static str, String)>,
}

/// One transport and file-local option set for Session and shells which
/// own their libmpv instance. No synchronous property reads on the UI thread.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_resolved_load(
    mpv: &Mpv,
    resolved: &ResolvedUrlStream,
    resume_from: Option<f64>,
    cache_scope: Option<&str>,
    mpv_version: Option<&str>,
    probed: Option<okp_core::youtube_stream::ProbedVodTracks>,
    check_guest: bool,
    youtube_options: &[(&'static str, String)],
    youtube_stream_options: &[(&'static str, String)],
) -> ResolvedLoad {
    prepare_resolved_load_with_loopback(
        mpv,
        resolved,
        resume_from,
        cache_scope,
        mpv_version,
        probed,
        check_guest,
        youtube_options,
        youtube_stream_options,
        cfg!(test),
    )
}

#[allow(clippy::too_many_arguments)]
fn prepare_resolved_load_with_loopback(
    mpv: &Mpv,
    resolved: &ResolvedUrlStream,
    resume_from: Option<f64>,
    cache_scope: Option<&str>,
    mpv_version: Option<&str>,
    probed: Option<okp_core::youtube_stream::ProbedVodTracks>,
    check_guest: bool,
    youtube_options: &[(&'static str, String)],
    youtube_stream_options: &[(&'static str, String)],
    allow_loopback_okpyt: bool,
) -> ResolvedLoad {
    let mut options: Vec<(&str, String)> = Vec::new();
    let (target, registered_uris) = resolved_engine_target(
        resolved,
        youtube_options,
        youtube_stream_options,
        &mut options,
        resume_from,
        cache_scope,
        mpv_version,
        probed,
        allow_loopback_okpyt,
    );
    // Pause is an entry option. Queueing it after loadfile can already
    // have sent samples from a refused guest stream to the audio output.
    let held = check_guest
        && cache_scope.is_some()
        && !registered_uris.is_empty()
        && !mpv.observed_playback_state().paused;
    if held {
        options.push(("pause", "yes".to_owned()));
    }
    if let Some(seconds) = resume_from {
        options.push(("start", media_position(seconds).to_string()));
    }
    if let Some(title) = resolved.title.as_ref() {
        options.push(("force-media-title", title.clone()));
    }
    if let Some(user_agent) = resolved.user_agent.as_ref() {
        options.push(("user-agent", user_agent.clone()));
    }
    if let Some(referrer) = resolved.referrer.as_ref() {
        options.push(("referrer", referrer.clone()));
    }
    // The stream URL has no chapters of its own: hand libmpv the page's.
    if let Some(chapters) = resolved.chapters_ffmetadata() {
        options.push(("chapters-file", format!("memory://{chapters}")));
    }
    ResolvedLoad {
        target,
        uris: registered_uris,
        held,
        options,
    }
}

/// Session defaults followed by the shell's options, which win on conflict.
fn engine_options(config: &SessionConfig) -> Vec<(String, String)> {
    let mut options = vec![
        #[cfg(target_os = "macos")]
        ("ao".to_owned(), "coreaudio".to_owned()),
        // The shell owns every key and mouse binding.
        ("input-default-bindings".to_owned(), "no".to_owned()),
        ("input-vo-keyboard".to_owned(), "no".to_owned()),
        // Track and sync choices belong to one file. libmpv keeps them
        // as engine options, so without this a track turned off, or a delay set,
        // would carry into the next file (which may then have nothing to play).
        (
            "reset-on-next-file".to_owned(),
            okp_core::hand_picked_tracks::PER_FILE_OPTIONS.to_owned(),
        ),
        // The pinned macOS runtime has no Lua, so it exposes no osc option.
        #[cfg(not(target_os = "macos"))]
        ("osc".to_owned(), "no".to_owned()),
    ];
    options.extend(
        config
            .mpv_options
            .iter()
            .map(|option| (option.name.clone(), option.value.clone())),
    );
    options
}

fn sets_stream_silence<'a>(mut names: impl Iterator<Item = &'a str>) -> bool {
    names.any(|name| name == okp_core::audio_device_hold::STREAM_SILENCE_OPTION)
}

fn uses_silent_audio_output<'a>(options: impl Iterator<Item = (&'a str, &'a str)>) -> bool {
    let mut silent = false;
    for (name, value) in options {
        if name == "ao" {
            let trimmed = value.trim();
            silent = trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("null")
                || trimmed.eq_ignore_ascii_case("none")
                || trimmed.eq_ignore_ascii_case("no");
        }
    }
    silent
}

/// The session manages the hold only where the output needs it. It starts from
/// mpv's default, released, as `AudioDeviceHold::new` does. An
/// `audio-stream-silence` of the user's (in the shell's options or the startup
/// snippet) is left alone, and headless/silent outputs (`ao=null`/`none`) have
/// no hardware audio device to hold.
fn holds_audio_device(config: &SessionConfig, startup_options: &[(String, String)]) -> bool {
    let all_options = config
        .mpv_options
        .iter()
        .map(|option| (option.name.as_str(), option.value.as_str()))
        .chain(
            startup_options
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str())),
        );
    okp_core::audio_device_hold::holds_across_seeks(config.app.platform)
        && !sets_stream_silence(config.mpv_options.iter().map(|option| option.name.as_str()))
        && !sets_stream_silence(startup_options.iter().map(|(name, _)| name.as_str()))
        && !uses_silent_audio_output(all_options)
}

/// The file-local options of a copy that is still downloading. The audio is a file of
/// its own, and `end` keeps the engine from playing on in silence, or without a
/// picture, past what is on disk.
pub(crate) fn partial_replay_options(
    audio: &Path,
    resume_from: Option<f64>,
    end: Option<f64>,
) -> Vec<(&'static str, String)> {
    let mut options = vec![
        ("ytdl", "no".to_owned()),
        ("audio-file", audio.to_string_lossy().into_owned()),
    ];
    if let Some(seconds) = resume_from {
        options.push(("start", media_position(seconds).to_string()));
    }
    if let Some(end) = end {
        options.push(("end", media_position(end).to_string()));
    }
    options
}

impl Engine for MpvEngine {
    fn supports_partial_replay(&self) -> bool {
        true
    }

    fn forward_partial_replay(
        &self,
        video: &Path,
        audio: &Path,
        resume_from: Option<f64>,
        end: Option<f64>,
    ) -> Result<Option<i64>, String> {
        // The engine takes both paths as text. A path that is not text would reach it
        // changed, and a video whose audio then fails to load plays in silence.
        if video.to_str().is_none() || audio.to_str().is_none() {
            return Err("the partial copy's path is not valid UTF-8".to_owned());
        }
        let options = partial_replay_options(audio, resume_from, end);
        self.set_tracked_media_source(Some(video.to_path_buf()));
        self.cancel_active_youtube_streams(true);
        self.mpv
            .load_with_file_options_sync(&video.to_string_lossy(), &options)
            .map_err(|error| error.to_string())
    }

    fn open_paused(&self, source: &MediaSource, seconds: f64) -> Result<Option<i64>, String> {
        self.open(source, Some(seconds), true)
    }

    fn forward(&self, command: &Command, request_id: u64) -> Result<Option<i64>, String> {
        let engine = &self.mpv;
        let result = match command {
            Command::Open {
                source,
                resume_from,
                ..
            } => return self.open(source, *resume_from, false),
            // `load_with_file_options_sync` runs `loadfile` synchronously, so `Close`
            // must also stop synchronously or a queued async `stop` races an
            // immediate reopen (for example reopening a cached replay after close).
            Command::Close {} => {
                self.cancel_active_youtube_streams(true);
                self.set_tracked_media_source(None);
                engine.stop_sync()
            }
            Command::SetPaused { paused } => engine.command_async_with_userdata(
                &["set", "pause", if *paused { "yes" } else { "no" }],
                request_id,
            ),
            Command::TogglePause {} => {
                engine.command_async_with_userdata(&["cycle", "pause"], request_id)
            }
            Command::Seek {
                seconds,
                mode,
                precision,
            } => {
                okp_core::open_trace::mark("mpv seek-command");
                engine.command_async_with_userdata(
                    &[
                        "seek",
                        &seek_seconds(*seconds, *mode).to_string(),
                        seek_flags(*mode, *precision),
                    ],
                    request_id,
                )
            }
            Command::SetVolume { volume } => engine.set_volume(*volume),
            Command::SetMute { muted } => engine.command_async_with_userdata(
                &["set", "mute", if *muted { "yes" } else { "no" }],
                request_id,
            ),
            Command::SetSpeed { speed } => engine.set_speed(*speed),
            Command::SelectTrack { kind, id } => match kind {
                TrackKind::Audio => engine.select_audio(*id),
                TrackKind::Subtitle => engine.select_subtitle(*id),
            },
            Command::SetSubtitleDelay { seconds } => engine.set_subtitle_delay(*seconds),
            Command::AudioSettings {
                action: crate::protocol::AudioSettingsAction::SetDelay { seconds },
            } => engine.set_audio_delay(*seconds),
            // `cached` selects an existing same-path external track instead of
            // duplicating an auto-loaded subtitle. New files are loaded and
            // selected; an unreadable file fails through the command's reply.
            Command::AddSubtitle { path } => engine.add_subtitle_file_async(path, request_id),
            Command::SetSubtitleScale { scale } => engine.set_subtitle_scale(*scale),
            // The session resolves a size nudge into a `set_subtitle_scale` first.
            Command::NudgeSubtitleScale { .. } => {
                return Err("a subtitle size nudge must be resolved by the session".to_owned());
            }
            Command::Playlist { .. } => {
                return Err("playlist commands are carried out by the session".to_owned());
            }
            // The session carries history actions out itself.
            Command::History { .. } => {
                return Err("a history action is not an engine command".to_owned());
            }
            Command::SetAppearanceTheme { .. } => {
                return Err("an appearance setting is not an engine command".to_owned());
            }
            Command::SetPlaybackSettings { .. } | Command::AudioSettings { .. } => {
                return Err("a playback setting is not an engine command".to_owned());
            }
            Command::Lyrics { .. } => {
                return Err("a lyrics action is not an engine command".to_owned());
            }
            Command::Karaoke { .. } => {
                return Err("a karaoke action is not an engine command".to_owned());
            }
            Command::ConfigureUrlResolver { .. }
            | Command::PrefetchUrl { .. }
            | Command::CancelUrlOpen { .. } => {
                return Err("the session handles URL resolver commands".to_owned());
            }
            Command::RestoreQueue {}
            | Command::PlayOn { .. }
            | Command::DiscardQueueResume {}
            | Command::CloseForQuit { .. }
            | Command::HandleLink { .. }
            | Command::HandleLaunchArgs { .. }
            | Command::SetUriSchemeHandling { .. }
            | Command::ReplayCache { .. } => {
                return Err("integration handoffs are carried out by the session".to_owned());
            }
            Command::SelectCaption { .. } => {
                return Err("the text of a caption is read by the session".to_owned());
            }
            Command::Chapters { .. } => {
                return Err("a chapters action is not an engine command".to_owned());
            }
            Command::SeekDetails { .. } => {
                return Err("a seek details action is not an engine command".to_owned());
            }
            Command::Screenshot { .. } => {
                return Err("a screenshot action is not an engine command".to_owned());
            }
            Command::ClipExport { .. } => {
                return Err("a clip export action is not an engine command".to_owned());
            }
            Command::VideoSettings { .. } | Command::SetMpvConfig { .. } => {
                return Err("a video settings edit is not an engine command".to_owned());
            }
            Command::EditShortcuts { .. } => {
                return Err("a shortcut edit is not an engine command".to_owned());
            }
            Command::Subtitles { .. } => {
                return Err("a subtitles action is not an engine command".to_owned());
            }
            Command::SaveVideo { .. } => {
                return Err("a save video action is not an engine command".to_owned());
            }
            Command::YoutubeAccess { .. } => {
                return Err("a YouTube access action is not an engine command".to_owned());
            }
            // The session resolves an invoked registry command to the command it
            // stands for before anything reaches the engine.
            Command::InvokeCommand { id } => {
                return Err(format!("invoke_command `{id}` is not an engine command"));
            }
            // The session resolves a nudge into a `set_volume` first.
            Command::NudgeVolume { .. } => {
                return Err("a volume nudge must be resolved by the session".to_owned());
            }
            // And a mute toggle into a `set_volume` or a `set_mute`.
            Command::ToggleMute {} => {
                return Err("a mute toggle must be resolved by the session".to_owned());
            }
        };
        result.map(|()| None).map_err(|error| error.to_string())
    }

    fn forward_resolved_url(
        &self,
        resolved: &ResolvedUrlStream,
        resume_from: Option<f64>,
        private: bool,
    ) -> Result<(Option<i64>, String), String> {
        self.forward_resolved_url_with_probe(resolved, resume_from, private, None)
    }

    fn start_resolved_url(
        &self,
        resolved: &ResolvedUrlStream,
        resume_from: Option<f64>,
        private: bool,
        probed: Option<okp_core::youtube_stream::ProbedVodTracks>,
        check_guest: bool,
        audio_off: bool,
    ) -> Result<(Option<i64>, String, bool), String> {
        self.cancel_active_youtube_streams(true);
        let ResolvedLoad {
            target,
            uris: registered_uris,
            held,
            mut options,
        } = prepare_resolved_load_with_loopback(
            &self.mpv,
            resolved,
            resume_from,
            (!private).then_some(self.cache_scope.as_str()),
            self.mpv_version.as_deref(),
            probed,
            check_guest,
            &self.youtube_options,
            &self.youtube_stream_options,
            self.allow_loopback_okpyt,
        );
        if audio_off {
            options.push(("aid", "no".to_owned()));
        }
        self.set_tracked_media_source(None);
        if !registered_uris.is_empty() {
            let stream_urls = if registered_uris.len() == 2 {
                match resolved.audio_url.as_ref() {
                    Some(audio_url) => vec![resolved.media_url.clone(), audio_url.clone()],
                    None => vec![resolved.media_url.clone()],
                }
            } else {
                vec![resolved.media_url.clone()]
            };
            self.replace_active_youtube_streams(registered_uris, stream_urls);
        }
        okp_core::open_trace::mark("mpv loadfile");
        match self.mpv.load_with_file_options_sync(&target, &options) {
            Ok(entry) => Ok((entry, target, held)),
            Err(error) => {
                self.cancel_active_youtube_streams(false);
                Err(error.to_string())
            }
        }
    }

    fn supports_local_handoff(&self) -> bool {
        true
    }

    fn supports_local_preprobe(&self) -> bool {
        true
    }

    fn youtube_foreground_demand(&self) -> bool {
        let mut uris = self
            .active_youtube_uris
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let retiring = self
            .retiring_youtube_uris
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        uris.extend(retiring.iter().cloned());
        okp_core::youtube_stream::handoff_activity(&uris).foreground_in_flight
    }

    fn live_handoff_position(&self) -> Option<f64> {
        self.mpv
            .playback_state()
            .ok()
            .and_then(|state| state.time_pos)
            .filter(|t| t.is_finite() && *t >= 0.0)
            .or_else(|| {
                self.mpv
                    .observed_playback_state()
                    .time_pos
                    .filter(|t| t.is_finite() && *t >= 0.0)
            })
    }

    fn forward_local_handoff(&self, req: &LocalHandoffLoad) -> Result<Option<i64>, String> {
        self.commit_staged_cutover(req)
    }

    fn commit_local_handoff(&self) {
        self.drain_retiring_youtube_streams();
    }

    fn abandon_retiring_handoff(&self) {
        self.drain_retiring_youtube_streams();
    }

    fn active_okpyt_targets(&self) -> Vec<(String, Option<String>)> {
        let uris = self
            .active_youtube_uris
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let urls = self
            .active_youtube_stream_urls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        uris.into_iter()
            .enumerate()
            .map(|(idx, uri)| (uri, urls.get(idx).cloned()))
            .collect()
    }

    fn commit_in_place_local_backings(
        &self,
        backings: Vec<okp_core::youtube_stream::VerifiedLocalStreamBacking>,
        local_path: &Path,
    ) -> okp_core::youtube_stream::CommitBackingsOutcome {
        if !matches!(backings.len(), 1 | 2)
            || (backings.len() == 2 && backings[0].uri() == backings[1].uri())
        {
            return okp_core::youtube_stream::CommitBackingsOutcome::Ineligible;
        }
        let uris_match = {
            let active = self
                .active_youtube_uris
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            active.len() == backings.len()
                && active
                    .iter()
                    .all(|uri| backings.iter().any(|backing| backing.uri() == uri))
                && backings
                    .iter()
                    .all(|backing| active.iter().any(|uri| uri == backing.uri()))
        };
        if !uris_match {
            return okp_core::youtube_stream::CommitBackingsOutcome::Ineligible;
        }
        let outcome = okp_core::youtube_stream::commit_verified_local_backings(backings);
        if matches!(
            outcome,
            okp_core::youtube_stream::CommitBackingsOutcome::Committed
        ) {
            self.abort_staged_handoff();
            self.set_tracked_media_source(Some(local_path.to_path_buf()));
        }
        outcome
    }

    fn stage_local_handoff(&self, req: &LocalHandoffLoad) -> Result<(), String> {
        self.abort_staged_handoff();
        let file = open_regular_nofollow(&req.local_path)
            .map_err(|error| format!("local staged file unusable: {error}"))?;
        let meta = file
            .metadata()
            .map_err(|error| format!("local staged metadata unreadable: {error}"))?;
        if !meta.file_type().is_file() || meta.len() == 0 {
            return Err("local staged target is empty or not a regular file".to_owned());
        }
        drop(file);

        let init_options = [
            ("ao".to_owned(), "null".to_owned()),
            ("pause".to_owned(), "yes".to_owned()),
            ("mute".to_owned(), "yes".to_owned()),
            ("hr-seek".to_owned(), "yes".to_owned()),
            ("audio-display".to_owned(), "no".to_owned()),
            ("idle".to_owned(), "yes".to_owned()),
        ];
        let mut mpv = Mpv::new_headless_with_options(&init_options)
            .map_err(|error| format!("staged headless libmpv init failed: {error}"))?;
        mpv.start_event_pump_without_audio_devices();
        let listener = self
            .observation_listener
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        mpv.set_observation_listener(listener);
        let file_options = crate::local_handoff::build_file_local_options(req);
        mpv.load_with_file_options_sync(&req.local_path.to_string_lossy(), &file_options)
            .map_err(|error| format!("staged headless load failed: {error}"))?;
        *self
            .staged_handoff
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(StagedLocalEngine {
            mpv,
            entry_loaded: false,
            playback_restarted: false,
            ended: None,
            loaded_video: None,
            verify_step: StagedVerifyStep::NotStarted,
        });
        Ok(())
    }

    fn poll_staged_handoff(&self) -> Option<StagedHandoffSnapshot> {
        let mut guard = self
            .staged_handoff
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let staged = guard.as_mut()?;
        let _ = drain_staged_lifecycle_events(staged);
        let playback = staged.mpv.observed_playback_state();
        let dims = staged
            .mpv
            .observed_video_dimensions()
            .or(staged.loaded_video);
        let tracks = staged.mpv.observed_tracks();
        let media_info = staged.mpv.observed_media_info();
        let video_codec = crate::local_handoff::extract_video_codec(media_info.as_ref());
        Some(StagedHandoffSnapshot {
            entry_loaded: staged.entry_loaded,
            playback_restarted: staged.playback_restarted,
            ended: staged.ended.clone(),
            duration: playback.duration.filter(|d| d.is_finite() && *d > 0.0),
            video_height: dims.map(|d| i64::from(d.height)).filter(|h| *h > 0),
            video_codec,
            container_fps: playback
                .container_fps
                .filter(|fps| fps.is_finite() && *fps > 0.0),
            tracks,
        })
    }

    fn poll_staged_selection(&self, preserved: &PreservedPlaybackState) -> StagedSelectionPoll {
        let mut guard = self
            .staged_handoff
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(staged) = guard.as_mut() else {
            return StagedSelectionPoll::Failed("no active staged handoff engine".to_owned());
        };

        loop {
            if let Err(reason) = drain_staged_lifecycle_events(staged) {
                return StagedSelectionPoll::Failed(reason);
            }

            let step = std::mem::replace(&mut staged.verify_step, StagedVerifyStep::Verified);
            match step {
                StagedVerifyStep::NotStarted => {
                    let initial_tracks = staged.mpv.observed_tracks();
                    let audio_candidates =
                        track_descriptors(&initial_tracks, okp_mpv::TrackKind::Audio);
                    if preserved.active_has_audio && audio_candidates.is_empty() {
                        staged.verify_step = StagedVerifyStep::NotStarted;
                        return StagedSelectionPoll::Failed(
                            "staged target is missing audio tracks".to_owned(),
                        );
                    }
                    if let Some(ref intent) = preserved.audio_intent {
                        match match_preserved_track_excluding(intent, &audio_candidates, &[]) {
                            Some(target_audio) => {
                                if let Err(error) = staged.mpv.select_audio(target_audio) {
                                    staged.verify_step = StagedVerifyStep::NotStarted;
                                    return StagedSelectionPoll::Failed(format!(
                                        "staged select_audio failed: {error}"
                                    ));
                                }
                                staged.verify_step = StagedVerifyStep::WaitingAudio {
                                    target_audio,
                                    deadline: Instant::now() + Duration::from_millis(400),
                                };
                            }
                            None if matches!(intent, SelectedTrackIntent::Match(_)) => {
                                staged.verify_step = StagedVerifyStep::NotStarted;
                                return StagedSelectionPoll::Failed(
                                    "staged audio track selection mismatch".to_owned(),
                                );
                            }
                            None => match start_staged_external_subs(&staged.mpv, preserved) {
                                Ok(next) => staged.verify_step = next,
                                Err(reason) => {
                                    staged.verify_step = StagedVerifyStep::NotStarted;
                                    return StagedSelectionPoll::Failed(reason);
                                }
                            },
                        }
                    } else {
                        match start_staged_external_subs(&staged.mpv, preserved) {
                            Ok(next) => staged.verify_step = next,
                            Err(reason) => {
                                staged.verify_step = StagedVerifyStep::NotStarted;
                                return StagedSelectionPoll::Failed(reason);
                            }
                        }
                    }
                }
                StagedVerifyStep::WaitingAudio {
                    target_audio,
                    deadline,
                } => {
                    let current = staged.mpv.observed_tracks();
                    let matched = match target_audio {
                        Some(id) => current.iter().any(|t| {
                            t.kind == okp_mpv::TrackKind::Audio && t.id == id && t.selected
                        }),
                        None => !current
                            .iter()
                            .any(|t| t.kind == okp_mpv::TrackKind::Audio && t.selected),
                    };
                    if matched {
                        match start_staged_external_subs(&staged.mpv, preserved) {
                            Ok(next) => staged.verify_step = next,
                            Err(reason) => {
                                staged.verify_step = StagedVerifyStep::WaitingAudio {
                                    target_audio,
                                    deadline,
                                };
                                return StagedSelectionPoll::Failed(reason);
                            }
                        }
                    } else if Instant::now() >= deadline {
                        staged.verify_step = StagedVerifyStep::WaitingAudio {
                            target_audio,
                            deadline,
                        };
                        return StagedSelectionPoll::Failed(
                            "staged audio selection did not take effect".to_owned(),
                        );
                    } else {
                        staged.verify_step = StagedVerifyStep::WaitingAudio {
                            target_audio,
                            deadline,
                        };
                        return StagedSelectionPoll::Pending;
                    }
                }
                StagedVerifyStep::WaitingExternalSubs {
                    added_paths,
                    deadline,
                } => {
                    let current = staged.mpv.observed_tracks();
                    let all_present = added_paths.iter().all(|path| {
                        current.iter().any(|t| {
                            t.kind == okp_mpv::TrackKind::Subtitle
                                && t.external
                                && t.external_filename.as_deref() == Some(path.as_str())
                        })
                    });
                    if all_present {
                        match start_staged_subtitle_selection(&staged.mpv, preserved) {
                            Ok(next) => staged.verify_step = next,
                            Err(reason) => {
                                staged.verify_step = StagedVerifyStep::WaitingExternalSubs {
                                    added_paths,
                                    deadline,
                                };
                                return StagedSelectionPoll::Failed(reason);
                            }
                        }
                    } else if Instant::now() >= deadline {
                        staged.verify_step = StagedVerifyStep::WaitingExternalSubs {
                            added_paths,
                            deadline,
                        };
                        return StagedSelectionPoll::Failed(
                            "staged external subtitle failed to become ready".to_owned(),
                        );
                    } else {
                        staged.verify_step = StagedVerifyStep::WaitingExternalSubs {
                            added_paths,
                            deadline,
                        };
                        return StagedSelectionPoll::Pending;
                    }
                }
                StagedVerifyStep::WaitingSubtitleSelection {
                    primary_target,
                    secondary_target,
                    deadline,
                } => {
                    let (current_tracks, current_sec) =
                        staged.mpv.observed_tracks_and_secondary_subtitle();
                    let primary_ok = match primary_target {
                        None => true,
                        Some(Some(id)) => current_tracks.iter().any(|t| {
                            t.kind == okp_mpv::TrackKind::Subtitle
                                && t.id == id
                                && t.selected
                                && current_sec != Some(id)
                        }),
                        Some(None) => !current_tracks.iter().any(|t| {
                            t.kind == okp_mpv::TrackKind::Subtitle
                                && t.selected
                                && current_sec != Some(t.id)
                        }),
                    };
                    let secondary_ok = match secondary_target {
                        None => true,
                        Some(target_sec) => current_sec == target_sec,
                    };
                    if primary_ok && secondary_ok {
                        staged.verify_step = StagedVerifyStep::Verified;
                        return StagedSelectionPoll::Ready;
                    } else if Instant::now() >= deadline {
                        staged.verify_step = StagedVerifyStep::WaitingSubtitleSelection {
                            primary_target,
                            secondary_target,
                            deadline,
                        };
                        return StagedSelectionPoll::Failed(
                            "staged subtitle selection did not take effect".to_owned(),
                        );
                    } else {
                        staged.verify_step = StagedVerifyStep::WaitingSubtitleSelection {
                            primary_target,
                            secondary_target,
                            deadline,
                        };
                        return StagedSelectionPoll::Pending;
                    }
                }
                StagedVerifyStep::Verified => {
                    staged.verify_step = StagedVerifyStep::Verified;
                    return StagedSelectionPoll::Ready;
                }
            }
        }
    }

    fn abort_staged_handoff(&self) {
        let mut guard = self
            .staged_handoff
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.take();
    }

    fn commit_staged_cutover(&self, req: &LocalHandoffLoad) -> Result<Option<i64>, String> {
        self.drain_retiring_youtube_streams();
        let active_uris = self
            .active_youtube_uris
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if !active_uris.is_empty() {
            okp_core::youtube_stream::snapshot_warm_handoffs(
                &active_uris,
                self.current_playback_fraction(),
            );
        }
        // Drop the staged handle now so OS pagecache keeps local pages warm for cutover.
        self.abort_staged_handoff();

        let options = crate::local_handoff::build_file_local_options(req);
        let moved_uris = {
            let mut active = self
                .active_youtube_uris
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *active)
        };
        let prev_stream_urls = std::mem::take(
            &mut *self
                .active_youtube_stream_urls
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        if !moved_uris.is_empty() {
            *self
                .retiring_youtube_uris
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = moved_uris;
        }
        let prev_source = self
            .last_media_source
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();

        let observed = self.mpv.observed_playback_state();
        if observed.paused != req.paused {
            let _ = self.mpv.set_paused(req.paused);
        }
        let target_speed = req.speed.clamp(0.25, 4.0);
        if observed
            .speed
            .is_none_or(|current| (current - target_speed).abs() > 1e-4)
        {
            let _ = self.mpv.set_speed(target_speed);
        }

        self.set_tracked_media_source(Some(req.local_path.clone()));
        match self
            .mpv
            .load_with_file_options_sync(&req.local_path.to_string_lossy(), &options)
        {
            Ok(entry) => Ok(entry),
            Err(error) => {
                let restored = {
                    let mut retiring = self
                        .retiring_youtube_uris
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    std::mem::take(&mut *retiring)
                };
                if !restored.is_empty() {
                    let mut active = self
                        .active_youtube_uris
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    if active.is_empty() {
                        *active = restored;
                        *self
                            .active_youtube_stream_urls
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner) = prev_stream_urls;
                    } else {
                        okp_core::youtube_stream::cancel_handoffs(&restored);
                    }
                }
                self.set_tracked_media_source(prev_source);
                Err(error.to_string())
            }
        }
    }

    fn youtube_handoff_refusal(&self) -> Option<u16> {
        let uris = self
            .active_youtube_uris
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if uris.is_empty() {
            return None;
        }
        okp_core::youtube_stream::handoff_refusal(&uris)
    }

    fn set_opening_pause(&self, paused: bool, _request_id: u64) -> Result<bool, String> {
        self.mpv
            .replace_paused_sync(paused)
            .map_err(|error| error.to_string())
    }

    fn release_guest_start(&self) -> Result<(), String> {
        self.mpv
            .set_paused(false)
            .map_err(|error| error.to_string())
    }

    fn hold_at_end(&self, hold: bool) {
        if let Err(error) = self.mpv.hold_at_end(hold) {
            eprintln!("[okp-session] the end of the file could not be held: {error}");
        }
    }

    fn web_end(&self) -> WebEnd {
        self.mpv.web_end()
    }

    fn last_place(&self) -> Option<f64> {
        self.mpv.last_place()
    }

    fn place_before_seek(&self) -> Option<f64> {
        self.mpv.place_before_seek()
    }

    fn start_again(&self) -> Result<(), String> {
        self.mpv.start_again().map_err(|error| error.to_string())
    }

    fn started_again(&self) {
        self.mpv.started_again();
    }

    fn stop_for_resolution(&self) {
        self.cancel_active_youtube_streams(true);
        let _ = self.mpv.stop_sync();
    }

    fn apply_resolved_chapters(&self, chapters: &[ResolvedChapter]) {
        let chapters: Vec<_> = chapters
            .iter()
            .map(|chapter| (chapter.start, chapter.title.as_deref()))
            .collect();
        let _ = self.mpv.set_chapters(&chapters);
    }

    fn add_external_audio(&self, path: &str, title: &str, select: bool) -> Result<(), String> {
        let flag = if select { "select" } else { "auto" };
        self.mpv
            .command_async_with_userdata(&["audio-add", path, flag, title], 0)
            .map_err(|error| error.to_string())
    }

    fn select_jellyfin_audio(
        &self,
        track: &okp_core::jellyfin::AudioChoice,
        request_id: u64,
    ) -> Result<(), String> {
        self.mpv
            .command_async_with_userdata(
                &[
                    "audio-add",
                    &track.uri,
                    "cached",
                    &track.title,
                    &track.language,
                ],
                request_id,
            )
            .map_err(|e| e.to_string())
    }

    fn set_audio_device_hold(&self, held: bool) -> Result<(), String> {
        if !self.holds_audio_device {
            return Ok(());
        }
        // The output reads the option when it opens, so reopen it. Commands run
        // in order: the reload sees the new value, and so does a resume or an
        // open the session forwards next.
        self.mpv
            .command_async_with_userdata(
                &[
                    "set",
                    okp_core::audio_device_hold::STREAM_SILENCE_OPTION,
                    if held { "yes" } else { "no" },
                ],
                0,
            )
            .and_then(|()| self.mpv.command_async_with_userdata(&["ao-reload"], 0))
            .map_err(|error| error.to_string())
    }

    fn set_audio_graph(&self, graph: &str) -> Result<(), String> {
        self.mpv
            .command_async_with_userdata(&["set", "file-local-options/lavfi-complex", graph], 0)
            .map_err(|error| error.to_string())
    }

    fn frame_step(&self, forward: bool, request_id: u64) -> Result<(), String> {
        let result = if forward {
            self.mpv.frame_step_async_with_userdata(request_id)
        } else {
            self.mpv.frame_back_step_async_with_userdata(request_id)
        };
        result.map_err(|error| error.to_string())
    }

    fn toggle_ab_loop(&self) -> Result<AbLoopState, String> {
        crate::seek_details::toggle_mpv_ab_loop(&self.mpv).map_err(|error| error.to_string())
    }

    fn set_ab_loop(&self, start: f64, end: f64) -> Result<(), String> {
        // The pump may still be delivering the previous clear when the user
        // has just set A. Check mpv itself before changing either endpoint.
        let current = self.mpv.ab_loop_state().map_err(|e| e.to_string())?;
        if current.a.is_some() || current.b.is_some() {
            return Err("Clear the active A–B loop before rehearsing".to_owned());
        }
        self.mpv
            .set_ab_loop(start, end)
            .map_err(|error| error.to_string())
    }

    fn set_ab_loop_points(&self, a: Option<f64>, b: Option<f64>) -> Result<(), String> {
        match (a, b) {
            (Some(start), Some(end)) => self
                .mpv
                .set_ab_loop(start, end)
                .map_err(|error| error.to_string()),
            (Some(start), None) => {
                self.mpv
                    .command_async_with_userdata(&["set", "ab-loop-b", "no"], 0)
                    .map_err(|error| error.to_string())?;
                self.mpv
                    .command_async_with_userdata(&["set", "ab-loop-a", &format!("{start:.6}")], 0)
                    .map_err(|error| error.to_string())
            }
            (None, Some(end)) => {
                self.mpv
                    .command_async_with_userdata(&["set", "ab-loop-a", "no"], 0)
                    .map_err(|error| error.to_string())?;
                self.mpv
                    .command_async_with_userdata(&["set", "ab-loop-b", &format!("{end:.6}")], 0)
                    .map_err(|error| error.to_string())
            }
            (None, None) => self.mpv.clear_ab_loop().map_err(|error| error.to_string()),
        }
    }

    fn ab_loop_writes(&self) -> u64 {
        self.mpv.ab_loop_writes()
    }

    fn clear_ab_loop(&self) -> Result<AbLoopState, String> {
        self.mpv
            .clear_ab_loop()
            .map_err(|error| error.to_string())?;
        self.mpv.ab_loop_state().map_err(|error| error.to_string())
    }

    fn screenshot_raw(&self, include_subtitles: bool, request_id: u64) -> Result<(), String> {
        self.mpv
            .screenshot_raw_async_with_userdata(include_subtitles, request_id)
            .map_err(|error| error.to_string())
    }

    fn preload_jellyfin_subtitle(
        &self,
        path: &str,
        title: &str,
        language: &str,
    ) -> Result<(), String> {
        self.mpv
            .add_server_subtitle(path, title, language)
            .map_err(|error| error.to_string())
    }

    fn subtitle_and_delay_now(&self) -> Option<(Option<i64>, f64)> {
        self.mpv.subtitle_and_delay_now()
    }

    fn subtitles_and_delay_now(&self) -> Option<([Option<i64>; 2], f64)> {
        self.mpv.subtitles_and_delay_now()
    }

    fn select_secondary_subtitle(&self, id: Option<i64>) -> Result<(), String> {
        self.mpv
            .select_secondary_subtitle(id)
            .map_err(|error| error.to_string())
    }

    fn set_subtitle_style(&self, options: &[(&str, &str)]) -> Result<(), String> {
        self.mpv
            .set_subtitle_style(options)
            .map_err(|error| error.to_string())
    }

    fn expect_subtitles(&self, given: Option<okp_mpv::AskGiven>) {
        self.mpv.expect_subtitles(given);
    }

    fn offers_subtitle_text_direction(&self) -> bool {
        self.mpv.offers_subtitle_text_direction()
    }

    fn set_subtitle_layout(&self, layout: SubtitleLayout) -> Result<(), String> {
        self.mpv
            .set_subtitle_layout(layout)
            .map_err(|error| error.to_string())
    }

    fn set_subtitle_layout_beside(
        &self,
        layout: SubtitleLayout,
        staying: okp_mpv::SubtitlePlace,
        choosing: Option<i64>,
    ) -> Result<(), String> {
        self.mpv
            .set_subtitle_layout_beside(layout, staying, choosing)
            .map_err(|error| error.to_string())
    }

    fn subtitle_layout(&self) -> SubtitleLayout {
        self.mpv.subtitle_layout()
    }

    fn set_subtitle_position(&self, position: f64) -> Result<(), String> {
        let clamped = position.clamp(0.0, 100.0);
        *self
            .base_subtitle_position
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = clamped;
        self.apply_effective_subtitle_position()
    }

    fn set_subtitle_language_preference(&self, languages: &str) -> Result<(), String> {
        self.mpv
            .set_subtitle_language_preference(languages)
            .map_err(|error| error.to_string())
    }

    fn set_external_subtitle_autoload(&self, enabled: bool) -> Result<(), String> {
        self.mpv
            .set_external_subtitle_autoload(enabled)
            .map_err(|error| error.to_string())
    }

    fn seek_subtitle_cue(&self, step: i32, request_id: u64) -> Result<(), String> {
        self.mpv
            .seek_subtitle_cue_async_with_userdata(step, request_id)
            .map_err(|error| error.to_string())
    }

    fn deband_option(&self) -> Option<String> {
        self.mpv.deband_option().ok().flatten()
    }

    fn set_deband_option(&self, value: &str) -> Result<(), String> {
        self.mpv
            .set_deband_option(value)
            .map_err(|error| error.to_string())
    }

    fn set_hardware_decoder(&self, value: &str) -> Result<(), String> {
        self.mpv.set_hwdec(value).map_err(|error| error.to_string())
    }

    fn set_picture_adjustment(
        &self,
        adjustment: PictureAdjustment,
        value: f64,
    ) -> Result<(), String> {
        self.mpv
            .set_picture_adjustment(adjustment, value)
            .map_err(|error| error.to_string())
    }

    fn set_video_geometry(&self, geometry: VideoGeometry) -> Result<(), String> {
        self.mpv
            .apply_video_geometry(geometry)
            .map_err(|error| error.to_string())
    }

    fn observe(&self) -> Observation {
        let engine = &self.mpv;
        let (playback, diagnostics) = engine.observed_playback_with_diagnostics();
        let (tracks, secondary_subtitle_id) = engine.observed_tracks_and_secondary_subtitle();
        let mut audio_output = engine.observed_audio_output();
        if self.normalization_requires_tags {
            audio_output.normalization = audio_output.replaygain;
        }
        let media = engine.observed_media_info();
        let (ab_loop, ab_loop_writes) = engine.observed_ab_loop_with_writes();
        let video_codec = crate::local_handoff::extract_video_codec(media.as_ref());
        let video_transfer = media
            .as_ref()
            .and_then(|info| {
                info.sections
                    .iter()
                    .find(|section| section.title == "Video")
            })
            .and_then(|section| section.rows.iter().find(|row| row.label == "Transfer"))
            .map(|row| row.value.clone());
        Observation {
            playback,
            engine_position: engine.observed_engine_position(),
            end: engine.observed_end(),
            subtitle_delay: engine.observed_subtitle_delay(),
            subtitle_scale: Some(engine.observed_subtitle_scale()),
            secondary_subtitle_id,
            buffering: diagnostics.paused_for_cache,
            seeking: diagnostics.seeking,
            arriving: diagnostics.arriving(),
            waiting_for_playback: diagnostics.seeking || diagnostics.core_idle,
            buffering_percent: diagnostics.cache_buffering_state,
            tracks,
            chapters: engine.observed_chapters(),
            title: media.map(|info| info.title),
            video_codec,
            video_decoder: diagnostics.hwdec_current,
            video_transfer,
            video: engine.observed_video_dimensions(),
            audio_metadata: engine.observed_audio_metadata(),
            audio_output,
            audio_delay: engine.observed_audio_delay(),
            ab_loop,
            ab_loop_writes,
        }
    }

    fn inspect_media_info(&self) -> Option<(i64, okp_mpv::MediaInfo)> {
        let (entry, mut info) = self.mpv.inspect_media_info()?;
        // Only a shell that draws through the render context presents frames.
        if self.renderer().is_some() {
            let now = Instant::now();
            let presentation = self.presentation();
            match info
                .sections
                .iter_mut()
                .find(|section| section.title == "Playback")
            {
                Some(section) => presentation.add_rows(section, now),
                None => {
                    let mut section = okp_core::media_info::InfoSection::new("Playback");
                    presentation.add_rows(&mut section, now);
                    info.sections.push(section);
                }
            }
        }
        Some((entry, info))
    }

    fn apply_audio_setting(&self, edit: &AudioSettingsEdit) -> Result<(), String> {
        crate::audio_settings::apply_mpv_setting(&self.mpv, self.normalization_requires_tags, edit)
    }

    fn normalization_requires_tags(&self) -> bool {
        self.normalization_requires_tags
    }

    fn take_events(&self) -> Vec<EntryEvent> {
        self.mpv.take_lifecycle_events_with_entries()
    }

    fn set_listener(&self, listener: Option<ChangeListener>) {
        *self
            .observation_listener
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = listener.clone();
        self.mpv.set_observation_listener(listener);
    }

    fn diagnostics(&self) -> EngineDiagnostics {
        EngineDiagnostics {
            mpv_version: self.mpv_version.clone(),
            ffmpeg_version: self.ffmpeg_version.clone(),
            render_api: self.renderer().as_ref().map(|_| RenderApi::OpenGl),
            hardware_decode: self.mpv.observed_playback_diagnostics().hwdec_current,
        }
    }

    fn set_subtitle_clearance(&self, surface_height: f64, obscured_bottom: f64) -> bool {
        if !surface_height.is_finite() || surface_height <= 0.0 || !obscured_bottom.is_finite() {
            return false;
        }
        *self
            .last_clearance
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some((surface_height, obscured_bottom));
        self.apply_effective_subtitle_position().is_ok()
    }

    fn set_secondary_subtitle_clearance(&self, reference_height: f64, obscured_top: f64) -> bool {
        let next = okp_core::subtitle_lift::legacy_secondary_margin(
            self.base_subtitle_margin,
            reference_height,
            obscured_top,
        );
        let mut margin = self
            .subtitle_margin
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if next != *margin {
            if self.mpv.set_subtitle_margin_y_async(next).is_err() {
                return false;
            }
            *margin = next;
        }
        true
    }

    fn render_create(&self, on_update: RenderUpdate) -> Result<(), String> {
        let mut renderer = self.renderer();
        if renderer.is_none() {
            // SAFETY: the renderer lives in `self.renderer`, which is dropped
            // before `self.mpv`.
            let created = unsafe { self.mpv.create_opengl_renderer(on_update) };
            *renderer = Some(created.map_err(|error| error.to_string())?);
        }
        Ok(())
    }

    fn render_update(&self) -> bool {
        self.renderer().as_mut().is_some_and(OpenGlRenderer::update)
    }

    fn render(&self, width: i32, height: i32) -> Result<(), String> {
        match self.renderer().as_mut() {
            Some(renderer) => renderer
                .draw(width, height)
                .map_err(|error| error.to_string()),
            None => Err("the render context has not been created".to_owned()),
        }
    }

    fn render_report_swap(&self) -> u64 {
        let (swaps, presented) = match self.renderer().as_mut() {
            Some(renderer) => (renderer.report_swap(), renderer.presented_frames()),
            None => return 0,
        };
        let now = Instant::now();
        let mut presentation = self.presentation();
        if presentation.sample(presented, now) && presentation.logging() {
            let diagnostics = self.mpv.observed_playback_diagnostics();
            presentation.write_line(
                now,
                LogContext {
                    vo_drops: diagnostics.vo_drops,
                    decoder_drops: diagnostics.decoder_drops,
                    position: self.mpv.observed_playback_state().time_pos,
                },
            );
        }
        swaps
    }

    fn render_destroy(&self) {
        self.renderer().take();
    }
}

fn seek_flags(mode: SeekMode, precision: SeekPrecision) -> &'static str {
    match (mode, precision) {
        (SeekMode::Absolute, SeekPrecision::Exact) => "absolute+exact",
        (SeekMode::Absolute, SeekPrecision::Keyframe) => "absolute+keyframes",
        (SeekMode::Relative, SeekPrecision::Exact) => "relative+exact",
        (SeekMode::Relative, SeekPrecision::Keyframe) => "relative+keyframes",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::MpvOption;
    use okp_core::app::AppIdentity;

    #[test]
    fn only_finite_youtube_pages_get_the_vod_cache_and_parallel_streams() {
        let mut stream = okp_core::url_resolver::parse_yt_dlp_json(
            r#"{"duration":60,"url":"https://cdn.example/movie.mp4"}"#,
            "https://youtu.be/fixture0001",
        )
        .unwrap();
        let cache = youtube_cache_options(&[]);
        let mut options = Vec::new();
        assert_eq!(
            resolved_target(&stream, &cache, &mut options),
            stream.media_url
        );
        assert!(options.contains(&("cache-pause-initial", "yes".into())));
        assert!(!options.iter().any(|(name, _)| *name == "pause"));

        let audio = "https://cdn.example/track.m4a";
        stream.audio_url = Some(audio.to_owned());
        options.clear();
        let target = resolved_target(&stream, &cache, &mut options);
        assert!(target.starts_with("edl://"));
        assert!(options.contains(&("force-media-title", "YouTube".into())));
        assert!(!options.iter().any(|(name, _)| *name == "audio-file"));

        for (page, live, duration) in [
            ("https://youtube.com/live/fixture0001", true, Some(60.0)),
            ("https://youtu.be/fixture0001", false, None),
            ("https://youtube.com.example/watch", false, Some(60.0)),
        ] {
            stream.original_url = page.into();
            stream.is_live = live;
            stream.duration = duration;
            options.clear();
            assert_eq!(
                resolved_target(&stream, &cache, &mut options),
                stream.media_url
            );
            assert_eq!(options, [("audio-file", audio.to_owned())]);
        }
    }

    #[test]
    fn youtube_cache_respects_explicit_startup_choices() {
        assert!(youtube_cache_options(&[("cache".into(), "no".into())]).is_empty());
        assert_eq!(
            youtube_cache_options(&[("cache-pause".into(), "no".into())]),
            [("cache", "yes".to_owned())]
        );
        let options = youtube_cache_options(&[
            ("cache".into(), "auto".into()),
            ("cache-pause-wait".into(), "0.5".into()),
            ("demuxer-max-bytes".into(), "4000000".into()),
        ]);
        assert_eq!(options, [("cache-pause-initial", "yes".to_owned())]);
        assert!(
            youtube_cache_options(&[
                ("cache".into(), "yes".into()),
                ("cache-pause-initial".into(), "no".into()),
                ("cache-pause-wait".into(), "2".into()),
            ])
            .is_empty()
        );
    }

    #[test]
    fn jellyfin_buffers_both_directions_without_spooling_or_delaying_startup() {
        let options = jellyfin_cache_options(&[]);
        for (name, value) in [
            ("cache", "yes"),
            ("cache-secs", "20"),
            ("demuxer-max-bytes", "134217728"),
            ("demuxer-max-back-bytes", "67108864"),
            ("cache-pause-initial", "no"),
            ("cache-on-disk", "no"),
        ] {
            assert!(options.contains(&(name, value.to_owned())));
        }
        let tuned = jellyfin_cache_options(&[
            ("cache".into(), "no".into()),
            ("demuxer-max-bytes".into(), "8388608".into()),
            ("cache-on-disk".into(), "yes".into()),
        ]);
        assert!(
            !tuned
                .iter()
                .any(|(name, _)| matches!(*name, "cache" | "demuxer-max-bytes"))
        );
        assert!(tuned.contains(&("cache-on-disk", "no".into())));
    }

    #[test]
    fn shell_options_follow_and_override_the_session_defaults() {
        let config = SessionConfig {
            schema_version: crate::protocol::SCHEMA_VERSION,
            app: AppIdentity {
                name: "OK Player".to_owned(),
                platform: okp_core::app::Platform::MacOs,
            },
            data_dir: "/data".into(),
            config_dir: "/config".into(),
            cache_dir: "/cache".into(),
            hwdec: None,
            mpv_options: vec![MpvOption {
                name: "input-vo-keyboard".to_owned(),
                value: "yes".to_owned(),
            }],
            shell_commands: Vec::new(),
        };
        let options = engine_options(&config);
        let last = options
            .iter()
            .rposition(|(name, _)| name == "input-vo-keyboard")
            .expect("the shell option is passed on");
        assert_eq!(options[last].1, "yes");
        assert_eq!(last, options.len() - 1, "shell options come last and win");
        assert!(options.contains(&("input-default-bindings".to_owned(), "no".to_owned())));
    }

    fn config_for(platform: okp_core::app::Platform, mpv_options: Vec<MpvOption>) -> SessionConfig {
        SessionConfig {
            schema_version: crate::protocol::SCHEMA_VERSION,
            app: AppIdentity {
                name: "OK Player".to_owned(),
                platform,
            },
            data_dir: "/data".into(),
            config_dir: "/config".into(),
            cache_dir: "/cache".into(),
            hwdec: None,
            mpv_options,
            shell_commands: Vec::new(),
        }
    }

    fn stream_silence(options: &[(String, String)]) -> Vec<&str> {
        options
            .iter()
            .filter(|(name, _)| name == "audio-stream-silence")
            .map(|(_, value)| value.as_str())
            .collect()
    }

    #[test]
    fn macos_holds_the_audio_device_through_seeks() {
        // CoreAudio stops its output unit on every seek; holding it keeps a
        // karaoke line click from interrupting the music (#1187).
        let macos = config_for(okp_core::app::Platform::MacOs, Vec::new());
        assert!(holds_audio_device(&macos, &[]));
        // It starts released, so a file that opens paused leaves the device alone.
        assert!(stream_silence(&engine_options(&macos)).is_empty());

        let linux = config_for(okp_core::app::Platform::Linux, Vec::new());
        assert!(!holds_audio_device(&linux, &[]));
    }

    #[test]
    fn a_users_stream_silence_choice_is_left_alone() {
        let own = config_for(
            okp_core::app::Platform::MacOs,
            vec![MpvOption {
                name: "audio-stream-silence".to_owned(),
                value: "no".to_owned(),
            }],
        );
        assert_eq!(stream_silence(&engine_options(&own)), ["no"]);
        assert!(!holds_audio_device(&own, &[]));

        let macos = config_for(okp_core::app::Platform::MacOs, Vec::new());
        let startup = [("audio-stream-silence".to_owned(), "no".to_owned())];
        assert!(!holds_audio_device(&macos, &startup));
    }

    #[test]
    fn silent_audio_output_does_not_hold_a_device() {
        for ao in ["null", "none", "no", ""] {
            let silent = config_for(
                okp_core::app::Platform::MacOs,
                vec![MpvOption {
                    name: "ao".to_owned(),
                    value: ao.to_owned(),
                }],
            );
            assert!(!holds_audio_device(&silent, &[]), "ao={ao}");
        }
        let macos = config_for(okp_core::app::Platform::MacOs, Vec::new());
        let startup = [("ao".to_owned(), "null".to_owned())];
        assert!(!holds_audio_device(&macos, &startup));

        let coreaudio = config_for(
            okp_core::app::Platform::MacOs,
            vec![MpvOption {
                name: "ao".to_owned(),
                value: "coreaudio".to_owned(),
            }],
        );
        assert!(holds_audio_device(&coreaudio, &[]));
    }

    #[test]
    fn seek_flags_cover_mode_and_precision() {
        assert_eq!(
            seek_flags(SeekMode::Relative, SeekPrecision::Keyframe),
            "relative+keyframes"
        );
        assert_eq!(
            seek_flags(SeekMode::Absolute, SeekPrecision::Exact),
            "absolute+exact"
        );
    }

    #[test]
    fn youtube_vod_direct_streams_wrap_into_okpyt_edl_while_manifests_and_other_hosts_keep_original_url()
     {
        let vod = okp_core::url_resolver::parse_yt_dlp_json(
            r#"{"duration":60,"requested_formats":[
                {"url":"https://v1.googlevideo.com/videoplayback?itag=299","vcodec":"avc1","acodec":"none","ext":"mp4","filesize":1000},
                {"url":"https://v2.googlevideo.com/videoplayback?itag=140","vcodec":"none","acodec":"mp4a","ext":"m4a","filesize":500}
            ]}"#,
            "https://youtu.be/fixture0001",
        )
        .unwrap();
        let cache = youtube_cache_options(&[]);
        let stream = youtube_stream_options(&[]);
        let mut options = Vec::new();
        let (target, uris) = resolved_engine_target(
            &vod,
            &cache,
            &stream,
            &mut options,
            None,
            None,
            Some("mpv 0.41.0"),
            None,
            false,
        );
        assert!(target.starts_with("edl://"));
        assert!(target.contains("okpyt://"));
        assert_eq!(uris.len(), 2);
        okp_core::youtube_stream::cancel_handoffs(&uris);
        assert!(options.contains(&("load-unsafe-playlists", "yes".into())));
        assert!(options.contains(&("demuxer-lavf-o", "protocol_whitelist=okp_none".into())));
        assert!(options.contains(&("demuxer-max-bytes", "134217728".into())));
        assert!(options.contains(&("demuxer-max-back-bytes", "67108864".into())));
        assert!(options.contains(&("cache-on-disk", "no".into())));

        for version in [Some("mpv 0.36.0"), Some("0.39.0"), None] {
            options.clear();
            let (_, uris) = resolved_engine_target(
                &vod,
                &cache,
                &stream,
                &mut options,
                None,
                None,
                version,
                None,
                false,
            );
            okp_core::youtube_stream::cancel_handoffs(&uris);
            assert!(!options.iter().any(|(k, _)| *k == "load-unsafe-playlists"));
        }
        let hls = okp_core::url_resolver::parse_yt_dlp_json(
            r#"{"duration":60,"url":"https://manifest.googlevideo.com/api/manifest/hls_playlist/index.m3u8"}"#,
            "https://youtu.be/fixture0001",
        )
        .unwrap();
        options.clear();
        let (hls_target, hls_uris) = resolved_engine_target(
            &hls,
            &cache,
            &stream,
            &mut options,
            None,
            Some("scope-a"),
            Some("mpv 0.41.0"),
            None,
            false,
        );
        assert_eq!(hls_target, hls.media_url);
        assert!(hls_uris.is_empty());
        assert!(!hls_target.contains("okpyt://"));
        assert!(!options.iter().any(|(k, _)| *k == "load-unsafe-playlists"));
        assert!(!options.iter().any(|(k, _)| *k == "demuxer-lavf-o"));

        let arbitrary = okp_core::url_resolver::parse_yt_dlp_json(
            r#"{"duration":60,"requested_formats":[
                {"url":"https://cdn.example.invalid/googlevideo.com/v.mp4","vcodec":"avc1","acodec":"none","ext":"mp4","filesize":1000},
                {"url":"https://cdn.example.invalid/googlevideo.com/a.m4a","vcodec":"none","acodec":"mp4a","ext":"m4a","filesize":500}
            ]}"#,
            "https://youtu.be/fixture0001",
        )
        .unwrap();
        options.clear();
        let (arb_target, arb_uris) = resolved_engine_target(
            &arbitrary,
            &cache,
            &stream,
            &mut options,
            None,
            Some("scope-a"),
            Some("mpv 0.41.0"),
            None,
            false,
        );
        assert!(arb_uris.is_empty());
        assert!(!arb_target.contains("okpyt://"));
        assert!(!options.iter().any(|(k, _)| *k == "load-unsafe-playlists"));
        assert!(!options.iter().any(|(k, _)| *k == "demuxer-lavf-o"));
    }

    #[test]
    fn loopback_okpyt_requires_explicit_allow_flag() {
        let loopback = okp_core::url_resolver::parse_yt_dlp_json(
            r#"{"duration":60,"url":"http://127.0.0.1:4567/vod.mp4"}"#,
            "https://youtu.be/fixture0002",
        )
        .unwrap();
        let cache = youtube_cache_options(&[]);
        let stream = youtube_stream_options(&[]);
        let mut options = Vec::new();
        let (prod_target, prod_uris) = resolved_engine_target(
            &loopback,
            &cache,
            &stream,
            &mut options,
            None,
            Some("scope-a"),
            Some("mpv 0.41.0"),
            None,
            false,
        );
        assert!(prod_uris.is_empty());
        assert!(!prod_target.starts_with("okpyt://"));

        options.clear();
        let (test_target, test_uris) = resolved_engine_target(
            &loopback,
            &cache,
            &stream,
            &mut options,
            None,
            Some("scope-a"),
            Some("mpv 0.41.0"),
            None,
            true,
        );
        assert_eq!(test_uris.len(), 1);
        assert!(test_target.starts_with("okpyt://"));
        okp_core::youtube_stream::cancel_handoffs(&test_uris);
    }

    #[test]
    fn a_partial_copy_loads_with_its_audio_beside_it_and_an_end_at_what_is_on_disk() {
        let audio = Path::new("/cache/staging/job/media.f251.webm");
        assert_eq!(
            partial_replay_options(audio, Some(42.5), Some(310.0)),
            [
                ("ytdl", "no".to_owned()),
                (
                    "audio-file",
                    "/cache/staging/job/media.f251.webm".to_owned()
                ),
                ("start", "42.5".to_owned()),
                ("end", "310".to_owned()),
            ]
        );
        // A video that is whole on disk, opened at its start: no limit and no seek.
        assert_eq!(
            partial_replay_options(audio, None, None),
            [
                ("ytdl", "no".to_owned()),
                (
                    "audio-file",
                    "/cache/staging/job/media.f251.webm".to_owned()
                ),
            ]
        );
    }
}

#[cfg(test)]
mod youtube_vod;
