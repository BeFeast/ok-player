//! The viewer signs out, and the client is waiting for a server that says nothing (#1875).
//!
//! `logout` is a request and waits for its turn. What the account has given out may not work until then.
//! So the sign-out counts from [`Places::ahead`], which every request passes before it waits for anything.
//! A shell that does not use that says it with [`SignOut::now`]. It ends the sign-ins that were asked for before,
//! whether they are over or still wait for their server, and with them every address that they give out
//! later. One that is asked for after that is a new one. What the account still has to save is saved until
//! `logout` has its turn.
//!
//! The next request still waits for the one that hangs, up to 12 s. A `restore` that a shell sends with
//! `"gives_way": true` ends with the sign-out as well, as if the server were away: neither expired nor
//! another server. What the server says after that goes nowhere.
//!
//! [`Places::ahead`]: super::Places::ahead
use super::news::Line;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::thread;
use std::time::Duration;

/// How soon a sign-in that gives way sees that it was left.
const LOOK: Duration = Duration::from_millis(20);

/// Stays valid for as long as the client, whoever is signed in.
#[derive(Clone, Default)]
pub struct SignOut(Arc<Count>);

#[derive(Default)]
struct Count {
    number: AtomicU64,
    /// The connections that a sign-out ends.
    lines: Mutex<Vec<Weak<Line>>>,
}

impl SignOut {
    /// The addresses end now. The requests to sign in that come after this take the number that is
    /// returned along, as `"after"`.
    pub fn now(&self) -> u64 {
        let number = self.0.number.fetch_add(1, Ordering::AcqRel) + 1;
        let lines = std::mem::take(&mut *self.lines());
        for line in lines.iter().filter_map(Weak::upgrade) {
            line.hang_up();
        }
        super::direct::saved::rows_changed();
        number
    }

    pub(super) fn number(&self) -> u64 {
        self.0.number.load(Ordering::Acquire)
    }

    fn lines(&self) -> std::sync::MutexGuard<'_, Vec<Weak<Line>>> {
        self.0.lines.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A sign-in that was asked for after so many of them. None: just now.
    pub(super) fn term(&self, after: Option<u64>) -> Term {
        let now = self.number();
        let after = after.map_or(now, |after| after.min(now));
        Term(self.clone(), after)
    }
}

/// One sign-in, until the viewer leaves it.
#[derive(Clone, Default)]
pub(super) struct Term(SignOut, u64);

impl Term {
    pub(super) fn is_over(&self) -> bool {
        self.0.number() > self.1
    }

    /// What `work` brings, unless the viewer leaves before that. It waits for a server on a thread of
    /// its own, which cannot be stopped: it ends with its request, and nobody hears it.
    pub(super) fn unless_left<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        if self.is_over() {
            return None;
        }
        let (tell, told) = mpsc::channel();
        thread::Builder::new()
            .name("okp-jellyfin-restore".to_owned())
            .spawn(move || {
                let _ = tell.send(work());
            })
            .ok()?;
        let brought = loop {
            match told.recv_timeout(LOOK) {
                Ok(brought) => break brought,
                Err(RecvTimeoutError::Timeout) if !self.is_over() => {}
                Err(_) => return None,
            }
        };
        (!self.is_over()).then_some(brought)
    }

    /// End `line` when the viewer leaves this sign-in, without waiting for anything.
    pub(super) fn ends_with(&self, line: &Arc<Line>) {
        {
            let mut lines = self.0.lines();
            lines.retain(|line| line.strong_count() > 0);
            lines.push(Arc::downgrade(line));
        }
        if self.is_over() {
            line.hang_up();
        }
    }
}
