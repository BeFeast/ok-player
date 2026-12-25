//! When playback that waits for the network says so.
//!
//! libmpv holds playback while its cache refills. It also blocks on a remote seek and on the
//! first decoded packet without calling that a refill. Most of these waits are over before the
//! viewer misses the picture, so the notice comes only when one goes on, and leaves at once.
//! The delays add up to the session's and the macOS shell's.

use std::time::{Duration, Instant};

/// How long a cache refill goes on before the notice.
const REFILL_DELAY: Duration = Duration::from_millis(180);
/// The same for a remote seek or an idle decoder, which more often end by themselves.
const STALL_DELAY: Duration = Duration::from_millis(480);

/// What one look at the player says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NetworkWaitFacts {
    /// The source still opens, and the loading cue says so.
    pub opening: bool,
    /// The source is open and the viewer has not paused it.
    pub playing: bool,
    /// The engine reads the source from an address, not from a file.
    pub remote: bool,
    /// libmpv's `paused-for-cache`.
    pub refilling: bool,
    /// libmpv's `seeking` or `core-idle`.
    pub stalled: bool,
}

/// Follows the waits of the playing source from one look to the next.
#[derive(Debug, Default)]
pub struct NetworkWait {
    since: Option<Instant>,
    refilling_since: Option<Instant>,
    shown: bool,
}

impl NetworkWait {
    /// Whether the notice shows now.
    pub fn observe(&mut self, facts: NetworkWaitFacts, now: Instant) -> bool {
        if facts.opening {
            // A wait right after the open takes over from the loading cue without a gap.
            *self = Self {
                shown: true,
                ..Self::default()
            };
            return false;
        }
        let waits = facts.refilling || (facts.remote && facts.stalled);
        if !(facts.playing && waits) {
            *self = Self::default();
            return false;
        }
        let since = *self.since.get_or_insert(now);
        self.refilling_since = facts.refilling.then(|| self.refilling_since.unwrap_or(now));
        let lasts = |since: Instant, delay| now.saturating_duration_since(since) >= delay;
        self.shown |= lasts(since, STALL_DELAY)
            || self
                .refilling_since
                .is_some_and(|since| lasts(since, REFILL_DELAY));
        self.shown
    }
}

/// The line of the notice. `percent` is libmpv's `cache-buffering-state`, which measures only a
/// cache refill.
#[must_use]
pub fn buffering_label(percent: Option<i64>) -> String {
    percent.map_or_else(
        || "Buffering…".to_owned(),
        |percent| format!("Buffering {}%", percent.clamp(0, 100)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAYING: NetworkWaitFacts = NetworkWaitFacts {
        opening: false,
        playing: true,
        remote: true,
        refilling: false,
        stalled: false,
    };
    const REFILLING: NetworkWaitFacts = NetworkWaitFacts {
        refilling: true,
        stalled: true,
        ..PLAYING
    };
    const STALLED: NetworkWaitFacts = NetworkWaitFacts {
        stalled: true,
        ..PLAYING
    };
    const OPENING: NetworkWaitFacts = NetworkWaitFacts {
        opening: true,
        playing: false,
        ..STALLED
    };

    /// The answers to looks 200 ms apart, as the Linux shell takes them.
    fn looks(wait: &mut NetworkWait, facts: &[NetworkWaitFacts]) -> Vec<bool> {
        let start = Instant::now();
        (0_u32..)
            .zip(facts)
            .map(|(look, facts)| wait.observe(*facts, start + Duration::from_millis(200) * look))
            .collect()
    }

    #[test]
    fn a_refill_that_goes_on_is_shown_until_playback_runs() {
        assert_eq!(
            looks(
                &mut NetworkWait::default(),
                &[PLAYING, REFILLING, REFILLING, STALLED, PLAYING, REFILLING]
            ),
            [false, false, true, true, false, false]
        );
    }

    #[test]
    fn short_waits_never_add_up_to_a_notice() {
        let facts = [REFILLING, PLAYING, STALLED, STALLED, PLAYING].repeat(4);
        assert!(!looks(&mut NetworkWait::default(), &facts).contains(&true));
    }

    #[test]
    fn a_seek_waits_longer_and_only_for_an_address() {
        assert_eq!(
            looks(&mut NetworkWait::default(), &[STALLED; 4]),
            [false, false, false, true]
        );
        let file = NetworkWaitFacts {
            remote: false,
            ..STALLED
        };
        assert!(!looks(&mut NetworkWait::default(), &[file; 20]).contains(&true));
    }

    #[test]
    fn a_pause_by_the_viewer_hides_the_notice_and_starts_the_count_again() {
        let paused = NetworkWaitFacts {
            playing: false,
            ..REFILLING
        };
        assert_eq!(
            looks(
                &mut NetworkWait::default(),
                &[REFILLING, REFILLING, paused, paused, REFILLING, REFILLING]
            ),
            [false, true, false, false, false, true]
        );
    }

    #[test]
    fn the_first_refill_follows_the_loading_cue_without_a_gap() {
        assert_eq!(
            looks(
                &mut NetworkWait::default(),
                &[OPENING, OPENING, STALLED, REFILLING, PLAYING, STALLED]
            ),
            [false, false, true, true, false, false]
        );
    }

    #[test]
    fn the_line_names_the_progress_libmpv_reports() {
        assert_eq!(buffering_label(None), "Buffering…");
        assert_eq!(buffering_label(Some(45)), "Buffering 45%");
        assert_eq!(buffering_label(Some(250)), "Buffering 100%");
    }
}
