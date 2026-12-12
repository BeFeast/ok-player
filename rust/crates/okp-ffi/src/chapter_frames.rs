//! Chapter JPEGs for shells that already own a libmpv instance.
use std::ffi::{CStr, c_char};

use okp_core::youtube_storyboard::Storyboard;

/// Synchronously emit one memory-only JPEG per available chapter of the active
/// YouTube page. Run on a worker. The caller supplies its own ytdl_hook result,
/// so this never starts a resolver, a decoder, or a second playback session.
///
/// # Safety
/// Both strings must be NUL-terminated UTF-8 and valid for the entire call.
/// Callbacks run on this thread and must not unwind. Return zero from
/// `active` when the panel is closed, the source changes, or privacy is on.
/// The bytes are borrowed only until `publish` returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_chapter_frames_read(
    page: *const c_char,
    metadata: *const c_char,
    active: Option<extern "C" fn() -> u8>,
    publish: Option<extern "C" fn(f64, *const u8, usize)>,
) {
    let (Some(active), Some(publish)) = (active, publish) else {
        return;
    };
    if page.is_null() || metadata.is_null() || active() == 0 {
        return;
    }
    let (Ok(page), Ok(metadata)) = (unsafe {
        (
            CStr::from_ptr(page).to_str(),
            CStr::from_ptr(metadata).to_str(),
        )
    }) else {
        return;
    };
    if let Some(board) = Storyboard::from_mpv_hook(page, metadata) {
        board.fetch_jpegs(
            || active() != 0,
            |images| {
                for (time, bytes) in images {
                    if active() == 0 {
                        break;
                    }
                    publish(time, bytes.as_ptr(), bytes.len());
                }
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn an_inactive_panel_never_starts_a_fetch_or_publishes_an_image() {
        static CHECKS: AtomicUsize = AtomicUsize::new(0);
        static PUBLISHED: AtomicUsize = AtomicUsize::new(0);
        extern "C" fn inactive() -> u8 {
            CHECKS.fetch_add(1, Ordering::Relaxed);
            0
        }
        extern "C" fn publish(_: f64, _: *const u8, _: usize) {
            PUBLISHED.fetch_add(1, Ordering::Relaxed);
        }
        let metadata = cr#"{"id":"0123456789a","duration":4,"chapters":[{"start_time":0}],
            "formats":[{"format_id":"sb0","protocol":"mhtml","width":16,"height":8,
            "rows":1,"columns":2,"fps":0.5,
            "fragments":[{"url":"https://i.ytimg.com/sb/0123456789a/L0/M0.jpg"}]}]}"#;
        unsafe {
            okp_chapter_frames_read(
                c"https://youtu.be/0123456789a".as_ptr(),
                metadata.as_ptr(),
                Some(inactive),
                Some(publish),
            );
        }
        assert_eq!(CHECKS.load(Ordering::Relaxed), 1);
        assert_eq!(PUBLISHED.load(Ordering::Relaxed), 0);
    }
}
