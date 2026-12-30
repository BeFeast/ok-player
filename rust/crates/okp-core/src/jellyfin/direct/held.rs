//! A song of an album whose successor the engine has already (#1762).
//!
//! The engine takes a failed read for the end of the song and goes on to the next one. It cannot be
//! asked to stay from within the read, so the read waits until the player has taken that next song
//! back. A song that comes to its end, and one without a successor, never wait.
use super::{Grant, Server, forget};
use std::collections::HashSet;
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

/// A player that does not answer for so long is not waited for.
const LIMIT: Duration = Duration::from_secs(1);
/// How often a wait looks whether anybody still wants the song.
const LOOK: Duration = Duration::from_millis(10);

static HELD: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);
static CHANGED: Condvar = Condvar::new();

fn held() -> MutexGuard<'static, HashSet<String>> {
    HELD.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether the engine has a song that follows the one at `location`. Without one a failed read is
/// answered at once, also one that waits now.
pub fn hold_break(location: &str, follows: bool) {
    if follows {
        held().insert(location.to_owned());
    } else if held().remove(location) {
        CHANGED.notify_all();
    }
}

/// A read that failed, with everything that is needed to wait. It borrows nothing of the stream.
pub(in crate::jellyfin) struct Held {
    pub(super) location: String,
    pub(super) grant: Grant,
    pub(super) server: Weak<Server>,
}

impl Held {
    /// Until the player has answered, `cancelled`, or the account or its policy took the song away.
    pub(in crate::jellyfin) fn wait(self, cancelled: impl Fn() -> bool) {
        let until = Instant::now() + LIMIT;
        while !cancelled() {
            // Without the lock: this can be the last one that has the server.
            if !self.allowed() {
                // That is no lost connection.
                forget(&self.location);
                break;
            }
            let held = held();
            if !held.contains(&self.location) {
                return;
            }
            if Instant::now() >= until {
                break;
            }
            drop(
                CHANGED
                    .wait_timeout(held, LOOK)
                    .unwrap_or_else(PoisonError::into_inner),
            );
        }
        // The engine asks for the same bytes again. Once is enough.
        held().remove(&self.location);
    }

    fn allowed(&self) -> bool {
        self.grant.active() && self.server.upgrade().is_some_and(|it| !it.stopped())
    }
}
