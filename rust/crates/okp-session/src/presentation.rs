//! The rate at which new video frames reach the screen.
//!
//! The render context counts a frame as presented when a draw consumed a new
//! frame libmpv queued and the shell then reported the swap
//! (`OpenGlRenderer::presented_frames`). This turns that count into the
//! `Presented Frames` and `Presented FPS` rows of Media information, and, when
//! `OKP_PRESENTATION_LOG` names a file, into one line a second there, from
//! which an acceptance run derives the presented rate over any window.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::time::{Duration, Instant};

use okp_core::media_info::InfoSection;

/// The environment variable naming the presentation log file.
pub(crate) const LOG_ENV: &str = "OKP_PRESENTATION_LOG";

/// How long a rate window lasts, and so how often a log line is written.
const WINDOW: Duration = Duration::from_secs(1);
/// After this long without a new frame (paused, ended), no rate is shown.
const STALE_AFTER: Duration = Duration::from_millis(1500);

/// Engine state the log line carries next to the count.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub(crate) struct LogContext {
    pub(crate) vo_drops: i64,
    pub(crate) decoder_drops: i64,
    pub(crate) position: Option<f64>,
}

pub(crate) struct PresentationMeter {
    started: Instant,
    /// Frames presented across every render context this engine had.
    total: u64,
    /// The current render context's count at the last sample.
    context_count: u64,
    window_start: Instant,
    window_total: u64,
    rate: Option<f64>,
    last_frame: Option<Instant>,
    log: Option<File>,
}

impl PresentationMeter {
    pub(crate) fn new(now: Instant, log: Option<File>) -> Self {
        Self {
            started: now,
            total: 0,
            context_count: 0,
            window_start: now,
            window_total: 0,
            rate: None,
            last_frame: None,
            log,
        }
    }

    /// The meter with the log file `OKP_PRESENTATION_LOG` names, if any. A file
    /// that cannot be opened leaves the log off.
    pub(crate) fn from_env(now: Instant) -> Self {
        let log = std::env::var_os(LOG_ENV)
            .filter(|path| !path.is_empty())
            .and_then(|path| OpenOptions::new().create(true).append(true).open(path).ok());
        Self::new(now, log)
    }

    pub(crate) fn logging(&self) -> bool {
        self.log.is_some()
    }

    /// Take the render context's presented count after a swap. Returns true when
    /// a rate window closed, which is when a log line is due.
    pub(crate) fn sample(&mut self, context_count: u64, now: Instant) -> bool {
        // A new render context counts from zero again.
        let new_frames = context_count
            .checked_sub(self.context_count)
            .unwrap_or(context_count);
        self.context_count = context_count;
        if new_frames == 0 {
            return false;
        }
        self.total += new_frames;
        // Playback that resumes after a pause starts a fresh window, so the
        // pause is not averaged into the rate.
        if self
            .last_frame
            .is_none_or(|last| now.duration_since(last) >= STALE_AFTER)
        {
            self.window_start = now;
            self.window_total = self.total;
        }
        self.last_frame = Some(now);
        let elapsed = now.duration_since(self.window_start);
        if elapsed < WINDOW {
            return false;
        }
        self.rate = Some((self.total - self.window_total) as f64 / elapsed.as_secs_f64());
        self.window_start = now;
        self.window_total = self.total;
        true
    }

    pub(crate) fn total(&self) -> u64 {
        self.total
    }

    /// The presented rate over the last closed window, while frames still arrive.
    pub(crate) fn rate(&self, now: Instant) -> Option<f64> {
        self.last_frame
            .filter(|last| now.duration_since(*last) < STALE_AFTER)
            .and(self.rate)
    }

    /// One line: seconds since the engine started, the total presented count,
    /// the last window's rate, and the drop counters and position at that time.
    pub(crate) fn line(&self, now: Instant, context: LogContext) -> String {
        let rate = self
            .rate(now)
            .map_or_else(|| "-".to_owned(), |rate| format!("{rate:.3}"));
        let position = context
            .position
            .filter(|position| position.is_finite())
            .map_or_else(|| "-".to_owned(), |position| format!("{position:.3}"));
        format!(
            "okp-presentation t={:.3} presented={} fps={rate} vo_drops={} decoder_drops={} pos={position}\n",
            now.duration_since(self.started).as_secs_f64(),
            self.total,
            context.vo_drops,
            context.decoder_drops,
        )
    }

    pub(crate) fn write_line(&mut self, now: Instant, context: LogContext) {
        let line = self.line(now, context);
        if let Some(log) = &mut self.log
            && log.write_all(line.as_bytes()).is_err()
        {
            // A log that cannot be written stays off rather than retrying each
            // second on the render thread.
            self.log = None;
        }
    }

    /// Add the presented rows to the statistics section.
    pub(crate) fn add_rows(&self, section: &mut InfoSection, now: Instant) {
        section.add("Presented Frames", self.total().to_string());
        section.add_option(
            "Presented FPS",
            self.rate(now).map(|rate| format!("{rate:.2}")),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(start: Instant, millis: u64) -> Instant {
        start + Duration::from_millis(millis)
    }

    #[test]
    fn the_rate_is_frames_over_a_closed_window() {
        let start = Instant::now();
        let mut meter = PresentationMeter::new(start, None);
        assert!(!meter.sample(1, at(start, 0)));
        // 30 more frames over the next second, one every 33⅓ ms.
        let mut closed = false;
        for frame in 1..=30u64 {
            closed = meter.sample(1 + frame, at(start, frame * 1000 / 30));
        }
        assert!(closed, "the window closes at one second");
        let rate = meter.rate(at(start, 1000)).expect("a rate while playing");
        assert!((rate - 30.0).abs() < 1e-9, "{rate}");
        assert_eq!(meter.total(), 31);
    }

    #[test]
    fn a_pause_hides_the_rate_and_is_not_averaged_in() {
        let start = Instant::now();
        let mut meter = PresentationMeter::new(start, None);
        for frame in 0..=60u64 {
            meter.sample(frame + 1, at(start, frame * 1000 / 60));
        }
        assert!(meter.rate(at(start, 1000)).is_some());
        assert_eq!(meter.rate(at(start, 3000)), None, "paused: no rate");
        // Resumed after five seconds: the first window holds only new frames.
        for frame in 0..=30u64 {
            meter.sample(62 + frame, at(start, 6000 + frame * 1000 / 30));
        }
        let rate = meter.rate(at(start, 7000)).expect("playing again");
        assert!((rate - 30.0).abs() < 1e-9, "{rate}");
    }

    #[test]
    fn a_new_render_context_keeps_the_total() {
        let start = Instant::now();
        let mut meter = PresentationMeter::new(start, None);
        meter.sample(40, at(start, 0));
        meter.sample(3, at(start, 10));
        assert_eq!(meter.total(), 43);
    }

    #[test]
    fn the_log_line_and_rows_report_the_count_and_rate() {
        let start = Instant::now();
        let mut meter = PresentationMeter::new(start, None);
        for frame in 0..=30u64 {
            meter.sample(frame + 1, at(start, frame * 1000 / 30));
        }
        let context = LogContext {
            vo_drops: 2,
            decoder_drops: 0,
            position: Some(5.25),
        };
        assert_eq!(
            meter.line(at(start, 1000), context),
            "okp-presentation t=1.000 presented=31 fps=30.000 vo_drops=2 decoder_drops=0 pos=5.250\n"
        );
        let mut section = InfoSection::new("Playback");
        meter.add_rows(&mut section, at(start, 1000));
        let rows: Vec<_> = section
            .rows
            .iter()
            .map(|row| (row.label.as_str(), row.value.as_str()))
            .collect();
        assert_eq!(
            rows,
            [("Presented Frames", "31"), ("Presented FPS", "30.00")]
        );
    }
}
