//! Physical key press latching for commands that must ignore auto-repeat.
//!
//! Desktop shells often receive repeated key-pressed events while a key remains
//! held, followed by a single release. This policy turns that stream into one
//! command dispatch per physical press without depending on toolkit-specific
//! repeat flags.

/// Tracks whether a command key is currently held.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct KeyPressLatch {
    pressed: bool,
}

impl KeyPressLatch {
    /// Records a press and returns `true` only for the first press before release.
    pub fn press(&mut self) -> bool {
        !std::mem::replace(&mut self.pressed, true)
    }

    /// Records the physical key release so the next press can dispatch again.
    pub fn release(&mut self) {
        self.pressed = false;
    }

    /// Whether the key is currently latched as held.
    pub fn is_pressed(self) -> bool {
        self.pressed
    }
}

/// The key held right now, for a toolkit that reports auto-repeat as more presses of the
/// same key. A shell asks it which presses repeat, so an action that must run once per
/// physical press ([`crate::shortcuts::ShortcutAction::repeats_while_held`]) can skip them.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct HeldKey {
    /// Key code and event time of the last press.
    last: Option<(u32, u32)>,
}

impl HeldKey {
    /// The longest pause before a repeat. A window that lost the keyboard to a dialog never
    /// sees the release, so a later press of the same key must count as a new one.
    const REPEAT_WITHIN_MS: u32 = 1000;

    /// Records a press at an event time in milliseconds, which may wrap. Returns `true` when
    /// it repeats the key already held.
    pub fn press(&mut self, keycode: u32, time_ms: u32) -> bool {
        self.last
            .replace((keycode, time_ms))
            .is_some_and(|(held, last)| {
                held == keycode && time_ms.wrapping_sub(last) < Self::REPEAT_WITHIN_MS
            })
    }

    /// Records a release. Another key's release leaves the held one alone.
    pub fn release(&mut self, keycode: u32) {
        if self.last.is_some_and(|(held, _)| held == keycode) {
            self.last = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_press_dispatches_and_repeats_do_not() {
        let mut latch = KeyPressLatch::default();

        assert!(latch.press());
        assert!(latch.is_pressed());
        for _ in 0..20 {
            assert!(!latch.press());
        }
    }

    #[test]
    fn release_allows_exactly_one_new_dispatch() {
        let mut latch = KeyPressLatch::default();

        assert!(latch.press());
        assert!(!latch.press());
        latch.release();
        assert!(!latch.is_pressed());
        assert!(latch.press());
        assert!(!latch.press());
    }

    #[test]
    fn release_without_a_press_is_idempotent() {
        let mut latch = KeyPressLatch::default();

        latch.release();
        latch.release();
        assert!(!latch.is_pressed());
        assert!(latch.press());
    }

    #[test]
    fn a_held_key_repeats_until_it_is_let_go() {
        let (m, f) = (58, 41);
        let mut held = HeldKey::default();

        assert!(!held.press(m, 100));
        assert!(held.press(m, 760));
        assert!(held.press(m, 800));
        // Another key takes over the repeat, and the first one's release does not end it.
        assert!(!held.press(f, 900));
        held.release(m);
        assert!(held.press(f, 1500));
        held.release(f);
        assert!(!held.press(f, 1600));
    }

    #[test]
    fn a_press_after_a_release_nobody_saw_is_a_new_one() {
        let mut held = HeldKey::default();

        assert!(!held.press(32, 100));
        assert!(!held.press(32, 3000));
        // Event times wrap around.
        assert!(!held.press(32, u32::MAX - 100));
        assert!(held.press(32, 200));
    }
}
