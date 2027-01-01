use okp_core::settings_store::{AudioSettingsEdit, SettingsStore, audio_language};
use okp_core::volume::{MAX_VOLUME, clamp_level};
use okp_mpv::{AudioDevice, AudioOutput, Mpv};
use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::protocol::{DispatchResult, RejectReason, SessionSnapshot, Status};
use crate::tracks::TrackChoice;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum AudioSettingsAction {
    SetDevice { device: String },
    SetNormalization { enabled: bool },
    SetDownmix { enabled: bool },
    SetLanguage { language: String },
    SetDelay { seconds: f64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioDeviceRow {
    pub id: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioSettingsView {
    pub devices: Vec<AudioDeviceRow>,
    pub preferred_device: String,
    /// The routing choice read from mpv. Auto delegates to the system.
    pub selected_device: Option<String>,
    pub device_problem: Option<String>,
    pub normalization: Option<bool>,
    pub normalization_requires_tags: bool,
    pub downmix: Option<bool>,
    pub output_channels: Option<i64>,
    pub preferred_language: String,
    pub default_volume: f64,
    pub volume: Option<f64>,
    pub max_volume: f64,
    pub delay: Option<f64>,
    pub tracks: Vec<TrackChoice>,
}

#[derive(Default)]
pub(crate) struct AudioState {
    pub(crate) output: AudioOutput,
    pub(crate) delay: f64,
    preferred_device: String,
    attempted_device: Option<String>,
    device_problem: Option<String>,
    normalization_requires_tags: bool,
}

impl AudioState {
    pub(crate) fn new(store: Option<&SettingsStore>, engine: &dyn Engine) -> Self {
        let Some(store) = store else {
            return Self {
                normalization_requires_tags: engine.normalization_requires_tags(),
                ..Self::default()
            };
        };
        // Unset defaults leave explicit mpv startup options available to callers.
        if store.audio_normalization_enabled() {
            let _ = engine.apply_audio_setting(&AudioSettingsEdit::Normalization(true));
        }
        if store.downmix_surround_to_stereo_enabled() {
            let _ = engine.apply_audio_setting(&AudioSettingsEdit::Downmix(true));
        }
        let language = store.preferred_audio_language();
        if !language.is_empty() {
            let _ = engine.apply_audio_setting(&AudioSettingsEdit::Language(language));
        }
        Self {
            preferred_device: store.audio_device().to_owned(),
            normalization_requires_tags: engine.normalization_requires_tags(),
            ..Self::default()
        }
    }

    pub(crate) fn observe(&mut self, output: AudioOutput, delay: f64, engine: &dyn Engine) -> bool {
        let changed = self.output != output || self.delay != delay;
        self.output = output;
        self.delay = delay;
        if self.preferred_device.is_empty()
            || self.preferred_device == "auto"
            || self.output.device.is_none()
            || self.output.devices.is_empty()
        {
            return changed;
        }

        // One attempt per availability transition. libmpv reports an inventory
        // again on hotplug, so a missing preferred route can recover on reconnect.
        let target = if self.has_device(&self.preferred_device) {
            self.preferred_device.as_str()
        } else {
            "auto"
        };
        if self.attempted_device.as_deref() == Some(target) {
            return changed;
        }
        self.attempted_device = Some(target.to_owned());
        self.device_problem = None;
        if self.output.device.as_deref() != Some(target)
            && engine
                .apply_audio_setting(&AudioSettingsEdit::Device(target.to_owned()))
                .is_err()
        {
            self.device_problem = Some("Could not restore the preferred output.".to_owned());
            if self
                .output
                .device
                .as_deref()
                .is_some_and(|id| !self.has_device(id))
            {
                let _ = engine.apply_audio_setting(&AudioSettingsEdit::Device("auto".to_owned()));
            }
        }
        true
    }

    fn has_device(&self, id: &str) -> bool {
        self.output.devices.iter().any(|device| device.name == id)
    }

    pub(crate) fn edit(
        &mut self,
        action: &AudioSettingsAction,
        store: &mut SettingsStore,
        mut apply: impl FnMut(&AudioSettingsEdit) -> Result<(), String>,
    ) -> DispatchResult {
        let (edit, previous) = match action {
            AudioSettingsAction::SetDevice { device } => {
                if !self.has_device(device) {
                    return rejected(RejectReason::Unavailable, "Audio output is unavailable.");
                }
                let previous = self.output.device.as_deref().unwrap_or("auto");
                (
                    AudioSettingsEdit::Device(device.clone()),
                    AudioSettingsEdit::Device(previous.to_owned()),
                )
            }
            AudioSettingsAction::SetNormalization { enabled } => (
                AudioSettingsEdit::Normalization(*enabled),
                AudioSettingsEdit::Normalization(
                    self.output
                        .normalization
                        .unwrap_or_else(|| store.audio_normalization_enabled()),
                ),
            ),
            AudioSettingsAction::SetDownmix { enabled } => (
                AudioSettingsEdit::Downmix(*enabled),
                AudioSettingsEdit::Downmix(
                    self.output
                        .downmix
                        .unwrap_or_else(|| store.downmix_surround_to_stereo_enabled()),
                ),
            ),
            AudioSettingsAction::SetLanguage { language } => {
                let Some(language) = audio_language(language) else {
                    return rejected(
                        RejectReason::InvalidArgument,
                        "Enter an ISO language code, such as en or jpn.",
                    );
                };
                (
                    AudioSettingsEdit::Language(language),
                    AudioSettingsEdit::Language(store.preferred_audio_language()),
                )
            }
            AudioSettingsAction::SetDelay { .. } => {
                unreachable!("file-local delay is handled by the session")
            }
        };

        if let Err(message) = apply(&edit) {
            let _ = apply(&previous);
            return rejected(
                RejectReason::Unavailable,
                format!("Could not apply audio setting: {message}"),
            );
        }
        match SettingsStore::edit_audio_at(store.path_for_edit(), edit.clone()) {
            Ok(updated) => store.adopt(updated),
            Err(error) => {
                let _ = apply(&previous);
                return rejected(
                    RejectReason::Unavailable,
                    format!("Could not save audio setting: {error}"),
                );
            }
        }
        if let AudioSettingsEdit::Device(device) = edit {
            self.preferred_device.clone_from(&device);
            self.attempted_device = Some(device);
            self.device_problem = None;
        }
        DispatchResult::Applied {}
    }

    pub(crate) fn view(
        &self,
        store: Option<&SettingsStore>,
        snapshot: &SessionSnapshot,
        tracks: Vec<TrackChoice>,
    ) -> AudioSettingsView {
        let preferred_device = if self.preferred_device.is_empty() {
            "auto"
        } else {
            &self.preferred_device
        };
        let device_problem = self.device_problem.clone().or_else(|| {
            (!self.output.devices.is_empty()
                && preferred_device != "auto"
                && !self.has_device(preferred_device))
            .then(|| "Preferred output is disconnected. Using the system output.".to_owned())
        });
        let delay = (matches!(snapshot.status, Status::Playing | Status::Paused)
            && tracks.iter().any(|track| track.selected))
        .then_some(self.delay);
        AudioSettingsView {
            devices: self
                .output
                .devices
                .iter()
                .map(|device| AudioDeviceRow {
                    id: device.name.clone(),
                    label: device.label.clone(),
                })
                .collect(),
            preferred_device: preferred_device.to_owned(),
            selected_device: self.output.device.clone(),
            device_problem,
            normalization: self.output.normalization,
            normalization_requires_tags: self.normalization_requires_tags,
            downmix: self.output.downmix,
            output_channels: self.output.channels,
            preferred_language: store
                .map_or_else(String::new, SettingsStore::preferred_audio_language),
            default_volume: store.map_or(100.0, SettingsStore::volume),
            volume: snapshot.volume.map(clamp_level),
            max_volume: MAX_VOLUME,
            delay,
            tracks,
        }
    }
}

/// The device list as observed by libmpv, with selection carried on its rows.
pub fn output_devices(mpv: Option<&Mpv>) -> Vec<AudioDevice> {
    mpv.map(Mpv::observed_audio_devices).unwrap_or_default()
}

/// Apply a persistent Audio settings action against the engine already owned by the shell.
/// With no engine attached, normalization and downmix edits still save the next launch's defaults.
pub fn edit_mpv_audio_settings(
    store: &mut SettingsStore,
    mpv: Option<&Mpv>,
    action: &AudioSettingsAction,
) -> DispatchResult {
    edit_mpv_audio_settings_with_alang(store, mpv, action, None)
}

/// Apply Audio settings using the configured mpv language when the preference is empty.
pub fn edit_mpv_audio_settings_with_alang(
    store: &mut SettingsStore,
    mpv: Option<&Mpv>,
    action: &AudioSettingsAction,
    configured_alang: Option<&str>,
) -> DispatchResult {
    if matches!(action, AudioSettingsAction::SetDelay { .. }) {
        return rejected(
            RejectReason::InvalidArgument,
            "Audio delay is a per-file setting.",
        );
    }
    let mut state = AudioState {
        output: mpv.map(Mpv::observed_audio_output).unwrap_or_default(),
        ..AudioState::default()
    };
    state.edit(action, store, |edit| {
        mpv.map_or(Ok(()), |mpv| {
            if let AudioSettingsEdit::Language(language) = edit
                && language.is_empty()
                && let Some(configured_alang) = configured_alang
            {
                return mpv
                    .set_preferred_audio_language(configured_alang)
                    .map_err(|error| error.to_string());
            }
            apply_mpv_setting(mpv, false, edit)
        })
    })
}

pub(crate) fn apply_mpv_setting(
    mpv: &Mpv,
    normalization_requires_tags: bool,
    edit: &AudioSettingsEdit,
) -> Result<(), String> {
    match edit {
        AudioSettingsEdit::Device(device) => mpv.set_audio_device(device),
        AudioSettingsEdit::Normalization(enabled) if normalization_requires_tags => {
            mpv.set_replaygain_normalization(*enabled)
        }
        AudioSettingsEdit::Normalization(enabled) => mpv.set_audio_normalization(*enabled),
        AudioSettingsEdit::Downmix(enabled) => mpv.set_downmix_surround_to_stereo(*enabled),
        AudioSettingsEdit::Language(language) => mpv.set_preferred_audio_language(language),
    }
    .map_err(|error| error.to_string())
}

/// Normalize the per-file delay before applying it to the engine or recording it in history.
pub fn normalized_delay(seconds: f64) -> Option<f64> {
    let limit = okp_core::subtitle_delay::MAX_ENTRY_SECONDS;
    seconds.is_finite().then(|| seconds.clamp(-limit, limit))
}

pub(crate) fn rejected(reason: RejectReason, message: impl Into<String>) -> DispatchResult {
    DispatchResult::Rejected {
        reason,
        message: message.into(),
    }
}
