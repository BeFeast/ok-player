//! The queue handoff between two starts ([`okp_core::queue_handoff`]) for a shell
//! with a playlist and an engine of its own: the Windows shell (#1476). The core
//! decides what is kept, what is dropped and how the document looks; the shell
//! passes its queue as plain texts and loads what comes back, paused.

use okp_core::media_lanes::MediaLane;
use okp_core::playlist::{Playlist, PlaylistItem, RepeatMode};
use okp_core::queue_handoff::{FrontQueue, JellyfinRows, ShellQueueResume};
use okp_core::queue_resume::ResumeQueue;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::ffi::{CStr, CString, c_char};
use std::path::PathBuf;
use std::ptr;
use std::sync::{Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A queue as the shell holds it. An item with `://` is an address, any other one
/// is a local path.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Queue {
    items: Vec<String>,
    index: usize,
    repeat: RepeatMode,
    auto_advance: bool,
    /// The play order when shuffled, otherwise empty.
    order: Vec<usize>,
    /// Left out for Video, as in the document.
    #[serde(default, skip_serializing_if = "is_video")]
    lane: MediaLane,
}

fn is_video(lane: &MediaLane) -> bool {
    *lane == MediaLane::Video
}

impl Queue {
    fn into_list(self) -> Playlist {
        let items = self.items.into_iter().map(item);
        let mut list = Playlist::from_items(items.collect(), None, false);
        list.set_current_index(self.index);
        list.set_repeat(self.repeat);
        list.set_auto_advance(self.auto_advance);
        // The save refuses an order that is not one.
        list.restore_shuffle(self.order);
        list
    }

    fn of(list: &Playlist, lane: MediaLane) -> Option<Self> {
        Some(Self {
            items: list.items().iter().map(text).collect::<Option<_>>()?,
            index: list.current_index()?,
            repeat: list.repeat(),
            auto_advance: list.auto_advance(),
            order: list.shuffled_order().unwrap_or_default().to_vec(),
            lane,
        })
    }
}

fn item(text: String) -> PlaylistItem {
    if text.contains("://") {
        PlaylistItem::Url(text)
    } else {
        PlaylistItem::Local(text.into())
    }
}

fn text(item: &PlaylistItem) -> Option<String> {
    match item {
        PlaylistItem::Local(path) => path.to_str().map(str::to_owned),
        PlaylistItem::Url(url) => Some(url.clone()),
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
enum Request {
    Launch {
        config_dir: PathBuf,
        explicit: bool,
        private: bool,
        resume: bool,
    },
    Ready,
    Take,
    Cancel,
    Leaves,
    Replaces,
    DiscardUnread,
    LeaveUnread,
    /// The file is in the Recycle Bin: it leaves the queue on disk, and the rest of it stays.
    FileLeft {
        path: PathBuf,
    },
    ForgetLocalFile {
        path: PathBuf,
    },
    LocalPlayed {
        row: String,
        position: f64,
    },
    OpenedFilm {
        stream: String,
    },
    PageOpens {
        opens: bool,
    },
    PagePlays,
    SetAside,
    DiscardKept,
    Hold {
        queue: Option<Queue>,
        position: Option<f64>,
        #[serde(default)]
        resume: bool,
    },
    GiveBack {
        row: String,
        position: f64,
        parked: bool,
    },
    LetGo,
    DiscardHeld,
    SignOut,
    DiscardHeldWaiting,
    SetPrivate {
        private: bool,
    },
    Restoring {
        row: String,
        position: f64,
    },
    Rows {
        queue: Queue,
        /// The `playlistProfile` of the account, None when there is none.
        profile: Option<String>,
        #[serde(default)]
        earlier: Vec<String>,
        only: Option<String>,
    },
    Answered {
        queue: Queue,
        streams: Vec<String>,
    },
    Quit {
        /// None when the queue must not come back.
        queue: Option<Queue>,
        /// The engine is opening or playing the current item.
        playing: bool,
        position: Option<f64>,
        private: bool,
        resume: bool,
        grace_ms: u32,
    },
    Finish,
    PlayableSteps {
        queue: Queue,
    },
}

#[derive(Default, Serialize)]
struct Reply {
    #[serde(rename = "heldLocal", skip_serializing_if = "std::ops::Not::not")]
    held_local: bool,
    #[serde(rename = "returnsLocal", skip_serializing_if = "std::ops::Not::not")]
    returns_local: bool,
    #[serde(rename = "continuesLocal", skip_serializing_if = "std::ops::Not::not")]
    continues_local: bool,
    queue: Option<Queue>,
    position: f64,
    /// A saved queue may still come back.
    reading: bool,
    /// The current item of `queue` opens nothing yet.
    waits: bool,
    /// It is a YouTube page and waits for Play, not for an account.
    #[serde(rename = "waitsForPlay")]
    waits_for_play: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    sources: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rows: Option<Vec<Row>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    start: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    previous: Option<usize>,
}

/// `row` of the queue is called `stream` now.
#[derive(Serialize)]
struct Row {
    row: String,
    stream: String,
}

#[derive(Default)]
struct State {
    shell: ShellQueueResume,
    asked: JellyfinRows,
    writers: Vec<JoinHandle<()>>,
    quit_deadline: Option<Instant>,
}

impl Reply {
    fn restore(&mut self, shell: &mut ShellQueueResume, queue: ResumeQueue) {
        let (position, waits) = (queue.position, queue.current_waits());
        let page = queue.current_is_youtube();
        if let Some((queue, current)) = restored(queue) {
            if waits {
                shell.wait(current, position);
            }
            self.queue = Some(queue);
            self.position = position;
            self.waits = waits;
            self.waits_for_play = page;
        }
    }
}

impl State {
    fn perform(&mut self, request: Request) -> Reply {
        let Self {
            shell,
            asked,
            writers,
            quit_deadline,
        } = self;
        let mut reply = Reply::default();
        match request {
            Request::Launch {
                config_dir,
                explicit,
                private,
                resume,
            } => shell.launch(Some(&config_dir), explicit, private, resume),
            Request::Ready => shell.player_ready(),
            Request::Take => {
                if let Some(queue) = shell.take() {
                    reply.restore(shell, queue);
                }
            }
            Request::Cancel => shell.cancel(),
            Request::Leaves => shell.leaves(),
            Request::Replaces => shell.replaces(),
            Request::DiscardUnread => shell.discard_unread(),
            Request::LeaveUnread => shell.leave_unread(),
            Request::FileLeft { path } => {
                if let Some(edit) = shell.saved_without(&path) {
                    if let Ok(worker) = std::thread::Builder::new()
                        .name("queue-without".into())
                        .spawn(edit)
                    {
                        writers.push(worker);
                    }
                } else {
                    shell.file_left(&path);
                }
            }
            Request::ForgetLocalFile { path } => shell.forget_public_local_file(&path),
            Request::LocalPlayed { row, position } => shell.local_played(&item(row), position),
            Request::OpenedFilm { stream } => shell.opened_film(&stream),
            Request::PageOpens { opens } => shell.page_opens(opens),
            Request::PagePlays => shell.page_plays(),
            Request::SetAside => shell.set_aside(),
            Request::DiscardKept => shell.discard_kept(),
            Request::Hold {
                queue,
                position,
                resume,
            } => {
                if let Some(queue) = queue {
                    let lane = queue.lane;
                    let list = queue.into_list();
                    reply.held_local = shell.hold_local(&FrontQueue {
                        playlist: Some(&list),
                        lane,
                        source: list.current(),
                        position,
                        private_session: false,
                        resume_enabled: resume,
                    });
                } else {
                    shell.hold();
                }
            }
            Request::GiveBack {
                row,
                position,
                parked,
            } => shell.give_back(item(row), position, parked),
            Request::LetGo => shell.let_go(),
            Request::SignOut => shell.forget_jellyfin_checkpoint(false),
            Request::DiscardHeld => shell.discard_held(),
            Request::DiscardHeldWaiting => shell.discard_held_waiting(),
            Request::SetPrivate { private } => {
                shell.set_private(private);
                if let Some(queue) = shell.take_public_local() {
                    reply.position = queue.position;
                    reply.queue = Queue::of(&queue.playlist, MediaLane::Video);
                    reply.continues_local = !queue.reopen;
                } else if let Some(queue) = shell.take_public_jellyfin() {
                    reply.restore(shell, queue);
                }
            }
            Request::Restoring { row, position } => shell.restoring(item(row), position),
            Request::Rows {
                queue,
                profile,
                earlier,
                only,
            } => {
                let mut list = queue.into_list();
                if let Some(row) = only.map(item) {
                    let row = list.items().contains(&row).then_some(row);
                    list = Playlist::from_items(row.into_iter().collect(), None, false);
                }
                *asked = shell.jellyfin_rows_since(&list, profile.as_deref(), &earlier);
                reply.sources = Some(asked.request()["sources"].take());
            }
            Request::Answered { queue, streams } => {
                let asked = std::mem::take(asked);
                let list = queue.into_list();
                if asked.still_in(&list)
                    && let Some(answered) = shell.answered(&asked, streams, &list)
                {
                    let rows = answered.rows.iter().filter_map(|(row, stream)| {
                        Some(Row {
                            row: text(row)?,
                            stream: text(stream)?,
                        })
                    });
                    reply.rows = Some(rows.collect());
                    reply.start = answered.start;
                }
            }
            Request::Quit {
                queue,
                playing,
                position,
                private,
                resume,
                grace_ms,
            } => {
                let lane = queue.as_ref().map(|queue| queue.lane).unwrap_or_default();
                let list = queue.map(Queue::into_list);
                let source = list.as_ref().filter(|_| playing);
                let grace = Duration::from_millis(grace_ms.into());
                let deadline = Instant::now() + grace;
                let front = FrontQueue {
                    playlist: list.as_ref(),
                    lane,
                    source: source.and_then(Playlist::current),
                    position,
                    private_session: private,
                    resume_enabled: resume,
                };
                *quit_deadline = Some(deadline);
                writers.extend(shell.quit(&front, grace));
            }
            Request::PlayableSteps { queue } => {
                if queue.index < queue.items.len() {
                    let list = queue.into_list();
                    let wrap = list.repeat() == RepeatMode::All;
                    reply.next = list.playable_step_index(1, wrap);
                    reply.previous = list.playable_step_index(-1, wrap);
                }
            }
            Request::Finish => {
                if let Some(deadline) = quit_deadline.take() {
                    // A sleeping volume may hold a writer past this deadline.
                    while writers.iter().any(|writer| !writer.is_finished())
                        && Instant::now() < deadline
                    {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
                writers.clear();
            }
        }
        reply.returns_local = shell.returns_local();
        reply.reading = shell.is_reading();
        reply
    }
}

/// The queue and its current item. Nobody has authorized the Jellyfin rows yet: they are
/// locations that open nothing, and a quit keeps them again. Of the other items only the
/// current one has to open now.
fn restored(queue: ResumeQueue) -> Option<(Queue, PlaylistItem)> {
    let lane = queue.lane();
    let rows = queue.unavailable_jellyfin_rows();
    let mut list = Playlist::default();
    let filled = if queue.current_waits() {
        queue.restore_rows(&mut list, rows)
    } else {
        queue.restore_with_jellyfin(&mut list, rows)
    };
    if !filled {
        return None;
    }
    Some((Queue::of(&list, lane)?, list.current()?.clone()))
}

/// One shell process' side of the queue handoff between two starts.
pub struct OkpQueueResume(Mutex<State>);

/// Create it once per process and release it with `okp_queue_resume_free`.
#[unsafe(no_mangle)]
pub extern "C" fn okp_queue_resume_new() -> *mut OkpQueueResume {
    Box::into_raw(Box::new(OkpQueueResume(Mutex::default())))
}

/// Perform one step. `request` is a JSON object with `op`:
///
/// - `launch` (`configDir`, `explicit`, `private`, `resume`): the process started,
///   `explicit` with something to open. The saved queue is read on another thread.
/// - `ready`: the player can take media.
/// - `take`: the saved queue, once, when it was read and the player is ready. Load
///   its current item paused at `position`. With `waits` in the reply that item is
///   a Jellyfin title: show the queue, load nothing, and ask its account. With
///   `waitsForPlay` it is a YouTube page: load it when the viewer presses Play.
/// - `rows` (`queue`, `profile`): what to ask the Jellyfin client for, whose
///   `visibility` reply named `profile` as its `playlistProfile` (null without one).
///   The reply has the `sources` of a `prepareplaylist` request, empty when no row
///   of the queue waits for this account or in a private session. `only` asks for
///   that one row: a server that refuses a title refuses them all. `earlier` has the
///   profiles the same sign-in had before: a new content policy changes them.
/// - `answered` (`queue`, `streams`): the client gave `streams` for the last
///   `sources`, and `queue` is the queue as it is now. The reply has `rows`, each
///   with the `row` that is called `stream` from now on, and `start`, the second
///   to load the current one at, paused. Without `start` nothing loads: something
///   else was opened, or the server does not offer the title. Without `rows` it was
///   no answer to the question, or none of the rows is in the queue any more.
/// - `restoring` (`row`, `position`): that item of the queue is loading, or it is on
///   screen again and waits. A quit before it has loaded keeps this place.
/// - `leaves`: what was in front goes, as it was closed or something else opens. A queue that
///   nobody has seen does not come back in this process, and stays on disk.
/// - `replaces`: a new queue is in front, opened outside of a private session and not chosen in
///   one. The queue that nobody has seen goes.
/// - `cancel`: both, for a shell that does not tell them apart.
/// - `leaveUnread`: something was chosen that may open nothing. A queue still being read
///   does not come back in this process. It stays on disk until something opens, as one that
///   waits for its account does.
/// - `fileLeft` (`path`): this file went to the Recycle Bin. A queue on disk that was not shown,
///   or that waits, loses only its rows. The shell then sends neither `discardUnread` nor
///   `discardKept` for the entry that leaves History with it. A shell that does not know this
///   request sends those, and the whole queue goes, as before.
/// - `openedFilm` (`stream`): this film was opened from the library. A quit can name it also
///   when a later request has withdrawn its address while it plays on.
/// - `pageOpens` (`opens`): the shell opens the YouTube page that waits, from true until the
///   engine has it. A `leaves` in between drops nothing: the page may fail.
/// - `pagePlays`: the YouTube page that waited plays. What is on disk was for it.
/// - `setAside`: the queue that waits is parked, and something plays over it. It stays
///   on disk until `restoring` shows it again.
/// - `discardUnread`: History was cleared or something was removed from it.
/// - `discardKept`: the same, and the queue that waits for its account holds it.
/// - `setPrivate` (`private`): the private session was switched. In it nothing comes
///   back, and what waits stays on disk. On exit, `continuesLocal` asks the shell to replace
///   the list in place. A displaced source is reopened paused at the public position, after any required grants.
/// - `localPlayed` (`row`, `position`): the public playhead advanced after an in-place return.
/// - `forgetLocalFile` (`path`): remove this file from the public snapshot and its checkpoint.
/// - `hold`: a private session begins, before `setPrivate`. The shell has put away what waits,
///   or supplies an active local or Jellyfin `queue`, `position` and `resume`. `heldLocal` acknowledges
///   the in-memory snapshot. With resume enabled a worker can write the checkpoint
///   while playback continues. Only `returnsLocal` asks
///   the shell to retire guest playback before exiting private mode. For a waiting queue,
///   until `giveBack` neither `leaves` nor `pagePlays` drops the document.
/// - `giveBack` (`row`, `position`, `parked`): the session is over, and the queue is shown as it
///   was: that item waits, `parked` under a song or in front.
/// - `letGo`: instead, something else was opened outside of a private session.
/// - `signOut`: forget an active snapshot containing Jellyfin rows.
/// - `discardHeld`: History was cleared, or something in the queue that is put away left it.
/// - `discardHeld`: History was cleared.
/// - `discardHeldWaiting`: a queue that only waited may have held the removed History entry.
/// - `quit` (`queue`, `playing`, `position`, `private`, `resume`, `graceMs`): the
///   shell closes. Another thread writes the queue, but not after the grace period.
///   A queue that is not `playing` is kept only while its current item waits or has
///   not loaded yet.
/// - `finish`: wait for the save and any late Trash edit, up to the grace deadline.
///
/// Only `finish` waits for the writer. The other steps may run on the UI thread. The reply is
/// `{"queue", "position", "reading", "waits"}`: `queue` is null except after a
/// successful `take` or return from private playback, and `reading` says that asking again is worth it. A queue is
/// `items` (paths or addresses), `index`, `repeat` (`off`, `one`, `all`),
/// `autoAdvance`, `order` (the play order when shuffled, otherwise empty) and, only
/// when it is `music`, `lane`. A row that waits for its account is an
/// `okpjellyfin://` address that ends in `/Unavailable` and opens nothing. Null for
/// a request that is not valid. Never log a request or a reply. Release a reply
/// with `okp_string_free`.
///
/// # Safety
/// `handle` must be null or live. `request` must be null or a valid
/// NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_queue_resume_request(
    handle: *const OkpQueueResume,
    request: *const c_char,
) -> *mut c_char {
    let Some(handle) = (unsafe { handle.as_ref() }) else {
        return ptr::null_mut();
    };
    if request.is_null() {
        return ptr::null_mut();
    }
    let Ok(request) = serde_json::from_slice(unsafe { CStr::from_ptr(request) }.to_bytes()) else {
        return ptr::null_mut();
    };
    let mut state = handle.0.lock().unwrap_or_else(PoisonError::into_inner);
    let reply = state.perform(request);
    serde_json::to_vec(&reply)
        .ok()
        .and_then(|reply| CString::new(reply).ok())
        .map_or(ptr::null_mut(), CString::into_raw)
}

/// Release the handle. A queue that is still being written is not waited for.
///
/// # Safety
/// `handle` must be null or a pointer returned by `okp_queue_resume_new` that has
/// not already been freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_queue_resume_free(handle: *mut OkpQueueResume) {
    if !handle.is_null() {
        drop(unsafe { Box::from_raw(handle) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::fs;
    use std::path::Path;
    use std::thread;

    /// Only a step that never happens uses this up.
    const LIMIT: Duration = Duration::from_secs(40);

    struct Shell(*mut OkpQueueResume);

    impl Shell {
        fn start(profile: &Path, change: Value) -> Self {
            let shell = Self(okp_queue_resume_new());
            let mut request = json!({
                "op": "launch", "configDir": profile,
                "explicit": false, "private": false, "resume": true,
            });
            merge(&mut request, change);
            shell.ask(request);
            shell
        }

        fn ask(&self, request: Value) -> Value {
            let request = CString::new(request.to_string()).unwrap();
            let reply = unsafe { okp_queue_resume_request(self.0, request.as_ptr()) };
            assert!(!reply.is_null(), "the request was refused");
            let value = serde_json::from_slice(unsafe { CStr::from_ptr(reply) }.to_bytes());
            unsafe { crate::okp_string_free(reply) };
            value.unwrap()
        }

        /// The queue that comes back, or null once none will.
        fn taken(&self) -> Value {
            self.ask(json!({"op": "ready"}));
            let deadline = Instant::now() + LIMIT;
            loop {
                let reply = self.ask(json!({"op": "take"}));
                if reply["reading"] == false {
                    return reply;
                }
                assert!(Instant::now() < deadline, "the queue was never read");
                thread::sleep(Duration::from_millis(2));
            }
        }

        fn quit(&self, queue: &Value, change: Value) {
            let mut request = json!({
                "op": "quit", "queue": queue, "playing": true, "position": 77.5,
                "private": false, "resume": true, "graceMs": LIMIT.as_millis() as u32,
            });
            merge(&mut request, change);
            self.ask(request);
            self.ask(json!({"op": "finish"}));
        }
    }

    impl Drop for Shell {
        fn drop(&mut self) {
            unsafe { okp_queue_resume_free(self.0) };
        }
    }

    fn merge(request: &mut Value, change: Value) {
        for (key, value) in change.as_object().unwrap() {
            request[key] = value.clone();
        }
    }

    fn queue(profile: &Path) -> Value {
        let items = ["a.mkv", "Фильм.mkv", "a.mkv", "c.mkv"].map(|name| {
            let path = profile.join(name);
            fs::write(&path, b"media").unwrap();
            path
        });
        json!({
            "items": items, "index": 2, "repeat": "all", "autoAdvance": false,
            "order": [2, 0, 3, 1],
        })
    }

    fn saved(profile: &Path) -> bool {
        profile.join("queue-resume.json").exists()
    }

    fn wait_for_checkpoint(profile: &Path) {
        let deadline = Instant::now() + LIMIT;
        while !saved(profile) {
            assert!(Instant::now() < deadline, "checkpoint was never published");
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn leave(profile: &Path) -> Value {
        let queue = queue(profile);
        Shell::start(profile, json!({"explicit": true})).quit(&queue, json!({}));
        assert!(saved(profile));
        queue
    }

    #[test]
    fn private_local_queue_toggle_without_opening_never_requests_a_reload() {
        let profile = tempfile::tempdir().unwrap();
        let shell = Shell::start(profile.path(), json!({}));
        shell.ask(
            json!({"op":"hold", "queue":queue(profile.path()), "position":42.5, "resume":true}),
        );
        for private in [true, false] {
            let reply = shell.ask(json!({"op":"setPrivate", "private":private}));
            assert!(reply["returnsLocal"].is_null());
            if private {
                assert!(reply["queue"].is_null());
                wait_for_checkpoint(profile.path());
            } else {
                assert_eq!(reply["queue"], queue(profile.path()));
                assert_eq!(reply["continuesLocal"], true);
            }
            assert_eq!(saved(profile.path()), private);
        }
    }

    #[test]
    fn private_local_queue_puts_public_edits_back_without_a_reload() {
        let profile = tempfile::tempdir().unwrap();
        let public = queue(profile.path());
        let shell = Shell::start(profile.path(), json!({"explicit":true}));
        shell.ask(json!({"op":"hold", "queue":public, "position":42.5, "resume":true}));
        shell.ask(json!({"op":"setPrivate", "private":true}));
        let mut guest = public.clone();
        guest["repeat"] = json!("off");
        guest["order"] = json!([]);
        let reply = shell.ask(json!({"op":"setPrivate", "private":false, "front":guest}));
        assert_eq!(reply["queue"], public);
        assert_eq!(reply["continuesLocal"], true);
        assert_eq!(reply["position"], 42.5);
    }

    #[test]
    fn private_local_queue_returns_or_recovers_only_the_public_occurrence() {
        for crash in [false, true] {
            let profile = tempfile::tempdir().unwrap();
            let public = queue(profile.path());
            let shell = Shell::start(profile.path(), json!({}));
            shell.ask(json!({"op":"hold", "queue": public, "position":42.5, "resume":true}));
            shell.ask(json!({"op":"setPrivate", "private":true}));
            shell.ask(json!({"op":"leaves"}));
            shell.ask(json!({"op":"replaces"}));
            let mut guest = public.clone();
            guest["index"] = json!(1);
            shell.ask(json!({"op":"hold", "queue":guest, "position":99.0, "resume":true}));
            let reply = if crash {
                wait_for_checkpoint(profile.path());
                drop(shell);
                Shell::start(profile.path(), json!({})).taken()
            } else {
                shell.ask(json!({"op":"setPrivate", "private":false}))
            };
            assert_eq!(reply["queue"], public);
            assert_eq!(reply["position"], 42.5);
            assert_eq!(reply["waits"], false);
            assert!(!saved(profile.path()));
        }
    }

    #[test]
    fn private_local_queue_checkpoint_is_removed_with_history() {
        let profile = tempfile::tempdir().unwrap();
        let shell = Shell::start(profile.path(), json!({}));
        shell.ask(
            json!({"op":"hold", "queue":queue(profile.path()), "position":42.5, "resume":true}),
        );
        shell.ask(json!({"op":"setPrivate", "private":true}));
        wait_for_checkpoint(profile.path());
        shell.ask(json!({"op":"discardHeld"}));
        assert!(!saved(profile.path()));
        assert!(shell.ask(json!({"op":"setPrivate", "private":false}))["queue"].is_null());
    }

    #[test]
    fn playable_steps_skip_unavailable_occurrences_in_shuffled_order() {
        let shell = Shell(okp_queue_resume_new());
        let hidden = okp_core::queue_resume::JellyfinRef {
            profile: "a".repeat(64),
            item: "00000000000000000000000000000001".parse().unwrap(),
            edition: "edit1".into(),
        }
        .unavailable_row();
        let mut request = json!({
            "op": "playableSteps",
            "queue": {
                "items": ["first.mkv", hidden, "current.mkv", "first.mkv"],
                "index": 2,
                "repeat": "all",
                "autoAdvance": false,
                "order": [0, 2, 1, 3]
            }
        });
        let answer = shell.ask(request.clone());
        assert_eq!(answer["next"], 3);
        assert_eq!(answer["previous"], 0);

        request["queue"]["items"] = json!(["current.mkv", hidden]);
        request["queue"]["index"] = json!(0);
        request["queue"]["order"] = json!([]);
        let answer = shell.ask(request);
        assert_eq!(answer["next"], Value::Null);
        assert_eq!(answer["previous"], Value::Null);
    }

    #[test]
    fn the_next_plain_start_gets_the_same_queue_occurrence_order_and_place_once() {
        let profile = tempfile::tempdir().unwrap();
        let left = leave(profile.path());

        let reply = Shell::start(profile.path(), json!({})).taken();
        assert_eq!(reply["queue"], left);
        assert_eq!(reply["position"], 77.5);
        assert!(!saved(profile.path()));
        let reply = Shell::start(profile.path(), json!({})).taken();
        assert_eq!(reply["queue"], Value::Null);
    }

    #[test]
    fn an_album_comes_back_as_music() {
        let profile = tempfile::tempdir().unwrap();
        let mut left = queue(profile.path());
        left["lane"] = json!("music");
        Shell::start(profile.path(), json!({"explicit": true})).quit(&left, json!({}));

        let reply = Shell::start(profile.path(), json!({})).taken();
        assert_eq!(reply["queue"], left);
    }

    #[test]
    fn nothing_is_handed_out_before_the_player_is_ready() {
        let profile = tempfile::tempdir().unwrap();
        leave(profile.path());
        let shell = Shell::start(profile.path(), json!({}));
        // Long enough for the queue to be read.
        for _ in 0..50 {
            let reply = shell.ask(json!({"op": "take"}));
            assert_eq!(reply["queue"], Value::Null);
            assert_eq!(reply["reading"], true);
            thread::sleep(Duration::from_millis(4));
        }
        assert_ne!(shell.taken()["queue"], Value::Null);
    }

    #[test]
    fn a_start_with_a_file_or_without_resume_drops_the_queue_and_a_private_one_leaves_it() {
        for (change, stays) in [
            (json!({"explicit": true}), false),
            (json!({"resume": false}), false),
            (json!({"private": true}), true),
        ] {
            let profile = tempfile::tempdir().unwrap();
            leave(profile.path());
            let reply = Shell::start(profile.path(), change.clone()).taken();
            assert_eq!(reply["queue"], Value::Null, "{change}");
            assert_eq!(saved(profile.path()), stays, "{change}");
        }
    }

    #[test]
    fn a_queue_that_is_still_read_goes_when_something_opens_or_history_is_cleared() {
        for op in ["cancel", "discardUnread"] {
            let profile = tempfile::tempdir().unwrap();
            leave(profile.path());
            let shell = Shell::start(profile.path(), json!({}));
            assert_eq!(shell.ask(json!({ "op": op }))["reading"], false);
            assert_eq!(shell.taken()["queue"], Value::Null, "{op}");
            shell.quit(&Value::Null, json!({"playing": false, "position": null}));
            assert!(!saved(profile.path()), "{op}");
        }
    }

    #[test]
    fn what_must_not_come_back_is_not_written() {
        for change in [
            json!({"private": true}),
            json!({"resume": false}),
            json!({"playing": false}),
            json!({"position": null}),
            json!({"queue": null}),
            json!({"graceMs": 0}),
        ] {
            let profile = tempfile::tempdir().unwrap();
            let queue = queue(profile.path());
            Shell::start(profile.path(), json!({})).quit(&queue, change.clone());
            assert!(!saved(profile.path()), "{change}");
        }
        for (key, value) in [("index", json!(4)), ("order", json!([0, 0, 1, 2]))] {
            let profile = tempfile::tempdir().unwrap();
            let mut queue = queue(profile.path());
            queue[key] = value;
            Shell::start(profile.path(), json!({})).quit(&queue, json!({}));
            assert!(!saved(profile.path()), "{key}");
        }
    }

    #[test]
    fn a_jellyfin_row_comes_back_unavailable_and_is_kept_again() {
        let profile = tempfile::tempdir().unwrap();
        leave(profile.path());
        let file = profile.path().join("queue-resume.json");
        let mut document: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        let reference = json!({"jellyfin": {
            "profile": "a".repeat(64),
            "item": "6f9619ff-8b86-4011-b42d-00c04fc964ff",
            "edition": "edition-1",
        }});
        document["version"] = json!(3);
        document["paths"][3] = reference.clone();
        fs::write(&file, document.to_string()).unwrap();

        let shell = Shell::start(profile.path(), json!({}));
        let reply = shell.taken();
        let row = reply["queue"]["items"][3].as_str().unwrap();
        assert!(row.starts_with("okpjellyfin://"));
        assert!(okp_core::jellyfin::is_unavailable_playlist_stream(row));

        shell.quit(&reply["queue"], json!({}));
        let document: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(document["paths"][3], reference);
    }

    /// A row of the account `profile`, as a start hands it out.
    fn waiting_row(profile: &str) -> String {
        let reference: okp_core::queue_resume::JellyfinRef = serde_json::from_value(json!({
            "profile": profile.repeat(64),
            "item": "6f9619ff-8b86-4011-b42d-00c04fc964ff",
            "edition": "edition-1",
        }))
        .unwrap();
        reference.unavailable_row()
    }

    fn waiting_document(profile: &Path) -> std::path::PathBuf {
        profile.join("queue-resume-jellyfin.json")
    }

    /// The next start of a player that was closed in a film of the account `a`. Another
    /// account's film is next.
    fn waiting(profile: &Path) -> (Shell, Value) {
        let mut left = queue(profile);
        left["items"][2] = json!(waiting_row("a"));
        left["items"][3] = json!(waiting_row("b"));
        let shell = Shell::start(profile, json!({"explicit": true}));
        shell.ask(json!({"op": "restoring", "row": left["items"][2], "position": 77.5}));
        shell.quit(&left, json!({"playing": false, "position": null}));
        assert!(waiting_document(profile).exists());
        assert!(!saved(profile));

        let shell = Shell::start(profile, json!({}));
        let reply = shell.taken();
        assert_eq!(reply["waits"], true);
        assert_eq!(reply["position"], 77.5);
        assert_eq!(reply["queue"]["index"], 2);
        assert_eq!(reply["queue"]["order"], left["order"]);
        (shell, reply["queue"].clone())
    }

    fn sources(shell: &Shell, queue: &Value, profile: &str) -> Value {
        let profile = profile.repeat(64);
        shell.ask(json!({"op": "rows", "queue": queue, "profile": profile}))["sources"].clone()
    }

    #[test]
    fn private_jellyfin_return_waits_for_a_fresh_grant_in_both_lanes() {
        for lane in ["video", "music"] {
            for sign_out in [false, true] {
                let profile = tempfile::tempdir().unwrap();
                let shell = Shell::start(profile.path(), json!({"explicit":true}));
                let mut list = queue(profile.path());
                list["lane"] = json!(lane);
                list["items"][2] = json!(waiting_row("a"));
                if sign_out {
                    list["items"] = json!([waiting_row("a")]);
                    list["index"] = json!(0);
                    list["order"] = json!([]);
                }
                let index = list["index"].as_u64().unwrap() as usize;
                assert_eq!(sources(&shell, &list, "a").as_array().unwrap().len(), 1);
                shell.ask(json!({"op":"answered","queue":list,"streams":[FILM]}));
                list["items"][index] = json!(FILM);
                let held =
                    shell.ask(json!({"op":"hold","queue":list,"position":35.0,"resume":true}));
                assert_eq!(held["heldLocal"], true);
                shell.ask(json!({"op":"setPrivate","private":true}));
                shell.ask(json!({"op":"leaves"}));
                if sign_out {
                    let deadline = Instant::now() + LIMIT;
                    while !waiting_document(profile.path()).exists() {
                        assert!(
                            Instant::now() < deadline,
                            "Jellyfin checkpoint was never published"
                        );
                        thread::sleep(Duration::from_millis(2));
                    }
                    let signed_out = shell.ask(json!({"op":"signOut"}));
                    assert!(signed_out.get("returnsLocal").is_none());
                    assert!(!waiting_document(profile.path()).exists());
                }
                let reply = shell.ask(json!({"op":"setPrivate","private":false}));
                assert!(!waiting_document(profile.path()).exists());
                if sign_out {
                    assert!(reply["queue"].is_null());
                    assert!(!saved(profile.path()));
                    assert!(Shell::start(profile.path(), json!({})).taken()["queue"].is_null());
                    continue;
                }
                assert_eq!(reply["waits"], true);
                let back = &reply["queue"];
                assert_eq!(back["index"], 2);
                assert_eq!(back["order"], list["order"]);
                assert_eq!(back["lane"].as_str().unwrap_or("video"), lane);
                assert_ne!(back["items"][2], FILM);
                assert_eq!(sources(&shell, back, "b"), json!([]));
                assert_eq!(sources(&shell, back, "a").as_array().unwrap().len(), 1);
                let answer = shell
                    .ask(json!({"op":"answered","queue":back,"streams":["okpjellyfin://2/fresh"]}));
                assert_eq!(answer["start"], 35.0);
            }
        }
    }

    #[test]
    fn private_jellyfin_sign_out_returns_the_local_rows_and_place() {
        let profile = tempfile::tempdir().unwrap();
        let shell = Shell::start(profile.path(), json!({"explicit":true}));
        let mut list = queue(profile.path());
        let local = list["items"].clone();
        list["items"][1] = json!(waiting_row("a"));
        list["items"][3] = json!(FILM);
        let held = shell.ask(json!({"op":"hold","queue":list,"position":35.0}));
        assert_eq!(held["heldLocal"], true);
        shell.ask(json!({"op":"setPrivate","private":true}));
        shell.ask(json!({"op":"signOut"}));
        let back = shell.ask(json!({"op":"setPrivate","private":false}));
        assert_eq!(back["queue"]["items"], json!([local[0], local[2]]));
        assert_eq!(back["queue"]["index"], 1);
        assert_eq!(back["queue"]["order"], json!([1, 0]));
        assert_eq!(back["position"], 35.0);
        assert_eq!(back["continuesLocal"], true);
    }

    #[test]
    fn private_sign_out_from_playing_film_returns_a_paused_successor() {
        for (order, index, remaining_order) in [
            (json!([]), 1, json!([])),
            (json!([0, 2, 1]), 0, json!([0, 1])),
        ] {
            let profile = tempfile::tempdir().unwrap();
            let shell = Shell::start(profile.path(), json!({"explicit":true}));
            let mut list = queue(profile.path());
            let local = json!([list["items"][0], list["items"][3]]);
            list["items"] = json!([local[0], waiting_row("a"), local[1]]);
            list["index"] = json!(1);
            list["order"] = order;
            assert_eq!(sources(&shell, &list, "a").as_array().unwrap().len(), 1);
            shell.ask(json!({"op":"answered","queue":list,"streams":[FILM]}));
            list["items"][1] = json!(FILM);
            let held = shell.ask(json!({"op":"hold","queue":list,"position":35.0,"resume":false}));
            assert_eq!(held["heldLocal"], true);
            shell.ask(json!({"op":"setPrivate","private":true}));
            let signed_out = shell.ask(json!({"op":"signOut"}));
            assert_eq!(signed_out["returnsLocal"], true);
            let back = shell.ask(json!({"op":"setPrivate","private":false}));
            assert_eq!(back["queue"]["items"], local);
            assert_eq!(back["queue"]["index"], index);
            assert_eq!(back["queue"]["order"], remaining_order);
            assert_eq!(back["queue"]["repeat"], "all");
            assert_eq!(back["queue"]["autoAdvance"], false);
            assert_eq!(back["position"], 0.0);
            // Without continuesLocal the shell opens the successor paused.
            assert!(back.get("continuesLocal").is_none());
            assert_eq!(back["waits"], false);
            assert!(fs::read_dir(profile.path()).unwrap().all(|file| {
                file.unwrap()
                    .path()
                    .extension()
                    .is_some_and(|ext| ext == "mkv")
            }));
        }
    }

    const FILM: &str = "okpjellyfin://1/Jellyfin.mkv";

    #[test]
    fn a_film_nobody_signed_in_for_is_kept_again_with_its_place() {
        let profile = tempfile::tempdir().unwrap();
        let (shell, queue) = waiting(profile.path());
        shell.quit(&queue, json!({"playing": false, "position": null}));

        let shell = Shell::start(profile.path(), json!({}));
        let reply = shell.taken();
        assert_eq!(
            (&reply["waits"], &reply["position"]),
            (&json!(true), &json!(77.5))
        );
        // A queue in a file does not wait.
        let profile = tempfile::tempdir().unwrap();
        leave(profile.path());
        let reply = Shell::start(profile.path(), json!({})).taken();
        assert_eq!(reply["waits"], false);
    }

    #[test]
    fn the_account_is_asked_for_its_rows_and_the_film_starts_at_its_place() {
        let profile = tempfile::tempdir().unwrap();
        let (shell, queue) = waiting(profile.path());
        let nobody = shell.ask(json!({"op": "rows", "queue": queue, "profile": null}));
        assert_eq!(nobody["sources"], json!([]));
        assert_eq!(sources(&shell, &queue, "c"), json!([]));

        let asked = sources(&shell, &queue, "a");
        assert_eq!(
            asked,
            json!([{
                "kind": "jellyfin", "profile": "a".repeat(64), "edition": "edition-1",
                "item": "6f9619ff-8b86-4011-b42d-00c04fc964ff",
            }])
        );
        let reply = shell.ask(json!({"op": "answered", "queue": queue, "streams": [FILM]}));
        assert_eq!(
            reply["rows"],
            json!([{"row": queue["items"][2], "stream": FILM}])
        );
        assert_eq!(reply["start"], 77.5);

        let only = |row: &Value| {
            let profile = "a".repeat(64);
            shell.ask(json!({"op": "rows", "queue": queue, "profile": profile, "only": row}))
        };
        assert_eq!(only(&queue["items"][3])["sources"], json!([]));
        let mut since = asked.clone();
        since[0]["profile"] = json!("c".repeat(64));
        let reply = shell.ask(json!({
            "op": "rows", "queue": queue, "profile": "c".repeat(64), "earlier": ["a".repeat(64)],
        }));
        assert_eq!(reply["sources"], since);
        assert_eq!(only(&queue["items"][2])["sources"], asked);

        // One question, one answer.
        shell.ask(json!({"op": "answered", "queue": queue, "streams": [FILM]}));
        let reply = shell.ask(json!({"op": "answered", "queue": queue, "streams": [FILM]}));
        assert!(reply.get("rows").is_none() && reply.get("start").is_none());
    }

    #[test]
    fn a_late_answer_starts_nothing_and_no_answer_changes_nothing() {
        let profile = tempfile::tempdir().unwrap();
        let (shell, queue) = waiting(profile.path());
        sources(&shell, &queue, "a");
        shell.ask(json!({"op": "cancel"}));
        assert!(!waiting_document(profile.path()).exists());
        let reply = shell.ask(json!({"op": "answered", "queue": queue, "streams": [FILM]}));
        assert_eq!(reply["rows"].as_array().unwrap().len(), 1);
        assert!(reply.get("start").is_none());

        // Another queue is in front, or the streams are not what was asked for.
        let files = self::queue(profile.path());
        for (now, streams) in [(&files, json!([FILM])), (&queue, json!([]))] {
            sources(&shell, &queue, "a");
            let reply = shell.ask(json!({"op": "answered", "queue": now, "streams": streams}));
            assert!(reply.get("rows").is_none());
        }
    }

    #[test]
    fn a_film_that_waits_outlives_a_private_session_but_not_a_cleared_history() {
        let profile = tempfile::tempdir().unwrap();
        let document = waiting_document(profile.path());
        let (shell, queue) = waiting(profile.path());
        shell.ask(json!({"op": "setPrivate", "private": true}));
        assert_eq!(sources(&shell, &queue, "a"), json!([]));
        shell.ask(json!({"op": "cancel"}));
        assert!(document.exists());

        let (shell, queue) = waiting(profile.path());
        shell.ask(json!({"op": "setPrivate", "private": true}));
        shell.ask(json!({"op": "setPrivate", "private": false}));
        assert_eq!(sources(&shell, &queue, "a").as_array().unwrap().len(), 1);
        shell.ask(json!({"op": "discardUnread"}));
        assert!(document.exists(), "it was read and does not hold it");
        shell.ask(json!({"op": "discardKept"}));
        assert!(!document.exists());
        shell.quit(&Value::Null, json!({"playing": false, "position": null}));
        assert!(!document.exists());
    }

    #[test]
    fn a_film_that_was_put_away_for_a_private_session_outlives_what_opens_in_it() {
        for op in ["giveBack", "letGo", "discardHeld"] {
            let profile = tempfile::tempdir().unwrap();
            let document = waiting_document(profile.path());
            let (shell, queue) = waiting(profile.path());
            shell.ask(json!({"op": "hold"}));
            shell.ask(json!({"op": "setPrivate", "private": true}));
            shell.ask(json!({"op": "cancel"}));
            shell.ask(json!({"op": "setPrivate", "private": false}));
            shell.ask(json!({"op": "cancel"}));
            assert!(document.exists());
            let row = &queue["items"][2];
            shell.ask(json!({"op": op, "row": row, "position": 77.5, "parked": false}));
            assert_eq!(document.exists(), op == "giveBack");
            shell.ask(json!({"op": "cancel"}));
            assert!(!document.exists());
        }
    }

    #[test]
    fn a_film_a_song_parked_stays_on_disk_until_it_is_shown_again() {
        for quits in [true, false] {
            let profile = tempfile::tempdir().unwrap();
            let document = waiting_document(profile.path());
            let (shell, queue) = waiting(profile.path());
            shell.ask(json!({"op": "setAside"}));
            shell.ask(json!({"op": "cancel"}));
            assert!(document.exists());
            shell.ask(json!({"op": "setPrivate", "private": true}));
            if quits {
                shell.quit(&Value::Null, json!({"playing": false, "private": true}));
                assert!(document.exists());
            }

            // It is back in front, and something replaces it. After the quit that changes nothing.
            shell.ask(json!({"op": "setPrivate", "private": false}));
            shell.ask(json!({"op": "restoring", "row": queue["items"][2], "position": 77.5}));
            shell.ask(json!({"op": "cancel"}));
            assert_eq!(document.exists(), quits);
        }
    }

    #[test]
    fn invalid_requests_are_refused() {
        let refused = |handle: *const OkpQueueResume, request: *const c_char| {
            let reply = unsafe { okp_queue_resume_request(handle, request) };
            reply.is_null()
        };
        let shell = Shell(okp_queue_resume_new());
        assert!(refused(ptr::null(), cr#"{"op":"take"}"#.as_ptr()));
        assert!(refused(shell.0, ptr::null()));
        for request in [c"{}", c"take", cr#"{"op":"other"}"#, cr#"{"op":"quit"}"#] {
            assert!(refused(shell.0, request.as_ptr()));
        }
        unsafe { okp_queue_resume_free(ptr::null_mut()) };
    }
}
