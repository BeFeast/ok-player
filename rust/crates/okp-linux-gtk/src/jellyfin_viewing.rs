//! Where the viewer is in a Jellyfin film or episode (#1584).
//!
//! The shared core keeps the place in a file of its own, one per account, next to the
//! history; this shell only says where the playhead is. Every request to the client goes
//! through one [`RequestQueue`], so a place is written before the sign-out, account change
//! or clearing that follows it. Nothing here asks the core to tell the server: consent is
//! never sent, so the core never reports playback to Jellyfin.

use crate::jellyfin_view::VideoStart;
use gtk::{gio, glib};
use okp_core::jellyfin::Jellyfin;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub(crate) type Client = Arc<Mutex<Jellyfin>>;
/// How the viewer is told something.
pub(crate) type Notice = Rc<dyn Fn(&str)>;

/// How often a playing film tells the core where it is. The core itself writes far less
/// often: on the first sample, every 15 s, at a pause and at the stop.
const CHECKPOINT: Duration = Duration::from_secs(1);

fn unavailable() -> Value {
    json!({"error":"Jellyfin is unavailable."})
}

/// One request, on the calling thread.
pub(crate) fn exchange(client: &Client, request: &[u8]) -> Value {
    Jellyfin::shared_request(client, request)
}

/// The disk and network each see the requests in submission order. The disk thread
/// takes a handle to the places once, before this client's first network request.
struct Writer {
    client: std::sync::Weak<Mutex<Jellyfin>>,
    work: mpsc::Sender<(Value, mpsc::Sender<Prepared>)>,
    thread: JoinHandle<()>,
}

enum Prepared {
    Answer(Value),
    Send(Vec<u8>),
}

impl Writer {
    fn new(client: &Client) -> Self {
        let (work, requests) = mpsc::channel::<(Value, mpsc::Sender<Prepared>)>();
        let owner = Arc::clone(client);
        let thread = std::thread::spawn(move || {
            let Ok(places) = owner.lock().map(|client| client.places()) else {
                return;
            };
            drop(owner);
            for (mut request, reply) in requests {
                let bytes = request.to_string().into_bytes();
                let prepared = match places.ahead(&bytes) {
                    None => Prepared::Send(bytes),
                    Some(answer) if answer["ask"].is_null() => Prepared::Answer(answer),
                    Some(answer) => {
                        request["ask"] = answer["ask"].clone();
                        Prepared::Send(request.to_string().into_bytes())
                    }
                };
                let _ = reply.send(prepared);
            }
        });
        Self {
            client: Arc::downgrade(client),
            work,
            thread,
        }
    }
}

fn complete(client: &Client, prepared: mpsc::Receiver<Prepared>) -> Value {
    match prepared.recv() {
        Ok(Prepared::Answer(answer)) => answer,
        Ok(Prepared::Send(request)) => exchange(client, &request),
        Err(_) => unavailable(),
    }
}

struct Job {
    client: Client,
    prepared: mpsc::Receiver<Prepared>,
    /// Changes what is kept on this computer, so it is sent even when its account is left.
    saves: bool,
    /// Nobody looks at its answer yet: a page that the viewer asked for goes before it.
    patient: bool,
    wanted: Box<dyn Fn() -> bool>,
    /// None for a sign-out: nobody waits for the server to answer it.
    done: Option<Box<dyn FnOnce(Value)>>,
}

/// The client's requests, one after another in the order they were made, each on a worker
/// thread. Only pictures and lists for later let a page go first that the viewer pressed. A reply is handled on the main thread before the next request starts.
#[derive(Default)]
pub(crate) struct RequestQueue {
    jobs: RefCell<VecDeque<Job>>,
    writer: RefCell<Option<Writer>>,
    running: Cell<bool>,
}

impl RequestQueue {
    fn prepare(&self, client: &Client, request: Value) -> mpsc::Receiver<Prepared> {
        let mut writer = self.writer.borrow_mut();
        // A new account must not wait for the old client's logout.
        if writer
            .as_ref()
            .is_some_and(|w| !w.client.ptr_eq(&Arc::downgrade(client)))
        {
            *writer = None;
        }
        let writer = writer.get_or_insert_with(|| Writer::new(client));
        let (send, reply) = mpsc::channel();
        let _ = writer.work.send((request, send));
        reply
    }

    /// Queue `request` for `client`. `wanted` is asked just before it is sent: a request
    /// that is no longer wanted is dropped unsent and `done` never runs.
    pub(crate) fn push(
        self: &Rc<Self>,
        client: Client,
        request: &Value,
        wanted: impl Fn() -> bool + 'static,
        done: impl FnOnce(Value) + 'static,
    ) {
        let mut request = request.clone();
        let ahead = request.as_object_mut().and_then(|it| it.remove("ahead"));
        let action = request["action"].as_str().unwrap_or_default();
        let patient = ahead.is_some()
            || matches!(
                action,
                "artworks" | "backdrop" | "videothumbnail" | "wide" | "still" | "fresh" | "history"
            );
        let pressed = !patient && matches!(action, "children" | "details");
        let job = Job {
            patient,
            prepared: self.prepare(&client, request.clone()),
            client,
            saves: matches!(
                request["action"].as_str(),
                Some("observe" | "clearviewing" | "retainviewing")
            ),
            wanted: Box::new(wanted),
            done: Some(Box::new(done)),
        };
        self.start(job, pressed);
    }

    /// The account of `client` is left. What it still has to save is saved, what it only
    /// wanted to read is dropped, and it signs out in its turn. The next request, usually
    /// another sign-in, does not wait for the old server to answer that.
    pub(crate) fn sign_out(self: &Rc<Self>, client: Client) {
        self.jobs
            .borrow_mut()
            .retain(|job| job.saves || !Arc::ptr_eq(&job.client, &client));
        let job = Job {
            prepared: self.prepare(&client, json!({"action":"logout"})),
            client,
            saves: false,
            patient: false,
            wanted: Box::new(|| true),
            done: None,
        };
        self.start(job, false);
    }

    /// `pressed`: it goes before the patient requests at the end, and never before another one. So a
    /// content policy that was sent earlier still comes first.
    fn start(self: &Rc<Self>, job: Job, pressed: bool) {
        {
            let mut jobs = self.jobs.borrow_mut();
            let last = jobs.iter().rposition(|waiting| !waiting.patient);
            let at = match pressed {
                true => last.map_or(0, |last| last + 1),
                false => jobs.len(),
            };
            jobs.insert(at, job);
        }
        if self.running.replace(true) {
            return;
        }
        let queue = Rc::clone(self);
        glib::MainContext::ref_thread_default().spawn_local(async move {
            loop {
                let next = queue.jobs.borrow_mut().pop_front();
                let Some(job) = next else { break };
                if !(job.wanted)() {
                    continue;
                }
                let Job {
                    client,
                    prepared,
                    done,
                    ..
                } = job;
                let reply = gio::spawn_blocking(move || complete(&client, prepared));
                let Some(done) = done else { continue };
                done(reply.await.unwrap_or_else(|_| unavailable()));
            }
            queue.running.set(false);
        });
    }

    /// Nothing is queued or on its way.
    #[cfg(test)]
    pub(crate) fn is_idle(&self) -> bool {
        !self.running.get()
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
    seeking: Option<okp_mpv::SeekUnderWay>,
}

impl Playhead {
    pub(crate) fn from_clock(
        position: Option<f64>,
        duration: Option<f64>,
        playing: bool,
        seeking: Option<okp_mpv::SeekUnderWay>,
    ) -> Option<Self> {
        // A target cannot start tracking a restored film or count as playback.
        let mut head = Self::new(position, duration, playing && seeking.is_none())?;
        head.seeking = seeking;
        Some(head)
    }

    /// A sample the core accepts, or none: an engine still opening knows no length.
    pub(crate) fn new(position: Option<f64>, duration: Option<f64>, playing: bool) -> Option<Self> {
        let (position, duration) = (position?, duration?);
        (position.is_finite() && duration.is_finite() && position >= 0.0 && duration > 0.0).then(
            || Self {
                position: position.min(duration),
                duration,
                playing,
                seeking: None,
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
    target: Option<Playhead>,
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

impl Tracking {
    fn on_leaving(&self) -> Option<Playhead> {
        self.target
            .filter(|head| {
                head.seeking
                    .is_some_and(|seek| seek.is_place_on_leaving(Instant::now()))
                    && !okp_core::jellyfin::broke_off(&self.stream)
            })
            .or(self.last)
    }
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
            target: None,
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
                tracking.target = playhead.seeking.map(|_| playhead);
                if tracking.target.is_some() {
                    return;
                }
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

    /// The engine reached the end of `stream`, and the film was watched. Where it was last seen says
    /// nothing: a seek to the end ends the file before it has arrived. A connection that broke does
    /// not come here, see `film_broke_off`.
    pub(crate) fn reached_end(&self, stream: &str) {
        let ends_here = {
            let tracking = self.tracking.borrow();
            tracking.as_ref().is_some_and(|t| t.stream == stream)
        };
        if ends_here {
            self.stop(true);
        }
    }

    /// `stream` played to its end and begins again: the film was watched, and it is followed on.
    pub(crate) fn repeated(&self, stream: &str) {
        let (client, last) = {
            let tracking = self.tracking.borrow();
            let Some(tracking) = tracking.as_ref().filter(|t| t.stream == stream) else {
                return;
            };
            // Also while a new policy is on its way: the request waits for it, as at any end.
            let Some(last) = tracking.last else {
                return;
            };
            (Arc::clone(&tracking.client), last)
        };
        let me = self.me.clone();
        self.send(client, &observe(stream, last, false, true), move |reply| {
            if let Some(me) = me.upgrade()
                && let Some(error) = reply["error"].as_str()
                && reply["unknown"] != true
            {
                me.say(error);
            }
        });
    }

    /// The connection broke when `stream` was at `place`, whatever was seen of it last. The place
    /// is saved now: the film can stay on its card, and the next open reads it.
    pub(crate) fn cut_short(&self, stream: &str, place: f64) {
        let last = {
            let mut tracking = self.tracking.borrow_mut();
            let Some(last) = tracking
                .as_mut()
                .filter(|tracking| tracking.stream == stream)
                .and_then(|tracking| {
                    tracking.target = None;
                    tracking.last.as_mut()
                })
            else {
                return;
            };
            last.position = place.clamp(0.0, last.duration);
            last.playing = false;
            *last
        };
        self.checkpoint(last);
    }

    /// Stop following the film and save its last place.
    pub(crate) fn stop(&self, finished: bool) {
        let Some(tracking) = self.tracking.borrow_mut().take() else {
            return;
        };
        let Some(last) = tracking.on_leaving() else {
            return;
        };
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
    /// wait for a little. Pending local writes precede it even if their replies are dropped.
    pub(crate) fn finish(&self) -> Option<JoinHandle<()>> {
        self.epoch.set(self.epoch.get() + 1);
        let tracking = self.tracking.borrow_mut().take();
        if self.private.get() {
            return None;
        }
        let Some((tracking, last)) = tracking.and_then(|t| t.on_leaving().map(|last| (t, last)))
        else {
            // The film may have closed just before quit. Drain its queued disk writes
            // without waiting for the main loop or for the server.
            return self
                .queue
                .running
                .get()
                .then(|| self.queue.writer.take().map(|w| w.thread))
                .flatten();
        };
        let request = observe(&tracking.stream, last, true, false);
        let client = tracking.client;
        let prepared = self.queue.prepare(&client, request);
        Some(std::thread::spawn(move || {
            if let Some(error) = complete(&client, prepared)["error"].as_str() {
                eprintln!("jellyfin: the last place was not saved: {error}");
            }
        }))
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
