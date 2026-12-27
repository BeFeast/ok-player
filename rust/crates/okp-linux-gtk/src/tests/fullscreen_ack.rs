//! The acknowledgement timeout of a fullscreen request, driven through the
//! functions the shell calls, with a manual clock in place of the main loop and
//! a compositor that answers only when the test says so.

use super::*;
use fullscreen_toggle::{FullscreenAction, FullscreenToggle, GeometryDisposition};

type Expired = Box<dyn FnOnce()>;

#[derive(Default)]
struct FakeCompositor {
    now: Duration,
    timers: Vec<(Duration, Expired)>,
    fullscreen: bool,
    reissued: Vec<bool>,
    applied: Vec<fullscreen_toggle::VideoPlaneGeometry>,
    boundaries: Vec<String>,
}

#[derive(Clone, Default)]
struct FakeWindow(Rc<RefCell<FakeCompositor>>);

impl FullscreenAckWindow for FakeWindow {
    fn schedule_ack_timeout(&self, delay: Duration, expired: Expired) {
        let mut compositor = self.0.borrow_mut();
        let deadline = compositor.now + delay;
        compositor.timers.push((deadline, expired));
    }

    fn reports_fullscreen(&self) -> bool {
        self.0.borrow().fullscreen
    }

    fn reissue_fullscreen_request(&self, is_fullscreen: bool) {
        self.0.borrow_mut().reissued.push(is_fullscreen);
    }

    fn apply_released_geometry(
        &self,
        _state: &Rc<RefCell<PlayerState>>,
        geometry: fullscreen_toggle::VideoPlaneGeometry,
    ) {
        self.0.borrow_mut().applied.push(geometry);
    }

    fn log_ack_boundary(&self, _state: &Rc<RefCell<PlayerState>>, boundary: &str) {
        self.0.borrow_mut().boundaries.push(boundary.to_owned());
    }
}

impl FakeWindow {
    fn showing(fullscreen: bool) -> Self {
        let window = Self::default();
        window.0.borrow_mut().fullscreen = fullscreen;
        window
    }

    /// Move the clock on and run every timer that falls due, also one that
    /// another timer arms on the way.
    fn advance(&self, by: Duration) {
        let until = self.0.borrow().now + by;
        loop {
            let (deadline, expired) = {
                let mut compositor = self.0.borrow_mut();
                let next = (0..compositor.timers.len())
                    .filter(|&index| compositor.timers[index].0 <= until)
                    .min_by_key(|&index| compositor.timers[index].0);
                let Some(next) = next else {
                    compositor.now = until;
                    return;
                };
                compositor.timers.remove(next)
            };
            self.0.borrow_mut().now = deadline;
            expired();
        }
    }

    /// The compositor carries out the newest request and says so.
    fn acknowledge(&self, state: &Rc<RefCell<PlayerState>>, fullscreen: bool) {
        self.0.borrow_mut().fullscreen = fullscreen;
        state.borrow_mut().fullscreen_toggle.observe(fullscreen);
    }

    fn armed(&self) -> usize {
        self.0.borrow().timers.len()
    }
}

fn player(fullscreen: bool) -> Rc<RefCell<PlayerState>> {
    Rc::new(RefCell::new(PlayerState {
        fullscreen_toggle: FullscreenToggle::new(fullscreen),
        ..PlayerState::default()
    }))
}

fn offer(
    state: &Rc<RefCell<PlayerState>>,
    geometry: fullscreen_toggle::VideoPlaneGeometry,
) -> GeometryDisposition {
    state
        .borrow_mut()
        .fullscreen_toggle
        .offer_geometry(geometry)
}

const TICK: Duration = Duration::from_millis(1);

/// A request was just made for leaving fullscreen and the compositor stays
/// silent. The first deadline asks once more, the second ends the hold.
fn assert_silence_ends_the_hold(window: &FakeWindow, state: &Rc<RefCell<PlayerState>>) {
    assert_eq!(offer(state, RESTORED_PLANE), GeometryDisposition::Held);

    window.advance(FULLSCREEN_ACK_TIMEOUT - TICK);
    assert!(window.0.borrow().reissued.is_empty(), "asked again early");
    window.advance(TICK);
    assert_eq!(window.0.borrow().reissued, [false]);
    assert!(window.0.borrow().applied.is_empty());
    assert_eq!(offer(state, RESTORED_PLANE), GeometryDisposition::Held);

    window.advance(FULLSCREEN_ACK_TIMEOUT - TICK);
    assert!(state.borrow().fullscreen_toggle.transition_pending());
    window.advance(TICK);
    assert!(!state.borrow().fullscreen_toggle.transition_pending());
    assert_eq!(window.0.borrow().applied, [RESTORED_PLANE]);
    assert_eq!(
        window.0.borrow().boundaries,
        ["fullscreen-ack-retry", "fullscreen-ack-timeout"]
    );

    // The window never left fullscreen, so that is what the player believes
    // again, and the plane follows its allocation from here on.
    assert!(state.borrow().fullscreen_toggle.intended());
    assert_eq!(
        offer(state, FULLSCREEN_PLANE),
        GeometryDisposition::Apply(FULLSCREEN_PLANE)
    );
    assert_eq!(window.armed(), 0, "a settled request keeps no timer");
}

/// The compositor answers just before the deadline. The timer still expires,
/// and does nothing.
fn assert_an_answer_disarms_the_timeout(window: &FakeWindow, state: &Rc<RefCell<PlayerState>>) {
    assert_eq!(offer(state, RESTORED_PLANE), GeometryDisposition::Held);
    window.advance(FULLSCREEN_ACK_TIMEOUT - TICK);
    window.acknowledge(state, false);
    assert_eq!(window.armed(), 1, "the timer is still to come");

    window.advance(3 * FULLSCREEN_ACK_TIMEOUT);
    assert_eq!(window.armed(), 0);
    let compositor = window.0.borrow();
    assert!(compositor.reissued.is_empty());
    assert!(compositor.applied.is_empty());
    assert!(compositor.boundaries.is_empty());
    let mut state = state.borrow_mut();
    assert!(!state.fullscreen_toggle.intended());
    // The held allocation is left for the acknowledgement to replay.
    assert_eq!(
        state.fullscreen_toggle.release_held_geometry(),
        Some(RESTORED_PLANE)
    );
}

#[test]
fn an_explicit_request_nobody_answers_releases_the_geometry_hold() {
    let (window, state) = (FakeWindow::showing(true), player(true));
    request_fullscreen(&window, &state, false);
    assert_silence_ends_the_hold(&window, &state);
}

#[test]
fn a_toggle_nobody_answers_releases_the_geometry_hold() {
    let (window, state) = (FakeWindow::showing(true), player(true));
    assert_eq!(
        toggle_fullscreen_intent(&window, &state),
        FullscreenAction::Leave
    );
    assert_silence_ends_the_hold(&window, &state);
}

#[test]
fn an_answered_explicit_request_is_not_force_released() {
    let (window, state) = (FakeWindow::showing(true), player(true));
    request_fullscreen(&window, &state, false);
    assert_an_answer_disarms_the_timeout(&window, &state);
}

#[test]
fn an_answered_toggle_is_not_force_released() {
    let (window, state) = (FakeWindow::showing(true), player(true));
    assert_eq!(
        toggle_fullscreen_intent(&window, &state),
        FullscreenAction::Leave
    );
    assert_an_answer_disarms_the_timeout(&window, &state);
}

/// The timer of a request the viewer has already reversed must not settle the
/// newer one: that one has its own full deadline.
#[test]
fn the_timeout_of_a_reversed_toggle_leaves_the_newer_one_alone() {
    let (window, state) = (FakeWindow::showing(true), player(true));
    toggle_fullscreen_intent(&window, &state);
    window.advance(FULLSCREEN_ACK_TIMEOUT / 2);
    toggle_fullscreen_intent(&window, &state);
    assert_eq!(offer(&state, FULLSCREEN_PLANE), GeometryDisposition::Held);

    window.advance(FULLSCREEN_ACK_TIMEOUT / 2);
    assert!(state.borrow().fullscreen_toggle.transition_pending());
    assert!(window.0.borrow().applied.is_empty());

    window.advance(FULLSCREEN_ACK_TIMEOUT / 2);
    assert!(!state.borrow().fullscreen_toggle.transition_pending());
    assert_eq!(window.0.borrow().applied, [FULLSCREEN_PLANE]);
    assert!(window.0.borrow().reissued.is_empty());
}
