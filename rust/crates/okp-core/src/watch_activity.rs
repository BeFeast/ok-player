//! History policy shared by local playback and authenticated media sources.
mod catalog;
mod search;
pub use catalog::{
    Edit, HistoryCandidate, HistoryCategory, RemoteDismissals, Timeline, ViewOptions, WatchFeed,
    WatchRow,
};
use std::time::{Duration, Instant};

/// Track a short replay separately until the viewer has actually watched for
/// three minutes. Seeking, pausing, and keeping a stalled stream open must not
/// promote a demonstration to the main resume point.
#[derive(Debug, Clone, Default)]
pub struct PreviewGuard {
    main: Option<f64>,
    previous: Option<(Instant, f64)>,
    watched: Duration,
}

impl PreviewGuard {
    pub fn new(main_position: Option<f64>) -> Self {
        Self {
            main: main_position.filter(|p| p.is_finite() && *p > 0.0),
            ..Self::default()
        }
    }

    /// The media was watched to its end and goes on from its start by itself. What was kept of it
    /// stays, wherever the playhead is, until it is really watched again.
    pub fn after_the_end() -> Self {
        Self {
            main: Some(f64::INFINITY),
            ..Self::default()
        }
    }

    /// Nothing at all may be written about the media, not even a short replay.
    pub fn keeps_the_end(&self) -> bool {
        self.main == Some(f64::INFINITY) && self.watched < Duration::from_secs(180)
    }

    fn behind(&self, position: f64) -> bool {
        position >= 0.0 && self.main.is_some_and(|main| position + 120.0 < main)
    }

    pub fn observe(&mut self, now: Instant, position: f64, playing: bool) {
        if !self.behind(position) {
            self.previous = None;
            self.watched = Duration::ZERO;
            return;
        }
        if let Some((then, last)) = self.previous {
            let elapsed = now.saturating_duration_since(then);
            let advance = position - last;
            // UI queries can poll the same engine sample several times. Keep
            // the previous frame's clock until video advances, but bound the
            // interval during stalls so a later seek cannot count the wait.
            if playing && advance == 0.0 && elapsed < Duration::from_secs(2) {
                return;
            }
            // A large jump forward is a seek. Do not count a clock gap
            // during sleep or buffering as watched time either.
            if advance > 0.0 && advance <= elapsed.as_secs_f64() * 4.0 + 1.0 {
                self.watched = self.watched.saturating_add(
                    elapsed.min(Duration::from_secs_f64((advance * 4.0).min(180.0))),
                );
            }
        }
        self.previous = playing.then_some((now, position));
    }

    pub fn protects(&self, position: f64) -> bool {
        self.behind(position) && self.watched < Duration::from_secs(180)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_waits_for_playback_and_excludes_pauses_and_skips() {
        let now = Instant::now();
        let mut preview = PreviewGuard::new(Some(3120.0));
        let at = |seconds| now + Duration::from_secs(seconds);
        preview.observe(now, 0.0, true);
        preview.observe(at(1), 175.0, true);
        preview.observe(at(6), 180.0, false);
        preview.observe(at(300), 180.0, true);
        preview.observe(at(474), 354.0, true);
        assert!(preview.protects(354.0));
        preview.observe(at(475), 355.0, true);
        assert!(!preview.protects(355.0));
        assert!(!preview.protects(3000.0));
        assert!(!PreviewGuard::default().protects(180.0));
    }

    #[test]
    fn the_end_stays_until_the_media_is_really_watched_again() {
        let now = Instant::now();
        let mut guard = PreviewGuard::after_the_end();
        for second in 0..180 {
            guard.observe(now + Duration::from_secs(second), second as f64, true);
        }
        assert!(guard.keeps_the_end() && guard.protects(179.0));
        // A jump to the end is not watching.
        guard.observe(now + Duration::from_secs(180), 7199.0, true);
        assert!(guard.keeps_the_end());
        guard.observe(now + Duration::from_secs(182), 7201.0, true);
        assert!(!guard.keeps_the_end() && !guard.protects(7201.0));
        assert!(!PreviewGuard::new(Some(3120.0)).keeps_the_end());
    }

    #[test]
    fn repeated_observations_between_frames_do_not_delay_a_real_restart() {
        let now = Instant::now();
        let mut preview = PreviewGuard::new(Some(3120.0));
        for step in 0..=360 {
            let position = (step / 2) as f64;
            preview.observe(now + Duration::from_millis(step * 500), position, true);
        }
        assert!(!preview.protects(180.0));
    }
}

#[cfg(test)]
mod feed_tests;
