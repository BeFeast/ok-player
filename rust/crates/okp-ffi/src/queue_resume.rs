//! The queue handoff between two starts ([`okp_core::queue_handoff`]) for a shell
//! with a playlist and an engine of its own: the Windows shell (#1476). The core
//! decides what is kept, what is dropped and how the document looks; the shell
//! passes its queue as plain texts and loads what comes back, paused.

use okp_core::media_lanes::MediaLane;
use okp_core::playlist::{Playlist, PlaylistItem, RepeatMode};
use okp_core::queue_handoff::{FrontQueue, ShellQueueResume};
use okp_core::queue_resume::ResumeQueue;
use serde::{Deserialize, Serialize};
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
        let items = self.items.into_iter().map(|item| {
            if item.contains("://") {
                PlaylistItem::Url(item)
            } else {
                PlaylistItem::Local(item.into())
            }
        });
        let mut list = Playlist::from_items(items.collect(), None, false);
        list.set_current_index(self.index);
        list.set_repeat(self.repeat);
        list.set_auto_advance(self.auto_advance);
        // The save refuses an order that is not one.
        list.restore_shuffle(self.order);
        list
    }

    fn of(list: &Playlist, lane: MediaLane) -> Option<Self> {
        let text = |item: &PlaylistItem| match item {
            PlaylistItem::Local(path) => path.to_str().map(str::to_owned),
            PlaylistItem::Url(url) => Some(url.clone()),
        };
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
    DiscardUnread,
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
}

#[derive(Default, Serialize)]
struct Reply {
    queue: Option<Queue>,
    position: f64,
    /// A saved queue may still come back.
    reading: bool,
}

#[derive(Default)]
struct State {
    shell: ShellQueueResume,
    writer: Option<(JoinHandle<()>, Instant)>,
}

impl State {
    fn perform(&mut self, request: Request) -> Reply {
        let Self { shell, writer } = self;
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
                if let Some((queue, position)) = shell.take().and_then(restored) {
                    reply.queue = Some(queue);
                    reply.position = position;
                }
            }
            Request::Cancel => shell.cancel(),
            Request::DiscardUnread => shell.discard_unread(),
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
                *writer = shell.quit(&front, grace).map(|thread| (thread, deadline));
            }
            Request::Finish => {
                if let Some((thread, deadline)) = writer.take() {
                    // Not joined: a sleeping volume may hold the writer for long, and it
                    // publishes nothing after the deadline.
                    while !thread.is_finished() && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
            }
        }
        reply.reading = shell.is_reading();
        reply
    }
}

/// Nothing authorizes the Jellyfin rows again yet: they stay in the queue as
/// locations that open nothing, and the next quit keeps them again.
fn restored(queue: ResumeQueue) -> Option<(Queue, f64)> {
    let (position, lane) = (queue.position, queue.lane());
    let rows = queue.unavailable_jellyfin_rows();
    let mut list = Playlist::default();
    queue
        .restore_with_jellyfin(&mut list, rows)
        .then(|| Queue::of(&list, lane))?
        .map(|queue| (queue, position))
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
///   its current item paused at `position`.
/// - `cancel`: something else was opened or closed.
/// - `discardUnread`: History was cleared or something was removed from it.
/// - `quit` (`queue`, `playing`, `position`, `private`, `resume`, `graceMs`): the
///   shell closes. Another thread writes the queue, but not after the grace period.
/// - `finish`: wait for that thread, at most until the grace period is over.
///
/// Only `finish` waits, so the other steps may run on the UI thread. The reply is
/// `{"queue", "position", "reading"}`: `queue` is null except after a successful
/// `take`, and `reading` says that asking again is worth it. A queue is `items`
/// (paths or addresses), `index`, `repeat` (`off`, `one`, `all`), `autoAdvance`,
/// `order` (the play order when shuffled, otherwise empty) and, only when it is
/// `music`, `lane`. Null for a request that is not valid. Never log a request or a reply. Release a reply with
/// `okp_string_free`.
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

    fn leave(profile: &Path) -> Value {
        let queue = queue(profile);
        Shell::start(profile, json!({"explicit": true})).quit(&queue, json!({}));
        assert!(saved(profile));
        queue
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
