//! The viewer signs out, and the client is waiting for a server that says nothing (#1875).
//!
//! `logout` is a request and waits for its turn. What the account has given out may not work until then.
//! So the sign-out counts from [`Places::ahead`], which every request passes before it waits for anything.
//! A shell that does not use that says it with [`SignOut::now`]. It ends the sign-ins that were asked for before,
//! whether they are over or still wait for their server, and with them every address that they give out
//! later. One that is asked for after that is a new one. What the account still has to save is saved until
//! `logout` has its turn.
//!
//! [`Places::ahead`]: super::Places::ahead
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Stays valid for as long as the client, whoever is signed in.
#[derive(Clone, Default)]
pub struct SignOut(Arc<AtomicU64>);

impl SignOut {
    /// The addresses end now. The requests to sign in that come after this take the number that is
    /// returned along, as `"after"`.
    pub fn now(&self) -> u64 {
        let number = self.0.fetch_add(1, Ordering::AcqRel) + 1;
        super::direct::saved::rows_changed();
        number
    }

    pub(super) fn number(&self) -> u64 {
        self.0.load(Ordering::Acquire)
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
}
