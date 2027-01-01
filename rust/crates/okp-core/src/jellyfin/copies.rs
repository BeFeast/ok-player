//! One copy of a film at the server, which is one play session, and what is asked of it.
//!
//! Jellyfin answers the parts of a session one after another. It goes on with a request whose
//! connection is closed, and each one that still waits when the copy is ended begins it again
//! (#1832). So the next part is asked for only when the one before has been answered. What waits
//! here when the copy is ended never reaches the server.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError, TryLockError};
use std::time::{Duration, Instant};

/// The first and longest pauses between calls while a part is still asked for.
const FIRST_PAUSE: Duration = Duration::from_millis(100);
const LONGEST_PAUSE: Duration = Duration::from_millis(1600);
/// The same while the server cannot be reached.
const AWAY: Duration = Duration::from_millis(500);
/// No answer takes longer. By then the server has ended the copy by itself.
const MOST: Duration = Duration::from_secs(60);

pub(super) struct FilmCopy {
    pub(super) session: String,
    over: AtomicBool,
    turn: Mutex<()>,
}

impl FilmCopy {
    pub(super) fn new(session: String) -> Self {
        Self {
            session,
            over: AtomicBool::new(false),
            turn: Mutex::new(()),
        }
    }

    /// None if the copy was ended before it was the turn of this request.
    pub(super) fn ask<T>(&self, request: impl FnOnce() -> T) -> Option<T> {
        let _turn = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
        (!self.over.load(Ordering::Acquire)).then(request)
    }

    /// Nothing more is asked of it from here on.
    pub(super) fn close(&self) {
        self.over.store(true, Ordering::Release);
    }

    /// Returns once the server has ended the copy. `tell` asks it to, and says whether it has heard.
    pub(super) fn end(&self, tell: impl Fn() -> bool) {
        self.close();
        let since = Instant::now();
        self.end_with_clock(tell, || since.elapsed(), std::thread::sleep);
    }

    fn end_with_clock(
        &self,
        tell: impl Fn() -> bool,
        elapsed: impl Fn() -> Duration,
        wait: impl Fn(Duration),
    ) {
        let mut pause = FIRST_PAUSE;
        while !self.is_free() && elapsed() < MOST {
            tell();
            wait(pause.min(MOST.saturating_sub(elapsed())));
            pause = (pause * 2).min(LONGEST_PAUSE);
        }
        // Even if polling reached its deadline, the final call must follow the last reply.
        drop(self.turn.lock().unwrap_or_else(PoisonError::into_inner));
        while !tell() && elapsed() < MOST {
            wait(AWAY);
        }
    }

    /// Whether nothing is asked for.
    fn is_free(&self) -> bool {
        !matches!(self.turn.try_lock(), Err(TryLockError::WouldBlock))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::thread;

    /// As Jellyfin does it: a request begins ffmpeg, and waits until that is ended or has come to
    /// the part.
    #[derive(Default)]
    struct Server {
        runs: AtomicBool,
        starts: AtomicUsize,
    }

    impl Server {
        fn part(&self, before: u64, takes: u64) {
            thread::sleep(Duration::from_millis(before));
            self.starts.fetch_add(1, Ordering::AcqRel);
            self.runs.store(true, Ordering::Release);
            let since = Instant::now();
            while self.runs.load(Ordering::Acquire) && since.elapsed().as_millis() < takes.into() {
                thread::sleep(Duration::from_millis(5));
            }
        }

        fn end(&self) -> bool {
            self.runs.store(false, Ordering::Release);
            true
        }
    }

    #[test]
    fn what_waits_when_a_film_is_closed_does_not_begin_it_again() {
        let (server, copy) = (Server::default(), FilmCopy::new(String::new()));
        thread::scope(|scope| {
            for _ in 0..10 {
                scope.spawn(|| copy.ask(|| server.part(0, 3000)));
            }
            thread::sleep(Duration::from_millis(200));
            let asked = Instant::now();
            copy.end(|| server.end());
            assert!(asked.elapsed() < Duration::from_secs(1));
        });
        assert_eq!(server.starts.load(Ordering::Acquire), 1);
        assert!(!server.runs.load(Ordering::Acquire));
        assert!(copy.ask(|| ()).is_none());
    }

    /// The word to the server comes from another thread, which may be late.
    #[test]
    fn a_closed_copy_is_asked_for_nothing_before_the_server_hears_of_it() {
        let copy = FilmCopy::new(String::new());
        assert!(copy.ask(|| ()).is_some());
        copy.close();
        assert!(copy.ask(|| ()).is_none());
    }

    /// A film goes on in another copy when the server is back, and the one before ran on meanwhile.
    #[test]
    fn a_server_that_was_away_hears_of_the_end_later() {
        let (server, copy) = (Server::default(), FilmCopy::new(String::new()));
        copy.ask(|| server.part(0, 0));
        let tries = AtomicUsize::new(0);
        copy.end(|| tries.fetch_add(1, Ordering::AcqRel) == 2 && server.end());
        assert!(!server.runs.load(Ordering::Acquire));
        assert_eq!(tries.load(Ordering::Acquire), 3);
    }

    #[test]
    fn ending_a_slow_copy_backs_off_and_finishes_after_the_reply() {
        use std::cell::{Cell, RefCell};

        let copy = FilmCopy::new(String::new());
        copy.close();
        let pending = RefCell::new(Some(copy.turn.lock().unwrap()));
        let reply_at = Duration::from_secs(50);
        let now = Cell::new(Duration::ZERO);
        let calls = RefCell::new(Vec::new());

        copy.end_with_clock(
            || {
                calls
                    .borrow_mut()
                    .push((now.get(), pending.borrow().is_some()));
                true
            },
            || now.get(),
            |pause| {
                now.set(now.get() + pause);
                if now.get() >= reply_at {
                    pending.borrow_mut().take();
                }
            },
        );

        let calls = calls.into_inner();
        assert_eq!(calls[0], (Duration::ZERO, true));
        assert_eq!(calls[1], (Duration::from_millis(100), true));
        let (last, pending) = calls[calls.len() - 1];
        assert!(!pending);
        assert!((reply_at..=reply_at + Duration::from_millis(1600)).contains(&last));
        assert!(calls[..calls.len() - 1].iter().all(|&(_, pending)| pending));
        assert!(calls.len() <= 40, "{} finish-copy calls", calls.len());
    }

    /// The server hears of the end just before a request begins the copy, which is answered soon.
    #[test]
    fn a_copy_that_begins_after_the_word_of_the_end_is_ended_too() {
        for before in [20, 60, 95, 140] {
            let (server, copy) = (Server::default(), FilmCopy::new(String::new()));
            thread::scope(|scope| {
                let (asks, asked) = std::sync::mpsc::channel();
                let (server, copy) = (&server, &copy);
                scope.spawn(move || {
                    copy.ask(|| {
                        asks.send(()).unwrap();
                        server.part(before, 10);
                    })
                });
                asked.recv().unwrap();
                copy.end(|| server.end());
            });
            assert!(!server.runs.load(Ordering::Acquire), "{before}");
        }
    }
}
