//! When a video is so heavy that the picture has to be scaled the cheap way.
//!
//! libmpv's default scalers took 6 to 7 ms of an integrated GPU for each frame of
//! a 4K60 film shown on a 1080p screen, on top of 5 to 6 ms of decoding. A frame
//! has 16.7 ms, so a laptop that shares its power limit with other programs fell
//! to about 10 frames a second (#1706). The bilinear scalers take 0.4 ms, and
//! close to half size they average the same source pixels.
//!
//! Only scaling is touched: dithering, tone mapping and colours stay as they are.

/// Pixels a second from which the cheap scalers are used: 4K at 40 frames.
/// 4K films at 24 or 30 frames and 1440p60 keep the default ones.
pub const HEAVY_PIXELS_PER_SECOND: f64 = 3840.0 * 2160.0 * 40.0;

/// The mpv options of cheap scaling.
pub const LIGHT_SCALING: &[(&str, &str)] = &[
    ("scale", "bilinear"),
    ("dscale", "bilinear"),
    ("cscale", "bilinear"),
    ("correct-downscaling", "no"),
    ("linear-downscaling", "no"),
    ("sigmoid-upscaling", "no"),
];

/// Whether a video of this size and frame rate needs [`LIGHT_SCALING`].
pub fn needs_light_scaling(width: i64, height: i64, frames_per_second: f64) -> bool {
    width > 0
        && height > 0
        && frames_per_second.is_finite()
        && width as f64 * height as f64 * frames_per_second >= HEAVY_PIXELS_PER_SECOND
}

/// Whether the viewer's own mpv.conf decides about scaling: it names one of the
/// options, or a profile that may set them.
pub fn viewer_chose_scaling(options: &[(String, String)]) -> bool {
    options.iter().any(|(name, _)| {
        name.eq_ignore_ascii_case("profile")
            || LIGHT_SCALING
                .iter()
                .any(|(light, _)| name.eq_ignore_ascii_case(light))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_fast_4k_is_heavy() {
        assert!(needs_light_scaling(3840, 2160, 60000.0 / 1001.0));
        assert!(needs_light_scaling(2160, 3840, 50.0));
        assert!(!needs_light_scaling(3840, 2160, 30.0));
        assert!(!needs_light_scaling(2560, 1440, 60.0));
        assert!(!needs_light_scaling(1920, 1080, 120.0));
        assert!(!needs_light_scaling(3840, 2160, f64::NAN));
        assert!(!needs_light_scaling(0, 2160, 60.0));
    }

    #[test]
    fn a_scaler_or_profile_of_the_viewer_wins() {
        let named = |name: &str| vec![(name.to_owned(), "x".to_owned())];
        assert!(viewer_chose_scaling(&named("scale")));
        assert!(viewer_chose_scaling(&named("Profile")));
        assert!(!viewer_chose_scaling(&named("hwdec")));
        assert!(!viewer_chose_scaling(&[]));
    }
}
