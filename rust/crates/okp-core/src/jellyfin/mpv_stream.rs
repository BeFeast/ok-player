//! The libmpv side of Direct Play (stream_cb.h): an engine that has the protocol
//! opens an opaque, single-open `okpjellyfin://` location through these callbacks.
//! They run on mpv threads and must not call back into libmpv.
//!
//! Nothing here links libmpv. Whoever owns the engine passes the address of
//! `mpv_stream_cb_add_ro` from the libmpv that created it.

use super::DirectStream;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

const LOADING_FAILED: c_int = -13;
const GENERIC_ERROR: i64 = -20;

/// `mpv_stream_cb_open_ro_fn`; the last argument is a `mpv_stream_cb_info*`.
pub type OpenReadOnly = unsafe extern "C" fn(*mut c_void, *mut c_char, *mut c_void) -> c_int;

/// `mpv_stream_cb_add_ro`; the first argument is a `mpv_handle*`.
pub type AddReadOnly =
    unsafe extern "C" fn(*mut c_void, *const c_char, *mut c_void, OpenReadOnly) -> c_int;

// mpv_stream_cb_info, including cancel_fn from client API 1.106.
#[repr(C)]
struct StreamInfo {
    cookie: *mut c_void,
    read_fn: unsafe extern "C" fn(*mut c_void, *mut c_char, u64) -> i64,
    seek_fn: unsafe extern "C" fn(*mut c_void, i64) -> i64,
    size_fn: unsafe extern "C" fn(*mut c_void) -> i64,
    close_fn: unsafe extern "C" fn(*mut c_void),
    cancel_fn: unsafe extern "C" fn(*mut c_void),
}

/// Let an engine open `okpjellyfin://` until it is destroyed. Returns the mpv
/// error code: 0 on success, an error if the engine already has the protocol.
///
/// # Safety
/// `mpv` must be a live `mpv_handle*`, and `add` the `mpv_stream_cb_add_ro` of
/// the library that created it. This code must stay loaded as long as the engine.
pub unsafe fn register(mpv: *mut c_void, add: AddReadOnly) -> c_int {
    // SAFETY: the callbacks are static functions and need no application pointer.
    unsafe { add(mpv, c"okpjellyfin".as_ptr(), ptr::null_mut(), open) }
}

struct Cookie {
    reader: Mutex<DirectStream>,
    size: i64,
    cancelled: AtomicBool,
}

unsafe extern "C" fn open(_: *mut c_void, uri: *mut c_char, info: *mut c_void) -> c_int {
    if uri.is_null() || info.is_null() {
        return LOADING_FAILED;
    }
    // SAFETY: libmpv supplies the C string and writable info for this call.
    let Some(reader) = unsafe { CStr::from_ptr(uri) }
        .to_str()
        .ok()
        .and_then(DirectStream::open)
    else {
        return LOADING_FAILED;
    };
    let cookie = Box::new(Cookie {
        size: reader.size(),
        reader: Mutex::new(reader),
        cancelled: AtomicBool::new(false),
    });
    unsafe {
        info.cast::<StreamInfo>().write(StreamInfo {
            cookie: Box::into_raw(cookie).cast(),
            read_fn: read,
            seek_fn: seek,
            size_fn: size,
            close_fn: close,
            cancel_fn: cancel,
        });
    }
    0
}

unsafe extern "C" fn read(cookie: *mut c_void, buffer: *mut c_char, count: u64) -> i64 {
    // SAFETY: libmpv passes the cookie from open until close. The cancellation
    // callback can run concurrently, but only touches the atomic flag.
    let cookie = unsafe { &*cookie.cast::<Cookie>() };
    if buffer.is_null() || cookie.cancelled.load(Ordering::Acquire) {
        return -1;
    }
    let Ok(mut reader) = cookie.reader.lock() else {
        return -1;
    };
    let Ok(data) = reader.read_chunk(count.min(isize::MAX as u64) as usize) else {
        let held = reader.held();
        // Nothing of the stream is locked while the player is waited for.
        drop(reader);
        if let Some(held) = held {
            held.wait(|| cookie.cancelled.load(Ordering::Acquire));
        }
        return -1;
    };
    if cookie.cancelled.load(Ordering::Acquire) {
        return -1;
    }
    // SAFETY: libmpv supplies count writable bytes in a separate buffer.
    // The slice stays valid while the mutex is held.
    unsafe { ptr::copy_nonoverlapping(data.as_ptr(), buffer.cast::<u8>(), data.len()) };
    data.len() as i64
}

unsafe extern "C" fn seek(cookie: *mut c_void, offset: i64) -> i64 {
    // SAFETY: same lifetime as read.
    let cookie = unsafe { &*cookie.cast::<Cookie>() };
    if !cookie.cancelled.load(Ordering::Acquire)
        && cookie.reader.lock().is_ok_and(|mut r| r.seek_to(offset))
    {
        offset
    } else {
        GENERIC_ERROR
    }
}

unsafe extern "C" fn size(cookie: *mut c_void) -> i64 {
    // SAFETY: same lifetime as read. Size is immutable after the probe.
    unsafe { (*cookie.cast::<Cookie>()).size }
}

unsafe extern "C" fn cancel(cookie: *mut c_void) {
    // SAFETY: same lifetime as read. Do not block on an in-flight HTTP request.
    unsafe { &*cookie.cast::<Cookie>() }
        .cancelled
        .store(true, Ordering::Release);
}

unsafe extern "C" fn close(cookie: *mut c_void) {
    // SAFETY: libmpv calls close exactly once, after the other callbacks finish.
    drop(unsafe { Box::from_raw(cookie.cast::<Cookie>()) });
}
