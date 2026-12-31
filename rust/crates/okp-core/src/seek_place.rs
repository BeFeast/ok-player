//! Which clock readings count as playback, including for hosts with their own libmpv pump.
use std::time::{Duration, Instant};

/// A seek whose target a server has still to send.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SeekUnderWay {
    since: Option<Instant>,
}

impl SeekUnderWay {
    /// A server that is there answers a seek within half a second or so, and a slow line takes longer.
    /// After this long it has most likely gone away, and nobody will ever be at the target.
    pub const ANSWERS_WITHIN: Duration = Duration::from_secs(3);

    /// `since`: when the viewer asked for the last seek.
    #[must_use]
    pub fn since(since: Instant) -> Self {
        Self { since: Some(since) }
    }

    /// Whether the target is the place of a viewer who leaves the film now: they see it on the clock
    /// and do not wait for the picture. Not for what is written while the film stays open, nor for a
    /// film whose connection broke.
    #[must_use]
    pub fn is_place_on_leaving(self, now: Instant) -> bool {
        self.since
            .is_some_and(|since| Self::within_wait(now.saturating_duration_since(since)))
    }

    /// For hosts that keep their own monotonic clock.
    #[must_use]
    pub fn within_wait(elapsed: Duration) -> bool {
        elapsed < Self::ANSWERS_WITHIN
    }
}

/// `gone`: a seek waits for a server that does not answer. `starts_again`: a film that repeats is on its
/// way to its start, and was watched to its end before.
#[must_use]
pub fn place_before_seek(gone: bool, starts_again: bool, played: Option<f64>) -> Option<f64> {
    played.filter(|_| gone && !starts_again)
}

/// Whether the clock says where the file is. While the file is being closed there is no answer to
/// `eof-reached`, and the clock can still name the target of a seek.
#[must_use]
pub fn is_settled(seeking: bool, eof_reached: Option<&str>) -> bool {
    !seeking && eof_reached == Some("no")
}

/// Whether libmpv reads this file from the computer itself. Its own protocols are not taken apart: what
/// they lead to can be on a server.
#[must_use]
pub fn is_on_disk(location: &str) -> bool {
    location
        .split_once("://")
        .is_none_or(|(scheme, _)| scheme.eq_ignore_ascii_case("file"))
}

/// A normal step of the playhead, allowing for playback speed and scheduling.
#[must_use]
pub fn playing_step(last: f64, at: f64, elapsed: Duration) -> bool {
    let most = elapsed.as_secs_f64().min(1.0) * 4.0 + 0.5;
    at > last && at - last <= most
}

/// One step can be the last picture that libmpv looks for after a broken connection.
#[must_use]
pub fn may_report(doubtful: bool, steps: u32) -> bool {
    !doubtful || steps > 1
}
