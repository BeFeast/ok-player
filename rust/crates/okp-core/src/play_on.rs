//! Go on playing after an update.
//!
//! An update that the viewer agreed to closes the player and opens it again, and the saved queue
//! comes back paused. When the film was playing at the moment of that agreement, the installer
//! starts the new version with [`ARGUMENT`] and the time of the press, and the film goes on.
//!
//! The rule is here, for every shell: the same file, at the place it was saved at, within
//! [`LIMIT`] of the press, once. Everything else stays paused. The value is never stored.
use crate::playlist::PlaylistItem;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Followed by the time of the press, in whole seconds since 1970.
pub const ARGUMENT: &str = "--play-on=";

/// Counted from the press and not from the start of the player.
pub const LIMIT: Duration = Duration::from_secs(60);

/// How far from the saved place the engine may say it is. A file without an exact index lands on a
/// picture beside it.
const NEAR: f64 = 5.0;

/// A permission to start one film. Asking it uses it up.
#[derive(Debug, PartialEq, Eq)]
pub struct PlayOn {
    pressed: SystemTime,
}

impl PlayOn {
    /// From the value after [`ARGUMENT`]. `None` when it is no time.
    #[must_use]
    pub fn read(value: &str) -> Option<Self> {
        if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let pressed = UNIX_EPOCH.checked_add(Duration::from_secs(value.parse().ok()?))?;
        Some(Self { pressed })
    }

    /// Whether the time of the press still counts. A press in the future does not.
    #[must_use]
    pub fn in_time(&self, now: SystemTime) -> bool {
        now.duration_since(self.pressed)
            .is_ok_and(|since| since <= LIMIT)
    }

    /// Whether the film that is open now, paused at `at`, goes on. `saved` is what the player has
    /// brought back and the place it was saved at.
    #[must_use]
    pub fn goes_on(
        self,
        now: SystemTime,
        saved: (&PlaylistItem, f64),
        open: Option<&PlaylistItem>,
        at: f64,
    ) -> bool {
        self.in_time(now) && open == Some(saved.0) && (at - saved.1).abs() <= NEAR
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRESSED: u64 = 1_800_000_000;

    fn after(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(PRESSED + seconds)
    }

    fn play_on() -> PlayOn {
        PlayOn::read(&PRESSED.to_string()).unwrap()
    }

    fn film(name: &str) -> PlaylistItem {
        PlaylistItem::Local(name.into())
    }

    #[test]
    fn the_same_film_at_its_place_goes_on() {
        let film = film("/films/a.mkv");
        assert!(play_on().goes_on(after(12), (&film, 90.0), Some(&film), 90.0));
        assert!(play_on().goes_on(after(12), (&film, 90.0), Some(&film), 88.2));
    }

    #[test]
    fn a_minute_is_counted_from_the_press() {
        assert!(play_on().in_time(after(0)));
        assert!(play_on().in_time(after(60)));
        assert!(!play_on().in_time(after(61)));
        let film = film("/films/a.mkv");
        assert!(!play_on().goes_on(after(61), (&film, 90.0), Some(&film), 90.0));
    }

    #[test]
    fn a_press_in_the_future_does_not_count() {
        assert!(!play_on().in_time(UNIX_EPOCH + Duration::from_secs(PRESSED - 1)));
    }

    #[test]
    fn another_film_or_another_place_stays_paused() {
        let (saved, other) = (film("/films/a.mkv"), film("/films/b.mkv"));
        assert!(!play_on().goes_on(after(1), (&saved, 90.0), Some(&other), 90.0));
        assert!(!play_on().goes_on(after(1), (&saved, 90.0), None, 90.0));
        assert!(!play_on().goes_on(after(1), (&saved, 90.0), Some(&saved), 0.0));
        assert!(!play_on().goes_on(after(1), (&saved, 90.0), Some(&saved), f64::NAN));
    }

    #[test]
    fn what_is_no_time_is_refused() {
        for value in [
            "",
            "now",
            "-5",
            "+5",
            "12.5",
            " 12",
            "99999999999999999999999",
        ] {
            assert_eq!(PlayOn::read(value), None, "{value:?}");
        }
        // Far beyond any clock: read, or refused, but never in time.
        assert!(PlayOn::read(&u64::MAX.to_string()).is_none_or(|it| !it.in_time(after(0))));
    }
}
