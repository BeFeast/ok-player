//! Read an opaque, single-open Jellyfin stream through libmpv stream_cb.h.
//! The callbacks run on mpv threads. They must not call back into libmpv.

use super::{MpvError, check};
use crate::ffi::mpv_handle;
use okp_core::jellyfin::DirectStream;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::{self, NonNull};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

const LOADING_FAILED: c_int = -13;
const GENERIC_ERROR: i64 = -20;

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

#[cfg_attr(windows, link(name = "libmpv-2", kind = "raw-dylib"))]
unsafe extern "C" {
    fn mpv_stream_cb_add_ro(
        ctx: *mut mpv_handle,
        protocol: *const c_char,
        user_data: *mut c_void,
        open_fn: unsafe extern "C" fn(*mut c_void, *mut c_char, *mut StreamInfo) -> c_int,
    ) -> c_int;
}

pub(super) fn register(handle: NonNull<mpv_handle>) -> Result<(), MpvError> {
    // SAFETY: the initialized instance owns the callbacks until termination.
    // They are static functions and need no application pointer.
    check(unsafe {
        mpv_stream_cb_add_ro(
            handle.as_ptr(),
            c"okpjellyfin".as_ptr(),
            ptr::null_mut(),
            open,
        )
    })
}

struct Cookie {
    reader: Mutex<DirectStream>,
    size: i64,
    cancelled: AtomicBool,
}

unsafe extern "C" fn open(_: *mut c_void, uri: *mut c_char, info: *mut StreamInfo) -> c_int {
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
        info.write(StreamInfo {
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
