//! Portable volume-control state and geometry.

pub const MIN_VOLUME: f64 = 0.0;
pub const UNITY_VOLUME: f64 = 100.0;
pub const MAX_VOLUME: f64 = 130.0;
pub const DEFAULT_RESTORE_VOLUME: f64 = UNITY_VOLUME;
const OBSERVED_LEVEL_EPSILON: f64 = 0.005;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VolumeState {
    level: f64,
    remembered_nonzero: f64,
}

impl Default for VolumeState {
    fn default() -> Self {
        Self::new(DEFAULT_RESTORE_VOLUME)
    }
}

impl VolumeState {
    pub fn new(level: f64) -> Self {
        let level = clamp_level(level);
        Self {
            level,
            remembered_nonzero: if level > MIN_VOLUME {
                level
            } else {
                DEFAULT_RESTORE_VOLUME
            },
        }
    }

    pub fn level(self) -> f64 {
        self.level
    }

    pub fn remembered_nonzero(self) -> f64 {
        self.remembered_nonzero
    }

    pub fn is_muted(self) -> bool {
        self.level <= MIN_VOLUME
    }

    pub fn is_boosted(self) -> bool {
        self.level > UNITY_VOLUME
    }

    pub fn set_level(&mut self, level: f64) -> f64 {
        self.level = clamp_level(level);
        if self.level > MIN_VOLUME {
            self.remembered_nonzero = self.level;
        }
        self.level
    }

    pub fn nudge(&mut self, delta: f64) -> f64 {
        self.set_level(self.level + finite_or_zero(delta))
    }

    pub fn toggle_mute(&mut self) -> f64 {
        if self.is_muted() {
            self.level = self.remembered_nonzero;
        } else {
            self.remembered_nonzero = self.level;
            self.level = MIN_VOLUME;
        }
        self.level
    }

    pub fn unity_fraction() -> f64 {
        UNITY_VOLUME / MAX_VOLUME
    }

    pub fn level_fraction(self) -> f64 {
        self.level / MAX_VOLUME
    }

    pub fn teal_fraction(self) -> f64 {
        self.level.min(UNITY_VOLUME) / MAX_VOLUME
    }

    pub fn boost_fraction(self) -> f64 {
        (self.level - UNITY_VOLUME).max(0.0) / MAX_VOLUME
    }

    pub fn readout(self) -> String {
        if self.is_muted() {
            "Muted".to_owned()
        } else if (self.level - self.level.round()).abs() < 0.05 {
            format!("{:.0}%", self.level)
        } else {
            format!("{:.1}%", self.level)
        }
    }
}

pub fn clamp_level(level: f64) -> f64 {
    if level.is_finite() {
        level.clamp(MIN_VOLUME, MAX_VOLUME)
    } else {
        DEFAULT_RESTORE_VOLUME
    }
}

pub fn parse_readout(text: &str) -> Option<f64> {
    let value = text.trim().strip_suffix('%').unwrap_or(text.trim()).trim();
    value
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .map(clamp_level)
}

/// Digits an exact-volume entry keeps before and after its decimal separator.
pub const ENTRY_INTEGER_DIGITS: usize = 3;
pub const ENTRY_FRACTION_DIGITS: usize = 2;

/// What typing or pasting `text` leaves in an exact-volume field: ASCII digits and
/// one decimal separator (`,` reads as `.`), at most three digits before it and
/// two after. Everything else, `%` included, is dropped; the unit is drawn beside
/// the field. [`parse_readout`] reads the result.
pub fn sanitize_entry(text: &str) -> String {
    let (mut integer, mut fraction) = (String::new(), String::new());
    let mut separated = false;
    for character in text.chars() {
        match character {
            '.' | ',' => separated = true,
            digit if digit.is_ascii_digit() => {
                if separated {
                    if fraction.len() < ENTRY_FRACTION_DIGITS {
                        fraction.push(digit);
                    }
                } else if integer.len() < ENTRY_INTEGER_DIGITS {
                    integer.push(digit);
                }
            }
            _ => {}
        }
    }
    if separated {
        format!("{integer}.{fraction}")
    } else {
        integer
    }
}

/// Reconcile an asynchronously observed engine level with the latest UI projection.
/// Older observations are ignored until mpv publishes the projected value, preventing
/// rapid nudges from re-basing on a stale poll snapshot.
pub fn reconcile_observed_level(pending: &mut Option<f64>, observed: f64) -> Option<f64> {
    let observed = clamp_level(observed);
    match *pending {
        Some(projected) if (projected - observed).abs() < OBSERVED_LEVEL_EPSILON => {
            *pending = None;
            Some(observed)
        }
        Some(_) => None,
        None => Some(observed),
    }
}

/// Where a horizontal volume track puts a level, and which level a pointer means.
///
/// The thumb is a disc `thumb` px wide riding a track `width` px wide, so its centre
/// travels from `thumb / 2` to `width - thumb / 2`. A pointer selects the level whose
/// thumb centre lands under it, and the level fill ends at that same centre, so the
/// cursor, the thumb and the fill stay together wherever the press starts (#1183).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackGeometry {
    width: f64,
    thumb: f64,
}

impl TrackGeometry {
    pub fn new(width: f64, thumb: f64) -> Self {
        let width = if width.is_finite() {
            width.max(0.0)
        } else {
            0.0
        };
        let thumb = if thumb.is_finite() {
            thumb.clamp(0.0, width)
        } else {
            0.0
        };
        Self { width, thumb }
    }

    /// Thumb-centre x at the lowest level.
    pub fn start(self) -> f64 {
        self.thumb / 2.0
    }

    /// Distance the thumb centre travels from the lowest to the highest level.
    pub fn span(self) -> f64 {
        self.width - self.thumb
    }

    /// Thumb-centre x for `level`.
    pub fn x_for_level(self, level: f64) -> f64 {
        self.start() + self.span() * (clamp_level(level) / MAX_VOLUME)
    }

    /// Level whose thumb centre sits at `x`, clamped to the track ends and rounded to
    /// the 0.1% the readout shows. `None` for a non-finite pointer or a track too narrow
    /// to travel.
    pub fn level_at(self, x: f64) -> Option<f64> {
        if !x.is_finite() || self.span() <= 0.0 {
            return None;
        }
        let fraction = ((x - self.start()) / self.span()).clamp(0.0, 1.0);
        let level = MIN_VOLUME + fraction * (MAX_VOLUME - MIN_VOLUME);
        Some(clamp_level((level * 10.0).round() / 10.0))
    }
}

fn finite_or_zero(value: f64) -> f64 {
    if value.is_finite() { value } else { 0.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_the_native_range_and_places_unity_at_76_9_percent() {
        assert_eq!(clamp_level(-1.0), 0.0);
        assert_eq!(clamp_level(131.0), 130.0);
        assert_eq!(clamp_level(f64::NAN), 100.0);
        assert!((VolumeState::unity_fraction() - 0.769_230_769).abs() < 1e-9);
    }

    #[test]
    fn separates_teal_unity_fill_from_amber_boost_fill() {
        let normal = VolumeState::new(65.0);
        assert_eq!(normal.teal_fraction(), 0.5);
        assert_eq!(normal.boost_fraction(), 0.0);
        assert!(!normal.is_boosted());

        let boosted = VolumeState::new(130.0);
        assert_eq!(boosted.teal_fraction(), VolumeState::unity_fraction());
        assert!((boosted.boost_fraction() - (30.0 / 130.0)).abs() < 1e-9);
        assert!(boosted.is_boosted());
    }

    #[test]
    fn track_pointer_puts_the_thumb_centre_under_the_cursor() {
        // The GTK capsule: a 122px track with a 14px thumb.
        let track = TrackGeometry::new(122.0, 14.0);
        assert_eq!(track.start(), 7.0);
        assert_eq!(track.span(), 108.0);
        assert_eq!(track.x_for_level(MIN_VOLUME), 7.0);
        assert_eq!(track.x_for_level(MAX_VOLUME), 115.0);
        for x in [7.0, 14.0, 30.5, 61.0, 90.0, 115.0] {
            let level = track.level_at(x).unwrap();
            // Within the readout's 0.1% rounding: 0.05% of 130% over 108px.
            assert!((track.x_for_level(level) - x).abs() < 0.05, "x={x}");
        }
        // Unity sits where its thumb centre is, not on the bare track ends.
        assert!((track.x_for_level(UNITY_VOLUME) - (7.0 + 108.0 / 1.3)).abs() < 1e-9);
    }

    #[test]
    fn track_pointer_clamps_past_the_ends_and_rejects_nonsense() {
        let track = TrackGeometry::new(122.0, 14.0);
        assert_eq!(track.level_at(0.0), Some(MIN_VOLUME));
        assert_eq!(track.level_at(-40.0), Some(MIN_VOLUME));
        assert_eq!(track.level_at(122.0), Some(MAX_VOLUME));
        assert_eq!(track.level_at(f64::NAN), None);
        assert_eq!(TrackGeometry::new(10.0, 14.0).level_at(5.0), None);
        assert_eq!(TrackGeometry::new(f64::NAN, 14.0).level_at(5.0), None);
    }

    #[test]
    fn mute_restores_the_previous_nonzero_level() {
        let mut volume = VolumeState::new(72.5);
        assert_eq!(volume.toggle_mute(), 0.0);
        assert!(volume.is_muted());
        assert_eq!(volume.remembered_nonzero(), 72.5);
        assert_eq!(volume.toggle_mute(), 72.5);
    }

    #[test]
    fn pointer_wheel_and_keyboard_nudges_share_clamping() {
        let mut volume = VolumeState::new(129.5);
        assert_eq!(volume.nudge(1.0), 130.0);
        assert_eq!(volume.nudge(1.0), 130.0);
        assert_eq!(volume.nudge(-0.1), 129.9);
        volume.set_level(0.0);
        assert_eq!(volume.nudge(-1.0), 0.0);
        assert_eq!(volume.nudge(0.1), 0.1);
    }

    #[test]
    fn readout_exposes_muted_integer_and_fine_values() {
        assert_eq!(VolumeState::new(0.0).readout(), "Muted");
        assert_eq!(VolumeState::new(100.0).readout(), "100%");
        assert_eq!(VolumeState::new(54.7).readout(), "54.7%");
    }

    #[test]
    fn exact_readout_input_accepts_percent_text_and_clamps() {
        assert_eq!(parse_readout("54.71%"), Some(54.71));
        assert_eq!(parse_readout(" 132 "), Some(130.0));
        assert_eq!(parse_readout("loud"), None);
        assert_eq!(parse_readout("NaN"), None);
    }

    #[test]
    fn entry_keeps_only_a_bounded_decimal_number() {
        assert_eq!(sanitize_entry("10dsd0"), "100");
        assert_eq!(sanitize_entry("54,7"), "54.7");
        assert_eq!(sanitize_entry("5.4.3"), "5.43");
        assert_eq!(sanitize_entry("12345"), "123");
        assert_eq!(sanitize_entry("99.555"), "99.55");
        assert_eq!(sanitize_entry("-5%"), "5");
        assert_eq!(sanitize_entry("Muted"), "");
        assert_eq!(sanitize_entry("٣"), "", "only ASCII digits");
        assert_eq!(parse_readout(&sanitize_entry("4x2,5")), Some(42.5));
        assert_eq!(parse_readout(&sanitize_entry(".5")), Some(0.5));
        assert_eq!(parse_readout(&sanitize_entry("70.")), Some(70.0));
        assert_eq!(parse_readout(&sanitize_entry(".")), None);
        assert_eq!(parse_readout(&sanitize_entry("loud")), None);
    }

    #[test]
    fn stale_engine_observations_cannot_rebase_rapid_ui_nudges() {
        let mut pending = Some(79.1);
        assert_eq!(reconcile_observed_level(&mut pending, 78.0), None);
        assert_eq!(pending, Some(79.1));

        let mut projected = VolumeState::new(pending.unwrap());
        assert_eq!(projected.nudge(1.0), 80.1);
        pending = Some(projected.level());
        assert_eq!(reconcile_observed_level(&mut pending, 79.1), None);
        assert_eq!(reconcile_observed_level(&mut pending, 80.1), Some(80.1));
        assert_eq!(pending, None);
        assert_eq!(reconcile_observed_level(&mut pending, 67.0), Some(67.0));
    }
}
