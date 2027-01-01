//! The places of an Apple TV on their way to the server.
//!
//! Other devices tell the server when a film is closed, once ([`super::progress`]). An Apple TV
//! tells it at each pause too, and again when it did not get through. A late word must not undo a
//! newer one, so only the last place of a film waits, in memory, beside what the server had when
//! it last agreed with this device. Each attempt asks the server first. When it has something else
//! by then, another device went on with the film, and this one says nothing more about it.
use super::{
    Failure, Server, Viewing,
    kept::{Playback, Sample},
    progress::stamp,
    timestamp,
};
use crate::jellyfin::direct::options::revision;
use crate::jellyfin::server::in_turn;
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

/// For everything that waits, together. The film that is opened or closed waits for it.
const TURN: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, PartialEq)]
struct Point {
    ticks: u64,
    finished: bool,
    /// The viewer closed the film in its last tenth. A pause there, for a while, is a place.
    closed: bool,
}

#[derive(Clone)]
pub(super) struct Share {
    source: String,
    revision: String,
    /// What the server had when it last agreed with this device.
    baseline: Value,
    /// What was sent since. An answer can be lost after the server has written the place.
    sent: Vec<Point>,
    waiting: Option<(Point, u64)>,
    told: Option<Point>,
    /// The place of `told` is there, and the time of its viewing is not yet.
    undated: bool,
}

impl Point {
    /// Only then may the server take it for the end, by a setting of its own.
    fn is_last(self) -> bool {
        self.finished || self.closed
    }

    /// Whether `data` is what the server has after it was `before` and wrote this.
    fn is_written(self, data: &Value, before: &Value) -> bool {
        let (ticks, played) = (data["position"].as_u64(), data["played"] == true);
        let is_over = played && ticks == Some(0) && self.is_last();
        // A place says nothing about whether the film was seen before.
        let is_there = ticks == Some(self.ticks) && data["played"] == before["played"];
        is_over || !self.finished && is_there
    }
}

fn user_data(item: Uuid) -> String {
    format!("/UserItems/{}/UserData", item.simple())
}

/// Seconds since 1970 as the server writes them.
fn utc(seconds: u64) -> String {
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    // Years that begin in March, in eras of 400 years.
    let days = days + 719_468;
    let (era, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let (day, next) = (day - (153 * month + 2) / 5 + 1, u64::from(month >= 10));
    format!(
        "{:04}-{:02}-{day:02}T{:02}:{:02}:{:02}Z",
        era * 400 + year + next,
        month + 3 - 12 * next,
        rest / 3600,
        rest / 60 % 60,
        rest % 60
    )
}

impl Share {
    pub(super) fn new(playback: &Playback, earlier: Option<Self>) -> Option<Self> {
        let earlier = earlier.filter(|earlier| earlier.revision == playback.revision);
        // The server said nothing just now. What it was to hear goes on waiting.
        let Some(baseline) = playback.baseline.clone() else {
            return earlier.filter(Self::waits);
        };
        // Without its length nobody can tell where the end is.
        playback.ticks?;
        let fresh = Self {
            source: playback.source.clone(),
            revision: playback.revision.clone(),
            baseline,
            sent: Vec::new(),
            waiting: None,
            told: None,
            undated: false,
        };
        // It was opened again before the last place got through.
        Some(match earlier {
            Some(earlier) if earlier.waits() && earlier.knows(&fresh.baseline) => earlier,
            _ => fresh,
        })
    }

    pub(super) fn waits(&self) -> bool {
        self.waiting.is_some()
    }

    fn has(&self, point: Point, data: &Value) -> bool {
        point.is_written(data, &self.baseline)
    }

    fn knows(&self, data: &Value) -> bool {
        // The answer to its date can be lost too.
        let dated = self.undated && self.told.is_some_and(|point| self.has(point, data));
        dated || self.baseline == *data || self.sent.iter().any(|point| self.has(*point, data))
    }

    fn write(&self, server: &Server, item: Uuid, point: Point, when: u64) -> Result<(), Failure> {
        // As other devices do it, with the rules of the server for the end of a film. Near the start those
        // would clear the place that is there, so any other place is written as it is.
        if point.is_last() {
            let payload = json!({
                "ItemId":item.simple().to_string(), "MediaSourceId":self.source,
                "PositionTicks":point.ticks, "Failed":false,
            });
            server.post("/Sessions/Playing/Stopped", Some(payload))?;
        } else {
            let payload = json!({
                "PlaybackPositionTicks":point.ticks, "LastPlayedDate":utc(when),
            });
            server.post(&user_data(item), Some(payload))?;
        }
        Ok(())
    }

    /// `Ok(false)`: the server has another file or another place by now.
    fn send(
        &mut self,
        server: &Server,
        item: Uuid,
        wanted: impl Fn() -> bool,
    ) -> Result<bool, Failure> {
        let Some((point, when)) = self.waiting else {
            return Ok(true);
        };
        if self.told == Some(point) && !self.undated {
            self.waiting = None;
            return Ok(true);
        }
        let info = server.playback_info(item)?;
        let Some([current]) = info["MediaSources"].as_array().map(Vec::as_slice) else {
            return Ok(false);
        };
        if revision(current, false) != self.revision {
            return Ok(false);
        }
        let mut data = stamp(server, item)?;
        if !self.knows(&data) {
            return Ok(false);
        }
        // The clock of this device can be wrong.
        let when = when.min(server.now());
        let is_there = self.told == Some(point) || self.sent.contains(&point);
        if !(is_there && self.has(point, &data)) {
            if !wanted() {
                return Ok(false);
            }
            self.sent.push(point);
            self.write(server, item, point, when)?;
            data = stamp(server, item)?;
            if !self.has(point, &data) {
                return Ok(false);
            }
        }
        // For a stop the server writes the time of the request, and this one can be late.
        self.undated = timestamp(&data["date"]).unwrap_or(0).abs_diff(when) > 2;
        self.baseline = data;
        self.sent.clear();
        self.told = Some(point);
        if self.undated && wanted() {
            match server.post(&user_data(item), Some(json!({"LastPlayedDate":utc(when)}))) {
                // Some accounts may not write it. The place is there.
                Ok(_) | Err(Failure::Denied) => {}
                Err(error) => return Err(error),
            }
            let data = stamp(server, item)?;
            if !self.has(point, &data) {
                return Ok(false);
            }
            self.baseline = data;
        }
        self.undated = false;
        self.waiting = None;
        Ok(true)
    }
}

impl Viewing {
    /// The place of this film is on disk. Its server hears of it now, or later.
    pub(super) fn share(
        &self,
        server: &Server,
        playback: &Playback,
        sample: &Sample,
        reply: &mut Value,
    ) -> Result<(), Failure> {
        let (item, length) = (playback.item, playback.ticks.unwrap_or(0));
        let ticks = if sample.finished {
            length
        } else {
            ((playback.main * 10_000_000.0) as u64).min(length)
        };
        let point = Point {
            ticks,
            finished: sample.finished,
            closed: sample.stopped && !sample.away && ticks >= length / 10 * 9,
        };
        self.places.with(|kept| {
            if let Some(share) = kept.shares.get_mut(&item) {
                share.waiting = Some((point, playback.saved_at));
            }
        });
        self.share_waiting(server)?;
        let told = self.places.with(|kept| {
            let share = kept.shares.get(&item)?;
            (share.told == Some(point)).then_some(())
        });
        reply["reported"] = told.is_some().into();
        Ok(())
    }

    /// Send what did not get through. Only an ended sign-in is an error: every place is kept here.
    pub(in crate::jellyfin) fn share_waiting(&self, server: &Server) -> Result<(), Failure> {
        let reports = &self.places.reports;
        let generation = reports.generation();
        let mut waiting = self.places.with(|kept| {
            let waiting = kept.shares.iter().filter(|(_, share)| share.waits());
            let waiting = waiting.map(|(item, share)| (*item, share.clone()));
            waiting.collect::<Vec<_>>()
        });
        // The last one that was watched first.
        waiting.sort_by_key(|(_, share)| std::cmp::Reverse(share.waiting.map(|it| it.1)));
        in_turn(TURN, || {
            for (item, mut share) in waiting {
                // The viewer can take the consent back at any moment.
                let wanted = || {
                    reports.generation() == generation
                        && self.places.with(|kept| {
                            let profile = kept.profile.as_ref();
                            kept.shares.contains_key(&item)
                                && profile.is_some_and(super::store::Profile::sync_enabled)
                        })
                };
                if !wanted() {
                    continue;
                }
                let sent = share.send(server, item, wanted);
                self.places.with(|kept| match &sent {
                    Ok(true) | Err(Failure::Expired) => kept.keep_share(item, share),
                    Err(error) if is_away(error) => kept.keep_share(item, share),
                    Ok(false) | Err(_) => {
                        kept.shares.remove(&item);
                    }
                });
                match sent {
                    Err(Failure::Expired) => return Err(Failure::Expired),
                    Err(error) if is_away(&error) => break, // so is it for the others
                    _ => {}
                }
            }
            Ok(())
        })
    }
}

/// It says nothing about this film. A gateway can answer for a server with a page of its own.
fn is_away(error: &Failure) -> bool {
    crate::jellyfin::later(error) || matches!(error, Failure::InvalidReply)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_date_is_written_as_it_is_read() {
        for (seconds, text) in [
            (0, "1970-01-01T00:00:00Z"),
            (951_827_696, "2000-02-29T12:34:56Z"),
            (1_798_761_599, "2026-12-31T23:59:59Z"),
            (1_798_761_600, "2027-01-01T00:00:00Z"),
        ] {
            assert_eq!(utc(seconds), text);
            assert_eq!(timestamp(&text.into()), Some(seconds));
        }
    }

    #[test]
    fn only_for_a_closed_film_may_the_server_take_a_place_for_the_end() {
        let at = |ticks, finished, closed| Point {
            ticks,
            finished,
            closed,
        };
        let data = |ticks: u64, played: bool| json!({"position":ticks,"played":played});
        let is = |point: Point, ticks: u64, played: bool| {
            point.is_written(&data(ticks, played), &data(300, false))
        };
        assert!(is(at(500, false, false), 500, false));
        let closed = at(950, false, true);
        assert!(is(closed, 0, true) && is(closed, 950, false));
        assert!(is(at(1000, true, true), 0, true) && !is(at(1000, true, true), 0, false));
        let paused = at(950, false, false);
        assert!(is(paused, 950, false) && !is(paused, 0, true));
        assert!(
            !is(at(40, false, false), 0, false),
            "somebody has cleared it"
        );
        assert!(!is(at(500, false, false), 600, false));
        assert!(
            !is(at(500, false, false), 500, true),
            "marked as watched meanwhile"
        );
        assert!(at(500, false, false).is_written(&data(500, true), &data(0, true)));
    }
}
