//! The film a headless decoder reads from a network volume, through libmpv `stream_cb.h`.
//! It stops at a number of bytes and at a moment, whatever the file asks for.
//! Callbacks run on mpv threads and must not re-enter libmpv.

use super::super::youtube::{StreamInfo, mpv_stream_cb_add_ro};
use super::Mpv;
use std::ffi::{c_char, c_int, c_void};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

/// What the decoder opens: always the one file it was made for.
pub(super) const LOCATION: &str = "okpfrugal://film";
const GENERIC_ERROR: i64 = -20;

struct Film {
    file: Mutex<File>,
    size: i64,
    most: u64,
    deadline: Instant,
    bytes: AtomicU64,
    refused: AtomicBool,
}

/// Outlives the decoder it serves.
pub(super) struct Frugal(Box<Film>);

impl Frugal {
    pub(super) fn new(file: File, most: u64, deadline: Instant) -> Option<Self> {
        let size = i64::try_from(file.metadata().ok()?.len()).ok()?;
        Some(Self(Box::new(Film {
            file: Mutex::new(file),
            size,
            most,
            deadline,
            bytes: AtomicU64::new(0),
            refused: AtomicBool::new(false),
        })))
    }

    /// Let `decoder` open [`LOCATION`]. The caller drops it before `self`.
    pub(super) fn serve(&self, decoder: &Mpv) -> Option<()> {
        // SAFETY: the decoder is initialized, and the film stays in its box until the
        // decoder is destroyed, after which no callback runs.
        let added = unsafe {
            mpv_stream_cb_add_ro(
                decoder.handle.as_ptr(),
                c"okpfrugal".as_ptr(),
                (&raw const *self.0).cast_mut().cast(),
                open,
            )
        };
        (added >= 0).then_some(())
    }

    /// Whether a read failed, came too late or went over the limit.
    pub(super) fn has_refused(&self) -> bool {
        self.0.refused.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn bytes(&self) -> u64 {
        self.0.bytes.load(Ordering::Acquire)
    }
}

/// One of the decoder's looks at the film.
struct Cookie {
    film: *const Film,
    place: Mutex<u64>,
    cancelled: AtomicBool,
}

unsafe extern "C" fn open(film: *mut c_void, _: *mut c_char, info: *mut StreamInfo) -> c_int {
    let cookie = Box::new(Cookie {
        film: film.cast_const().cast(),
        place: Mutex::new(0),
        cancelled: AtomicBool::new(false),
    });
    // SAFETY: libmpv supplies writable info for this call.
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
    // SAFETY: libmpv passes the cookie from open until close, and the film outlives both.
    let cookie = unsafe { &*cookie.cast::<Cookie>() };
    let film = unsafe { &*cookie.film };
    if cookie.cancelled.load(Ordering::Acquire) {
        return -1;
    }
    let (Ok(mut file), Ok(mut place)) = (film.file.lock(), cookie.place.lock()) else {
        return -1;
    };
    if *place >= film.size as u64 {
        return 0;
    }
    let left = film.most - film.bytes.load(Ordering::Acquire);
    let mut data = vec![0; count.min(left).min(128 * 1024) as usize];
    let done = (left > 0 && Instant::now() < film.deadline)
        .then(|| {
            file.seek(SeekFrom::Start(*place)).ok()?;
            loop {
                match file.read(&mut data) {
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    done => return done.ok(),
                }
            }
        })
        .flatten();
    let Some(done) = done else {
        film.refused.store(true, Ordering::Release);
        return -1;
    };
    film.bytes.fetch_add(done as u64, Ordering::AcqRel);
    *place += done as u64;
    // SAFETY: libmpv supplies `count` writable bytes in a separate buffer.
    unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), buffer.cast::<u8>(), done) };
    done as i64
}

unsafe extern "C" fn seek(cookie: *mut c_void, offset: i64) -> i64 {
    // SAFETY: same lifetime as read.
    let cookie = unsafe { &*cookie.cast::<Cookie>() };
    match (u64::try_from(offset), cookie.place.lock()) {
        (Ok(offset), Ok(mut place)) => {
            *place = offset;
            offset as i64
        }
        _ => GENERIC_ERROR,
    }
}

unsafe extern "C" fn size(cookie: *mut c_void) -> i64 {
    // SAFETY: same lifetime as read.
    unsafe { (*(*cookie.cast::<Cookie>()).film).size }
}

unsafe extern "C" fn cancel(cookie: *mut c_void) {
    // SAFETY: same lifetime as read. A read at work is not waited for.
    let cookie = unsafe { &*cookie.cast::<Cookie>() };
    cookie.cancelled.store(true, Ordering::Release);
}

unsafe extern "C" fn close(cookie: *mut c_void) {
    // SAFETY: libmpv calls close exactly once, after the other callbacks finish.
    drop(unsafe { Box::from_raw(cookie.cast::<Cookie>()) });
}
