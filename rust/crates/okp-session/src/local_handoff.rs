//! In-session local handoff state snapshot, file-local option generation, and
//! track/sync restoration when transitioning live playback to a verified cached copy.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use okp_core::ab_loop::AbLoopPoints;
use okp_core::replay_cache::{PinnedReplayCandidate, QuarantineVersion};
use okp_core::replay_handoff::{
    FileRevision, SelectedTrackIntent, TrackDescriptor, durations_compatible,
    is_transient_verify_io_error, match_preserved_track_excluding, open_regular_nofollow,
};
use okp_core::url_resolver::ResolvedChapter;
use okp_core::video_geometry::VideoGeometry as VideoTransform;

use crate::engine::{Engine, Observation};
use crate::protocol::{
    AudioSettingsAction, Command, SeekMode, SeekPrecision, TrackKind, media_position,
};
use crate::tracks::TrackState;

const HANDOFF_SUBTITLE_WAIT: Duration = Duration::from_secs(2);
const LOCAL_PREPROBE_TIMEOUT: Duration = Duration::from_secs(5);
const LOCAL_PREPROBE_SETTLE: Duration = Duration::from_millis(150);
const LOCAL_PREPROBE_POLL: Duration = Duration::from_millis(10);

/// Engine request to replace the currently streaming URL with a verified local
/// Replay Cache file while preserving exact playback state via file-local options.
#[derive(Debug, Clone)]
pub(crate) struct LocalHandoffLoad {
    pub(crate) local_path: PathBuf,
    pub(crate) start_seconds: f64,
    pub(crate) paused: bool,
    pub(crate) speed: f64,
    pub(crate) title: Option<String>,
    pub(crate) chapters_ffmetadata: Option<String>,
    pub(crate) audio_off: bool,
    pub(crate) subtitle_off: bool,
}

/// Complete playback state captured immediately prior to a local handoff load
/// so both seamless restoration and clean online rollback have full fidelity.
#[derive(Debug, Clone)]
pub(crate) struct PreservedPlaybackState {
    pub(crate) position: f64,
    pub(crate) paused: bool,
    pub(crate) speed: f64,
    pub(crate) video_height: Option<u64>,
    pub(crate) active_has_video: bool,
    pub(crate) active_has_audio: bool,
    pub(crate) audio_intent: Option<SelectedTrackIntent>,
    pub(crate) subtitle_intent: SelectedTrackIntent,
    pub(crate) secondary_subtitle_intent: SelectedTrackIntent,
    pub(crate) external_subtitles: Vec<String>,
    pub(crate) subtitle_delay: f64,
    pub(crate) subtitle_scale: Option<f64>,
    pub(crate) audio_delay: f64,
    pub(crate) ab_loop: AbLoopPoints,
    pub(crate) chapters: Vec<ResolvedChapter>,
    pub(crate) title: Option<String>,
    pub(crate) video_transform: VideoTransform,
}

/// Active audio/subtitle selection intent snapshot prior to local handoff.
#[derive(Debug, Clone)]
pub(crate) struct ActiveTrackIntents {
    pub(crate) active_has_audio: bool,
    pub(crate) audio_intent: Option<SelectedTrackIntent>,
    pub(crate) subtitle_intent: SelectedTrackIntent,
    pub(crate) secondary_subtitle_intent: SelectedTrackIntent,
    pub(crate) external_subtitles: Vec<String>,
}

/// Demuxed metadata and track layout discovered by probing a local cached file
/// in an isolated headless libmpv instance before committing handoff.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LocalProbedMedia {
    pub(crate) duration_secs: Option<f64>,
    pub(crate) video_height: Option<u64>,
    pub(crate) video_codec: Option<String>,
    pub(crate) container_fps: Option<f64>,
    pub(crate) has_video: bool,
    pub(crate) has_audio: bool,
    pub(crate) audio_tracks: Vec<TrackDescriptor>,
    pub(crate) subtitle_tracks: Vec<TrackDescriptor>,
}

/// Failure outcome from [`probe_local_media_with_mpv_detailed`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LocalPreProbeError {
    Cancelled,
    Transient(String),
    InvalidMedia(String),
}

/// Seek queued while cutover to the verified local file is in flight.
#[derive(Debug, Clone)]
pub(crate) struct PendingSwitchSeek {
    pub(crate) target: Option<f64>,
    pub(crate) delta: f64,
    pub(crate) mode: SeekMode,
    pub(crate) precision: SeekPrecision,
    pub(crate) request_id: u64,
}

/// Playback control action queued while cutover to the local file is in flight.
#[derive(Debug, Clone)]
pub(crate) enum PendingSwitchAction {
    SetPaused {
        paused: bool,
        request_id: u64,
    },
    SetSpeed {
        speed: f64,
        request_id: u64,
    },
    SelectTrack {
        kind: TrackKind,
        id: Option<i64>,
        request_id: u64,
    },
    SelectSecondarySubtitle {
        id: Option<i64>,
        request_id: u64,
    },
    AddSubtitle {
        path: String,
        request_id: u64,
    },
    SetSubtitleDelay {
        seconds: f64,
        request_id: u64,
    },
    SetSubtitleScale {
        scale: f64,
        request_id: u64,
    },
    SetAudioDelay {
        seconds: f64,
        request_id: u64,
    },
    ToggleAbLoop {
        request_id: u64,
    },
    ClearAbLoop {
        request_id: u64,
    },
}

/// Current stage of a mid-session local handoff.
pub(crate) enum PendingLocalHandoffPhase {
    /// Target is loading and verifying at `req.start_seconds` in an isolated
    /// headless engine while live Entry 1 continues playing uninterrupted.
    Staging,
    /// Target passed staging; active cutover loadfile is in flight awaiting `FileLoaded`.
    Switching {
        previous_load: Option<i64>,
        target_entry: Option<i64>,
        pending_seeks: Vec<PendingSwitchSeek>,
        pending_actions: Vec<PendingSwitchAction>,
    },
}

/// Active transition state held across two-stage staging and cutover to the
/// verified local entry (or clean abort / rollback).
pub(crate) struct PendingLocalHandoff {
    pub(crate) url: String,
    pub(crate) format_selector: Option<String>,
    pub(crate) source_generation: u64,
    pub(crate) candidate: PinnedReplayCandidate,
    pub(crate) local_path: PathBuf,
    pub(crate) expected_revision: FileRevision,
    pub(crate) candidate_version: QuarantineVersion,
    pub(crate) expected_duration_secs: Option<f64>,
    pub(crate) expected_video_codec: Option<String>,
    pub(crate) expected_container_fps: Option<f64>,
    pub(crate) req: LocalHandoffLoad,
    pub(crate) started_at: Instant,
    pub(crate) preserved: PreservedPlaybackState,
    pub(crate) staging_structural_verified: bool,
    pub(crate) phase: PendingLocalHandoffPhase,
}

/// The files that the viewer adds while a handoff waits, until the engine has answered for each.
#[derive(Default)]
pub(crate) struct AddedFiles(Vec<AddedFile>);

struct AddedFile {
    request_id: u64,
    path: String,
    /// The handoff did not know it before.
    is_new: bool,
    /// What was to be turned on before it: by the wait for the files, and by the commit. None once the viewer
    /// has chosen something else.
    before: Option<[Option<SelectedTrackIntent>; 2]>,
}

/// The choice and the files that a commit gives back.
type Kept<'a> = (&'a mut SelectedTrackIntent, &'a mut Vec<String>);

impl AddedFiles {
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn adds(
        &mut self,
        path: &str,
        request_id: u64,
        waits: Option<&mut SelectedTrackIntent>,
        commit: Option<Kept>,
    ) {
        if waits.is_none() && commit.is_none() {
            self.0.clear();
            return;
        }
        let waits = waits.map(|it| std::mem::replace(it, SelectedTrackIntent::Auto));
        let mut is_new = false;
        let commit = commit.map(|(intent, known)| {
            is_new = !known.iter().any(|it| it == path);
            if is_new {
                known.push(path.to_owned());
            }
            let file = TrackDescriptor {
                id: 0,
                external: true,
                external_filename: Some(path.to_owned()),
                default: false,
                title: None,
                lang: None,
                codec: None,
            };
            std::mem::replace(intent, SelectedTrackIntent::Match(file))
        });
        self.0.push(AddedFile {
            request_id,
            path: path.to_owned(),
            is_new,
            before: Some([waits, commit]),
        });
    }

    /// The engine can still refuse a file, and then what was on before it is to come back.
    pub(crate) fn can_give_back(&self) -> bool {
        self.0.iter().any(|it| it.before.is_some())
    }

    /// The viewer has chosen something else. No answer changes that any more.
    pub(crate) fn chosen(&mut self) {
        for file in &mut self.0 {
            file.before = None;
        }
    }

    pub(crate) fn answered(
        &mut self,
        request_id: u64,
        refused: bool,
        waits: Option<&mut SelectedTrackIntent>,
        commit: Option<Kept>,
    ) {
        let Some(at) = self.0.iter().position(|it| it.request_id == request_id) else {
            return;
        };
        let file = self.0.remove(at);
        if !refused {
            // It is on, and no refusal of one that was added before it turns that back.
            for file in &mut self.0[..at] {
                file.before = None;
            }
            return;
        }
        let (intent, known) = commit.unzip();
        if file.is_new
            && let Some(known) = known
        {
            known.retain(|path| *path != file.path);
        }
        let Some(before) = file.before else { return };
        // The one that was added after it takes its place, and would give this back.
        if let Some(next) = self.0.get_mut(at) {
            if next.before.is_some() {
                next.before = Some(before);
            }
            return;
        }
        let [was_waiting, was_kept] = before;
        for (now, was) in [(waits, was_waiting), (intent, was_kept)] {
            if let (Some(now), Some(was)) = (now, was) {
                *now = was;
            }
        }
    }
}

/// Deferred subtitle selection wait while asynchronous `sub-add` attaches external
/// subtitle tracks onto the newly loaded local file.
pub(crate) struct PendingHandoffSubtitles {
    pub(crate) expected_external_paths: Vec<String>,
    pub(crate) subtitle_intent: SelectedTrackIntent,
    pub(crate) secondary_subtitle_intent: SelectedTrackIntent,
    pub(crate) subtitle_delay: f64,
    pub(crate) strict: bool,
    pub(crate) deadline: Instant,
}

/// Build the per-entry `file-local-options` passed to libmpv `loadfile replace`.
///
/// Global player settings (`pause`, `speed`, `audio-delay`, `sub-delay`,
/// `ab-loop-a`, `ab-loop-b`) stay outside `file-local-options` so later user
/// adjustments during cached playback remain sticky across file boundaries.
pub(crate) fn build_file_local_options(req: &LocalHandoffLoad) -> Vec<(&'static str, String)> {
    let mut options = vec![
        ("start", media_position(req.start_seconds).to_string()),
        ("hr-seek", "yes".to_owned()),
        ("hr-seek-framedrop", "yes".to_owned()),
        ("ytdl", "no".to_owned()),
    ];
    if let Some(title) = req.title.as_ref().filter(|s| !s.is_empty()) {
        options.push(("force-media-title", title.clone()));
    }
    if let Some(chapters) = req.chapters_ffmetadata.as_ref().filter(|s| !s.is_empty()) {
        options.push(("chapters-file", format!("memory://{chapters}")));
    }
    if req.audio_off {
        options.push(("aid", "no".to_owned()));
    }
    if req.subtitle_off {
        options.push(("sid", "no".to_owned()));
    }
    options
}

/// Format resolved or observed chapters into an FFmpeg metadata document for
/// libmpv's `chapters-file=memory://...`.
pub(crate) fn chapters_to_ffmetadata(
    chapters: &[ResolvedChapter],
    duration: Option<f64>,
) -> Option<String> {
    okp_core::url_resolver::chapters_to_ffmetadata(chapters, duration)
}

fn is_stream_uri(path: &str) -> bool {
    path.starts_with("okpyt://") || path.starts_with("http://") || path.starts_with("https://")
}

pub(crate) fn to_descriptor(track: &okp_mpv::Track) -> TrackDescriptor {
    TrackDescriptor {
        id: track.id,
        external: track.external,
        external_filename: track.external_filename.clone(),
        default: track.default,
        title: track.title.clone(),
        lang: track.lang.clone(),
        codec: track.codec.clone(),
    }
}

pub(crate) fn track_descriptors(
    tracks: &[okp_mpv::Track],
    kind: okp_mpv::TrackKind,
) -> Vec<TrackDescriptor> {
    tracks
        .iter()
        .filter(|track| track.kind == kind)
        .map(to_descriptor)
        .collect()
}

/// Extract the canonical video codec identifier reported inside libmpv's `MediaInfo`.
pub(crate) fn extract_video_codec(media_info: Option<&okp_mpv::MediaInfo>) -> Option<String> {
    let raw = media_info?
        .sections
        .iter()
        .find(|section| section.title == "Video")?
        .rows
        .iter()
        .find(|row| row.label == "Codec")?
        .value
        .trim();
    if raw.is_empty() {
        return None;
    }
    Some(match raw {
        "H.264 / AVC" => "h264".to_owned(),
        "H.265 / HEVC" => "hevc".to_owned(),
        other => other.to_ascii_lowercase(),
    })
}

/// Derive audio/subtitle selection intents and filter stream-backed external subtitles.
pub(crate) fn extract_active_track_intents(
    observation: &Observation,
    secondary_subtitle_id: Option<i64>,
    explicit_audio_off: bool,
) -> ActiveTrackIntents {
    let audio_tracks: Vec<&okp_mpv::Track> = observation
        .tracks
        .iter()
        .filter(|t| t.kind == okp_mpv::TrackKind::Audio)
        .collect();
    let audio_intent = if explicit_audio_off {
        Some(SelectedTrackIntent::Off)
    } else if audio_tracks.is_empty() {
        Some(SelectedTrackIntent::Auto)
    } else {
        audio_tracks
            .iter()
            .copied()
            .find(|t| t.selected)
            .map(|selected| SelectedTrackIntent::Match(to_descriptor(selected)))
    };

    let sub_tracks: Vec<&okp_mpv::Track> = observation
        .tracks
        .iter()
        .filter(|t| t.kind == okp_mpv::TrackKind::Subtitle)
        .collect();
    let subtitle_intent = if let Some(selected) = sub_tracks
        .iter()
        .copied()
        .find(|t| t.selected && Some(t.id) != secondary_subtitle_id)
    {
        SelectedTrackIntent::Match(to_descriptor(selected))
    } else {
        SelectedTrackIntent::Off
    };
    let secondary_subtitle_intent = secondary_subtitle_id
        .and_then(|sec_id| sub_tracks.iter().copied().find(|t| t.id == sec_id))
        .map(|track| SelectedTrackIntent::Match(to_descriptor(track)))
        .unwrap_or(SelectedTrackIntent::Off);

    let mut external_subtitles = Vec::new();
    for track in &sub_tracks {
        if track.external
            && let Some(path) = track.external_filename.as_deref()
            && !is_stream_uri(path)
            && !external_subtitles.iter().any(|existing| existing == path)
        {
            external_subtitles.push(path.to_owned());
        }
    }

    ActiveTrackIntents {
        active_has_audio: !audio_tracks.is_empty(),
        audio_intent,
        subtitle_intent,
        secondary_subtitle_intent,
        external_subtitles,
    }
}

/// Probe a verified local file in a throwaway headless libmpv instance with
/// structured transient vs invalid-media classification.
pub(crate) fn probe_local_media_with_mpv_detailed(
    path: &Path,
    cancelled: &AtomicBool,
) -> Result<LocalProbedMedia, LocalPreProbeError> {
    if cancelled.load(Ordering::Acquire) {
        return Err(LocalPreProbeError::Cancelled);
    }
    let file = open_regular_nofollow(path).map_err(|err| {
        if is_transient_verify_io_error(&err) {
            LocalPreProbeError::Transient(format!(
                "transient I/O error opening cached replay: {err}"
            ))
        } else {
            LocalPreProbeError::InvalidMedia(format!("unusable cached replay path: {err}"))
        }
    })?;
    let meta = file.metadata().map_err(|err| {
        if is_transient_verify_io_error(&err) {
            LocalPreProbeError::Transient(format!(
                "transient I/O error reading cached replay metadata: {err}"
            ))
        } else {
            LocalPreProbeError::InvalidMedia(format!("unusable cached replay metadata: {err}"))
        }
    })?;
    if !meta.file_type().is_file() || meta.len() == 0 {
        return Err(LocalPreProbeError::InvalidMedia(
            "cached replay is empty or not a regular file".to_owned(),
        ));
    }
    drop(file);

    let options = [
        ("ao".to_owned(), "null".to_owned()),
        ("pause".to_owned(), "yes".to_owned()),
        ("audio-display".to_owned(), "no".to_owned()),
        ("idle".to_owned(), "yes".to_owned()),
    ];
    let mut mpv = okp_mpv::Mpv::new_headless_with_options(&options)
        .map_err(|err| LocalPreProbeError::Transient(format!("mpv preprobe init failed: {err}")))?;
    mpv.start_event_pump_without_audio_devices();
    mpv.load_file(path)
        .map_err(|err| LocalPreProbeError::Transient(format!("mpv preprobe load failed: {err}")))?;

    let deadline = Instant::now() + LOCAL_PREPROBE_TIMEOUT;
    let mut file_loaded = false;
    let mut loaded_dims: Option<okp_mpv::VideoDimensions> = None;
    let mut loaded_at: Option<Instant> = None;

    loop {
        if cancelled.load(Ordering::Acquire) {
            return Err(LocalPreProbeError::Cancelled);
        }
        for event in mpv.take_lifecycle_events() {
            match event {
                okp_mpv::MpvEvent::FileLoaded { video_dimensions } => {
                    file_loaded = true;
                    if loaded_dims.is_none() {
                        loaded_dims = video_dimensions;
                    }
                    if loaded_at.is_none() {
                        loaded_at = Some(Instant::now());
                    }
                }
                okp_mpv::MpvEvent::VideoReconfig { video_dimensions } => {
                    if video_dimensions.is_some() {
                        loaded_dims = video_dimensions;
                    }
                }
                okp_mpv::MpvEvent::EndFile {
                    reason,
                    diagnostic_messages,
                    ..
                } => {
                    if !file_loaded || matches!(reason, okp_mpv::EndFileReason::Error(_)) {
                        if cancelled.load(Ordering::Acquire) {
                            return Err(LocalPreProbeError::Cancelled);
                        }
                        let detail = crate::reconcile::endfile_error(reason, &diagnostic_messages)
                            .unwrap_or_else(|| {
                                format!("mpv preprobe ended unexpectedly ({reason:?})")
                            });
                        return match reason {
                            okp_mpv::EndFileReason::Stop | okp_mpv::EndFileReason::Quit
                                if !file_loaded =>
                            {
                                Err(LocalPreProbeError::Transient(detail))
                            }
                            _ => Err(LocalPreProbeError::InvalidMedia(detail)),
                        };
                    }
                }
                okp_mpv::MpvEvent::Shutdown if !file_loaded => {
                    return Err(LocalPreProbeError::Transient(
                        "mpv preprobe shut down before FileLoaded".to_owned(),
                    ));
                }
                _ => {}
            }
        }

        if file_loaded {
            let playback = mpv.observed_playback_state();
            let dims = mpv.observed_video_dimensions().or(loaded_dims);
            let tracks = mpv.observed_tracks();
            let media_info = mpv.observed_media_info();
            let video_codec = extract_video_codec(media_info.as_ref());
            let media_info_has_video = media_info
                .as_ref()
                .is_some_and(|info| info.sections.iter().any(|section| section.title == "Video"));
            let has_video =
                dims.is_some() || media_info_has_video || playback.container_fps.is_some();
            let video_height = dims
                .and_then(|d| u64::try_from(d.height).ok())
                .filter(|h| *h > 0);
            let duration_secs = playback.duration.filter(|d| d.is_finite() && *d > 0.0);
            let container_fps = playback
                .container_fps
                .filter(|fps| fps.is_finite() && *fps > 0.0);

            let metadata_ready = duration_secs.is_some()
                && !tracks.is_empty()
                && (!has_video
                    || (video_height.is_some()
                        && video_codec.is_some()
                        && container_fps.is_some()));
            let settle_elapsed = loaded_at.is_some_and(|at| at.elapsed() >= LOCAL_PREPROBE_SETTLE);

            if metadata_ready || settle_elapsed {
                let audio_tracks = track_descriptors(&tracks, okp_mpv::TrackKind::Audio);
                let subtitle_tracks = track_descriptors(&tracks, okp_mpv::TrackKind::Subtitle);
                return Ok(LocalProbedMedia {
                    duration_secs,
                    video_height,
                    video_codec,
                    container_fps,
                    has_video,
                    has_audio: !audio_tracks.is_empty(),
                    audio_tracks,
                    subtitle_tracks,
                });
            }
        }

        if Instant::now() >= deadline {
            return Err(LocalPreProbeError::Transient(
                "mpv preprobe timed out before metadata stabilized".to_owned(),
            ));
        }
        std::thread::sleep(LOCAL_PREPROBE_POLL);
    }
}

/// Capture active playback state, tracks, external subtitles, delays, A-B loop,
/// chapters, title, and video transform prior to `forward_local_handoff`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn snapshot_playback_state(
    position: f64,
    paused: bool,
    speed: f64,
    observation: &Observation,
    subtitle_delay: f64,
    subtitle_scale: Option<f64>,
    audio_delay: f64,
    ab_loop: AbLoopPoints,
    secondary_subtitle_id: Option<i64>,
    resolved_title: Option<&str>,
    resolved_chapters: &[ResolvedChapter],
    resolved_video_height: Option<u64>,
    video_transform: VideoTransform,
    explicit_audio_off: bool,
) -> PreservedPlaybackState {
    let track_intents =
        extract_active_track_intents(observation, secondary_subtitle_id, explicit_audio_off);

    let chapters = if !resolved_chapters.is_empty() {
        resolved_chapters.to_vec()
    } else {
        observation
            .chapters
            .iter()
            .map(|c| ResolvedChapter {
                start: c.time,
                title: c.title.clone(),
            })
            .collect()
    };

    let title = resolved_title
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| observation.title.clone().filter(|s| !s.is_empty()));

    PreservedPlaybackState {
        position: if position.is_finite() && position >= 0.0 {
            position
        } else {
            0.0
        },
        paused,
        speed: speed.clamp(0.25, 4.0),
        video_height: observation
            .video
            .and_then(|v| u64::try_from(v.height).ok())
            .or(resolved_video_height),
        active_has_video: observation.video.is_some(),
        active_has_audio: track_intents.active_has_audio,
        audio_intent: track_intents.audio_intent,
        subtitle_intent: track_intents.subtitle_intent,
        secondary_subtitle_intent: track_intents.secondary_subtitle_intent,
        external_subtitles: track_intents.external_subtitles,
        subtitle_delay,
        subtitle_scale,
        audio_delay,
        ab_loop,
        chapters,
        title,
        video_transform,
    }
}

/// Validate loaded tracks, media properties, and restore preserved state on
/// the handoff's local entry.
/// Returns `Err(reason)` if expectations fail or selection/subtitle attach fails.
pub(crate) fn restore_after_handoff_loaded(
    engine: &dyn Engine,
    handoff: &PendingLocalHandoff,
    observation: &Observation,
    file_loaded_video: Option<okp_mpv::VideoDimensions>,
    tracks: &mut TrackState,
    pending_speed: &mut Option<f64>,
    video_transform: &mut VideoTransform,
) -> Result<Option<PendingHandoffSubtitles>, String> {
    let preserved = &handoff.preserved;
    let target_entry = match &handoff.phase {
        PendingLocalHandoffPhase::Switching { target_entry, .. } => *target_entry,
        PendingLocalHandoffPhase::Staging => None,
    };
    if let (Some(expected_dur), Some(actual_dur)) = (
        handoff
            .expected_duration_secs
            .filter(|d| d.is_finite() && *d > 0.0),
        observation
            .playback
            .duration
            .filter(|d| d.is_finite() && *d > 0.0),
    ) && !durations_compatible(expected_dur, actual_dur)
    {
        return Err(format!(
            "duration mismatched on local target load ({actual_dur:.2}s vs {expected_dur:.2}s)"
        ));
    }

    let has_audio = observation
        .tracks
        .iter()
        .any(|t| t.kind == okp_mpv::TrackKind::Audio);
    if preserved.active_has_audio && !has_audio {
        return Err("missing expected audio track after local handoff".to_owned());
    }
    if preserved.active_has_video {
        let media_info_has_video = engine.inspect_media_info().is_some_and(|(entry, info)| {
            target_entry.is_none_or(|target| target == entry)
                && info.sections.iter().any(|section| section.title == "Video")
        });
        if file_loaded_video.is_none()
            && observation.video.is_none()
            && observation.video_codec.is_none()
            && !media_info_has_video
        {
            return Err("missing expected video track after local handoff".to_owned());
        }
        if let Some(expected_h) = preserved.video_height
            && let Some(actual_dims) = file_loaded_video.or(observation.video)
            && let Ok(actual_h) = u64::try_from(actual_dims.height)
            && actual_h > 0
            && actual_h < expected_h
        {
            return Err(format!(
                "video quality downgraded across handoff ({actual_h}p < {expected_h}p)"
            ));
        }
        if let (Some(expected_codec), Some(actual_codec)) = (
            handoff.expected_video_codec.as_deref(),
            observation.video_codec.as_deref(),
        ) && actual_codec != expected_codec
        {
            return Err(format!(
                "video codec changed on local target load ({actual_codec} != {expected_codec})"
            ));
        }
        if let (Some(expected_fps), Some(actual_fps)) = (
            handoff
                .expected_container_fps
                .filter(|fps| fps.is_finite() && *fps > 0.0),
            observation
                .playback
                .container_fps
                .filter(|fps| fps.is_finite() && *fps > 0.0),
        ) && (expected_fps - actual_fps).abs() > 1.0_f64.max(expected_fps * 0.05)
        {
            return Err(format!(
                "container fps changed on local target load ({actual_fps:.2} != {expected_fps:.2})"
            ));
        }
    }

    let audio_candidates = track_descriptors(&observation.tracks, okp_mpv::TrackKind::Audio);
    if let Some(ref intent) = preserved.audio_intent {
        match match_preserved_track_excluding(intent, &audio_candidates, &[]) {
            Some(target_audio) => {
                engine.forward(
                    &Command::SelectTrack {
                        kind: TrackKind::Audio,
                        id: target_audio,
                    },
                    0,
                )?;
            }
            None if matches!(intent, SelectedTrackIntent::Match(_)) => {
                return Err("requested audio track missing on local handoff target".to_owned());
            }
            None => {}
        }
    }

    let mut added_externals = Vec::new();
    for path in &preserved.external_subtitles {
        let already_present = observation.tracks.iter().any(|t| {
            t.kind == okp_mpv::TrackKind::Subtitle
                && t.external
                && t.external_filename.as_deref() == Some(path.as_str())
        });
        if !already_present {
            engine.forward(&Command::AddSubtitle { path: path.clone() }, 0)?;
            added_externals.push(path.clone());
        }
    }

    let pending_subs = if added_externals.is_empty() {
        apply_subtitle_intents(
            engine,
            observation,
            &preserved.subtitle_intent,
            &preserved.secondary_subtitle_intent,
            tracks,
            true,
        )?;
        None
    } else {
        Some(PendingHandoffSubtitles {
            expected_external_paths: added_externals,
            subtitle_intent: preserved.subtitle_intent.clone(),
            secondary_subtitle_intent: preserved.secondary_subtitle_intent.clone(),
            subtitle_delay: preserved.subtitle_delay,
            strict: true,
            deadline: Instant::now() + HANDOFF_SUBTITLE_WAIT,
        })
    };

    if observation
        .playback
        .speed
        .is_none_or(|observed| (observed - preserved.speed).abs() > 1e-4)
    {
        let _ = engine.forward(
            &Command::SetSpeed {
                speed: preserved.speed,
            },
            0,
        );
        *pending_speed = Some(preserved.speed.clamp(0.25, 4.0));
    }

    if observation.playback.paused != preserved.paused {
        let _ = engine.forward(
            &Command::SetPaused {
                paused: preserved.paused,
            },
            0,
        );
    }

    if preserved.audio_delay.abs() >= 1e-6
        && (observation.audio_delay - preserved.audio_delay).abs() > 1e-4
    {
        let _ = engine.forward(
            &Command::AudioSettings {
                action: AudioSettingsAction::SetDelay {
                    seconds: preserved.audio_delay,
                },
            },
            0,
        );
    }

    if preserved.subtitle_delay.abs() >= 1e-6
        && (observation.subtitle_delay - preserved.subtitle_delay).abs() > 1e-4
    {
        let cmd = Command::SetSubtitleDelay {
            seconds: preserved.subtitle_delay,
        };
        if engine.forward(&cmd, 0).is_ok() {
            tracks.forwarded(&cmd);
        }
    }

    if let Some(scale) = preserved.subtitle_scale
        && observation
            .subtitle_scale
            .is_none_or(|observed| (observed - scale).abs() > 1e-4)
    {
        let cmd = Command::SetSubtitleScale { scale };
        if engine.forward(&cmd, 0).is_ok() {
            tracks.forwarded(&cmd);
        }
    }

    // Always re-apply preserved A-B loop points unconditionally after FileLoaded:
    // libmpv's pump can still carry the stale pre-reset observation matching
    // `preserved.ab_loop` right before `reset-on-next-file` clears `ab-loop-a`/`b`
    // to `no`, so skipping the write on equality drops the loop once the grace
    // window expires.
    if preserved.ab_loop.a.is_some() || preserved.ab_loop.b.is_some() {
        let _ = engine.set_ab_loop_points(preserved.ab_loop.a, preserved.ab_loop.b);
    }

    if preserved.video_transform != VideoTransform::default()
        && engine.set_video_geometry(preserved.video_transform).is_ok()
    {
        *video_transform = preserved.video_transform;
    }

    Ok(pending_subs)
}

/// Complete deferred primary/secondary subtitle selection once asynchronous
/// `sub-add` entries appear in `observation.tracks` and the engine has answered for the files that the
/// viewer added meanwhile (or timeout).
pub(crate) fn finish_pending_handoff_subtitles(
    engine: &dyn Engine,
    observation: &Observation,
    added: &AddedFiles,
    pending: &mut Option<PendingHandoffSubtitles>,
    tracks: &mut TrackState,
) -> Result<bool, String> {
    let Some(state) = pending.as_ref() else {
        return Ok(false);
    };
    let all_present = state.expected_external_paths.iter().all(|path| {
        observation.tracks.iter().any(|t| {
            t.kind == okp_mpv::TrackKind::Subtitle
                && t.external
                && t.external_filename.as_deref() == Some(path.as_str())
        })
    });
    if (!all_present || added.can_give_back()) && Instant::now() < state.deadline {
        return Ok(false);
    }
    let state = pending.take().expect("checked above");
    if state.strict && !all_present {
        return Err("external subtitle track failed to attach after handoff".to_owned());
    }
    apply_subtitle_intents(
        engine,
        observation,
        &state.subtitle_intent,
        &state.secondary_subtitle_intent,
        tracks,
        state.strict,
    )?;
    if state.subtitle_delay.abs() >= 1e-6
        && (observation.subtitle_delay - state.subtitle_delay).abs() > 1e-4
    {
        let cmd = Command::SetSubtitleDelay {
            seconds: state.subtitle_delay,
        };
        if engine.forward(&cmd, 0).is_ok() {
            tracks.forwarded(&cmd);
        }
    }
    Ok(true)
}

fn apply_subtitle_intents(
    engine: &dyn Engine,
    observation: &Observation,
    subtitle_intent: &SelectedTrackIntent,
    secondary_subtitle_intent: &SelectedTrackIntent,
    tracks: &mut TrackState,
    strict: bool,
) -> Result<(), String> {
    let sub_candidates = track_descriptors(&observation.tracks, okp_mpv::TrackKind::Subtitle);
    let mut primary_target_id: Option<i64> = None;
    match match_preserved_track_excluding(subtitle_intent, &sub_candidates, &[]) {
        Some(target_sub) => {
            primary_target_id = target_sub;
            let already_selected = match target_sub {
                Some(id) => observation.tracks.iter().any(|t| {
                    t.kind == okp_mpv::TrackKind::Subtitle
                        && t.id == id
                        && t.selected
                        && observation.secondary_subtitle_id != Some(id)
                }),
                None => !observation.tracks.iter().any(|t| {
                    t.kind == okp_mpv::TrackKind::Subtitle
                        && t.selected
                        && observation.secondary_subtitle_id != Some(t.id)
                }),
            };
            if !already_selected {
                let res = engine.forward(
                    &Command::SelectTrack {
                        kind: TrackKind::Subtitle,
                        id: target_sub,
                    },
                    0,
                );
                if strict {
                    res?;
                }
            }
        }
        None if strict && matches!(subtitle_intent, SelectedTrackIntent::Match(_)) => {
            return Err("requested subtitle track missing on local handoff target".to_owned());
        }
        None => {}
    }

    let exclude_ids: Vec<i64> = primary_target_id.into_iter().collect();
    match match_preserved_track_excluding(secondary_subtitle_intent, &sub_candidates, &exclude_ids)
    {
        Some(target_sec) => {
            if observation.secondary_subtitle_id != target_sec {
                let res = engine.select_secondary_subtitle(target_sec);
                if strict {
                    res?;
                }
            }
            tracks.set_asked_secondary(target_sec);
        }
        None if strict && matches!(secondary_subtitle_intent, SelectedTrackIntent::Match(_)) => {
            return Err(
                "requested secondary subtitle track missing on local handoff target".to_owned(),
            );
        }
        None => {}
    }
    Ok(())
}

/// Re-apply preserved user playback settings onto an online stream reopened
/// after a local handoff rollback or post-commit failure.
pub(crate) fn apply_preserved_after_rollback(
    engine: &dyn Engine,
    observation: &Observation,
    preserved: &PreservedPlaybackState,
    tracks: &mut TrackState,
    pending_speed: &mut Option<f64>,
    video_transform: &mut VideoTransform,
) -> Option<PendingHandoffSubtitles> {
    let audio_candidates = track_descriptors(&observation.tracks, okp_mpv::TrackKind::Audio);
    if let Some(ref intent) = preserved.audio_intent
        && let Some(target_audio) = match_preserved_track_excluding(intent, &audio_candidates, &[])
    {
        let _ = engine.forward(
            &Command::SelectTrack {
                kind: TrackKind::Audio,
                id: target_audio,
            },
            0,
        );
    }

    let mut added_externals = Vec::new();
    for path in &preserved.external_subtitles {
        let already_present = observation.tracks.iter().any(|t| {
            t.kind == okp_mpv::TrackKind::Subtitle
                && t.external
                && t.external_filename.as_deref() == Some(path.as_str())
        });
        if !already_present
            && engine
                .forward(&Command::AddSubtitle { path: path.clone() }, 0)
                .is_ok()
        {
            added_externals.push(path.clone());
        }
    }
    let pending_subs = if added_externals.is_empty() {
        let _ = apply_subtitle_intents(
            engine,
            observation,
            &preserved.subtitle_intent,
            &preserved.secondary_subtitle_intent,
            tracks,
            false,
        );
        None
    } else {
        Some(PendingHandoffSubtitles {
            expected_external_paths: added_externals,
            subtitle_intent: preserved.subtitle_intent.clone(),
            secondary_subtitle_intent: preserved.secondary_subtitle_intent.clone(),
            subtitle_delay: preserved.subtitle_delay,
            strict: false,
            deadline: Instant::now() + HANDOFF_SUBTITLE_WAIT,
        })
    };

    let _ = engine.forward(
        &Command::SetSpeed {
            speed: preserved.speed,
        },
        0,
    );
    *pending_speed = Some(preserved.speed.clamp(0.25, 4.0));
    let _ = engine.forward(
        &Command::SetPaused {
            paused: preserved.paused,
        },
        0,
    );
    if preserved.audio_delay.abs() >= 1e-6 {
        let _ = engine.forward(
            &Command::AudioSettings {
                action: AudioSettingsAction::SetDelay {
                    seconds: preserved.audio_delay,
                },
            },
            0,
        );
    }
    if preserved.subtitle_delay.abs() >= 1e-6 {
        let cmd = Command::SetSubtitleDelay {
            seconds: preserved.subtitle_delay,
        };
        if engine.forward(&cmd, 0).is_ok() {
            tracks.forwarded(&cmd);
        }
    }
    if let Some(scale) = preserved.subtitle_scale {
        let cmd = Command::SetSubtitleScale { scale };
        if engine.forward(&cmd, 0).is_ok() {
            tracks.forwarded(&cmd);
        }
    }
    if preserved.ab_loop.a.is_some() || preserved.ab_loop.b.is_some() {
        let _ = engine.set_ab_loop_points(preserved.ab_loop.a, preserved.ab_loop.b);
    }
    if preserved.video_transform != VideoTransform::default()
        && engine.set_video_geometry(preserved.video_transform).is_ok()
    {
        *video_transform = preserved.video_transform;
    }
    pending_subs
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #1880. Files that are added while a handoff waits, and refused in any order: the choice from before them
    /// is what comes back, unless the viewer has chosen since.
    #[test]
    fn files_that_are_refused_leave_the_choice_from_before_them() {
        let was = SelectedTrackIntent::Off;
        for refused in [[1, 2], [2, 1]] {
            for chooses in [false, true] {
                let (mut waits, mut kept) = (was.clone(), was.clone());
                let mut known = vec!["/old.srt".to_owned()];
                let mut files = AddedFiles::default();
                for (id, path) in [(1, "/one.srt"), (2, "/two.srt")] {
                    files.adds(path, id, Some(&mut waits), Some((&mut kept, &mut known)));
                }
                assert_eq!(known.len(), 3);
                assert_ne!((&waits, &kept), (&was, &was));
                let chosen = SelectedTrackIntent::Auto;
                if chooses {
                    files.chosen();
                    (waits, kept) = (chosen.clone(), chosen.clone());
                }
                for id in refused {
                    files.answered(id, true, Some(&mut waits), Some((&mut kept, &mut known)));
                }
                let expected = if chooses { &chosen } else { &was };
                assert_eq!(
                    (&waits, &kept),
                    (expected, expected),
                    "{refused:?} {chooses}"
                );
                assert_eq!(known, ["/old.srt"]);
            }
        }
        // The first one is there, and only the second is refused: the first stays on.
        let (mut waits, mut kept, mut known) = (was.clone(), was, Vec::new());
        let mut files = AddedFiles::default();
        files.adds(
            "/one.srt",
            1,
            Some(&mut waits),
            Some((&mut kept, &mut known)),
        );
        let first = kept.clone();
        files.adds(
            "/two.srt",
            2,
            Some(&mut waits),
            Some((&mut kept, &mut known)),
        );
        files.answered(1, false, Some(&mut waits), Some((&mut kept, &mut known)));
        files.answered(2, true, Some(&mut waits), Some((&mut kept, &mut known)));
        assert_eq!(kept, first);
        assert_eq!(known, ["/one.srt"]);
        // The second one is there before the first is refused: the second stays on.
        let mut files = AddedFiles::default();
        let (mut waits, mut kept, mut known) = (SelectedTrackIntent::Off, first, Vec::new());
        for (id, path) in [(1, "/one.srt"), (2, "/two.srt")] {
            files.adds(path, id, Some(&mut waits), Some((&mut kept, &mut known)));
        }
        let second = kept.clone();
        files.answered(2, false, Some(&mut waits), Some((&mut kept, &mut known)));
        assert!(!files.can_give_back());
        files.answered(1, true, Some(&mut waits), Some((&mut kept, &mut known)));
        assert_eq!((waits, kept), (SelectedTrackIntent::Auto, second));
        assert_eq!(known, ["/two.srt"]);
    }

    #[test]
    fn build_file_local_options_includes_all_preserved_fields_and_suppresses_tracks_when_off() {
        let req = LocalHandoffLoad {
            local_path: PathBuf::from("replay.mp4"),
            start_seconds: 14.375,
            paused: false,
            speed: 1.5,
            title: Some("Title = Part; #1\nNext".to_owned()),
            chapters_ffmetadata: chapters_to_ffmetadata(
                &[
                    ResolvedChapter {
                        start: 0.0,
                        title: Some("Intro = One".to_owned()),
                    },
                    ResolvedChapter {
                        start: 9.0,
                        title: Some("Part; #2".to_owned()),
                    },
                ],
                Some(18.0),
            ),
            audio_off: true,
            subtitle_off: true,
        };
        let opts = build_file_local_options(&req);
        assert!(opts.contains(&("start", "14.375".to_owned())));
        assert!(opts.contains(&("hr-seek", "yes".to_owned())));
        assert!(opts.contains(&("hr-seek-framedrop", "yes".to_owned())));
        assert!(opts.contains(&("ytdl", "no".to_owned())));
        assert!(opts.contains(&("force-media-title", "Title = Part; #1\nNext".to_owned())));
        assert!(opts.contains(&("aid", "no".to_owned())));
        assert!(opts.contains(&("sid", "no".to_owned())));
        for excluded in [
            "pause",
            "speed",
            "audio-delay",
            "sub-delay",
            "ab-loop-a",
            "ab-loop-b",
        ] {
            assert!(
                !opts.iter().any(|(k, _)| *k == excluded),
                "global option {excluded} must not be placed in file-local-options"
            );
        }

        let chapters_opt = opts
            .iter()
            .find(|(k, _)| *k == "chapters-file")
            .map(|(_, v)| v.as_str())
            .expect("chapters-file option present");
        assert!(chapters_opt.starts_with("memory://;FFMETADATA1\n"));
        assert!(chapters_opt.contains("title=Intro \\= One"));
        assert!(chapters_opt.contains("title=Part\\; \\#2"));
        assert!(chapters_opt.contains("START=9000\nEND=18000\n"));
    }

    #[test]
    fn snapshot_playback_state_filters_stream_uris_from_external_subtitles() {
        let obs = Observation {
            video: Some(okp_mpv::VideoDimensions {
                width: 1920,
                height: 1080,
            }),
            video_codec: Some("h264".to_owned()),
            playback: okp_mpv::PlaybackState {
                container_fps: Some(24.0),
                ..Default::default()
            },
            tracks: vec![
                okp_mpv::Track {
                    id: 1,
                    kind: okp_mpv::TrackKind::Audio,
                    selected: true,
                    external: true,
                    external_filename: Some("okpyt://stream/audio".to_owned()),
                    default: false,
                    forced: false,
                    hearing_impaired: false,
                    visual_impaired: false,
                    title: Some("English".to_owned()),
                    lang: Some("eng".to_owned()),
                    codec: Some("aac".to_owned()),
                    audio_channels: None,
                },
                okp_mpv::Track {
                    id: 2,
                    kind: okp_mpv::TrackKind::Subtitle,
                    selected: true,
                    external: true,
                    external_filename: Some("/subs/film.en.srt".to_owned()),
                    default: false,
                    forced: false,
                    hearing_impaired: false,
                    visual_impaired: false,
                    title: None,
                    lang: Some("en".to_owned()),
                    codec: Some("subrip".to_owned()),
                    audio_channels: None,
                },
            ],
            ..Default::default()
        };

        let state = snapshot_playback_state(
            7.25,
            false,
            1.5,
            &obs,
            0.25,
            Some(1.1),
            0.05,
            AbLoopPoints::default(),
            None,
            Some("Fixture 1080p"),
            &[],
            Some(1080),
            VideoTransform::default(),
            false,
        );
        assert!(state.active_has_video);
        assert!(state.active_has_audio);
        assert_eq!(state.video_height, Some(1080));
        assert_eq!(obs.video_codec.as_deref(), Some("h264"));
        assert_eq!(obs.playback.container_fps, Some(24.0));
        assert!(matches!(
            state.audio_intent,
            Some(SelectedTrackIntent::Match(_))
        ));
        assert_eq!(state.external_subtitles, vec!["/subs/film.en.srt"]);
        assert_eq!(state.speed, 1.5);
        assert_eq!(state.subtitle_delay, 0.25);
        assert_eq!(state.audio_delay, 0.05);
    }

    #[test]
    fn extract_active_track_intents_distinguishes_unknown_unselected_audio_from_explicit_off() {
        let obs = Observation {
            tracks: vec![okp_mpv::Track {
                id: 1,
                kind: okp_mpv::TrackKind::Audio,
                selected: false,
                external: false,
                external_filename: None,
                default: true,
                forced: false,
                hearing_impaired: false,
                visual_impaired: false,
                title: None,
                lang: Some("eng".to_owned()),
                codec: Some("aac".to_owned()),
                audio_channels: None,
            }],
            ..Default::default()
        };

        let unknown = extract_active_track_intents(&obs, None, false);
        assert!(unknown.active_has_audio);
        assert_eq!(unknown.audio_intent, None);

        let disabled = extract_active_track_intents(&obs, None, true);
        assert_eq!(disabled.audio_intent, Some(SelectedTrackIntent::Off));
    }

    #[test]
    fn extract_video_codec_normalizes_mpv_friendly_names() {
        let info = |codec: &str| okp_mpv::MediaInfo {
            title: String::new(),
            path: None,
            sections: vec![okp_mpv::InfoSection {
                title: "Video".to_owned(),
                rows: vec![okp_mpv::InfoRow {
                    label: "Codec".to_owned(),
                    value: codec.to_owned(),
                }],
            }],
            tracks: Vec::new(),
        };

        assert_eq!(
            extract_video_codec(Some(&info("H.264 / AVC"))).as_deref(),
            Some("h264")
        );
        assert_eq!(
            extract_video_codec(Some(&info("H.265 / HEVC"))).as_deref(),
            Some("hevc")
        );
        assert_eq!(
            extract_video_codec(Some(&info("VP9"))).as_deref(),
            Some("vp9")
        );
        assert_eq!(
            extract_video_codec(Some(&info("AV1"))).as_deref(),
            Some("av1")
        );
    }

    #[test]
    fn explicit_audio_off_beats_stale_selected_audio_track_in_observation() {
        let obs = Observation {
            tracks: vec![okp_mpv::Track {
                id: 1,
                kind: okp_mpv::TrackKind::Audio,
                selected: true,
                external: false,
                external_filename: None,
                default: true,
                forced: false,
                hearing_impaired: false,
                visual_impaired: false,
                title: None,
                lang: Some("eng".to_owned()),
                codec: Some("aac".to_owned()),
                audio_channels: None,
            }],
            ..Default::default()
        };
        let intents = extract_active_track_intents(&obs, None, true);
        assert_eq!(intents.audio_intent, Some(SelectedTrackIntent::Off));
    }

    #[test]
    fn detailed_preprobe_classifies_missing_and_symlink_as_invalid_media() {
        let cancel = AtomicBool::new(false);
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("does-not-exist.mp4");
        assert!(matches!(
            probe_local_media_with_mpv_detailed(&missing, &cancel),
            Err(LocalPreProbeError::InvalidMedia(_))
        ));
        #[cfg(unix)]
        {
            let target = dir.path().join("real.mp4");
            std::fs::write(&target, b"dummy").expect("write target");
            let link = dir.path().join("link.mp4");
            std::os::unix::fs::symlink(&target, &link).expect("symlink");
            assert!(matches!(
                probe_local_media_with_mpv_detailed(&link, &cancel),
                Err(LocalPreProbeError::InvalidMedia(_))
            ));
        }
    }
}
