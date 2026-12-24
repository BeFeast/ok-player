//! Video Settings projection. The playback transform comes from okp-core and
//! the diagnostics report the source and decoder observed by libmpv.

use okp_core::app::Platform;
use okp_core::hdr::{DynamicRangeState, HdrHandlingState};
use okp_core::hwdec_policy::{self, HwdecPlan};
pub use okp_core::settings_store::{PictureAdjustment, VideoSettingsEdit};
use okp_core::settings_store::{SettingsStore, VideoAdjustments};

use crate::protocol::{DispatchResult, RejectReason};

pub const HDR_HANDLING: HdrHandlingState = HdrHandlingState::EngineManaged;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoSettingsView {
    pub hardware_decode_enabled: bool,
    pub hardware_decode_editable: bool,
    pub requested_decoder: String,
    pub effective_decoder: Option<String>,
    pub source_dynamic_range: Option<String>,
    pub hdr_handling: String,
    pub hdr_detail: String,
    pub adjustments: VideoAdjustments,
    pub adjustment_minimum: f64,
    pub adjustment_maximum: f64,
    pub has_video: bool,
}

#[derive(Default)]
pub struct DecoderPolicy {
    platform: Platform,
    renderer_override: Option<String>,
    raw_override: Option<String>,
}

impl DecoderPolicy {
    pub fn new(platform: Platform, configured: Option<&str>, options: &[(String, String)]) -> Self {
        Self {
            platform,
            renderer_override: configured.map(str::to_owned),
            raw_override: hwdec_policy::hwdec_from_options(options).map(str::to_owned),
        }
    }

    pub(crate) fn for_session(
        platform: Platform,
        configured: Option<&str>,
        options: &[(String, String)],
    ) -> Self {
        Self {
            platform,
            raw_override: hwdec_policy::hwdec_from_options(options)
                .or(configured)
                .map(str::to_owned),
            ..Self::default()
        }
    }

    pub fn plan(&self, enabled: bool) -> HwdecPlan {
        hwdec_policy::plan_hwdec_for(
            self.platform,
            enabled,
            self.renderer_override.as_deref(),
            self.raw_override.as_deref(),
        )
    }

    fn editable(&self) -> bool {
        self.renderer_override.is_none() && self.raw_override.is_none()
    }

    pub fn view(&self, store: Option<&SettingsStore>, signal: &VideoSignal) -> VideoSettingsView {
        let enabled = store.is_none_or(SettingsStore::hardware_decode_enabled);
        let hdr = HDR_HANDLING;
        VideoSettingsView {
            hardware_decode_enabled: enabled,
            hardware_decode_editable: store.is_some() && self.editable(),
            requested_decoder: self.plan(enabled).value,
            effective_decoder: signal.decoder.clone(),
            source_dynamic_range: signal.transfer.as_deref().and_then(|transfer| {
                match DynamicRangeState::from_media_info_value(Some(transfer)) {
                    DynamicRangeState::Hdr => Some(format!("HDR ({transfer})")),
                    _ if transfer.eq_ignore_ascii_case("unknown") => None,
                    _ => Some(format!("SDR ({transfer})")),
                }
            }),
            hdr_handling: hdr.settings_label().to_owned(),
            hdr_detail: hdr.detail().to_owned(),
            adjustments: store
                .map(SettingsStore::video_adjustments)
                .unwrap_or_default(),
            adjustment_minimum: okp_core::settings_store::MIN_VIDEO_ADJUSTMENT,
            adjustment_maximum: okp_core::settings_store::MAX_VIDEO_ADJUSTMENT,
            has_video: signal.has_video,
        }
    }
}

/// An edit resolved against the running decoder policy, ready for a shell's engine.
pub enum VideoEngineEdit {
    HardwareDecoder(HwdecPlan),
    PictureAdjustment(PictureAdjustment, f64),
}

pub struct VideoEditOutcome {
    pub result: DispatchResult,
    /// An applied edit or a failed rollback can change the published view.
    pub refresh: bool,
}

impl DecoderPolicy {
    /// Apply and save a settings edit, restoring the live value if persistence fails.
    /// A shell without an engine can supply a no-op apply callback to save defaults.
    pub fn edit(
        &self,
        store: &mut SettingsStore,
        edit: VideoSettingsEdit,
        mut apply: impl FnMut(VideoEngineEdit) -> Result<(), String>,
    ) -> VideoEditOutcome {
        let (requested, previous) = match edit {
            VideoSettingsEdit::SetHardwareDecode { enabled } if self.editable() => (
                VideoEngineEdit::HardwareDecoder(self.plan(enabled)),
                VideoEngineEdit::HardwareDecoder(self.plan(store.hardware_decode_enabled())),
            ),
            VideoSettingsEdit::SetHardwareDecode { .. } => {
                return rejected(
                    RejectReason::Unavailable,
                    "The hardware decoder is overridden by the engine configuration.".to_owned(),
                    false,
                );
            }
            VideoSettingsEdit::SetPictureAdjustment { adjustment, value } => {
                let Some(value) = adjustment.normalize(value) else {
                    return rejected(
                        RejectReason::NotFinite,
                        RejectReason::NotFinite.describe().to_owned(),
                        false,
                    );
                };
                (
                    VideoEngineEdit::PictureAdjustment(adjustment, value),
                    VideoEngineEdit::PictureAdjustment(
                        adjustment,
                        adjustment.value(store.video_adjustments()),
                    ),
                )
            }
        };
        if let Err(message) = apply(requested) {
            return rejected(RejectReason::Unavailable, message, false);
        }
        match SettingsStore::edit_video_at(store.path_for_edit(), edit) {
            Ok((saved, _)) => {
                store.adopt(saved);
                VideoEditOutcome {
                    result: DispatchResult::Applied {},
                    refresh: true,
                }
            }
            Err(error) => {
                let mut message = format!("Could not save video settings: {error}");
                let rollback_failed = if let Err(error) = apply(previous) {
                    message.push_str(&format!(". Could not restore previous value: {error}"));
                    true
                } else {
                    false
                };
                rejected(RejectReason::Unavailable, message, rollback_failed)
            }
        }
    }
}

fn rejected(reason: RejectReason, message: String, refresh: bool) -> VideoEditOutcome {
    VideoEditOutcome {
        result: DispatchResult::Rejected { reason, message },
        refresh,
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct VideoSignal {
    pub has_video: bool,
    pub decoder: Option<String>,
    pub transfer: Option<String>,
}

pub(crate) fn geometry_notice(
    action: okp_core::video_geometry::VideoGeometryAction,
    geometry: okp_core::video_geometry::VideoGeometry,
) -> String {
    use okp_core::video_geometry::VideoGeometryAction::*;
    match action {
        SetAspect(aspect) => format!("Aspect: {}", aspect.label()),
        ZoomIn | ZoomOut => format!("Zoom: {}%", geometry.zoom_percent()),
        PanLeft => "Pan: left".to_owned(),
        PanRight => "Pan: right".to_owned(),
        PanUp => "Pan: up".to_owned(),
        PanDown => "Pan: down".to_owned(),
        Center => "Image centered".to_owned(),
        RotateClockwise => format!("Rotation: {}°", geometry.rotation_degrees),
        ToggleFillScreen => if geometry.fill_screen {
            "Fill screen on"
        } else {
            "Fill screen off"
        }
        .to_owned(),
        ToggleDeinterlace => if geometry.deinterlace {
            "Deinterlace on"
        } else {
            "Deinterlace off"
        }
        .to_owned(),
        Reset => "Video reset".to_owned(),
    }
}
