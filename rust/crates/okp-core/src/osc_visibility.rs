//! Portable projection for the standard playback OSC's surface state.
//!
//! The platform shell supplies three facts: whether media is loaded, whether a
//! mutually exclusive surface such as compact mode suppresses the standard
//! OSC, and whether auto-hide currently reveals the controls. The projection
//! keeps the media-presence boundary distinct from the reveal animation: an
//! auto-hidden OSC remains mapped for motion, while an idle-canvas OSC is
//! absent from layout, focus traversal, and hit testing.

/// Effective surface state for the standard playback OSC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OscVisibility {
    pub visible: bool,
    pub mapped: bool,
    pub focusable: bool,
    pub hit_testable: bool,
}

impl OscVisibility {
    pub const HIDDEN: Self = Self {
        visible: false,
        mapped: false,
        focusable: false,
        hit_testable: false,
    };
}

/// Project media, surface, and reveal state into platform widget semantics.
#[must_use]
pub const fn project(has_media: bool, surface_suppressed: bool, revealed: bool) -> OscVisibility {
    let present = has_media && !surface_suppressed;
    let interactive = present && revealed;
    OscVisibility {
        visible: present,
        mapped: present,
        focusable: interactive,
        hit_testable: interactive,
    }
}

/// Tells a hand on the pointer from a pointer that merely rests over the window.
///
/// A toolkit repeats the motion event with unchanged coordinates whenever the
/// layout under a resting pointer changes, which during playback is about every
/// clock tick. Counting those as activity restarts the hide delay forever.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PointerActivity {
    last: Option<(f64, f64)>,
}

impl PointerActivity {
    /// Distance from the last counted position that counts as a movement.
    const MIN_TRAVEL: f64 = 1.0;

    /// Whether a motion event at this position is activity. A held button always
    /// is: the controls must not disappear in the middle of a drag.
    pub fn moved(&mut self, x: f64, y: f64, button_held: bool) -> bool {
        let travelled = self
            .last
            .is_none_or(|(last_x, last_y)| (x - last_x).hypot(y - last_y) >= Self::MIN_TRAVEL);
        if travelled {
            self.last = Some((x, y));
        }
        travelled || button_held
    }

    /// The pointer left the window; its next position is activity wherever it is.
    pub fn left(&mut self) {
        self.last = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_lifecycle_maps_the_osc_once_and_unmaps_it_once() {
        let visible = OscVisibility {
            visible: true,
            mapped: true,
            focusable: true,
            hit_testable: true,
        };
        let states = [
            ("initial Welcome", false, OscVisibility::HIDDEN),
            ("Continue Watching", false, OscVisibility::HIDDEN),
            ("History", false, OscVisibility::HIDDEN),
            ("media loaded", true, visible),
            ("duplicate media poll", true, visible),
            ("Close Media", false, OscVisibility::HIDDEN),
        ];

        for (state, has_media, expected) in states {
            assert_eq!(project(has_media, false, true), expected, "{state}");
        }

        let mapping_changes = states
            .windows(2)
            .filter(|pair| pair[0].2.mapped != pair[1].2.mapped)
            .count();
        assert_eq!(mapping_changes, 2, "one load and one Close Media edge");
    }

    #[test]
    fn auto_hide_keeps_the_media_osc_mapped_but_noninteractive() {
        assert_eq!(
            project(true, false, false),
            OscVisibility {
                visible: true,
                mapped: true,
                focusable: false,
                hit_testable: false,
            }
        );
    }

    #[test]
    fn compact_mode_suppresses_the_standard_osc_even_with_media() {
        assert_eq!(project(true, true, true), OscVisibility::HIDDEN);
    }

    #[test]
    fn repeated_motion_at_one_place_is_not_activity() {
        let mut pointer = PointerActivity::default();
        assert!(pointer.moved(900.0, 994.0, false), "the first position");
        for _ in 0..100 {
            assert!(!pointer.moved(900.0, 994.0, false));
        }
        assert!(pointer.moved(901.0, 994.0, false), "one pixel of travel");
    }

    #[test]
    fn slow_travel_adds_up_to_activity() {
        let mut pointer = PointerActivity::default();
        assert!(pointer.moved(10.0, 10.0, false));
        assert!(!pointer.moved(10.5, 10.0, false));
        assert!(pointer.moved(11.0, 10.0, false));
    }

    #[test]
    fn a_held_button_is_activity_without_travel() {
        let mut pointer = PointerActivity::default();
        assert!(pointer.moved(10.0, 10.0, true));
        assert!(pointer.moved(10.0, 10.0, true));
        assert!(!pointer.moved(10.0, 10.0, false));
    }

    #[test]
    fn coming_back_to_the_same_place_is_activity() {
        let mut pointer = PointerActivity::default();
        assert!(pointer.moved(10.0, 10.0, false));
        pointer.left();
        assert!(pointer.moved(10.0, 10.0, false));
    }
}
