//! Scoped subtitle settings, secondary track selection, cue navigation, text search,
//! and truthful provider capability projections.
//!
//! Portable rules live in `okp-core` (`subtitle_style`, `subtitle_tracks`, `subtitle_search`,
//! `scribe_subtitles`, `online_subtitles`, `settings_store`). This module shapes the typed
//! JSON wire documents and coordinates them against the live session and engine.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use okp_core::online_subtitles::OnlineSubtitleSearchContext;
use okp_core::scribe_subtitles::{
    ScribeSubtitleContext, ScribeSubtitleRequest, ScribeSubtitleState,
};
use okp_core::settings_store::{SettingsStore, SubtitleSettingsPatch};
use okp_core::subtitle_format::SubtitlePresetApplicability;
use okp_core::subtitle_search::MAX_SEARCHABLE_SUBTITLE_BYTES;
use okp_core::subtitle_search::{
    self, SubtitleCueDirection, SubtitleCueIndex, SubtitleSearchSource, SubtitleSearchTrack,
};
use okp_core::subtitle_style;
use okp_core::subtitle_tracks::{self, SubtitleTrackMetadata};
use okp_core::time_code;
use serde::{Deserialize, Serialize};

use crate::protocol::{MediaSource, SessionSnapshot, Status, TrackKind};
use crate::tracks::{SubtitleValue, TrackChoice, TrackState};

/// Maximum external subtitle file size read for in-memory text search (8 MiB).
const DEFAULT_SEARCH_LIMIT: usize = 8;
/// The lines offered without a search, each with its own number key on the Mac.
const NEARBY_LINES: usize = 9;
const MAX_SEARCH_LIMIT: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubtitleCueStep {
    Previous,
    Next,
}

impl From<SubtitleCueStep> for SubtitleCueDirection {
    fn from(step: SubtitleCueStep) -> Self {
        match step {
            SubtitleCueStep::Previous => Self::Previous,
            SubtitleCueStep::Next => Self::Next,
        }
    }
}

/// A subtitle command dispatched through `Command::Subtitles`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum SubtitleAction {
    /// Register a downloaded sidecar without changing either selected track.
    PreloadJellyfin {
        path: String,
        language: String,
        /// What the film lists it under, for the menus.
        #[serde(default)]
        name: Option<String>,
        source_generation: u64,
        /// The viewer had it in this film before the film opened again at the same address, so it
        /// comes back also when files are not loaded by themselves.
        #[serde(default)]
        kept: bool,
        /// The address that the file belongs to. The shell reads it and the generation one after
        /// the other, and another film can open between the two.
        #[serde(default)]
        location: Option<String>,
    },
    /// The choice that a shell remembers for this film, or makes by the language of Settings: a
    /// track, Off, or the track from the file at `path`, once the player has it: before that nothing
    /// happens, and the shell asks again. As `SelectTrack`, but it is no pick of
    /// the viewer that goes on along the queue, and leaves the one that does. Only what is
    /// `remembered` for the first film of a queue goes on, as what History has for one does.
    Restore {
        #[serde(default)]
        id: Option<i64>,
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        remembered: bool,
    },
    /// Replay a recent line. Temporarily show captions when the primary is Off.
    ReplayDialogue {},
    /// Show the second track only when paused or replaying. Session-only.
    SecondaryOnPause { enabled: bool },
    /// Mark A at the live position, or fit A and B and return a new plain SRT.
    DriftAnchor {
        cue_index: u64,
        context: SubtitleCueContext,
        first: bool,
    },
    /// Select or turn off (`id: null`) the secondary subtitle track (`secondary-sid`).
    SelectSecondary {
        #[serde(default)]
        id: Option<i64>,
    },
    /// Restore a server film's second subtitle without treating it as a new viewer pick.
    RestoreSecondary {
        #[serde(default)]
        id: Option<i64>,
    },
    /// Persist and apply scoped subtitle defaults in Settings → Subtitles.
    UpdateSettings {
        #[serde(default)]
        scale: Option<f64>,
        #[serde(default)]
        position: Option<i64>,
        #[serde(default)]
        style: Option<String>,
        #[serde(default)]
        default_language: Option<String>,
        #[serde(default)]
        clear_default_language: bool,
        #[serde(default)]
        auto_load_external: Option<bool>,
    },
    /// Jump to the previous or next cue of the active primary subtitle track.
    StepCue { direction: SubtitleCueStep },
    /// Seek to a matched cue's rendered time, accounting for current subtitle delay.
    SeekToCue {
        start_seconds: f64,
        context: SubtitleCueContext,
    },
    /// Align a result of the latest search to the current playhead without seeking.
    SyncCue {
        cue_index: u64,
        context: SubtitleCueContext,
    },
    /// Restore the delay before the most recent alignment on this track.
    UndoCueSync { context: SubtitleCueContext },
    /// Cycle the curated text appearance preset (`Default` → `Bold` → `Classic` → `Contrast`).
    CycleStyle {},
    /// Attempt Scribe generation; returns the truthful reserved capability message.
    AttemptScribe {},
    /// Attempt online subtitle search; returns the truthful reserved capability message.
    AttemptOnlineSearch {},
}

/// The answer to `Command::Subtitles`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum SubtitleActionResult {
    RetimedSrt {
        text: String,
    },
    Done {
        message: String,
        settings: Box<SubtitleSettingsView>,
    },
    Unchanged {
        message: String,
        settings: Box<SubtitleSettingsView>,
    },
    Unavailable {
        message: String,
    },
    Failed {
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubtitleLanguageChoice {
    pub value: Option<String>,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubtitleStyleChoice {
    pub key: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecondaryTrackChoice {
    pub id: Option<i64>,
    pub label: String,
    pub selected: bool,
    /// True when this track currently occupies the primary subtitle slot so UI controls
    /// keep primary and secondary roles distinct.
    pub is_primary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubtitleSearchCapabilityView {
    pub available: bool,
    pub reason: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubtitleServiceStatusView {
    pub label: String,
    pub badge: String,
    pub message: String,
    pub available: bool,
}

/// Scoped read model for Settings → Subtitles and the extended subtitle switcher.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubtitleSettingsView {
    /// Persisted default size multiplier for new media (`0.8`, `1.0`, `1.4`, ...).
    pub scale: f64,
    /// Persisted vertical position baseline (`100` = Standard, `90` = Raised).
    pub position: i64,
    /// Persisted preset key (`Default`, `Bold`, `Classic`, `Contrast`).
    pub style: String,
    /// User-facing label for `style`.
    pub style_label: String,
    /// Persisted preferred subtitle language list (`slang`). `null`: only the language
    /// that was chosen last counts.
    pub default_language: Option<String>,
    /// Whether same-stem and tagged sidecar subtitles load automatically.
    pub auto_load_external: bool,
    pub language_options: Vec<SubtitleLanguageChoice>,
    pub style_options: Vec<SubtitleStyleChoice>,
    pub has_media: bool,
    pub primary_label: String,
    pub secondary_label: String,
    pub primary_tracks: Vec<TrackChoice>,
    pub can_offer_secondary: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub secondary_on_pause: bool,
    pub secondary_tracks: Vec<SecondaryTrackChoice>,
    /// Per-file subtitle delay.
    pub delay: SubtitleValue,
    /// Live subtitle scale (may differ from default `scale` after per-file adjustments).
    pub live_scale: SubtitleValue,
    pub preset_applies: bool,
    pub preset_hint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset_status: Option<String>,
    pub can_step_cue: bool,
    pub search: SubtitleSearchCapabilityView,
    pub scribe: SubtitleServiceStatusView,
    pub online_search: SubtitleServiceStatusView,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubtitleCueMatchView {
    pub cue_index: u64,
    pub context: SubtitleCueContext,
    pub start_seconds: f64,
    pub timestamp_label: String,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubtitleCueContext {
    pub source_generation: u64,
    pub track_id: i64,
}

/// Only the bounded search hits are needed to sync. Avoid reading the file
/// again at the instant the user hears a line, or trusting a shell timestamp.
pub(crate) struct CueSync {
    context: SubtitleCueContext,
    path: PathBuf,
    hits: Vec<(u64, f64)>,
    revision: Option<u64>,
    first_anchor: Option<subtitle_search::DialogueAnchor>,
    /// Previous and applied delays. A later manual edit takes precedence.
    pub(crate) undo: Option<(f64, f64)>,
}

impl CueSync {
    /// The corrected copy is plain text: it has not the look of such a file.
    pub(crate) fn is_styled(&self) -> bool {
        let extension = self.path.extension().and_then(|it| it.to_str());
        extension.is_some_and(|it| {
            ["ass", "ssa"]
                .iter()
                .any(|ass| it.eq_ignore_ascii_case(ass))
        })
    }

    pub(crate) fn drift_anchor(
        &mut self,
        cue_index: u64,
        position: Option<f64>,
        first: bool,
    ) -> Result<Option<String>, String> {
        let is = |wanted: &str| {
            let extension = self.path.extension();
            extension.is_some_and(|it| it.eq_ignore_ascii_case(wanted))
        };
        if !is("srt") && !self.is_styled() {
            return Err("Drift correction needs an external SRT or ASS file.".to_owned());
        }
        let cue = self
            .hits
            .iter()
            .find(|(id, _)| *id == cue_index)
            .map(|(_, start)| *start)
            .ok_or("Search again to select a current subtitle line.")?;
        let movie = position.ok_or("Playback position is unavailable.")?;
        subtitle_search::delay_for_cue_at_position(cue, movie)
            .ok_or("Choose a line within ten minutes of the current position.")?;
        let (index, revision) = load_with_revision(&self.path)?;
        if self.revision != Some(revision) {
            self.first_anchor = None;
            return Err("Subtitle text changed. Search again and mark A.".to_owned());
        }
        let anchor = subtitle_search::DialogueAnchor { cue, movie };
        if first {
            self.first_anchor = Some(anchor);
            return Ok(None);
        }
        let start = self
            .first_anchor
            .ok_or("Mark A on the first line before setting B.")?;
        subtitle_search::retime_srt(&index, start, anchor)
            .map(Some)
            .map_err(str::to_owned)
    }

    pub(crate) fn is_current(
        &self,
        context: SubtitleCueContext,
        tracks: &TrackState,
        snapshot: &SessionSnapshot,
        source_generation: u64,
    ) -> bool {
        context == self.context
            && context.source_generation == source_generation
            && matches!(snapshot.status, Status::Playing | Status::Paused)
            && primary_track_id(tracks, snapshot) == Some(context.track_id)
            && searchable_path(tracks, snapshot).as_ref() == Some(&self.path)
    }

    pub(crate) fn delay_for_hit(
        &self,
        cue_index: u64,
        position: Option<f64>,
    ) -> Result<f64, &'static str> {
        let (_, start) = self
            .hits
            .iter()
            .find(|(index, _)| *index == cue_index)
            .ok_or("Search again to select a current subtitle line.")?;
        let position = position
            .filter(|time| time.is_finite() && *time >= 0.0)
            .ok_or("Playback position is unavailable.")?;
        subtitle_search::delay_for_cue_at_position(*start, position)
            .ok_or("This line is more than 10 minutes from the current position.")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubtitleSearchView {
    pub available: bool,
    pub status: String,
    pub matches: Vec<SubtitleCueMatchView>,
}

/// Build the scoped subtitle settings & switcher view from the settings store, track state,
/// snapshot, and privacy mode.
pub(crate) fn project_settings_view(
    store: Option<&SettingsStore>,
    tracks: &TrackState,
    snapshot: &SessionSnapshot,
    private_session: bool,
    secondary_on_pause: bool,
) -> SubtitleSettingsView {
    let default_scale = store.map_or(subtitle_style::DEFAULT_SCALE, SettingsStore::subtitle_scale);
    let position = store.map_or(
        subtitle_style::DEFAULT_POSITION,
        SettingsStore::subtitle_position,
    );
    let style = store.map_or(&subtitle_style::DEFAULT, SettingsStore::subtitle_style);
    let default_language = store.and_then(SettingsStore::subtitle_default_language);
    let auto_load_external = store.is_none_or(SettingsStore::subtitle_auto_load_external);

    let mut language_options: Vec<SubtitleLanguageChoice> = subtitle_style::LANGUAGE_OPTIONS
        .iter()
        .map(|option| SubtitleLanguageChoice {
            value: option.value.map(str::to_owned),
            label: option.label.to_owned(),
        })
        .collect();
    if let Some(ref custom) = default_language
        && !language_options
            .iter()
            .any(|option| option.value.as_deref() == Some(custom.as_str()))
    {
        language_options.push(SubtitleLanguageChoice {
            value: Some(custom.clone()),
            label: format!("Custom ({custom})"),
        });
    }

    let style_options = subtitle_style::ALL
        .iter()
        .map(|preset| SubtitleStyleChoice {
            key: preset.key.to_owned(),
            label: subtitle_style::display_label(preset).to_owned(),
        })
        .collect();

    let tracks_view = tracks.view(snapshot);
    let secondary_id = tracks.effective_secondary_subtitle_id(snapshot);
    let has_media = matches!(snapshot.status, Status::Playing | Status::Paused);
    let primary_tracks = tracks_view.subtitles;
    let primary_id = primary_tracks
        .iter()
        .find(|choice| choice.selected)
        .and_then(|choice| choice.id);
    let primary_label = primary_tracks
        .iter()
        .find(|choice| choice.selected)
        .map_or_else(|| "Off".to_owned(), |choice| choice.label.clone());

    let subtitle_count = snapshot
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Subtitle)
        .count();
    let can_offer_secondary =
        subtitle_tracks::can_offer_secondary(subtitle_count, secondary_id.is_some());

    let mut secondary_tracks = Vec::with_capacity(subtitle_count + 1);
    secondary_tracks.push(SecondaryTrackChoice {
        id: None,
        label: "Off".to_owned(),
        selected: secondary_id.is_none(),
        is_primary: false,
    });
    for choice in primary_tracks.iter().filter(|choice| choice.id.is_some()) {
        secondary_tracks.push(SecondaryTrackChoice {
            id: choice.id,
            label: choice.label.clone(),
            selected: secondary_id.is_some() && choice.id == secondary_id,
            is_primary: primary_id.is_some() && choice.id == primary_id,
        });
    }
    let secondary_label = secondary_tracks
        .iter()
        .find(|choice| choice.selected)
        .map_or_else(|| "Off".to_owned(), |choice| choice.label.clone());

    let applicability = primary_preset_applicability(tracks, snapshot, secondary_id);
    let preset_applies = matches!(applicability, SubtitlePresetApplicability::Applies(_));
    let preset_hint = subtitle_style::preset_hint(applicability);
    let preset_status = subtitle_style::preset_compact_status(applicability);

    let search_source = resolve_search_source(tracks, snapshot, secondary_id);
    let search = SubtitleSearchCapabilityView {
        available: matches!(search_source, SubtitleSearchSource::Available(_)),
        reason: search_source.code().to_owned(),
        message: search_source.message().to_owned(),
    };

    let local_media_path = snapshot.source.as_ref().and_then(MediaSource::local_path);
    let scribe_context = ScribeSubtitleContext {
        private_session,
        request: local_media_path
            .as_deref()
            .and_then(ScribeSubtitleRequest::for_media_path),
    };
    let scribe_pres = ScribeSubtitleState::default().presentation(&scribe_context);
    let scribe = SubtitleServiceStatusView {
        label: scribe_pres.label,
        badge: scribe_pres.badge,
        message: scribe_pres.message,
        available: scribe_pres.can_generate,
    };

    let online_state = OnlineSubtitleSearchContext::reserved(private_session, has_media).state();
    let online_search = SubtitleServiceStatusView {
        label: "Search subtitles online…".to_owned(),
        badge: online_state.badge().to_owned(),
        message: online_state.message().to_owned(),
        available: online_state.allows_network(),
    };

    SubtitleSettingsView {
        scale: default_scale,
        position,
        style: style.key.to_owned(),
        style_label: subtitle_style::display_label(style).to_owned(),
        default_language,
        auto_load_external,
        language_options,
        style_options,
        has_media,
        primary_label,
        secondary_label,
        primary_tracks,
        can_offer_secondary,
        secondary_on_pause,
        secondary_tracks,
        delay: tracks_view.subtitle_delay,
        live_scale: tracks_view.subtitle_scale,
        preset_applies,
        preset_hint,
        preset_status,
        can_step_cue: has_media && primary_id.is_some(),
        search,
        scribe,
        online_search,
    }
}

pub(crate) fn resolve_search_source(
    tracks: &TrackState,
    snapshot: &SessionSnapshot,
    secondary_id: Option<i64>,
) -> SubtitleSearchSource {
    let current_file = snapshot.source.as_ref().and_then(MediaSource::local_path);
    let search_tracks: Vec<SubtitleSearchTrack<'_>> = snapshot
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Subtitle)
        .map(|track| SubtitleSearchTrack {
            id: track.id,
            selected: track.selected,
            external: track.external,
            external_filename: tracks.external_filename(track.id),
        })
        .collect();
    subtitle_search::select_subtitle_search_source(
        search_tracks,
        secondary_id,
        current_file.as_deref(),
    )
}

pub(crate) fn load_cue_index(path: &Path) -> Result<SubtitleCueIndex, String> {
    load_with_revision(path).map(|(index, _)| index)
}

/// Whether a subtitle file was typed for a left-to-right player. Reads the file.
pub(crate) fn is_reordered_file(path: &Path) -> bool {
    load_cue_index(path).is_ok_and(|index| index.is_reordered_for_left_to_right())
}

fn load_with_revision(path: &Path) -> Result<(SubtitleCueIndex, u64), String> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let metadata = fs::metadata(path).map_err(|_| "Could not read subtitle file".to_owned())?;
    if !metadata.is_file() {
        return Err("Could not read subtitle file".to_owned());
    }
    if metadata.len() > MAX_SEARCHABLE_SUBTITLE_BYTES {
        return Err("Subtitle file is too large to search".to_owned());
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| {
            file.take(MAX_SEARCHABLE_SUBTITLE_BYTES + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(|_| "Could not read subtitle file".to_owned())?;
    if bytes.len() as u64 > MAX_SEARCHABLE_SUBTITLE_BYTES {
        return Err("Subtitle file is too large to search".to_owned());
    }
    let text = okp_core::subtitle_text::decode(&bytes);
    let Some(index) = SubtitleCueIndex::from_path_text(path, Some(&text)) else {
        return Err("Search supports SRT, ASS and LRC subtitle files".to_owned());
    };
    if index.is_empty() {
        return Err("No searchable subtitle cues".to_owned());
    }
    // Local stale-result token. It is never persisted or used as a file identity.
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    Ok((index, hasher.finish()))
}

pub(crate) fn search_cues(
    tracks: &TrackState,
    snapshot: &SessionSnapshot,
    source_generation: u64,
    query: &str,
    limit: Option<u32>,
    cue_sync: &mut Option<CueSync>,
) -> SubtitleSearchView {
    let secondary_id = tracks.effective_secondary_subtitle_id(snapshot);
    let source = resolve_search_source(tracks, snapshot, secondary_id);
    let primary_id = primary_track_id(tracks, snapshot);
    let (SubtitleSearchSource::Available(path), Some(track_id)) = (&source, primary_id) else {
        *cue_sync = None;
        return SubtitleSearchView {
            available: false,
            status: source.message().to_owned(),
            matches: Vec::new(),
        };
    };
    let context = SubtitleCueContext {
        source_generation,
        track_id,
    };
    if cue_sync
        .as_ref()
        .is_some_and(|sync| sync.context != context || sync.path != *path)
    {
        *cue_sync = None;
    }
    let sync = cue_sync.get_or_insert_with(|| CueSync {
        context,
        path: path.clone(),
        hits: Vec::new(),
        revision: None,
        first_anchor: None,
        undo: None,
    });
    sync.hits.clear();
    let (index, revision) = match load_with_revision(path) {
        Ok(index) => index,
        Err(status) => {
            return SubtitleSearchView {
                available: false,
                status,
                matches: Vec::new(),
            };
        }
    };
    if sync.revision.replace(revision) != Some(revision) {
        sync.first_anchor = None;
    }
    let nearby = query.trim().is_empty();
    let hits = if nearby {
        // On the subtitle's own clock, whatever the delay is now.
        let delay = tracks.delay(snapshot.subtitle_delay);
        index.around(snapshot.time_pos.unwrap_or(0.0) - delay, NEARBY_LINES)
    } else {
        let limit = limit
            .map(|value| value as usize)
            .unwrap_or(DEFAULT_SEARCH_LIMIT)
            .clamp(1, MAX_SEARCH_LIMIT);
        index.search(query, limit)
    };
    let matches: Vec<SubtitleCueMatchView> = hits
        .into_iter()
        .map(|hit| SubtitleCueMatchView {
            cue_index: hit.cue_index as u64,
            context,
            start_seconds: hit.start_seconds,
            timestamp_label: time_code::format(hit.start_seconds),
            text: hit.text,
        })
        .collect();
    sync.hits
        .extend(matches.iter().map(|hit| (hit.cue_index, hit.start_seconds)));
    let status = if nearby {
        "Lines around this moment".to_owned()
    } else if matches.is_empty() {
        "No matching cues".to_owned()
    } else if matches.len() == 1 {
        "1 matching cue".to_owned()
    } else {
        format!("{} matching cues", matches.len())
    };
    SubtitleSearchView {
        available: true,
        status,
        matches,
    }
}

pub(crate) fn primary_track_id(tracks: &TrackState, snapshot: &SessionSnapshot) -> Option<i64> {
    let secondary_id = tracks.effective_secondary_subtitle_id(snapshot);
    snapshot
        .tracks
        .iter()
        .find(|track| {
            track.kind == TrackKind::Subtitle
                && subtitle_tracks::is_primary_subtitle(track.id, track.selected, secondary_id)
        })
        .map(|track| track.id)
}

pub(crate) fn save_subtitle_settings(
    store: Option<&mut SettingsStore>,
    patch: SubtitleSettingsPatch,
) -> Result<bool, String> {
    let Some(store) = store else {
        return Err("No settings profile is available.".to_owned());
    };
    match SettingsStore::edit_subtitles_at(store.path_for_edit(), patch) {
        Ok((updated, changed)) => {
            store.adopt(updated);
            Ok(changed)
        }
        Err(error) => Err(format!("Could not save subtitle settings: {error}")),
    }
}

pub(crate) fn resolve_external_cue_step(
    path: &Path,
    position_seconds: f64,
    delay_seconds: f64,
    direction: SubtitleCueStep,
) -> Result<Option<f64>, String> {
    let index = load_cue_index(path)?;
    let cue_position = (position_seconds - delay_seconds).max(0.0);
    let Some(cue_start) = index.adjacent_start(cue_position, direction.into()) else {
        return Ok(None);
    };
    Ok(subtitle_search::delayed_cue_seek_target(
        cue_start,
        delay_seconds,
    ))
}

pub(crate) fn primary_preset_applicability(
    tracks: &TrackState,
    snapshot: &SessionSnapshot,
    secondary_id: Option<i64>,
) -> SubtitlePresetApplicability {
    let items: Vec<SubtitleTrackMetadata<'_>> = snapshot
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Subtitle)
        .map(|track| SubtitleTrackMetadata {
            id: track.id,
            selected: track.selected,
            codec: tracks.subtitle_codec(track.id),
            external_filename: tracks.external_filename(track.id),
        })
        .collect();
    subtitle_tracks::primary_preset_applicability(items, secondary_id)
}

pub(crate) fn searchable_path(tracks: &TrackState, snapshot: &SessionSnapshot) -> Option<PathBuf> {
    let secondary_id = tracks.effective_secondary_subtitle_id(snapshot);
    match resolve_search_source(tracks, snapshot, secondary_id) {
        SubtitleSearchSource::Available(path) => Some(path),
        _ => None,
    }
}
