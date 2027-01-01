//! «Skip intro» (#1914): the marks that the server has for the opening titles of an episode, and the
//! one button that jumps over them. A shell tells where the film is, and hears whether the button is
//! there and where a press of it goes. Nothing is skipped by itself.
//!
//! Without marks, with an older server, after an error and until the answer is there, there is no
//! button. The marks are asked for on a thread of their own: neither the film nor a request of the
//! client waits for them.

use super::server::Server;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::thread;
use uuid::Uuid;

/// More marks than this are no titles of one episode.
const MAX_MARKS: usize = 64;
const TICKS: f64 = 10_000_000.0;
/// A seek can end a little before the place that it was sent to.
const ARRIVED: f64 = 0.5;
/// So far the viewer has to go back before that is a way back into the titles.
const BACK: f64 = 2.0;
/// The film that plays on so far after a press was never sought.
const PLAYS_ON: f64 = 3.0;

type Sources = HashMap<String, Weak<Source>>;

fn sources() -> MutexGuard<'static, Sources> {
    static SOURCES: LazyLock<Mutex<Sources>> = LazyLock::new(Mutex::default);
    SOURCES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Held by the stream of an open film. The marks go with it, and so does an answer that comes late.
pub(super) struct IntroLease {
    location: String,
    source: Arc<Source>,
}

impl IntroLease {
    /// `item`: the title of the server that the open file is of.
    pub(super) fn register(location: &str, server: Weak<Server>, item: Uuid) -> Self {
        let source = Arc::new(Source {
            server,
            item,
            asked: AtomicBool::new(false),
            marks: OnceLock::new(),
            button: Mutex::default(),
        });
        sources().insert(location.to_owned(), Arc::downgrade(&source));
        Self {
            location: location.to_owned(),
            source,
        }
    }
}

impl Drop for IntroLease {
    fn drop(&mut self) {
        // The row can be open again already.
        let mut sources = sources();
        let own = |it: &Weak<Source>| it.ptr_eq(&Arc::downgrade(&self.source));
        if sources.get(&self.location).is_some_and(own) {
            sources.remove(&self.location);
        }
    }
}

struct Source {
    server: Weak<Server>,
    item: Uuid,
    asked: AtomicBool,
    marks: OnceLock<Vec<Mark>>,
    button: Mutex<Button>,
}

impl Source {
    /// Once for each opening, and nobody waits for it.
    fn ask(self: &Arc<Self>) {
        if self.asked.swap(true, Ordering::AcqRel) {
            return;
        }
        let source = Arc::clone(self);
        let ask = move || {
            let Some(server) = source.server.upgrade().filter(|it| !it.stopped()) else {
                return;
            };
            let path = format!("/MediaSegments/{}", source.item.simple());
            if let Ok(reply) = server.get(&path, &[("includeSegmentTypes", "Intro")]) {
                let _ = source.marks.set(marks(&reply));
            }
        };
        // Without a thread there is no button either.
        let _ = thread::Builder::new()
            .name("jellyfin-intro".into())
            .spawn(ask);
    }
}

/// Where the button of the film at `location` goes now, in seconds, or nothing when it is not there.
/// `at` and `length` are of the film, as the engine has them. `pressed`: the viewer has pressed it just
/// now, and the shell seeks to the place that this returns. Waits for nobody.
pub fn skip_intro(location: &str, at: f64, length: f64, pressed: bool) -> Option<f64> {
    let source = sources().get(location)?.upgrade()?;
    source.ask();
    let marks = source.marks.get()?;
    let mut button = source.button.lock().unwrap_or_else(PoisonError::into_inner);
    button.look(marks, at, length, pressed)
}

/// Seconds from the beginning of the film.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Mark {
    start: f64,
    end: f64,
}

fn marks(reply: &Value) -> Vec<Mark> {
    let rows = reply["Items"].as_array().into_iter().flatten();
    rows.filter(|row| row["Type"] == "Intro")
        .filter_map(|row| {
            Some(Mark {
                start: row["StartTicks"].as_i64()? as f64 / TICKS,
                end: row["EndTicks"].as_i64()? as f64 / TICKS,
            })
        })
        .take(MAX_MARKS)
        .collect()
}

/// The titles that run at `at`. Marks that overlap are one: rather a few seconds of the titles than a
/// few of the episode lost, so the earliest end counts.
fn titles(marks: &[Mark], at: f64, length: f64) -> Option<Mark> {
    let inside = |mark: &&Mark| mark.start >= 0.0 && mark.start < mark.end && mark.end < length;
    let mut marks: Vec<Mark> = marks.iter().filter(inside).copied().collect();
    marks.sort_by(|a, b| a.start.total_cmp(&b.start));
    let mut all: Vec<(Mark, f64)> = Vec::new();
    for mark in marks {
        match all.last_mut() {
            Some((titles, last)) if mark.start < *last => {
                titles.end = titles.end.min(mark.end);
                *last = last.max(mark.end);
            }
            _ => all.push((mark, mark.end)),
        }
    }
    let mut all = all.into_iter().map(|(titles, _)| titles);
    all.find(|titles| (titles.start..titles.end).contains(&at))
}

#[derive(Default)]
struct Button {
    pressed: Option<Press>,
}

struct Press {
    from: f64,
    to: f64,
    arrived: bool,
}

impl Press {
    /// Whether it still keeps the button away when the film is `at`.
    fn holds(&mut self, at: f64) -> bool {
        self.arrived |= at >= self.to - ARRIVED;
        if self.arrived {
            return (self.to - BACK..=self.to + BACK).contains(&at);
        }
        // On its way, unless the viewer went back or the seek came to nothing.
        (self.from - ARRIVED..=self.from + PLAYS_ON).contains(&at)
    }
}

impl Button {
    fn look(&mut self, marks: &[Mark], at: f64, length: f64, pressed: bool) -> Option<f64> {
        if !at.is_finite() || !length.is_finite() {
            return None;
        }
        self.pressed.take_if(|press| !press.holds(at));
        let titles = titles(marks, at, length)?;
        if self
            .pressed
            .as_ref()
            .is_some_and(|press| press.to == titles.end)
        {
            return None;
        }
        if pressed {
            self.pressed = Some(Press {
                from: at,
                to: titles.end,
                arrived: false,
            });
        }
        Some(titles.end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const LENGTH: f64 = 1_400.0;

    fn of(marks: &[(f64, f64)]) -> Vec<Mark> {
        let mark = |&(start, end): &(f64, f64)| Mark { start, end };
        marks.iter().map(mark).collect()
    }

    fn shown(marks: &[(f64, f64)], at: f64) -> Option<f64> {
        Button::default().look(&of(marks), at, LENGTH, false)
    }

    #[test]
    fn the_button_is_there_only_while_the_titles_run() {
        let marks = [(30.0, 90.5)];
        for (at, to) in [
            (0.0, None),
            (29.9, None),
            (30.0, Some(90.5)),
            (90.4, Some(90.5)),
            (90.5, None),
            (700.0, None),
        ] {
            assert_eq!(shown(&marks, at), to, "{at}");
        }
        assert_eq!(shown(&[(0.0, 17.0)], 0.0), Some(17.0));
        assert_eq!(shown(&[], 40.0), None);
    }

    #[test]
    fn a_mark_that_is_empty_reversed_or_not_inside_the_film_is_ignored() {
        for mark in [
            (30.0, 30.0),
            (60.0, 20.0),
            (-5.0, 60.0),
            (30.0, LENGTH),
            (30.0, LENGTH + 1.0),
        ] {
            assert_eq!(shown(&[mark], 40.0), None, "{mark:?}");
            // It spoils no other mark either.
            assert_eq!(shown(&[mark, (35.0, 80.0)], 40.0), Some(80.0), "{mark:?}");
        }
        let marks = of(&[(30.0, 90.0)]);
        for (at, length) in [
            (f64::NAN, LENGTH),
            (40.0, f64::NAN),
            (40.0, f64::INFINITY),
            (40.0, 0.0),
        ] {
            assert_eq!(Button::default().look(&marks, at, length, false), None);
        }
    }

    #[test]
    fn two_marks_of_the_same_titles_are_one_button_that_goes_to_the_earlier_end() {
        for marks in [
            [(10.0, 70.0), (10.0, 90.0)],
            [(10.0, 90.0), (10.0, 70.0)],
            [(10.0, 70.0), (40.0, 90.0)],
        ] {
            let marks = of(&marks);
            let mut button = Button::default();
            assert_eq!(button.look(&marks, 20.0, LENGTH, true), Some(70.0));
            for at in [20.0, 69.8, 70.0, 75.0, 89.0] {
                assert_eq!(button.look(&marks, at, LENGTH, false), None, "{at}");
            }
        }
        // Two of an episode of two parts are two.
        let marks = [(10.0, 70.0), (700.0, 760.0)];
        assert_eq!(shown(&marks, 20.0), Some(70.0));
        assert_eq!(shown(&marks, 710.0), Some(760.0));
    }

    #[test]
    fn after_a_press_the_button_stays_away_until_the_viewer_goes_back_into_the_titles() {
        let marks = of(&[(30.0, 90.0)]);
        let mut button = Button::default();
        let mut look = |at, pressed| button.look(&marks, at, LENGTH, pressed);
        assert_eq!(look(40.0, false), Some(90.0));
        assert_eq!(look(40.2, true), Some(90.0));
        assert_eq!(look(40.2, true), None, "a second press does nothing");
        assert_eq!(look(40.4, false), None, "the seek is on its way");
        assert_eq!(look(89.7, false), None, "it ended a little before");
        assert_eq!(look(90.1, false), None);
        assert_eq!(look(60.0, false), Some(90.0), "the viewer went back");
        assert_eq!(look(60.0, true), Some(90.0));
        assert_eq!(look(90.0, false), None);
        assert_eq!(look(300.0, false), None);
        assert_eq!(look(89.0, false), Some(90.0), "and back from far behind");
    }

    #[test]
    fn a_press_whose_seek_came_to_nothing_gives_the_button_back() {
        let marks = of(&[(30.0, 90.0)]);
        for at in [43.5, 35.0] {
            let mut button = Button::default();
            assert_eq!(button.look(&marks, 40.0, LENGTH, true), Some(90.0));
            assert_eq!(button.look(&marks, 40.0, LENGTH, false), None);
            assert_eq!(button.look(&marks, at, LENGTH, false), Some(90.0), "{at}");
        }
    }

    #[test]
    fn a_press_outside_the_titles_goes_nowhere() {
        let marks = of(&[(30.0, 90.0)]);
        let mut button = Button::default();
        assert_eq!(button.look(&marks, 95.0, LENGTH, true), None);
        assert_eq!(button.look(&marks, 40.0, LENGTH, false), Some(90.0));
    }

    #[test]
    fn only_whole_marks_of_an_intro_are_read_from_the_reply() {
        let reply = json!({"Items":[
            {"Type":"Intro","StartTicks":300_000_000_i64,"EndTicks":905_000_000_i64},
            {"Type":"Outro","StartTicks":13_000_000_000_i64,"EndTicks":13_900_000_000_i64},
            {"Type":"Intro","StartTicks":"300000000","EndTicks":905_000_000_i64},
            {"Type":"Intro","StartTicks":300_000_000_i64},
            null,
        ]});
        assert_eq!(marks(&reply), of(&[(30.0, 90.5)]));
        for reply in [
            json!({}),
            json!([]),
            json!({"Items":null}),
            json!({"Items":{}}),
        ] {
            assert_eq!(marks(&reply), []);
        }
    }
}
