//! Go on playing after an update.
//!
//! An update that the viewer agreed to closes the player and opens it again, and the saved queue
//! comes back paused. When the film was playing at the moment of that agreement, the installer
//! starts the new version with [`ARGUMENT`] and the time of the press, and the film goes on.
//!
//! The rule is here, for every shell: the same file, at the place it was saved at and not at its
//! end, within [`LIMIT`] of the press, once. Everything else stays paused. The value is never stored.
//!
//! The new launch cannot know that the last one ended in a private session, and the queue from
//! before that session comes back all the same. So a quit outside a private session leaves an
//! empty file behind ([`leave_mark`]), every launch takes it away ([`take_mark`]), and without it
//! nothing goes on by itself. Nothing is ever written about a private session.
use crate::playlist::PlaylistItem;
use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Followed by the time of the press, in whole seconds since 1970.
pub const ARGUMENT: &str = "--play-on=";

/// The first Linux build that knows [`ARGUMENT`]. An earlier one takes it for a launch of its own and
/// drops the saved queue (#1960).
pub const FIRST_LINUX_BUILD: u64 = 1203;

/// Counted from the press and not from the start of the player.
pub const LIMIT: Duration = Duration::from_secs(60);

/// How far from the saved place the engine may say it is. A file without an exact index lands on a
/// picture beside it.
const NEAR: f64 = 5.0;

const MARK: &str = "quit-in-public";

/// The last thing of an ordinary quit, when no private session is on.
pub fn leave_mark(profile: &Path) -> io::Result<()> {
    std::fs::write(profile.join(MARK), [])
}

/// Whether the last launch ended with [`leave_mark`]. Takes the mark away first: one that cannot be
/// taken away would count again and again, so it does not count at all.
#[must_use]
pub fn take_mark(profile: &Path) -> bool {
    std::fs::remove_file(profile.join(MARK)).is_ok()
}

/// A permission to start one film. The caller consumes it when it starts the film.
#[derive(Debug, PartialEq, Eq)]
pub struct PlayOn {
    pressed: SystemTime,
}

/// The value after [`ARGUMENT`] for a press at that time.
#[must_use]
pub fn value(pressed: SystemTime) -> Option<String> {
    let since = pressed.duration_since(UNIX_EPOCH).ok()?;
    Some(since.as_secs().to_string())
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
    /// brought back and the place it was saved at. One that was at its start or near its end stays
    /// paused: it would begin anew, or the next title would start with nobody there.
    #[must_use]
    pub fn goes_on(
        &self,
        now: SystemTime,
        saved: (&PlaylistItem, f64),
        open: Option<&PlaylistItem>,
        at: f64,
        duration: Option<f64>,
    ) -> bool {
        let before_the_end = duration.is_some_and(|all| {
            all.is_finite() && all > 0.0 && at < crate::recents_shelf::completion_start(all)
        });
        self.in_time(now)
            && open == Some(saved.0)
            && saved.1 > 0.0
            && (at - saved.1).abs() <= NEAR
            && before_the_end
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
        assert!(play_on().goes_on(after(12), (&film, 90.0), Some(&film), 90.0, Some(5400.0)));
        assert!(play_on().goes_on(after(12), (&film, 90.0), Some(&film), 88.2, Some(5400.0)));
    }

    #[test]
    fn a_minute_is_counted_from_the_press() {
        assert!(play_on().in_time(after(0)));
        assert!(play_on().in_time(after(60)));
        assert!(!play_on().in_time(after(61)));
        let film = film("/films/a.mkv");
        assert!(!play_on().goes_on(after(61), (&film, 90.0), Some(&film), 90.0, Some(5400.0)));
    }

    #[test]
    fn a_press_in_the_future_does_not_count() {
        assert!(!play_on().in_time(UNIX_EPOCH + Duration::from_secs(PRESSED - 1)));
    }

    #[test]
    fn another_film_or_another_place_stays_paused() {
        let (saved, other) = (film("/films/a.mkv"), film("/films/b.mkv"));
        assert!(!play_on().goes_on(after(1), (&saved, 90.0), Some(&other), 90.0, Some(5400.0)));
        assert!(!play_on().goes_on(after(1), (&saved, 90.0), None, 90.0, Some(5400.0)));
        assert!(!play_on().goes_on(after(1), (&saved, 90.0), Some(&saved), 0.0, Some(5400.0)));
        assert!(!play_on().goes_on(
            after(1),
            (&saved, 90.0),
            Some(&saved),
            f64::NAN,
            Some(5400.0)
        ));
    }

    #[test]
    fn the_start_the_end_and_an_unknown_length_stay_paused() {
        let film = film("/films/a.mkv");
        let goes_on =
            |at: f64, duration| play_on().goes_on(after(1), (&film, at), Some(&film), at, duration);
        assert!(goes_on(300.0, Some(5400.0)));
        assert!(!goes_on(0.0, Some(5400.0)));
        assert!(!goes_on(5396.0, Some(5400.0)));
        assert!(!goes_on(5400.0, Some(5400.0)));
        assert!(!goes_on(300.0, None));
        assert!(!goes_on(300.0, Some(f64::INFINITY)));
    }

    #[test]
    fn a_mark_counts_for_one_launch() {
        let profile = tempfile::tempdir().unwrap();
        assert!(!take_mark(profile.path()));
        leave_mark(profile.path()).unwrap();
        assert!(std::fs::read(profile.path().join(MARK)).unwrap().is_empty());
        assert!(take_mark(profile.path()));
        assert!(!take_mark(profile.path()));
    }

    #[test]
    fn a_mark_that_cannot_be_taken_away_does_not_count() {
        let profile = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(profile.path().join(MARK).join("x")).unwrap();
        assert!(!take_mark(profile.path()));
        assert!(leave_mark(profile.path()).is_err());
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
