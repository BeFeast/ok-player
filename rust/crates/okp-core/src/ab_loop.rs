//! Portable A–B loop state machine, timeline marker/region projection, and
//! readout formatting shared across shells and M30 Clip Export.

use serde::{Deserialize, Serialize};

use crate::{seek_readout, time_code};

/// Endpoints closer than this (in seconds) collapse into one combined `A-B`
/// marker on the timeline so labels do not overlap, matching Linux GTK.
pub const COMBINED_MARK_EPSILON_SECS: f64 = 0.5;

/// The current A–B loop endpoints, in seconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AbLoopPoints {
    pub a: Option<f64>,
    pub b: Option<f64>,
}

/// High-level phase of the A–B loop state machine.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AbLoopPhase {
    Inactive,
    StartOnly { a: f64 },
    EndOnly { b: f64 },
    Looping { a: f64, b: f64 },
}

/// Kind of A–B marker drawn on the scrubber track.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbLoopMarkKind {
    Start,
    End,
    Combined,
}

/// One projected A–B marker on the timeline.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AbLoopMarker {
    pub time: f64,
    pub fraction: f64,
    pub kind: AbLoopMarkKind,
    pub label: String,
}

/// Highlighted loop span between A and B as normalized `[0, 1]` fractions.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AbLoopRegion {
    pub start_fraction: f64,
    pub end_fraction: f64,
}

impl AbLoopPoints {
    pub fn new(a: Option<f64>, b: Option<f64>) -> Self {
        Self { a, b }.sanitized()
    }

    /// Filter out non-finite or negative endpoints.
    #[must_use]
    pub fn sanitized(self) -> Self {
        Self {
            a: self.a.filter(|value| value.is_finite() && *value >= 0.0),
            b: self.b.filter(|value| value.is_finite() && *value >= 0.0),
        }
    }

    pub fn is_active(self) -> bool {
        let clean = self.sanitized();
        clean.a.is_some() || clean.b.is_some()
    }

    pub fn is_looping(self) -> bool {
        let clean = self.sanitized();
        clean.a.is_some() && clean.b.is_some()
    }

    pub fn phase(self) -> AbLoopPhase {
        let clean = self.sanitized();
        match (clean.a, clean.b) {
            (Some(a), Some(b)) => AbLoopPhase::Looping { a, b },
            (Some(a), None) => AbLoopPhase::StartOnly { a },
            (None, Some(b)) => AbLoopPhase::EndOnly { b },
            (None, None) => AbLoopPhase::Inactive,
        }
    }

    /// Ordered `(start, end)` pair in seconds when both endpoints are set.
    pub fn ordered_range(self) -> Option<(f64, f64)> {
        let clean = self.sanitized();
        match (clean.a, clean.b) {
            (Some(a), Some(b)) => Some((a.min(b), a.max(b))),
            _ => None,
        }
    }
}

/// Whether two endpoints sit close enough to combine into a single `A-B` tick.
pub fn should_combine_marks(a: f64, b: f64) -> bool {
    a.is_finite() && b.is_finite() && (a - b).abs() <= COMBINED_MARK_EPSILON_SECS
}

/// Pure A -> B -> Clear cycle matching mpv's `ab-loop` command.
///
/// - Inactive -> sets `A` to `position` (clamped to valid media range).
/// - `A` set (no `B`) -> sets `B` to `position`.
/// - Both set (or only `B` set) -> clears both endpoints.
#[must_use]
pub fn next_cycle_state(
    current: AbLoopPoints,
    position: f64,
    duration: Option<f64>,
) -> AbLoopPoints {
    let clean = current.sanitized();
    let clamped = seek_readout::clamp_target(position, duration.unwrap_or(0.0));
    match (clean.a, clean.b) {
        (None, None) => AbLoopPoints {
            a: Some(clamped),
            b: None,
        },
        (Some(a), None) => AbLoopPoints {
            a: Some(a),
            b: Some(clamped),
        },
        (Some(_), Some(_)) | (None, Some(_)) => AbLoopPoints::default(),
    }
}

/// Project timeline markers and the highlighted loop region for `points` against
/// `duration`. Unknown or non-positive durations (live streams) emit no markers
/// or region.
#[must_use]
pub fn markers_and_region(
    points: AbLoopPoints,
    duration: Option<f64>,
) -> (Vec<AbLoopMarker>, Option<AbLoopRegion>) {
    let Some(duration) = duration.filter(|value| value.is_finite() && *value > 0.0) else {
        return (Vec::new(), None);
    };
    let clean = points.sanitized();
    let fraction = |time: f64| (time / duration).clamp(0.0, 1.0);
    match (clean.a, clean.b) {
        (Some(a), Some(b)) => {
            let start = a.min(b);
            let end = a.max(b);
            let region = Some(AbLoopRegion {
                start_fraction: fraction(start),
                end_fraction: fraction(end),
            });
            let markers = if should_combine_marks(a, b) {
                let mid = a + (b - a) / 2.0;
                vec![AbLoopMarker {
                    time: mid,
                    fraction: fraction(mid),
                    kind: AbLoopMarkKind::Combined,
                    label: "A-B".to_owned(),
                }]
            } else {
                vec![
                    AbLoopMarker {
                        time: a,
                        fraction: fraction(a),
                        kind: AbLoopMarkKind::Start,
                        label: "A".to_owned(),
                    },
                    AbLoopMarker {
                        time: b,
                        fraction: fraction(b),
                        kind: AbLoopMarkKind::End,
                        label: "B".to_owned(),
                    },
                ]
            };
            (markers, region)
        }
        (Some(a), None) => (
            vec![AbLoopMarker {
                time: a,
                fraction: fraction(a),
                kind: AbLoopMarkKind::Start,
                label: "A".to_owned(),
            }],
            None,
        ),
        (None, Some(b)) => (
            vec![AbLoopMarker {
                time: b,
                fraction: fraction(b),
                kind: AbLoopMarkKind::End,
                label: "B".to_owned(),
            }],
            None,
        ),
        (None, None) => (Vec::new(), None),
    }
}

/// Human-readable transient toast notice describing an A–B loop state update.
/// Matches the Linux GTK copy verbatim.
#[must_use]
pub fn format_notice(points: AbLoopPoints, was_active: bool) -> Option<String> {
    let clean = points.sanitized();
    match (clean.a, clean.b) {
        (Some(a), Some(b)) => Some(format!(
            "A-B loop: {} - {}",
            time_code::format_clock(a),
            time_code::format_clock(b)
        )),
        (Some(a), None) => Some(format!("A-B loop: start at {}", time_code::format_clock(a))),
        (None, Some(b)) => Some(format!("A-B loop: end at {}", time_code::format_clock(b))),
        (None, None) if was_active => Some("A-B loop cleared".to_owned()),
        (None, None) => None,
    }
}

/// Compact indicator label for the on-screen A–B badge while active.
#[must_use]
pub fn format_indicator(points: AbLoopPoints) -> Option<String> {
    let clean = points.sanitized();
    match (clean.a, clean.b) {
        (Some(a), Some(b)) => Some(format!(
            "A–B {}–{}",
            time_code::format_clock(a),
            time_code::format_clock(b)
        )),
        (Some(a), None) => Some(format!("A {}", time_code::format_clock(a))),
        (None, Some(b)) => Some(format!("B {}", time_code::format_clock(b))),
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clip_export::{ClipExportLimits, ClipExportTooling, clip_export_eligibility};

    #[test]
    fn cycle_transitions_from_inactive_to_a_then_b_then_clear() {
        let start = AbLoopPoints::default();
        assert_eq!(start.phase(), AbLoopPhase::Inactive);
        assert!(!start.is_active());

        let with_a = next_cycle_state(start, 2.5, Some(20.0));
        assert_eq!(with_a, AbLoopPoints::new(Some(2.5), None));
        assert!(with_a.is_active());
        assert!(!with_a.is_looping());
        assert_eq!(
            format_notice(with_a, false).as_deref(),
            Some("A-B loop: start at 00:02")
        );
        assert_eq!(format_indicator(with_a).as_deref(), Some("A 00:02"));

        let with_ab = next_cycle_state(with_a, 8.2, Some(20.0));
        assert_eq!(with_ab, AbLoopPoints::new(Some(2.5), Some(8.2)));
        assert!(with_ab.is_looping());
        assert_eq!(with_ab.ordered_range(), Some((2.5, 8.2)));
        assert_eq!(
            format_notice(with_ab, true).as_deref(),
            Some("A-B loop: 00:02 - 00:08")
        );
        assert_eq!(
            format_indicator(with_ab).as_deref(),
            Some("A–B 00:02–00:08")
        );

        let cleared = next_cycle_state(with_ab, 5.0, Some(20.0));
        assert_eq!(cleared, AbLoopPoints::default());
        assert!(!cleared.is_active());
        assert_eq!(
            format_notice(cleared, true).as_deref(),
            Some("A-B loop cleared")
        );
        assert_eq!(format_notice(cleared, false), None);
        assert_eq!(format_indicator(cleared), None);
    }

    #[test]
    fn markers_and_region_follow_endpoints_and_combine_near_pairs() {
        let pair = AbLoopPoints::new(Some(4.0), Some(12.0));
        let (markers, region) = markers_and_region(pair, Some(20.0));
        assert_eq!(markers.len(), 2);
        assert_eq!(markers[0].kind, AbLoopMarkKind::Start);
        assert_eq!(markers[0].label, "A");
        assert!((markers[0].fraction - 0.2).abs() < 1e-12);
        assert_eq!(markers[1].kind, AbLoopMarkKind::End);
        assert_eq!(markers[1].label, "B");
        assert!((markers[1].fraction - 0.6).abs() < 1e-12);
        assert_eq!(
            region,
            Some(AbLoopRegion {
                start_fraction: 0.2,
                end_fraction: 0.6,
            })
        );

        // Degenerate pair collapses into one combined A-B marker.
        assert!(should_combine_marks(12.0, 12.5));
        assert!(!should_combine_marks(12.0, 12.501));
        let near = AbLoopPoints::new(Some(10.0), Some(10.4));
        let (near_markers, near_region) = markers_and_region(near, Some(20.0));
        assert_eq!(near_markers.len(), 1);
        assert_eq!(near_markers[0].kind, AbLoopMarkKind::Combined);
        assert_eq!(near_markers[0].label, "A-B");
        assert!((near_markers[0].time - 10.2).abs() < 1e-12);
        assert!(near_region.is_some());
    }

    #[test]
    fn unknown_duration_emits_no_markers_or_region_and_sanitizes_bad_points() {
        let pair = AbLoopPoints::new(Some(4.0), Some(12.0));
        assert_eq!(markers_and_region(pair, None), (Vec::new(), None));
        assert_eq!(markers_and_region(pair, Some(0.0)), (Vec::new(), None));
        assert_eq!(markers_and_region(pair, Some(f64::NAN)), (Vec::new(), None));

        let dirty = AbLoopPoints {
            a: Some(-3.0),
            b: Some(f64::INFINITY),
        };
        assert_eq!(dirty.sanitized(), AbLoopPoints::default());
        assert!(!dirty.is_active());
    }

    #[test]
    fn reversed_endpoints_still_produce_ordered_region() {
        let reversed = AbLoopPoints::new(Some(15.0), Some(5.0));
        let (_, region) = markers_and_region(reversed, Some(20.0));
        assert_eq!(
            region,
            Some(AbLoopRegion {
                start_fraction: 0.25,
                end_fraction: 0.75,
            })
        );
    }

    #[test]
    fn valid_loop_feeds_clip_export_eligibility() {
        let pair = AbLoopPoints::new(Some(2.0), Some(8.0));
        let eligibility = clip_export_eligibility(
            pair.a,
            pair.b,
            ClipExportTooling::Available,
            ClipExportLimits::default(),
        );
        assert!(eligibility.is_ready());
    }
}
