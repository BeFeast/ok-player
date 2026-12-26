use std::ffi::{CStr, c_char};
use std::ptr;

use okp_mpv::{
    MARKER_THUMB_HEIGHT, MARKER_THUMB_WIDTH, POSTER_HEIGHT, POSTER_WIDTH, PosterSample,
    decode_frame_at, decode_history_poster, history_poster_key, sample_history_poster,
};

const POSTER_KEY_BUFFER_LEN: usize = 17;
/// `continue-watching-posters/url-<64 hex>.jpg` and its terminating NUL.
const URL_POSTER_PATH_BUFFER_LEN: usize = 99;

/// Whether the page identifies one public YouTube video. An exact History
/// cache path can exist even for arbitrary URLs and is not proof of this.
///
/// # Safety
/// `url` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_is_youtube_video_page(url: *const c_char) -> bool {
    !url.is_null()
        && unsafe { CStr::from_ptr(url) }
            .to_str()
            .ok()
            .and_then(|page| okp_core::youtube_access::YoutubeVideo::from_page(page, None, None))
            .is_some()
}

/// Whether a video label can be shown beside a poster, including when
/// the decoder or queue supplied a locator instead of the title.
///
/// # Safety
/// `title` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_is_public_video_title(title: *const c_char) -> bool {
    !title.is_null()
        && unsafe { CStr::from_ptr(title) }
            .to_str()
            .is_ok_and(okp_core::youtube_access::is_video_title)
}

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
    unsafe { okp_history_url_poster_path_at(url, 0, output, output_len) }
}

/// Enumerate relative poster paths for offline lookup. Index 0 is the shared
/// path, followed by older exact-URL paths for the same YouTube video. Stop
/// at the first readable image or when this returns false. No disk or network I/O.
///
/// # Safety
/// `url` must be a valid NUL-terminated C string and `output` must point to
/// `output_len` writable bytes. The required size is 99 bytes including NUL.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_history_url_poster_path_at(
    url: *const c_char,
    index: u32,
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
    let Some(path) = okp_core::url_poster::url_poster_relative_path_at(url, index) else {
        return false;
    };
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

/// [`okp_history_poster_decode`] that tells why there is no picture: 1 for a written
/// picture, 0 for a video without a usable frame, and 2 when it could not be read now,
/// which another time may do.
///
/// # Safety
/// As for [`okp_history_poster_decode`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_history_poster_sample(
    path: *const c_char,
    duration: f64,
    output: *mut u8,
    output_len: usize,
) -> u32 {
    if path.is_null() || output.is_null() || output_len != POSTER_WIDTH * POSTER_HEIGHT * 4 {
        return 0;
    }
    let Ok(path) = (unsafe { CStr::from_ptr(path) }).to_str() else {
        return 0;
    };
    match sample_history_poster(path, duration) {
        PosterSample::Picture(frame) if frame.len() == output_len => {
            unsafe { ptr::copy_nonoverlapping(frame.as_ptr(), output, frame.len()) };
            1
        }
        PosterSample::Picture(_) | PosterSample::Nothing => 0,
        PosterSample::Unanswered => 2,
    }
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
    fn a_sample_tells_a_picture_from_none_and_from_a_file_that_is_gone() {
        let root = okp_test_fixtures::unique_temp_dir("okp-ffi-sample");
        let sample = |name: &str, bytes: Option<&[u8]>| {
            let path = root.path().join(name);
            if let Some(bytes) = bytes {
                std::fs::write(&path, bytes).unwrap();
            }
            let path = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
            let mut frame = vec![0; POSTER_WIDTH * POSTER_HEIGHT * 4];
            let result = unsafe {
                okp_history_poster_sample(path.as_ptr(), 4.0, frame.as_mut_ptr(), frame.len())
            };
            assert_eq!(result == 1, frame.iter().any(|byte| *byte != 0), "{name}");
            result
        };
        let mut lit = b"YUV4MPEG2 W32 H18 F10:1 Ip A1:1 C420jpeg\n".to_vec();
        for _ in 0..40 {
            lit.extend(b"FRAME\n");
            lit.extend([192; 32 * 18]);
            lit.extend([128; 32 * 18 / 2]);
        }
        assert_eq!(sample("lit.y4m", Some(&lit)), 1);
        assert_eq!(sample("broken.mkv", Some(&[7; 9000])), 0);
        assert_eq!(sample("gone.mkv", None), 2);
    }

    #[test]
    fn video_page_and_title_use_the_public_video_contract() {
        assert!(unsafe {
            okp_is_youtube_video_page(c"https://youtu.be/fixture0001?si=x".as_ptr())
        });
        for url in [
            c"https://other.youtube.com/watch?v=fixture0001",
            c"https://youtube.com/watch?v=fixture0001&v=fixture0002",
            c"https://example.org/fixture0001",
            c"https://user@youtube.com/watch?v=fixture0001",
            c"okpjellyfin://private/fixture0001",
        ] {
            assert!(!unsafe { okp_is_youtube_video_page(url.as_ptr()) });
            assert!(!unsafe { okp_is_public_video_title(url.as_ptr()) });
        }
        assert!(unsafe { okp_is_public_video_title(c"Winter tide".as_ptr()) });
        assert!(!unsafe { okp_is_public_video_title(c"fixture0001?si=private".as_ptr()) });
        for invalid in [ptr::null(), c"\xff".as_ptr()] {
            assert!(!unsafe { okp_is_youtube_video_page(invalid) });
            assert!(!unsafe { okp_is_public_video_title(invalid) });
        }
    }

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
    fn url_poster_candidates_start_with_the_shared_key_then_the_exact_legacy_key() {
        let shared = c"https://youtu.be/fixture0001?si=old#fragment";
        let watch = c"https://www.youtube.com/watch?v=fixture0001";
        let mut bytes = [1 as c_char; URL_POSTER_PATH_BUFFER_LEN];
        assert!(unsafe {
            okp_history_url_poster_path(watch.as_ptr(), bytes.as_mut_ptr(), bytes.len())
        });
        let canonical = bytes;
        let mut paths = std::collections::HashSet::new();
        for index in 0..=12 {
            if !unsafe {
                okp_history_url_poster_path_at(
                    shared.as_ptr(),
                    index,
                    bytes.as_mut_ptr(),
                    bytes.len(),
                )
            } {
                assert!(index >= 2);
                break;
            }
            assert!(paths.insert(bytes), "duplicate lookup");
            assert_eq!(bytes[bytes.len() - 1], 0);
            if index == 0 {
                assert_eq!(bytes, canonical);
            } else if index == 1 {
                assert_eq!(
                    unsafe { CStr::from_ptr(bytes.as_ptr()) }.to_str().unwrap(),
                    "continue-watching-posters/url-aaf7cc7848cf77dcb13b82c1d91eaf54d9744d706d6d253774cef84dbdbd08dc.jpg"
                );
            }
        }
        assert!(paths.len() <= 12);
        for (url, index) in [
            (shared, u32::MAX),
            (c"https://other.youtube.com/watch?v=fixture0001", 1),
            (c"https://example.com/a", 1),
        ] {
            let before = bytes;
            assert!(!unsafe {
                okp_history_url_poster_path_at(url.as_ptr(), index, bytes.as_mut_ptr(), bytes.len())
            });
            assert_eq!(bytes, before);
        }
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
