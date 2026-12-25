//! Where the viewer is in a Jellyfin film or episode (#1584).
//!
//! The shared core keeps the place in a file of its own, one per account, next to the
//! history; this shell only says where the playhead is. Every request to the client goes
//! through one [`RequestQueue`], so a place is written before the sign-out, account change
//! or clearing that follows it. The queue lets every request pass [`Places::ahead`] first, so a
//! place does not wait for a server that another request asks (#1661). Nothing here asks the core to tell the server: consent is
//! never sent, so the core never reports playback to Jellyfin.

use crate::jellyfin_view::VideoStart;
use gtk::{gio, glib};
use okp_core::jellyfin::{Jellyfin, Places};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The core's client of one account, and what can be reached of it while a request runs.
pub(crate) struct SessionClient {
    /// Locked for as long as a request takes. The server for phones browses with it as well.
    pub(crate) core: Arc<Mutex<Jellyfin>>,
    places: Places,
    /// The account was left: what only wanted to read is not sent any more.
    left: AtomicBool,
}

impl Default for SessionClient {
    fn default() -> Self {
        let core = Jellyfin::default();
        Self {
            places: core.places(),
            core: Arc::new(Mutex::new(core)),
            left: AtomicBool::new(false),
        }
    }
}

pub(crate) type Client = Arc<SessionClient>;
/// How the viewer is told something.
pub(crate) type Notice = Rc<dyn Fn(&str)>;

/// How often a playing film tells the core where it is. The core itself writes far less
/// often: on the first sample, every 15 s, at a pause and at the stop.
const CHECKPOINT: Duration = Duration::from_secs(1);
/// A film that stops this close to its end was watched to the end.
const END_TOLERANCE: f64 = 1.0;

fn unavailable() -> Value {
    json!({"error":"Jellyfin is unavailable."})
}

/// A request on its way to the core. Two threads can want it carried out, the worker of the
/// queue and the one that closes the player: the first one does it, once, and the other waits.
struct Passage {
    client: Client,
    /// It says where a film is.
    sample: bool,
    stage: Mutex<Stage>,
}

enum Stage {
    Made(Value),
    /// [`Places::ahead`] has seen it, and the client itself has to carry it out.
    Goes {
        request: Value,
        numbered: bool,
    },
    Answered(Value),
}

enum Passed {
    Answered(Value),
    /// `numbered`: it changes what is kept, or it is a place that has to wait for something.
    Goes {
        numbered: bool,
    },
}

impl Passage {
    fn new(client: Client, request: Value) -> Arc<Self> {
        Arc::new(Self {
            client,
            sample: request["action"] == "observe",
            stage: Mutex::new(Stage::Made(request)),
        })
    }

    fn stage(&self) -> MutexGuard<'_, Stage> {
        self.stage.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits for the disk, never for a server.
    fn pass(&self) -> Passed {
        let mut stage = self.stage();
        if let Stage::Made(request) = &mut *stage {
            let mut request = request.take();
            let reply = self.client.places.ahead(request.to_string().as_bytes());
            *stage = match reply {
                Some(reply) if reply["ask"].is_null() => Stage::Answered(reply),
                Some(mut reply) => {
                    request["ask"] = reply["ask"].take();
                    Stage::Goes {
                        request,
                        numbered: true,
                    }
                }
                None => Stage::Goes {
                    request,
                    numbered: false,
                },
            };
        }
        match &*stage {
            Stage::Answered(reply) => Passed::Answered(reply.clone()),
            Stage::Goes { numbered, .. } => Passed::Goes {
                numbered: *numbered,
            },
            Stage::Made(_) => unreachable!("it has just passed"),
        }
    }

    /// The client carries it out, after [`Self::pass`]. Waits for the server, and for the request
    /// that asks it now.
    fn send(&self) -> Value {
        let mut stage = self.stage();
        let (request, shared) = match &*stage {
            Stage::Answered(reply) => return reply.clone(),
            Stage::Goes { request, numbered } => (request, *numbered),
            Stage::Made(request) => (request, false),
        };
        let reply = match self.client.core.lock() {
            Ok(mut core) => core.request(request.to_string().as_bytes()),
            Err(_) => unavailable(),
        };
        // Nobody else asks for what was only read, and that can be long.
        *stage = Stage::Answered(if shared { reply.clone() } else { Value::Null });
        reply
    }
}

struct Job {
    passage: Arc<Passage>,
    /// Changes what is kept on this computer, so it is sent even when its account is left. The
    /// sign-out is as well.
    saves: bool,
    /// See [`Passed::Goes`]. Known once it has passed.
    numbered: bool,
    wanted: Box<dyn Fn() -> bool>,
    /// None for a sign-out: nobody waits for the server to answer it.
    done: Option<Box<dyn FnOnce(Value)>>,
}

impl Job {
    fn is_due(&self) -> bool {
        (self.saves || !self.passage.client.left.load(Ordering::Relaxed)) && (self.wanted)()
    }
}

/// The client's requests, one after another in the order they were made, each on a worker
/// thread. All of them go through the lane, which waits for the disk only, and then those that it
/// did not answer go through `jobs`. A reply is handled on the main thread before the next
/// request of the same stage starts.
#[derive(Default)]
pub(crate) struct RequestQueue {
    /// The first one may be on its way, here and in `jobs`.
    lane: RefCell<VecDeque<Job>>,
    passing: Cell<bool>,
    jobs: RefCell<VecDeque<Job>>,
    running: Cell<bool>,
}

impl RequestQueue {
    /// Queue `request` for `client`. `wanted` is asked just before it passes the lane and just
    /// before it is sent: a request that is no longer wanted is dropped and `done` never runs.
    pub(crate) fn push(
        self: &Rc<Self>,
        client: Client,
        request: &Value,
        wanted: impl Fn() -> bool + 'static,
        done: impl FnOnce(Value) + 'static,
    ) {
        self.start(Job {
            passage: Passage::new(client, request.clone()),
            saves: matches!(
                request["action"].as_str(),
                Some("observe" | "consent" | "clearviewing" | "retainviewing")
            ),
            numbered: false,
            wanted: Box::new(wanted),
            done: Some(Box::new(done)),
        });
    }

    /// The account of `client` is left. What it still has to save is saved, what it only
    /// wanted to read is dropped, and it signs out in its turn. The next request, usually
    /// another sign-in, does not wait for the old server to answer that.
    pub(crate) fn sign_out(self: &Rc<Self>, client: Client) {
        client.left.store(true, Ordering::Relaxed);
        self.start(Job {
            passage: Passage::new(client, json!({"action":"logout"})),
            saves: true,
            numbered: false,
            wanted: Box::new(|| true),
            done: None,
        });
    }

    fn start(self: &Rc<Self>, job: Job) {
        self.lane.borrow_mut().push_back(job);
        if self.passing.replace(true) {
            return;
        }
        let queue = Rc::clone(self);
        glib::MainContext::ref_thread_default().spawn_local(async move {
            while let Some(passage) = Self::next(&queue.lane) {
                let passed = gio::spawn_blocking(move || passage.pass()).await;
                let job = queue.lane.borrow_mut().pop_front();
                let Some(mut job) = job else { break };
                let reply = match passed {
                    Ok(Passed::Goes { numbered }) => {
                        job.numbered = numbered;
                        queue.carry_out(job);
                        continue;
                    }
                    Ok(Passed::Answered(reply)) => reply,
                    Err(_) => unavailable(),
                };
                if let Some(done) = job.done {
                    done(reply);
                }
            }
            queue.passing.set(false);
        });
    }

    fn carry_out(self: &Rc<Self>, job: Job) {
        self.jobs.borrow_mut().push_back(job);
        if self.running.replace(true) {
            return;
        }
        let queue = Rc::clone(self);
        glib::MainContext::ref_thread_default().spawn_local(async move {
            while let Some(passage) = Self::next(&queue.jobs) {
                let reply = gio::spawn_blocking(move || passage.send());
                let awaited = queue
                    .jobs
                    .borrow()
                    .front()
                    .is_some_and(|j| j.done.is_some());
                let reply = if awaited { Some(reply.await) } else { None };
                let job = queue.jobs.borrow_mut().pop_front();
                if let (Some(done), Some(reply)) = (job.and_then(|job| job.done), reply) {
                    done(reply.unwrap_or_else(|_| unavailable()));
                }
            }
            queue.running.set(false);
        });
    }

    /// The first request that is still due. It stays where it is until it is done.
    fn next(jobs: &RefCell<VecDeque<Job>>) -> Option<Arc<Passage>> {
        loop {
            if let Some(job) = jobs.borrow().front().filter(|job| job.is_due()) {
                return Some(Arc::clone(&job.passage));
            }
            let dropped = jobs.borrow_mut().pop_front();
            dropped.as_ref()?;
        }
    }

    /// What is still due and says what is kept: what has passed the lane, and what has not.
    fn unsaved(&self) -> [Vec<Arc<Passage>>; 2] {
        let (jobs, lane) = (self.jobs.borrow(), self.lane.borrow());
        let passed = jobs.iter().filter(|job| job.numbered && job.is_due());
        let waiting = lane.iter().filter(|job| job.is_due());
        [
            passed.map(|job| Arc::clone(&job.passage)).collect(),
            waiting.map(|job| Arc::clone(&job.passage)).collect(),
        ]
    }

    /// Nothing is queued or on its way.
    #[cfg(test)]
    pub(crate) fn is_idle(&self) -> bool {
        !self.passing.get() && !self.running.get()
    }
}

/// The player closes: write the places that are still on their way, and a consent that the viewer
/// has just taken back. The client is waited for only
/// when a place needs it, and then what comes before that place goes before it here as well.
fn keep_last_places(passed: Vec<Arc<Passage>>, waiting: Vec<Arc<Passage>>) {
    let say = |reply: &Value| {
        if let Some(error) = reply["error"].as_str()
            && reply["unknown"] != true
        {
            eprintln!("jellyfin: not saved before the player closed: {error}");
        }
    };
    let mut asks = passed;
    for passage in waiting {
        match passage.pass() {
            Passed::Answered(reply) => say(&reply),
            Passed::Goes { numbered: true } => asks.push(passage),
            Passed::Goes { numbered: false } => {}
        }
    }
    let needed = asks.iter().rposition(|passage| passage.sample);
    asks.truncate(needed.map_or(0, |last| last + 1));
    for passage in asks {
        let reply = passage.send();
        if passage.sample {
            say(&reply);
        }
    }
}

/// Where the core keeps the places: the folder of the history, and how long it keeps them.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ViewingPlace {
    pub(crate) directory: PathBuf,
    /// 0 keeps them forever.
    pub(crate) retention_days: u16,
}

impl ViewingPlace {
    /// The `viewing` object of a `visibility` request.
    pub(crate) fn config(&self) -> Value {
        json!({"directory": self.directory, "retention_days": self.retention_days})
    }
}

/// Whether the core keeps places for the account a `visibility` reply describes.
pub(crate) fn keeps_places(reply: &Value, private: bool) -> bool {
    !private && reply["viewing"] == true && reply["writable"] == true
}

/// The retention setting as the core takes it.
pub(crate) fn retention_days(days: i64) -> u16 {
    u16::try_from(days.clamp(0, i64::from(u16::MAX))).unwrap_or(0)
}

/// Where a film starts. The core's `resumeAt` is the place it verified for this edition,
/// kept here or on the server; the listed position counts only when the core gave none and
/// says the item may resume. A private session starts at the beginning, unless the viewer
/// chose a chapter.
pub(crate) fn start_position(start: VideoStart, reply: &Value, private: bool) -> f64 {
    let listed = match start {
        VideoStart::Resume(listed) => listed,
        VideoStart::Beginning => return 0.0,
        VideoStart::Chapter(at) => return at.max(0.0),
    };
    if private {
        return 0.0;
    }
    if let Some(at) = reply["resumeAt"].as_f64() {
        return if at.is_finite() && at > 0.0 { at } else { 0.0 };
    }
    if reply["canResume"] == true && listed.is_finite() && listed > 0.0 {
        listed
    } else {
        0.0
    }
}

/// What the engine shows of the open media at one poll.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Playhead {
    pub(crate) position: f64,
    pub(crate) duration: f64,
    pub(crate) playing: bool,
}

impl Playhead {
    /// A sample the core accepts, or none: an engine still opening knows no length.
    pub(crate) fn new(position: Option<f64>, duration: Option<f64>, playing: bool) -> Option<Self> {
        let (position, duration) = (position?, duration?);
        (position.is_finite() && duration.is_finite() && position >= 0.0 && duration > 0.0).then(
            || Self {
                position: position.min(duration),
                duration,
                playing,
            },
        )
    }
}

fn observe(stream: &str, playhead: Playhead, stopped: bool, finished: bool) -> Value {
    json!({
        "action": "observe",
        "stream": stream,
        "position": if finished { playhead.duration } else { playhead.position },
        "duration": playhead.duration,
        "playing": !stopped && playhead.playing,
        "stopped": stopped,
        "finished": finished,
    })
}

struct Tracking {
    /// The client that opened the stream: its account owns the place.
    client: Client,
    stream: String,
    last: Option<Playhead>,
    /// A checkpoint is on its way; the next one says it all.
    checking: bool,
    checked_at: Option<Instant>,
    /// The last checkpoint could not be saved, and the viewer was told.
    unsaved: bool,
    /// A new content policy is on its way: nothing is said until it is answered.
    held: bool,
    /// A film of the library that was followed or opened before a private policy: the viewer is
    /// told when the core does not know it any more.
    returns: bool,
}

/// Follows the one Jellyfin film or episode that is open, and tells the core where it is.
pub(crate) struct Viewing {
    queue: Rc<RequestQueue>,
    tracking: RefCell<Option<Tracking>>,
    /// Bumps when what was observed but not yet sent must be dropped.
    epoch: Cell<u64>,
    clearings: Cell<u64>,
    private: Cell<bool>,
    /// The core does not follow this one. Asking again would only fail again.
    refused: RefCell<Option<String>>,
    notice: RefCell<Option<Notice>>,
    on_stopped: RefCell<Option<Rc<dyn Fn()>>>,
    me: Weak<Viewing>,
}

impl Viewing {
    pub(crate) fn new(queue: Rc<RequestQueue>) -> Rc<Self> {
        Rc::new_cyclic(|me| Self {
            queue,
            tracking: RefCell::default(),
            epoch: Cell::new(0),
            clearings: Cell::new(0),
            private: Cell::new(false),
            refused: RefCell::default(),
            notice: RefCell::default(),
            on_stopped: RefCell::default(),
            me: me.clone(),
        })
    }

    /// How the viewer hears that a place could not be saved.
    pub(crate) fn set_notice(&self, notice: Notice) {
        *self.notice.borrow_mut() = Some(notice);
    }

    /// Runs once the last place in a film that stopped is saved.
    pub(crate) fn set_on_stopped(&self, handler: Rc<dyn Fn()>) {
        *self.on_stopped.borrow_mut() = Some(handler);
    }

    /// Changes when the viewer clears the places. What was asked for before starts over.
    pub(crate) fn clearings(&self) -> u64 {
        self.clearings.get()
    }

    pub(crate) fn places_cleared(&self) {
        self.clearings.set(self.clearings.get() + 1);
        self.forget();
    }

    pub(crate) fn follows(&self, stream: &str) -> bool {
        self.followed().as_deref() == Some(stream)
    }

    pub(crate) fn has_refused(&self, stream: &str) -> bool {
        self.refused.borrow().as_deref() == Some(stream)
    }

    /// `stream` begins anew: what the core said of it before is over.
    pub(crate) fn ask_again(&self, stream: &str) {
        self.refused
            .borrow_mut()
            .take_if(|refused| refused == stream);
    }

    /// The stream this follows, if any.
    pub(crate) fn followed(&self) -> Option<String> {
        self.tracking.borrow().as_ref().map(|t| t.stream.clone())
    }

    /// `client` opened `stream` and the engine has it. What played before is stopped first.
    /// Nothing is kept of it in a private session, or when the core keeps no places for
    /// this account.
    pub(crate) fn watch(&self, client: Client, stream: &str, private: bool, writable: bool) {
        self.stop(false);
        if private || !writable {
            return;
        }
        *self.tracking.borrow_mut() = Some(Tracking {
            client,
            stream: stream.to_owned(),
            last: None,
            checking: false,
            checked_at: None,
            unsaved: false,
            held: false,
            returns: false,
        });
    }

    /// [`Self::watch`] a film of the library again, which only paused in a private session or was
    /// opened just before it ended. A private policy has made the core forget it: say so.
    pub(crate) fn watch_again(&self, client: Client, stream: &str, writable: bool) {
        self.watch(client, stream, false, writable);
        if let Some(tracking) = self.tracking.borrow_mut().as_mut() {
            tracking.returns = true;
        }
    }

    /// The core cannot keep the place in the open film `stream`. Said once.
    pub(crate) fn is_not_kept(&self, stream: &str) {
        *self.refused.borrow_mut() = Some(stream.to_owned());
        self.say(okp_core::jellyfin::NOT_KEPT);
    }

    /// One engine poll: the media open now, where its playhead is, and whether the session
    /// is private. Cheap when nothing changed.
    pub(crate) fn follow(&self, open: Option<&str>, playhead: Option<Playhead>, private: bool) {
        if private {
            if !self.private.replace(true) {
                self.forget();
            }
            self.tracking.borrow_mut().take();
            return;
        }
        self.private.set(false);
        let sample = {
            let mut tracking = self.tracking.borrow_mut();
            let Some(tracking) = tracking.as_mut() else {
                return;
            };
            if open != Some(tracking.stream.as_str()) {
                None
            } else {
                let Some(playhead) = playhead else { return };
                let turned = tracking.last.map(|last| last.playing) != Some(playhead.playing);
                tracking.last = Some(playhead);
                let due = turned
                    || tracking
                        .checked_at
                        .is_none_or(|at| at.elapsed() >= CHECKPOINT);
                if !due || tracking.checking || tracking.held {
                    return;
                }
                Some(playhead)
            }
        };
        match sample {
            Some(playhead) => self.checkpoint(playhead),
            // Something else was opened, or the media was closed.
            None => self.stop(false),
        }
    }

    /// The engine reached the end of `stream`. It counts as watched only when the playhead
    /// was there: a dropped connection ends a stream too.
    pub(crate) fn reached_end(&self, stream: &str) {
        let finished = {
            let tracking = self.tracking.borrow();
            let Some(tracking) = tracking.as_ref().filter(|t| t.stream == stream) else {
                return;
            };
            tracking
                .last
                .is_some_and(|last| last.position >= last.duration - END_TOLERANCE)
        };
        self.stop(finished);
    }

    /// Stop following the film and save its last place.
    pub(crate) fn stop(&self, finished: bool) {
        let Some(tracking) = self.tracking.borrow_mut().take() else {
            return;
        };
        let Some(last) = tracking.last else { return };
        let request = observe(&tracking.stream, last, true, finished);
        let me = self.me.clone();
        self.send(tracking.client, &request, move |reply| {
            let Some(me) = me.upgrade() else { return };
            if let Some(error) = reply["error"].as_str() {
                if reply["unknown"] != true {
                    me.say(error);
                }
                return;
            }
            let handler = me.on_stopped.borrow().clone();
            if let Some(handler) = handler {
                handler();
            }
        });
    }

    /// The client gets a new content policy next, while `open` is on screen. The place is saved
    /// first, as at a pause. The core asks the new policy about a film that goes on, so it is
    /// followed further, from [`Self::go_on`]. Any other one stops here.
    pub(crate) fn hold(&self, open: Option<&str>) {
        let goes_on = |stream: &String| {
            open == Some(stream.as_str()) && okp_core::jellyfin::outlives_policy(stream)
        };
        if !self.followed().as_ref().is_some_and(goes_on) {
            self.stop(false);
            return;
        }
        let last = {
            let mut tracking = self.tracking.borrow_mut();
            tracking.as_mut().and_then(|tracking| {
                tracking.held = true;
                tracking.last
            })
        };
        if let Some(last) = last {
            self.checkpoint(Playhead {
                playing: false,
                ..last
            });
        }
    }

    /// The policy was answered. The next poll says where the film is.
    pub(crate) fn go_on(&self) {
        if let Some(tracking) = self.tracking.borrow_mut().as_mut() {
            tracking.held = false;
            tracking.checked_at = None;
        }
    }

    /// Drop the film and everything observed but not yet sent: the history was cleared or
    /// the session became private.
    pub(crate) fn forget(&self) {
        self.epoch.set(self.epoch.get() + 1);
        self.tracking.borrow_mut().take();
    }

    /// The player closes: save the last place on a thread of its own, which the caller may
    /// wait for a little. It starts at once, because the main loop is busy with the window by
    /// then. Places still on their way are taken along, other requests are not.
    pub(crate) fn finish(&self) -> Option<JoinHandle<()>> {
        let tracking = self.tracking.borrow_mut().take();
        let last = tracking
            .filter(|_| !self.private.get())
            .and_then(|tracking| {
                let request = observe(&tracking.stream, tracking.last?, true, false);
                Some(Passage::new(tracking.client, request))
            });
        let [passed, mut waiting] = self.queue.unsaved();
        self.epoch.set(self.epoch.get() + 1);
        waiting.extend(last);
        // What still waits for the lane may be written there, whatever it is.
        (!waiting.is_empty() || passed.iter().any(|passage| passage.sample))
            .then(|| std::thread::spawn(move || keep_last_places(passed, waiting)))
    }

    fn checkpoint(&self, playhead: Playhead) {
        let (client, stream) = {
            let mut tracking = self.tracking.borrow_mut();
            let Some(tracking) = tracking.as_mut() else {
                return;
            };
            tracking.checking = true;
            tracking.checked_at = Some(Instant::now());
            (Arc::clone(&tracking.client), tracking.stream.clone())
        };
        let request = observe(&stream, playhead, false, false);
        let me = self.me.clone();
        self.send(client, &request, move |reply| {
            if let Some(me) = me.upgrade() {
                me.checked(&stream, playhead, &reply);
            }
        });
    }

    fn checked(&self, stream: &str, sample: Playhead, reply: &Value) {
        let error = reply["error"].as_str();
        // `watching`: this one was not saved, a later one can be. Any other error: the core
        // has let go of the stream.
        let goes_on = error.is_none() || reply["watching"] == true;
        let mut said = false;
        let mut forgotten = false;
        {
            let mut tracking = self.tracking.borrow_mut();
            let mut ended = false;
            if let Some(current) = tracking.as_mut().filter(|t| t.stream == stream) {
                current.checking = false;
                if error.is_some() {
                    said = std::mem::replace(&mut current.unsaved, true);
                } else if reply["saved"] == true {
                    current.unsaved = false;
                }
                ended = !goes_on;
                forgotten = ended && current.returns && reply["unknown"] == true;
            }
            if ended {
                *self.refused.borrow_mut() = Some(stream.to_owned());
                *tracking = None;
            }
        }
        if forgotten {
            self.say(okp_core::jellyfin::NOT_KEPT);
        }
        // `unknown`: its place is not to be kept, which is no failure.
        if let Some(error) = error
            && !(said && goes_on)
            && reply["unknown"] != true
        {
            self.say(error); // once, not at every attempt, and again when it is the last one
        }
        if goes_on {
            self.catch_up(stream, sample);
        }
    }

    /// Paused or resumed while the checkpoint was on its way: no later sample would say so.
    fn catch_up(&self, stream: &str, sample: Playhead) {
        let last = self
            .tracking
            .borrow()
            .as_ref()
            .filter(|t| t.stream == stream && !t.checking && !t.held)
            .and_then(|t| t.last)
            .filter(|last| last.playing != sample.playing);
        if let Some(last) = last {
            self.checkpoint(last);
        }
    }

    fn send(&self, client: Client, request: &Value, done: impl FnOnce(Value) + 'static) {
        let epoch = self.epoch.get();
        let me = self.me.clone();
        self.queue.push(
            client,
            request,
            move || {
                me.upgrade()
                    .is_some_and(|me| me.epoch.get() == epoch && !me.private.get())
            },
            done,
        );
    }

    fn say(&self, message: &str) {
        let notice = self.notice.borrow().clone();
        match notice {
            Some(notice) => notice(message),
            None => eprintln!("jellyfin: {message}"),
        }
    }
}

#[cfg(test)]
mod tests;
