//! Bounded-range YouTube VOD stream callbacks through libmpv `stream_cb.h`.
//! Callbacks run on mpv threads and must not re-enter libmpv.

use super::{MpvError, check};
use crate::ffi::mpv_handle;
use okp_core::youtube_stream::{CancelHandle, YoutubeStream};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

const LOADING_FAILED: c_int = -13;
const UNSUPPORTED: i64 = -18;
const GENERIC_ERROR: i64 = -20;

// mpv_stream_cb_info, including cancel_fn from client API 1.106.
#[repr(C)]
pub(super) struct StreamInfo {
    pub cookie: *mut c_void,
    pub read_fn: unsafe extern "C" fn(*mut c_void, *mut c_char, u64) -> i64,
    pub seek_fn: unsafe extern "C" fn(*mut c_void, i64) -> i64,
    pub size_fn: unsafe extern "C" fn(*mut c_void) -> i64,
    pub close_fn: unsafe extern "C" fn(*mut c_void),
    pub cancel_fn: unsafe extern "C" fn(*mut c_void),
}

#[cfg_attr(windows, link(name = "libmpv-2", kind = "raw-dylib"))]
unsafe extern "C" {
    // Identical #[repr(C)] StreamInfo layout to sibling stream_cb protocol registration.
    #[allow(clashing_extern_declarations)]
    pub(super) fn mpv_stream_cb_add_ro(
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
        mpv_stream_cb_add_ro(handle.as_ptr(), c"okpyt".as_ptr(), ptr::null_mut(), open)
    })
}

struct Cookie {
    reader: Mutex<Reader>,
    size: Arc<AtomicI64>,
    cancel: CancelHandle,
}

struct Reader {
    stream: YoutubeStream,
    scratch: Vec<u8>,
}

unsafe extern "C" fn open(_: *mut c_void, uri: *mut c_char, info: *mut StreamInfo) -> c_int {
    if uri.is_null() || info.is_null() {
        return LOADING_FAILED;
    }
    // SAFETY: libmpv supplies the C string and writable info for this call.
    let Some(stream) = unsafe { CStr::from_ptr(uri) }
        .to_str()
        .ok()
        .and_then(YoutubeStream::open)
    else {
        return LOADING_FAILED;
    };
    let size = stream.atomic_size_handle();
    let cancel = stream.cancel_handle();
    let cookie = Box::new(Cookie {
        reader: Mutex::new(Reader {
            stream,
            scratch: Vec::new(),
        }),
        size,
        cancel,
    });
    unsafe {
        info.write(StreamInfo {
            cookie: Box::into_raw(cookie).cast(),
            read_fn: read,
            seek_fn: seek,
            size_fn: size_cb,
            close_fn: close,
            cancel_fn: cancel_cb,
        });
    }
    0
}

unsafe extern "C" fn read(cookie: *mut c_void, buffer: *mut c_char, count: u64) -> i64 {
    // SAFETY: libmpv passes the cookie from open until close. cancel_cb only
    // toggles an atomic flag and signals a condvar without locking `stream`.
    let cookie = unsafe { &*cookie.cast::<Cookie>() };
    if buffer.is_null() || cookie.cancel.is_cancelled() {
        return -1;
    }
    let Ok(mut reader) = cookie.reader.lock() else {
        return -1;
    };
    // mpv provides writable, potentially uninitialized memory. Read into a
    // reusable initialized slice before publishing bytes to the caller.
    let max_len = count.min(256 * 1024) as usize;
    let Reader { stream, scratch } = &mut *reader;
    if scratch.len() < max_len {
        scratch.resize(max_len, 0);
    }
    let Ok(n) = stream.read_into(&mut scratch[..max_len]) else {
        return -1;
    };
    if n > max_len || cookie.cancel.is_cancelled() {
        return -1;
    }
    // SAFETY: the caller's buffer is separate and holds at least count bytes.
    unsafe { ptr::copy_nonoverlapping(scratch.as_ptr(), buffer.cast::<u8>(), n) };
    n as i64
}

unsafe extern "C" fn seek(cookie: *mut c_void, offset: i64) -> i64 {
    // SAFETY: same lifetime as read.
    let cookie = unsafe { &*cookie.cast::<Cookie>() };
    if offset < 0 || cookie.cancel.is_cancelled() {
        return GENERIC_ERROR;
    }
    if cookie
        .reader
        .lock()
        .is_ok_and(|mut reader| reader.stream.seek_to(offset as u64))
    {
        offset
    } else {
        GENERIC_ERROR
    }
}

unsafe extern "C" fn size_cb(cookie: *mut c_void) -> i64 {
    // SAFETY: same lifetime as read; lock-free read of atomic size.
    let raw = unsafe { &*cookie.cast::<Cookie>() }
        .size
        .load(Ordering::Acquire);
    if raw >= 0 { raw } else { UNSUPPORTED }
}

unsafe extern "C" fn cancel_cb(cookie: *mut c_void) {
    // SAFETY: same lifetime as read; never blocks on stream mutex or network I/O.
    unsafe { &*cookie.cast::<Cookie>() }.cancel.cancel();
}

unsafe extern "C" fn close(cookie: *mut c_void) {
    // SAFETY: libmpv calls close exactly once, after the other callbacks finish.
    let boxed = unsafe { Box::from_raw(cookie.cast::<Cookie>()) };
    boxed.cancel.cancel();
    drop(boxed);
}
