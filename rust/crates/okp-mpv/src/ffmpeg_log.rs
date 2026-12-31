//! What ffmpeg says, for every engine of the process.
//!
//! ffmpeg has one log in a process, and libmpv gives it to the engine that was created first, until that
//! one is gone. Another engine hears nothing of its own lost connections, not even later: one that opened
//! while the last one still closed, or beside one that takes a picture of a film. So the first engine is
//! one that never plays. It has the log for as long as the process lives, and all others read it here.
//!
//! A line does not say whose it is, so each of them gets all lines.
use std::ffi::CStr;
use std::ptr::{self, NonNull};
use std::sync::{Mutex, MutexGuard, OnceLock, Weak};

use libc::{c_int, c_void};

use crate::ffi;
use crate::pump::log_message;

/// An engine that wants the lines.
pub(crate) trait Listener: Send + Sync {
    fn hears(&self, level: c_int, line: &str);
    /// There are lines to read. Called by libmpv, so it may not ask libmpv for anything.
    fn wakes(&self);
}

/// Never destroyed. libmpv allows reading the log of an engine that was not initialized.
struct Keeper(NonNull<ffi::mpv_handle>);

// The client API is thread-safe, and events are read under `READING` alone.
unsafe impl Send for Keeper {}
unsafe impl Sync for Keeper {}

static KEEPER: OnceLock<Option<Keeper>> = OnceLock::new();
static READING: Mutex<()> = Mutex::new(());
/// Never held while libmpv is asked for anything: its callback takes this.
static LISTENERS: Mutex<Vec<Weak<dyn Listener>>> = Mutex::new(Vec::new());

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The level of the log that every engine asks libmpv for. The open trace also wants the verbose lines
/// of the stream and the network.
pub(crate) fn level() -> &'static CStr {
    if okp_core::open_trace::enabled() {
        c"v"
    } else {
        c"warn"
    }
}

/// Has to come before the first engine is created, with the locale that libmpv wants. Without a keeper
/// the first engine has the log, as libmpv does it.
pub(crate) fn keep() {
    KEEPER.get_or_init(|| {
        let handle = NonNull::new(unsafe { ffi::mpv_create() })?;
        unsafe {
            ffi::mpv_request_log_messages(handle.as_ptr(), level().as_ptr());
            ffi::mpv_set_wakeup_callback(handle.as_ptr(), Some(has_lines), ptr::null_mut());
        }
        Some(Keeper(handle))
    });
}

unsafe extern "C" fn has_lines(_: *mut c_void) {
    for listener in lock(&LISTENERS).iter().filter_map(Weak::upgrade) {
        listener.wakes();
    }
}

/// From now on. What was said before is of other engines.
pub(crate) fn listen(listener: Weak<dyn Listener>) {
    read();
    let mut listeners = lock(&LISTENERS);
    listeners.retain(|it| it.strong_count() > 0);
    listeners.push(listener);
}

/// Everyone gets what ffmpeg has said so far. It says that a read failed before the file ends of it, so
/// the line is there for whoever reads after the event of that end.
pub(crate) fn read() {
    let Some(Some(Keeper(handle))) = KEEPER.get() else {
        return;
    };
    let _reading = lock(&READING);
    let mut lines = Vec::new();
    while let Some(event) = unsafe { ffi::mpv_wait_event(handle.as_ptr(), 0.0).as_ref() } {
        match event.event_id {
            ffi::MPV_EVENT_NONE => break,
            ffi::MPV_EVENT_LOG_MESSAGE => lines.extend(log_message(event)),
            _ => {}
        }
    }
    if lines.is_empty() {
        return;
    }
    for listener in lock(&LISTENERS).iter().filter_map(Weak::upgrade) {
        for (level, line) in &lines {
            listener.hears(*level, line);
        }
    }
}
