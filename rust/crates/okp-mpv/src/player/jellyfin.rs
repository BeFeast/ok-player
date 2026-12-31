//! Give the engine the shared core's `okpjellyfin://` stream protocol.

use super::{MpvError, RawReader, check};
use crate::ffi;
use crate::sidecar_subtitles::Held;
use ffi::mpv_handle;
use okp_core::jellyfin;
use okp_core::jellyfin::mpv_stream::{self, OpenReadOnly};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

#[cfg_attr(windows, link(name = "libmpv-2", kind = "raw-dylib"))]
unsafe extern "C" {
    fn mpv_stream_cb_add_ro(
        ctx: *mut c_void,
        protocol: *const c_char,
        user_data: *mut c_void,
        open_fn: OpenReadOnly,
    ) -> c_int;
}

pub(super) fn register(handle: NonNull<mpv_handle>) -> Result<(), MpvError> {
    // SAFETY: the instance is live and comes from the libmpv linked here.
    check(unsafe { mpv_stream::register(handle.as_ptr().cast(), mpv_stream_cb_add_ro) })
}

// A separate hook from on_preloaded, which runs after mpv has read the
// options for loading external audio and subtitles.
pub(crate) const LOAD_HOOK: u64 = 8;

pub(super) fn register_load_hook(handle: NonNull<mpv_handle>) {
    let result = unsafe { ffi::mpv_hook_add(handle.as_ptr(), LOAD_HOOK, c"on_load".as_ptr(), 0) };
    if result < 0 {
        eprintln!("[okp-mpv] could not register Jellyfin load hook ({result})");
    }
}

const TRACK_WAIT: Duration = Duration::from_millis(2500);

// Each real mpv case sets its budget in an isolated subprocess before starting the pump.
#[cfg(test)]
pub(super) static TEST_TRACK_WAIT: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
const TRACK_POLL: Duration = Duration::from_millis(20);
type Options = Vec<(&'static str, String)>;

/// Lives on the event pump, which owns both the hook and every mpv operation.
/// The network worker can outlive this value and has no mpv handle.
pub(crate) struct LoadHook {
    held: Held,
    entry: i64,
    deadline: Instant,
    cancelled: Arc<AtomicBool>,
    options: Receiver<Options>,
}

impl LoadHook {
    pub(crate) fn start(held: Held, entry: Option<i64>) -> Option<Self> {
        let entry = entry?;
        let reader = held.0;
        if !is_current(&reader, entry) {
            return None;
        }
        let path = reader.path()?;
        if !jellyfin::is_saved_playlist_stream(&path) {
            return None;
        }
        if !jellyfin::needs_track_retry(&path) {
            let options = jellyfin::cached_load_options(&path, None);
            if is_current(&reader, entry) {
                apply_tracks(&reader, options);
            }
            return None;
        }

        let track_wait = TRACK_WAIT;
        #[cfg(test)]
        let track_wait = TEST_TRACK_WAIT.get().copied().unwrap_or(track_wait);
        let deadline = Instant::now() + track_wait;
        let (send, options) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = cancelled.clone();
        thread::Builder::new()
            .name("okp-jellyfin-load".into())
            .spawn(move || {
                let result = jellyfin::retry_load_options(&path, deadline, || {
                    worker_cancelled.load(Ordering::Acquire)
                });
                let _ = send.send(result);
            })
            .ok()?;
        Some(Self {
            held,
            entry,
            deadline,
            cancelled,
            options,
        })
    }

    pub(crate) fn wait(&self) -> Duration {
        self.deadline
            .saturating_duration_since(Instant::now())
            .min(TRACK_POLL)
    }

    /// Reports completion for an answer, error, worker panic or a superseded load.
    pub(crate) fn finished(&self) -> bool {
        let reader = &self.held.0;
        if Instant::now() >= self.deadline || !is_current(reader, self.entry) {
            return true;
        }
        match self.options.try_recv() {
            Ok(options) => {
                apply_tracks(reader, options);
                true
            }
            Err(TryRecvError::Disconnected) => true,
            Err(TryRecvError::Empty) => false,
        }
    }
}

impl Drop for LoadHook {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        // Held continues the hook even if the pump unwinds.
    }
}

fn is_current(reader: &RawReader, entry: i64) -> bool {
    // A replace/stop changes the current playlist entry while mpv is still
    // waiting in the old entry's on_load, before another StartFile can arrive.
    reader
        .get_i64("playlist-pos")
        .ok()
        .flatten()
        .is_some_and(|pos| {
            pos >= 0 && reader.get_i64(&format!("playlist/{pos}/id")).ok().flatten() == Some(entry)
        })
}

fn apply_tracks(reader: &RawReader, options: Options) {
    for (name, value) in options {
        let result = match name {
            "aid" => reader.set_string_property("file-local-options/aid", &value),
            "sid" => reader.set_string_property("file-local-options/sid", &value),
            "audio-file" => set_file(reader, c"file-local-options/audio-files", &value),
            "sub-file" => set_file(reader, c"file-local-options/sub-files", &value),
            _ => continue,
        };
        if let Err(error) = result {
            eprintln!("[okp-mpv] could not apply Jellyfin track option {name}: {error}");
        }
    }
}

/// Use a list with one entry so mpv cannot split an opaque URL or a local path
/// at a path-list separator.
fn set_file(reader: &RawReader, property: &CStr, path: &str) -> Result<(), MpvError> {
    let path = CString::new(path)?;
    let mut value = ffi::mpv_node {
        value: ffi::mpv_node_value {
            string: path.as_ptr().cast_mut(),
        },
        format: ffi::MPV_FORMAT_STRING,
    };
    let mut list = ffi::mpv_node_list {
        num: 1,
        values: &mut value,
        keys: ptr::null_mut(),
    };
    let mut node = ffi::mpv_node {
        value: ffi::mpv_node_value { list: &mut list },
        format: ffi::MPV_FORMAT_NODE_ARRAY,
    };
    // SAFETY: the property and the entire node tree outlive this synchronous call.
    check(unsafe {
        ffi::mpv_set_property(
            reader.handle().as_ptr(),
            property.as_ptr(),
            ffi::MPV_FORMAT_NODE,
            (&mut node as *mut ffi::mpv_node).cast(),
        )
    })
}
