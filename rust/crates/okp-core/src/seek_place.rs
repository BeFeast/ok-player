//! Which clock readings count as playback, including for hosts with their own libmpv pump.
use crate::web_stream::{LastSeen, is_lost_connection, is_web_address};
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

/// A reading of the engine for a single open. Unknown EOF means the file is closing.
#[derive(Clone, Copy, Debug, Default)]
pub struct Reading {
    pub at: f64,
    pub duration: f64,
    pub seeking: bool,
    pub eof: Option<bool>,
    pub paused: bool,
    pub restart: bool,
}

struct Request {
    id: u64,
    target: f64,
    accepted: bool,
    moving: bool,
    failed: bool,
}

/// A run of consecutive, small steps. An isolated picture after a failed read
/// must not become the place to resume or evidence that a reader recovered.
#[derive(Default)]
struct Run {
    clock: Option<(Instant, f64)>,
    since: Option<Instant>,
    steps: u32,
}

impl Run {
    fn update(&mut self, now: Instant, at: f64) {
        if let Some((then, last)) = self.clock {
            let elapsed = now.saturating_duration_since(then);
            if at == last && elapsed <= Duration::from_millis(500) {
                return;
            }
            if playing_step(last, at, elapsed) {
                self.since.get_or_insert(then);
                self.steps = self.steps.saturating_add(1);
            } else {
                *self = Self::default();
            }
        }
        self.clock = Some((now, at));
    }

    fn interval(&self) -> Option<(Instant, Instant)> {
        self.since.zip(self.clock.map(|(last, _)| last))
    }
}

/// What a viewer can have reached, as opposed to a last picture that libmpv
/// finds on its own. The target lasts until a second of settled observations.
#[derive(Default)]
struct Course {
    last: Option<f64>,
    heading: Option<f64>,
    sought: Option<Instant>,
}

impl Course {
    fn near(&self, at: f64, length: f64) -> bool {
        let short = length / 10.0;
        let near = |from| (-short.min(15.0)..=short.min(5.0)).contains(&(at - from));
        // During a break an unanswered seek to the very end cannot vouch
        // for the last picture libmpv fetches on its own.
        near(self.last.unwrap_or(0.0))
            || self
                .heading
                .is_some_and(|target| target < length - 1.0 && near(target))
    }
}

/// One open reader. All time arguments are on the same monotonic clock as
/// Jellyfin's reads. Commands have serial numbers because an earlier restart
/// can arrive after another seek has already been submitted.
pub struct PlaybackClock {
    location: String,
    length: f64,
    played: f64,
    request: Option<Request>,
    course: Course,
    run: Run,
    web: LastSeen,
    false_end: bool,
    dragging: bool,
    resume_drag: bool,
    resume_after_end: bool,
    held_end: bool,
    finished: bool,
}

impl PlaybackClock {
    #[must_use]
    pub fn new(location: String) -> Self {
        Self {
            location,
            length: f64::INFINITY,
            played: 0.0,
            request: None,
            course: Course::default(),
            run: Run::default(),
            web: LastSeen::default(),
            false_end: false,
            dragging: false,
            resume_drag: false,
            resume_after_end: false,
            held_end: false,
            finished: false,
        }
    }

    fn broke_off(&self) -> bool {
        crate::jellyfin::broke_off(&self.location)
    }

    pub fn diagnostic(&mut self, message: &str) {
        if !is_on_disk(&self.location) && is_lost_connection(message) {
            self.web.lost = true;
        }
    }

    /// libmpv may have unloaded the file when it reports EOF. Keep the last
    /// available counts, just as the native pump does during recompute.
    pub fn bytes(&mut self, read: i64, size: i64) {
        if read >= 0 {
            self.web.read = Some(read);
        }
        if size > 0 {
            self.web.size = Some(size);
        }
    }

    fn web_cut_short(&mut self, read: i64, size: i64) -> bool {
        self.bytes(read, size);
        self.web.duration = self.length.is_finite().then_some(self.length);
        is_web_address(&self.location) && self.web.cut_short()
    }

    fn duration(&mut self, duration: f64) {
        if duration.is_finite() && duration > 0.0 {
            self.length = duration;
        }
    }

    pub fn ask(&mut self, id: u64, target: f64, opening: bool, now: Instant) {
        if !target.is_finite() {
            return;
        }
        // Even half a second back cancels a held end. The EOF tolerance is not a drag threshold.
        if target < self.length {
            // The pointer can already be on its way back when keep-open's EOF arrives.
            let crossed = self.course.heading.is_some_and(|at| at >= self.length);
            self.resume_after_end |=
                self.dragging && self.resume_drag && (self.held_end || crossed);
            self.held_end = false;
            self.finished = false;
        }
        self.request = Some(Request {
            id,
            target,
            accepted: false,
            moving: false,
            failed: false,
        });
        self.course.sought = Some(now);
        self.course.heading = Some(target);
        self.run = Run::default();
        self.false_end = false;
        // Resume and Repeat One begin here, even before a first picture.
        if opening {
            self.web.position = None;
            self.played = target;
            self.course.last = Some(target);
        }
    }

    /// True if the displayed target must be withdrawn.
    pub fn reply(&mut self, id: u64, accepted: bool) -> bool {
        let Some(request) = self.request.as_mut().filter(|r| r.id == id) else {
            return false;
        };
        request.accepted = accepted;
        if !accepted {
            self.request = None;
            self.course.heading = None;
            self.held_end = false;
        }
        !accepted
    }

    #[must_use]
    pub fn pending(&self) -> bool {
        self.request.is_some()
    }

    #[must_use]
    pub fn place(&self, now: Instant, leaving: bool) -> f64 {
        // A seek can show its first picture and then wait for the network.
        // Keep that landing even before two moving steps confirm playback.
        let last = if leaving {
            self.web.position.unwrap_or(self.played)
        } else {
            self.played
        };
        let Some(request) = &self.request else {
            return last;
        };
        let recent = self
            .course
            .sought
            .is_some_and(|at| SeekUnderWay::since(at).is_place_on_leaving(now));
        let gone = !is_on_disk(&self.location)
            && (!leaving || !recent || request.failed || self.broke_off());
        place_before_seek(gone, false, Some(last)).unwrap_or(request.target)
    }

    /// True when the new place should also move the visible thumb.
    pub fn observe(&mut self, reading: Reading, now: Instant) -> bool {
        let Reading {
            at,
            duration,
            seeking,
            eof,
            restart,
            paused,
        } = reading;
        self.duration(duration);
        if !at.is_finite() || at < 0.0 {
            return false;
        }
        if let Some(r) = &mut self.request {
            if !r.accepted {
                return false;
            }
            r.moving |= seeking || restart;
            r.failed |= eof == Some(true);
            if !r.moving && !r.failed {
                return false;
            }
        }
        let broken = self.broke_off();
        if seeking || eof != Some(false) {
            self.run = Run::default();
            if eof == Some(true) && broken {
                self.false_end = true;
            }
            // A search for a last picture is not a seek of the viewer.
            if seeking
                && self.request.is_some()
                && at < self.length - 1.0
                && (!broken || self.course.near(at, self.length))
            {
                self.course.last = Some(at);
            }
            return false;
        }
        if paused {
            self.run = Run::default();
        } else {
            self.run.update(now, at);
        }
        let tail_start = self.length - (self.length / 10.0).min(15.0);
        let tail = at > tail_start;
        if self.false_end {
            // A subtitle jump or Play can resume a held web stream without
            // an explicit seek. Ignore the last pictures libmpv searches for
            // on its own after a break far from the end.
            if broken
                || !is_web_address(&self.location)
                || !may_report(true, self.run.steps)
                || (tail && self.played < tail_start)
            {
                return false;
            }
            self.false_end = false;
        }
        let on_course = !broken || self.course.near(at, self.length);
        if on_course {
            self.course.last = Some(at);
        }
        if self
            .course
            .sought
            .is_some_and(|t| now.saturating_duration_since(t) >= Duration::from_secs(1))
        {
            self.course.heading = None;
        }
        let plays = self.run.interval().filter(|_| on_course || !tail);
        crate::jellyfin::goes_on(&self.location, self.course.sought, plays);
        let failed = self.broke_off() || self.request.as_ref().is_some_and(|r| r.failed);
        let doubtful = failed || self.web.lost;
        if may_report(doubtful, if on_course { self.run.steps } else { 0 }) {
            self.played = at;
        } else if failed || (!paused && self.request.is_none()) {
            return false;
        }
        // Only an accepted picture can replace the last position. While
        // seeking or held at EOF the engine may show its own search target.
        self.web.position = Some(at);
        self.request = None;
        if at < self.length - 1.0 {
            self.finished = false;
            self.held_end = false;
        }
        !self.dragging
    }

    /// With keep-open the engine can stand at EOF in mid-film. The viewer
    /// must have reached the end or asked for it. A short read can veto both.
    pub fn end(&mut self, duration: f64, read: i64, size: i64) -> bool {
        self.duration(duration);
        if self.dragging
            && self
                .request
                .as_ref()
                .is_some_and(|r| r.target < self.length)
        {
            self.resume_after_end |= self.resume_drag;
            return false;
        }
        if self.broke_off() || self.web_cut_short(read, size) {
            self.false_end = true;
            self.run = Run::default();
            self.request = None;
            self.held_end = false;
            return false;
        }
        // A pending target takes precedence: an EOF queued before Left
        // must not finish the old position.
        let at = self
            .request
            .as_ref()
            .map_or_else(|| self.web.position.unwrap_or(self.played), |r| r.target);
        if !self.length.is_finite() || at < self.length - 1.0 {
            if self.request.is_none() && is_web_address(&self.location) {
                self.false_end = true;
                self.run = Run::default();
            }
            return false;
        }
        if self.dragging {
            self.held_end = true;
            return false;
        }
        self.finish()
    }

    fn finish(&mut self) -> bool {
        if self.finished || self.false_end {
            return false;
        }
        self.played = self.length;
        self.web.position = None;
        self.finished = true;
        self.request = None;
        self.held_end = false;
        true
    }

    /// Release sends a final seek before ending the drag. It can only consume
    /// a held end if the viewer has not moved away from the edge.
    pub fn drag(&mut self, dragging: bool, paused: bool) -> (bool, bool) {
        self.dragging = dragging;
        if dragging {
            self.resume_drag = !paused;
            return (false, false);
        }
        let resume = std::mem::take(&mut self.resume_after_end);
        let ended = self.held_end && !self.broke_off() && self.finish();
        (ended, resume && !ended)
    }
}
