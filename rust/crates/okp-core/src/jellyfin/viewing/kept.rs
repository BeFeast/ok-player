//! What is kept of the films that play, behind a small lock of its own.
//!
//! The lock is held for memory and the profile document only, never while a server or a file of
//! the viewer is asked: a place has to reach the disk whatever else hangs. So nothing in this
//! file knows a [`super::Server`], the state is reached only through [`Places::with`], and a
//! debug build panics when a thread that holds the lock asks a server.
use super::{Failure, ReportCancellation, share::Share, store};
use crate::jellyfin::direct::same_file::SameFile;
use crate::jellyfin::sign_out::{SignOut, Term};
use crate::jellyfin::{Action, direct, films, refusal};
use crate::local_catalog::identity::VerifiedFile;
use crate::watch_activity::PreviewGuard;
use serde::Deserialize;
use serde_json::{Value, json};
use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};
use uuid::Uuid;

thread_local! {
    static HELD: Cell<bool> = const { Cell::new(false) };
}

/// Called before a server is asked anything.
pub(in crate::jellyfin) fn assert_free() {
    debug_assert!(
        !HELD.get(),
        "The places are locked while a server is asked."
    );
}

/// What a shell can reach of a client while a request of that client runs. It stays valid across
/// sign-ins.
#[derive(Clone, Default)]
pub struct Places {
    kept: Arc<Mutex<Kept>>,
    pub(super) reports: ReportCancellation,
    leaves: SignOut,
}

impl Places {
    /// The only way to the state. `work` must not call this again.
    pub(super) fn with<R>(&self, work: impl FnOnce(&mut Kept) -> R) -> R {
        struct Held;
        impl Drop for Held {
            fn drop(&mut self) {
                HELD.set(false);
            }
        }
        debug_assert!(!HELD.get(), "The places are locked already.");
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        HELD.set(true);
        let _held = Held; // dropped before the lock
        work(&mut kept)
    }

    pub(in crate::jellyfin) fn reports(&self) -> ReportCancellation {
        self.reports.clone()
    }

    pub(in crate::jellyfin) fn sign_out(&self) -> SignOut {
        self.leaves.clone()
    }

    /// The sign-in that the request `ask` would begin. `after`: what a shell says that does not use
    /// [`Self::ahead`].
    pub(in crate::jellyfin) fn term(&self, ask: Option<u64>, after: Option<u64>) -> Term {
        let known = |ask| self.with(|kept| kept.terms.iter().find(|it| it.0 == ask).copied());
        self.leaves
            .term(ask.and_then(known).map(|it| it.1).or(after))
    }

    /// Every request passes here first, in the order the shell makes them. It waits for the disk,
    /// never for a server.
    ///
    /// `None`: send the request on as it is. A reply without `ask` is the final one, and the
    /// request is not sent. With `ask`, add that number to the request as `ask` and send it: the
    /// reply to that one counts.
    #[must_use]
    pub fn ahead(&self, request: &[u8]) -> Option<Value> {
        // One that cannot be read raises nothing here, because nothing would lower it.
        let (action, ..) = Action::read(request).ok()?;
        // Another account, or none: what the last one gave out ends now, and not at the turn of this.
        let term = if action.changes_the_account() {
            self.leaves.now()
        } else {
            self.leaves.number()
        };
        match action {
            Action::Observe(sample) => Some(self.with(|kept| kept.arrives(&sample, &self.reports))),
            Action::Consent { enabled } => Some(self.with(|kept| kept.decides(enabled))),
            action if action.changes_what_is_kept() => Some(self.with(|kept| {
                let number = kept.next();
                kept.change = number;
                if action.changes_the_account() {
                    kept.account = number;
                    kept.terms.push_back((number, term));
                }
                json!({"ask": number})
            })),
            Action::Restore { .. } => Some(self.with(|kept| {
                let number = kept.next();
                kept.terms.push_back((number, term));
                json!({"ask": number})
            })),
            _ => None,
        }
    }

    /// The request with this number has been carried out, or it failed. Requests keep their
    /// order, so whatever has an earlier number is over too, or the shell has dropped it.
    pub(in crate::jellyfin) fn settle(&self, number: u64) {
        self.with(|kept| {
            kept.settled = kept.settled.max(number);
            kept.terms.retain(|(asked, _)| *asked > number);
            kept.waiting.retain(|sample| sample.arrival.number > number);
            kept.owed.retain(|(owed, _)| *owed > number);
        });
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::jellyfin) struct Sample {
    pub(super) stream: String,
    pub(super) position: f64,
    pub(super) duration: f64,
    pub(super) playing: bool,
    pub(super) finished: bool,
    pub(super) stopped: bool,
    /// Only the stream ends, as when the app leaves the screen or another sound is chosen. The viewer
    /// has not closed the film.
    #[serde(default)]
    pub(super) away: bool,
}

impl Sample {
    pub(in crate::jellyfin) fn stream(&self) -> &str {
        &self.stream
    }

    /// The film moves. One that is paused, still buffering or stopped is not being watched.
    pub(in crate::jellyfin) fn plays(&self) -> bool {
        self.playing && !self.stopped
    }

    pub(in crate::jellyfin) fn stopped(&self) -> bool {
        self.stopped
    }
}

/// As many films as open again from Up Next.
const MAX_OPENED: usize = 64;

/// One file of a title, and who has its place.
#[derive(Clone)]
pub(in crate::jellyfin) struct PlaceOf {
    item: Uuid,
    file: SameFile,
    kept: Weak<Mutex<Kept>>,
}

impl PlaceOf {
    /// The place that is kept in this file. `None` also in one that was seen to its end.
    pub(in crate::jellyfin) fn get(&self) -> Option<f64> {
        let places = Places {
            kept: self.kept.upgrade()?,
            reports: Default::default(),
            leaves: Default::default(),
        };
        places.with(|kept| {
            kept.forget_cleared();
            let mark = kept.profile.as_ref()?.place_in(self.item, &self.file)?;
            // It is 0 in a film that was seen to its end.
            let inside = mark.position > 0.0 && mark.position < mark.duration;
            inside.then_some(mark.position)
        })
    }
}

/// The films that were followed, by their addresses. For the thread of a shell, which asks no
/// client: a request of that can hang.
static OPENED: LazyLock<Mutex<VecDeque<(String, PlaceOf)>>> = LazyLock::new(Mutex::default);

impl Places {
    pub(in crate::jellyfin) fn place_of(&self, item: Uuid, file: SameFile) -> PlaceOf {
        PlaceOf {
            item,
            file,
            kept: Arc::downgrade(&self.kept),
        }
    }

    /// `stream` is followed from now on. Its place can be asked for with [`place_left`].
    pub(super) fn opened(&self, stream: &str, item: Uuid, file: SameFile) {
        let mut opened = OPENED.lock().unwrap_or_else(PoisonError::into_inner);
        opened.retain(|(other, film)| other != stream && film.kept.strong_count() > 0);
        if opened.len() == MAX_OPENED {
            opened.pop_front();
        }
        opened.push_back((stream.to_owned(), self.place_of(item, file)));
    }
}

/// Where the viewer left the film behind `stream`, when it was open before and its place is kept:
/// the same place that Home opens it at. The server is not asked for a later one. `None` after its
/// end, after the history was cleared, and for what a private session has seen (#1792).
pub fn place_left(stream: &str) -> Option<f64> {
    if !films::keeps_place(stream) {
        return None;
    }
    let film = {
        let opened = OPENED.lock().unwrap_or_else(PoisonError::into_inner);
        let mut films = opened.iter();
        films.find(|(other, _)| other == stream)?.1.clone()
    };
    film.get()
}

/// Like [`place_left`], and also for a row of a queue that was not opened yet: the place can be from
/// another day (#1801).
pub fn place_kept(stream: &str) -> Option<f64> {
    place_left(stream).or_else(|| {
        let film = direct::saved::place_of(stream).filter(|_| films::keeps_place(stream))?;
        film.get()
    })
}

/// When a sample came.
#[derive(Clone, Copy)]
pub(in crate::jellyfin) struct Arrival {
    /// Among everything that got a number. Only here: it is on no disk.
    number: u64,
    /// By the clock, in seconds.
    when: u64,
    /// How often the places had been cleared by then. `None` when nobody can say: what came
    /// before a clearing must not be taken for something newer.
    clearings: Option<u64>,
}

impl Arrival {
    fn cleared_since(&self, profile: &store::Profile) -> bool {
        self.clearings
            .is_none_or(|clearings| profile.cleared_since(clearings))
    }
}

/// A sample that is on its way through the queue of the shell.
struct Waiting {
    stream: String,
    arrival: Arrival,
}

#[derive(Clone)]
pub(super) struct CopyProof {
    pub(super) file: VerifiedFile,
    /// The original it is a copy of.
    pub(super) original: SameFile,
}

#[derive(Clone)]
pub(super) struct Playback {
    pub(super) stream: String,
    pub(super) item: Uuid,
    pub(super) source: String,
    /// The video file, which its place is kept for.
    pub(super) file: SameFile,
    /// All the server said of it. A report is sent only while that is the same.
    pub(super) revision: String,
    pub(super) ticks: Option<u64>,
    pub(super) baseline: Option<Value>,
    pub(super) local: Option<VerifiedFile>,
    pub(super) sync: bool,
    pub(super) report_generation: u64,
    pub(super) guard: PreviewGuard,
    pub(super) main: f64,
    pub(super) last_save: Option<Instant>,
    /// By the clock, when `main` was watched.
    pub(super) saved_at: u64,
    /// Its server hears of every pause, as from an Apple TV. Otherwise only of the end.
    pub(super) at_pauses: bool,
    pub(super) was_playing: bool,
    pub(super) observed_playing: bool,
    /// Its address is that of a saved row, which ends with the content policy.
    pub(super) saved_row: bool,
    /// The content policy changed since this film was opened, and has not been asked about it.
    pub(super) unproven: bool,
    /// How often the places had been cleared when `main` was read.
    pub(super) read_at: u64,
}

impl Playback {
    /// The places were cleared. Returns whether this film goes on being followed.
    pub(super) fn starts_over(&mut self, read_at: Option<u64>) -> bool {
        self.read_at = read_at.unwrap_or(self.read_at);
        self.main = 0.0;
        self.guard = PreviewGuard::new(None);
        !self.observed_playing
    }

    /// Its file is a copy on this computer, or on a drive that may be gone. That file is looked
    /// at before every place, and not under the lock.
    fn has_copy(&self) -> bool {
        self.local.is_some() || self.stream.starts_with("okpverified://")
    }
}

#[derive(Default)]
pub(super) struct Kept {
    /// The sign-in that a request would begin, by the number of the request: see [`SignOut`].
    terms: VecDeque<(u64, u64)>,
    pub(super) profile: Option<store::Profile>,
    /// Where the places are. Also while a new policy is on its way and there is no profile.
    pub(super) folder: Option<PathBuf>,
    pub(super) active: Vec<Playback>,
    /// What played while the server could not say anything about it, and since when. It was
    /// watched, so a pause or the stop is worth another question.
    pub(super) unseen: HashMap<String, Instant>,
    pub(super) copies: HashMap<Uuid, CopyProof>,
    /// The document the films in `active` have their places in, while a new policy is on its way.
    pub(super) held_for: Option<PathBuf>,
    /// Documents in which the consent was taken back and may still stand. It is not used again.
    pub(super) revocations: HashSet<PathBuf>,
    /// The last number given to a sample or a request.
    numbers: u64,
    /// The last request that changes what is kept, and the last number that is over. While the
    /// first is the greater one, no place is written ahead of the queue.
    change: u64,
    settled: u64,
    /// The last of these that leads to another account, or to none.
    account: u64,
    /// The last time the viewer took the consent back. An earlier yes does not undo that.
    refused: u64,
    waiting: Vec<Waiting>,
    /// Films whose last place is on disk, and whose server is to hear of it in the queue.
    owed: Vec<(u64, Playback)>,
    /// What the server of an Apple TV is to hear, by film.
    pub(super) shares: HashMap<Uuid, Share>,
    /// The number of the sample each place came from, by film and file.
    placed: HashMap<(Uuid, String), u64>,
}

impl Kept {
    fn next(&mut self) -> u64 {
        self.numbers += 1;
        self.numbers
    }

    /// The account is left. Numbers go on: requests with earlier ones may still come.
    pub(super) fn leave(&mut self) {
        *self = Self {
            terms: std::mem::take(&mut self.terms),
            numbers: self.numbers,
            change: self.change,
            settled: self.settled,
            account: self.account,
            refused: self.refused,
            revocations: std::mem::take(&mut self.revocations),
            ..Self::default()
        };
    }

    /// The viewer decides whether the server may be told. A no needs no server and does not wait
    /// for one: it is on disk now, whatever becomes of the session. A yes takes its turn.
    fn decides(&mut self, enabled: bool) -> Value {
        let number = self.next();
        if enabled || self.account > self.settled {
            return json!({"ask": number});
        }
        if self.profile.is_some() {
            return self
                .consent(false, number)
                .unwrap_or_else(|error| refusal(&error));
        }
        let Some(file) = &self.held_for else {
            return json!({"ask": number});
        };
        // The document may be read for the new policy at this moment, so that one is told too.
        self.refused = number;
        self.revocations.insert(file.clone());
        for playback in &mut self.active {
            playback.sync = false;
        }
        self.shares.clear();
        match store::withdraw_consent(file) {
            Ok(()) => json!({"sync": false}),
            Err(error) => json!({"error": error.message(), "expired": false, "sync": false,
                "revokePending": true}),
        }
    }

    /// `ask`: the number the decision was given, if it was.
    pub(super) fn configure_sync(
        &mut self,
        enabled: bool,
        ask: Option<u64>,
    ) -> Result<Value, Failure> {
        let number = ask.unwrap_or_else(|| self.next());
        self.consent(enabled, number)
    }

    fn consent(&mut self, enabled: bool, number: u64) -> Result<Value, Failure> {
        let profile = self.profile.as_mut().ok_or(Failure::InvalidRequest)?;
        let file = profile.document_path().to_owned();
        if enabled && number < self.refused {
            let mut reply = json!({"sync": false});
            if self.revocations.contains(&file) {
                reply["revokePending"] = true.into();
            }
            return Ok(reply);
        }
        let result = if enabled && self.revocations.contains(&file) {
            Err(Failure::HistoryStore)
        } else {
            profile.consent(enabled)
        };
        if !enabled {
            // Consent is prospective. Revoking it also disarms all live reports.
            self.refused = self.refused.max(number);
            for playback in &mut self.active {
                playback.sync = false;
            }
            self.stop_sharing_owed();
        }
        if let Err(error) = result {
            if !enabled {
                self.revocations.insert(file.clone());
            }
            return Ok(json!({
                "error":error.message(), "expired":false, "sync":false,
                "revokePending":self.revocations.contains(&file)
            }));
        }
        self.revocations.remove(&file);
        Ok(json!({"sync":enabled}))
    }

    /// The viewer cleared the places on disk since they were read here.
    pub(super) fn forget_cleared(&mut self) {
        if self.profile.as_mut().is_some_and(store::Profile::renew) {
            self.start_over();
        }
    }

    /// What was watched is not followed any more, and no server hears of it. A film that is only
    /// being opened is followed: it begins, without the place that was cleared.
    pub(super) fn start_over(&mut self) {
        let read_at = self.profile.as_ref().map(store::Profile::read_at);
        self.active.retain_mut(|open| open.starts_over(read_at));
        self.unseen.clear();
        self.copies.clear();
        self.stop_sharing_owed();
    }

    pub(super) fn forget_stream(&mut self, stream: &str) {
        self.active.retain(|open| open.stream != stream);
        self.waiting.retain(|sample| sample.stream != stream);
        self.unseen.remove(stream);
    }

    /// Their places stay. The entries do too: they say that nothing is left to write.
    pub(super) fn stop_sharing_owed(&mut self) {
        for (_, playback) in &mut self.owed {
            playback.sync = false;
        }
        self.shares.clear();
    }

    /// After it was asked about without the lock. One that was dropped meanwhile stays so.
    pub(super) fn keep_share(&mut self, item: Uuid, share: Share) {
        if let Some(kept) = self.shares.get_mut(&item) {
            *kept = share;
        }
    }

    /// The film was opened on a device that tells its server of every pause. Those that are
    /// closed are forgotten, unless a place of them still waits.
    pub(super) fn begins_to_share(&mut self, playback: &mut Playback) {
        let active = &self.active;
        self.shares.retain(|item, share| {
            share.waits() || *item == playback.item || active.iter().any(|open| open.item == *item)
        });
        let earlier = self.shares.remove(&playback.item);
        if let Some(share) = Share::new(playback, earlier) {
            self.shares.insert(playback.item, share);
        }
        playback.sync = self.shares.contains_key(&playback.item);
    }

    /// A sample as the shell makes it. It is written now when nothing has to be asked first and
    /// nothing before it still waits. Otherwise it goes through the queue as ever.
    fn arrives(&mut self, sample: &Sample, reports: &ReportCancellation) -> Value {
        self.forget_cleared();
        let arrival = self.arrives_now();
        let number = arrival.number;
        if self.profile.is_some() && self.change <= self.settled {
            if direct::saved::is_music(&sample.stream) {
                return json!({});
            }
            if !films::keeps_place(&sample.stream) {
                return unknown();
            }
            let followed = self
                .active
                .iter()
                .any(|open| open.stream == sample.stream && !open.unproven && !open.has_copy());
            if followed && self.waiting.iter().all(|w| w.stream != sample.stream) {
                return match self.observe(sample, arrival, true) {
                    Ok((mut reply, due)) => {
                        if let Some(playback) = due
                            && playback.report_generation == reports.generation()
                        {
                            self.owed.push((number, playback));
                            reply["ask"] = number.into();
                        }
                        reply
                    }
                    Err(error) => refusal(&error),
                };
            }
        }
        self.waiting.push(Waiting {
            stream: sample.stream.clone(),
            arrival,
        });
        json!({"ask": number})
    }

    fn arrives_now(&mut self) -> Arrival {
        Arrival {
            number: self.next(),
            when: store::now(),
            clearings: self.folder.as_deref().map(store::clearings_of),
        }
    }

    /// A sample gets its turn in the queue. `ask` is the number it was given, if it was. One with
    /// a number that is not known any more is from before the account was left.
    pub(super) fn arrival(&mut self, ask: Option<u64>) -> Arrival {
        let Some(number) = ask else {
            return self.arrives_now();
        };
        let mut waiting = self.waiting.iter().map(|sample| sample.arrival);
        waiting
            .find(|arrival| arrival.number == number)
            .unwrap_or(Arrival {
                number,
                when: store::now(),
                clearings: None,
            })
    }

    /// `stream` plays, but the server could not say anything about it.
    pub(super) fn plays_unseen(&mut self, stream: &str, arrival: Arrival) {
        // Not when the viewer has cleared the places since. It may have begun anew by now.
        let profile = self.profile.as_ref();
        if !profile.is_some_and(|profile| arrival.cleared_since(profile)) {
            self.unseen
                .entry(stream.to_owned())
                .or_insert_with(Instant::now);
        }
    }

    /// The film at `stream`: as it is followed, and as its reports to the server wait.
    pub(super) fn followed_at(&mut self, stream: &str) -> impl Iterator<Item = &mut Playback> {
        let owed = self.owed.iter_mut().map(|(_, playback)| playback);
        let all = self.active.iter_mut().chain(owed);
        all.filter(move |playback| playback.stream == stream)
    }

    /// The film of a sample whose place is on disk already.
    pub(super) fn take_owed(&mut self, ask: Option<u64>) -> Option<Playback> {
        let index = self.owed.iter().position(|(n, _)| Some(*n) == ask)?;
        let (_, mut playback) = self.owed.remove(index);
        playback.sync &= self
            .profile
            .as_ref()
            .is_some_and(store::Profile::sync_enabled);
        Some(playback)
    }

    /// Write the place, if this sample calls for it. Returns the film when its server is to hear
    /// of that.
    /// `same_file`: the copy this film plays from is the one that was compared, or it has none.
    pub(super) fn observe(
        &mut self,
        sample: &Sample,
        arrival: Arrival,
        same_file: bool,
    ) -> Result<(Value, Option<Playback>), Failure> {
        let profile = self.profile.as_mut().ok_or(Failure::InvalidRequest)?;
        if arrival.cleared_since(profile) {
            // The viewer cleared the history while this waited or the server was being asked. If
            // the film is still followed, it has begun anew, and this sample is not of that.
            return Ok((json!({}), None));
        }
        let index = self
            .active
            .iter()
            .position(|p| p.stream == sample.stream)
            .ok_or(Failure::InvalidRequest)?;
        if !(sample.duration > 0.0
            && sample.position >= 0.0
            && sample.position <= sample.duration + 1.0)
        {
            return Err(Failure::InvalidRequest);
        }
        let mut playback = self.active.remove(index);
        if !same_file || (playback.stream.starts_with("okpverified://") && playback.local.is_none())
        {
            return Err(Failure::InvalidRequest);
        }
        let now = Instant::now();
        playback.guard.observe(now, sample.position, sample.playing);
        let paused = playback.was_playing && !sample.playing;
        playback.was_playing = sample.playing;
        playback.observed_playing |= sample.playing;
        // It played to its end and goes on from its start (#1760).
        let again = sample.finished && !sample.stopped;
        let save = playback.observed_playing
            && (sample.stopped
                || again
                || paused
                || (playback.main == 0.0 && sample.position > 0.0)
                || playback
                    .last_save
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(15)));
        let mut reply = json!({});
        // Until the next round is really watched, the film stays the one that was seen to its end.
        let save = save && (sample.finished || !playback.guard.keeps_the_end());
        if save {
            let protected = !sample.finished && playback.guard.protects(sample.position);
            let position = if sample.finished {
                0.0
            } else if protected {
                playback.main
            } else {
                sample.position.min(sample.duration)
            };
            if position > sample.duration {
                return self.missed(playback, sample, Failure::InvalidRequest);
            }
            if !protected {
                playback.guard = if again {
                    PreviewGuard::after_the_end()
                } else {
                    PreviewGuard::new(Some(position))
                };
            }
            playback.main = position;
            playback.last_save = Some(now);
            playback.saved_at = arrival.when;
            // The same film can be open at two addresses, and only one of them had to wait.
            let name = playback.file.name();
            let place = (playback.item, SameFile::key(&name).to_owned());
            let placed = &self.placed;
            let newer = |place: &(Uuid, String)| {
                placed
                    .get(place)
                    .is_some_and(|placed| *placed > arrival.number)
            };
            let newest = !newer(&place);
            if newest {
                let mark = store::Mark {
                    item: playback.item,
                    revision: name,
                    when: arrival.when,
                    position,
                    duration: sample.duration,
                    finished: sample.finished,
                    preview: protected.then_some(sample.position),
                };
                // Another edition of it, or another film, may have been written meanwhile.
                let newer = |mark: &store::Mark| {
                    newer(&(mark.item, SameFile::key(&mark.revision).to_owned()))
                };
                if let Err(error) = profile.record(mark, &playback.file, newer) {
                    return self.missed(playback, sample, error);
                }
                self.placed.insert(place, arrival.number);
            }
            reply["saved"] = true.into();
            if newest
                && (sample.stopped || again || paused && playback.at_pauses)
                && playback.sync
                && profile.sync_enabled()
                && !protected
                && (position > 0.0 || sample.finished)
            {
                if !sample.stopped {
                    self.active.push(playback.clone());
                }
                return Ok((reply, Some(playback)));
            }
        }
        if !sample.stopped {
            self.active.push(playback);
        }
        Ok((reply, None))
    }

    /// A checkpoint that failed says nothing about the film. Follow it further,
    /// so that the next one can save the place, and let the shell do the same.
    fn missed(
        &mut self,
        playback: Playback,
        sample: &Sample,
        error: Failure,
    ) -> Result<(Value, Option<Playback>), Failure> {
        if sample.stopped {
            return Err(error);
        }
        self.active.push(playback);
        let mut reply = refusal(&error);
        reply["watching"] = true.into();
        Ok((reply, None))
    }
}

/// The place of this stream is not kept, or it is not this client's any more, as after a new
/// content policy. Not a failure of the history, and no later sample will do better.
pub(in crate::jellyfin) fn unknown() -> Value {
    let mut reply = refusal(&Failure::InvalidRequest);
    reply["unknown"] = true.into();
    reply
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jellyfin::server::Server;

    #[test]
    #[should_panic(expected = "The places are locked while a server is asked.")]
    fn a_server_is_never_asked_under_the_lock() {
        let server = Server::new("http://127.0.0.1:1").unwrap();
        let _ = Places::default().with(|_| server.get("/Items", &[]));
    }

    #[test]
    fn a_server_can_be_asked_after_the_lock() {
        let server = Server::new("http://127.0.0.1:1").unwrap();
        Places::default().with(|kept| kept.next());
        assert!(server.get("/Items", &[]).is_err());
    }
}
