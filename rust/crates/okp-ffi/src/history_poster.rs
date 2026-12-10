use std::ffi::{CStr, c_char};
use std::ptr;

use okp_mpv::{
    MARKER_THUMB_HEIGHT, MARKER_THUMB_WIDTH, POSTER_HEIGHT, POSTER_WIDTH, decode_frame_at,
    decode_history_poster, history_poster_key,
};

const POSTER_KEY_BUFFER_LEN: usize = 17;
/// `continue-watching-posters/url-<64 hex>.jpg` and its terminating NUL.
const URL_POSTER_PATH_BUFFER_LEN: usize = 99;

/// Write the local video's current 16-digit ASCII fingerprint, including a terminating NUL.
/// Returns false when the source is ineligible, unavailable, or the buffer is not 17 bytes.
///
/// # Safety
/// `path` must be a valid NUL-terminated C string and `output` must point to
/// `output_len` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_history_poster_key(
    path: *const c_char,
    output: *mut c_char,
    output_len: usize,
) -> bool {
    if path.is_null() || output.is_null() || output_len != POSTER_KEY_BUFFER_LEN {
        return false;
    }
    let Some(key) = (unsafe { CStr::from_ptr(path) })
        .to_str()
        .ok()
        .and_then(history_poster_key)
    else {
        return false;
    };
    if key.len() != output_len - 1 {
        return false;
    }
    unsafe {
        ptr::copy_nonoverlapping(key.as_ptr().cast(), output, key.len());
        *output.add(key.len()) = 0;
    }
    true
}

/// Write where the poster of the online History entry `url` is cached, relative to the
/// application cache directory, including a terminating NUL: the page thumbnail the session
/// stored after resolving it, or a frame captured while it played. Lookup only: nothing is
/// fetched. Returns false for an empty or non-UTF-8 URL or a buffer that is not 99 bytes.
///
/// # Safety
/// `url` must be a valid NUL-terminated C string and `output` must point to
/// `output_len` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_history_url_poster_path(
    url: *const c_char,
    output: *mut c_char,
    output_len: usize,
) -> bool {
    if url.is_null() || output.is_null() || output_len != URL_POSTER_PATH_BUFFER_LEN {
        return false;
    }
    let Some(url) = (unsafe { CStr::from_ptr(url) })
        .to_str()
        .ok()
        .filter(|url| !url.is_empty())
    else {
        return false;
    };
    let path = okp_core::url_poster::url_poster_relative_path(url);
    if path.len() != output_len - 1 {
        return false;
    }
    unsafe {
        ptr::copy_nonoverlapping(path.as_ptr().cast(), output, path.len());
        *output.add(path.len()) = 0;
    }
    true
}

/// Sample the local video off the UI thread. On success, write one 384×216 BGRx image
/// on little-endian targets. The FFI never keeps the caller's buffer.
///
/// # Safety
/// `path` must be a valid NUL-terminated C string and `output` must point to
/// `output_len` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_history_poster_decode(
    path: *const c_char,
    duration: f64,
    output: *mut u8,
    output_len: usize,
) -> bool {
    if path.is_null() || output.is_null() || output_len != POSTER_WIDTH * POSTER_HEIGHT * 4 {
        return false;
    }
    let Some(frame) = (unsafe { CStr::from_ptr(path) })
        .to_str()
        .ok()
        .and_then(|path| decode_history_poster(path, duration))
    else {
        return false;
    };
    if frame.len() != output_len {
        return false;
    }
    unsafe { ptr::copy_nonoverlapping(frame.as_ptr(), output, frame.len()) };
    true
}

/// Sample one 160×90 BGRx frame at `time` seconds off the UI thread, for bookmark
/// and chapter thumbnails. The FFI never keeps the caller's buffer.
///
/// # Safety
/// `path` must be a valid NUL-terminated C string and `output` must point to
/// `output_len` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_media_frame_decode(
    path: *const c_char,
    time: f64,
    output: *mut u8,
    output_len: usize,
) -> bool {
    if path.is_null()
        || output.is_null()
        || !time.is_finite()
        || time < 0.0
        || output_len != MARKER_THUMB_WIDTH * MARKER_THUMB_HEIGHT * 4
    {
        return false;
    }
    let Some(frame) = (unsafe { CStr::from_ptr(path) })
        .to_str()
        .ok()
        .and_then(|path| decode_frame_at(path, time))
    else {
        return false;
    };
    if frame.len() != output_len {
        return false;
    }
    unsafe { ptr::copy_nonoverlapping(frame.as_ptr(), output, frame.len()) };
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poster_key_leaves_a_short_output_buffer_untouched() {
        let path = std::env::current_exe().expect("test binary path");
        let path = std::ffi::CString::new(path.to_str().expect("UTF-8 test binary path")).unwrap();
        let mut bytes = [1 as c_char; POSTER_KEY_BUFFER_LEN];
        let short_len = bytes.len() - 1;
        assert!(!unsafe { okp_history_poster_key(path.as_ptr(), bytes.as_mut_ptr(), short_len) });
        assert_eq!(bytes, [1 as c_char; POSTER_KEY_BUFFER_LEN]);
    }

    #[test]
    fn url_poster_path_is_the_shared_cache_entry_of_the_url() {
        let url = std::ffi::CString::new("https://youtu.be/abc123").unwrap();
        let mut bytes = [1 as c_char; URL_POSTER_PATH_BUFFER_LEN];
        assert!(unsafe {
            okp_history_url_poster_path(url.as_ptr(), bytes.as_mut_ptr(), bytes.len())
        });
        let written = unsafe { CStr::from_ptr(bytes.as_ptr()) }.to_str().unwrap();
        assert_eq!(
            written,
            okp_core::url_poster::url_poster_relative_path("https://youtu.be/abc123")
        );

        let mut short = [1 as c_char; URL_POSTER_PATH_BUFFER_LEN - 1];
        assert!(!unsafe {
            okp_history_url_poster_path(url.as_ptr(), short.as_mut_ptr(), short.len())
        });
        assert_eq!(short, [1 as c_char; URL_POSTER_PATH_BUFFER_LEN - 1]);
        let empty = std::ffi::CString::new("").unwrap();
        assert!(!unsafe {
            okp_history_url_poster_path(empty.as_ptr(), bytes.as_mut_ptr(), bytes.len())
        });
    }

    #[test]
    fn media_frame_decode_rejects_short_buffer_and_invalid_time() {
        let path = std::env::current_exe().expect("test binary path");
        let path = std::ffi::CString::new(path.to_str().expect("UTF-8 test binary path")).unwrap();
        let mut short = [7u8; 16];
        assert!(!unsafe { okp_media_frame_decode(path.as_ptr(), 1.0, short.as_mut_ptr(), 16) });
        assert_eq!(short, [7u8; 16]);
        let mut full = vec![9u8; MARKER_THUMB_WIDTH * MARKER_THUMB_HEIGHT * 4];
        assert!(!unsafe {
            okp_media_frame_decode(path.as_ptr(), -1.0, full.as_mut_ptr(), full.len())
        });
        assert!(!unsafe {
            okp_media_frame_decode(path.as_ptr(), f64::NAN, full.as_mut_ptr(), full.len())
        });
        assert!(full.iter().all(|&b| b == 9));
    }
}
