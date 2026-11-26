//! Video Settings projection. The playback transform comes from okp-core and
//! the diagnostics report the source and decoder observed by libmpv.

use okp_core::app::Platform;
use okp_core::hdr::{DynamicRangeState, HdrHandlingState};
use okp_core::hwdec_policy::{self, HwdecPlan};
use okp_core::settings_store::{SettingsStore, VideoAdjustments};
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
pub(crate) struct DecoderPolicy {
    platform: Platform,
    override_value: Option<String>,
}

impl DecoderPolicy {
    pub(crate) fn new(
        platform: Platform,
        configured: Option<&str>,
        options: &[(String, String)],
    ) -> Self {
        Self {
            platform,
            override_value: hwdec_policy::hwdec_from_options(options)
                .or(configured)
                .map(str::to_owned),
        }
    }

    pub(crate) fn plan(&self, enabled: bool) -> HwdecPlan {
        hwdec_policy::plan_hwdec_for(self.platform, enabled, None, self.override_value.as_deref())
    }

    pub(crate) fn editable(&self) -> bool {
        self.override_value.is_none()
    }

    pub(crate) fn view(
        &self,
        store: Option<&SettingsStore>,
        signal: &VideoSignal,
    ) -> VideoSettingsView {
        let enabled = store.is_none_or(SettingsStore::hardware_decode_enabled);
        let hdr = HdrHandlingState::EngineManaged;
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

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct VideoSignal {
    pub(crate) has_video: bool,
    pub(crate) decoder: Option<String>,
    pub(crate) transfer: Option<String>,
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
