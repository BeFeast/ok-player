//! Whose place in a film is not kept (#1476).
//!
//! What was reached in a private session, or was on screen or set aside when the viewer cleared
//! the history, is not written down when the player brings the film back: from under a song,
//! after a new sign-in or content policy, from Retry. It is once the film begins anew, chosen
//! by the viewer or in its turn of Up Next.
//!
//! The marks belong to a film of an account, because its address changes, and to the process,
//! because every sign-in has a client of its own. Nothing here is saved or asks a server, and
//! nothing waits for a request: a shell tells it on its own thread. One process of the player
//! for a folder of places is assumed: a second one would write back what this one cleared.

use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use uuid::Uuid;

/// A paused film in a private session that moved less than this was only shown.
const SHOWN: f64 = 1.0;

#[derive(Clone, PartialEq, Eq, Hash)]
struct Film {
    account: String,
    item: Uuid,
}

#[derive(Default)]
struct Films {
    /// Every address a client gave out. An address is never given out twice.
    addresses: HashMap<String, Film>,
    kept_out: HashSet<Film>,
    /// Where a film was when the private session first saw it.
    shown: HashMap<Film, f64>,
}

fn films() -> MutexGuard<'static, Films> {
    static FILMS: LazyLock<Mutex<Films>> = LazyLock::new(Mutex::default);
    FILMS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The client of `account` gave out `stream` for `item`.
pub(super) fn given_out(stream: &str, account: &str, item: Uuid) {
    let film = Film {
        account: account.to_owned(),
        item,
    };
    films().addresses.insert(stream.to_owned(), film);
}

/// Whether the place in the film behind `stream` may be written down.
pub fn keeps_place(stream: &str) -> bool {
    let films = films();
    let film = films.addresses.get(stream);
    film.is_none_or(|film| !films.kept_out.contains(film))
}

/// The film behind `stream` begins anew: the viewer opened it, or its turn in Up Next came.
/// Not when the player brings back what was there before.
pub fn film_begins(stream: &str) {
    let films = &mut *films();
    if let Some(film) = films.addresses.get(stream) {
        films.kept_out.remove(film);
        films.shown.remove(film);
    }
}

/// `stream` is open in a private session, `position` seconds in. Returns whether its place is
/// kept out by now: nothing more has to be told of it in this session.
pub fn film_in_private(stream: &str, position: f64, playing: bool) -> bool {
    let films = &mut *films();
    let Some(film) = films.addresses.get(stream) else {
        return false;
    };
    let first = *films.shown.entry(film.clone()).or_insert(position);
    if playing || (position - first).abs() > SHOWN {
        films.kept_out.insert(film.clone());
    }
    films.kept_out.contains(film)
}

/// `stream` is open and no private session is on. If it was only shown in the last one, it is a
/// film like any other. No film that was chosen in a private session opens again.
pub fn film_in_public(stream: &str) {
    super::private_session_over();
    let films = &mut *films();
    if let Some(film) = films.addresses.get(stream) {
        films.shown.remove(film);
    }
}

/// These were followed when a client dropped its places.
pub(super) fn keep_out<'a>(streams: impl IntoIterator<Item = &'a str>) {
    let films = &mut *films();
    for stream in streams {
        if let Some(film) = films.addresses.get(stream) {
            films.kept_out.insert(film.clone());
        }
    }
}

/// The viewer cleared the history. `streams` are open or set aside. With `directory` the places
/// of every account in it go at once, whatever a client still waits for. A `signed_in` viewer
/// keeps the answer whether the server may be told. Returns whether all of them went.
pub fn places_cleared(directory: Option<PathBuf>, streams: &[&str], signed_in: bool) -> bool {
    keep_out(streams.iter().copied());
    super::direct::again::forget_start();
    directory.is_none_or(|directory| super::viewing::clear_all(&directory, signed_in))
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "lowercase", deny_unknown_fields)]
enum Event {
    Begins {
        stream: String,
    },
    Private {
        stream: String,
        position: f64,
        playing: bool,
    },
    Public {
        stream: String,
    },
    Cleared {
        directory: Option<PathBuf>,
        streams: Vec<String>,
        signed_in: bool,
    },
}

/// The functions above for a shell behind the C ABI. What it returns is theirs; false also for
/// an event that cannot be read.
pub fn film_event(event: &[u8]) -> bool {
    match serde_json::from_slice(event) {
        Ok(Event::Begins { stream }) => film_begins(&stream),
        Ok(Event::Private {
            stream,
            position,
            playing,
        }) => return film_in_private(&stream, position, playing),
        Ok(Event::Public { stream }) => film_in_public(&stream),
        Ok(Event::Cleared {
            directory,
            streams,
            signed_in,
        }) => {
            let streams: Vec<_> = streams.iter().map(String::as_str).collect();
            return places_cleared(directory, &streams, signed_in);
        }
        Err(_) => return false,
    }
    true
}
