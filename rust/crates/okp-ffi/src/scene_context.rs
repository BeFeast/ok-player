//! Read only a selected local subtitle file. The caller takes a snapshot on
//! the session thread, then does this blocking work away from playback.

use okp_core::scene_context::scene_excerpt;
use okp_core::subtitle_search::{SubtitleCueIndex, is_supported_subtitle_path};
use std::ffi::{CStr, CString, c_char};
use std::fs;
use std::io::Read;
use std::path::Path;
use std::ptr;

const MAX_BYTES: u64 = 8 * 1024 * 1024;

/// Search subtitles through an explicit playhead, or extract a recap when
/// `query` is null. All times are seconds on the media timeline. Positive
/// delay shows captions later. `since` bounds the earliest allowed time.
/// Returns owned UTF-8 JSON or null on invalid input or unreadable subtitles.
/// Release a non-null result with `okp_string_free`. Never log the payload.
///
/// # Safety
/// The arguments `path` and `query` must each be null or a valid NUL-terminated
/// C string for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_scene_context(
    path: *const c_char,
    position: f64,
    delay: f64,
    since: f64,
    query: *const c_char,
) -> *mut c_char {
    if path.is_null() {
        return ptr::null_mut();
    }
    let Ok(path) = unsafe { CStr::from_ptr(path) }.to_str() else {
        return ptr::null_mut();
    };
    let query = if query.is_null() {
        None
    } else {
        let Ok(query) = unsafe { CStr::from_ptr(query) }.to_str() else {
            return ptr::null_mut();
        };
        if query.trim().is_empty() || query.len() > 2048 {
            return ptr::null_mut();
        }
        Some(query)
    };
    read_excerpt(Path::new(path), position, delay, since, query)
        .map_or(ptr::null_mut(), CString::into_raw)
}

fn read_excerpt(
    path: &Path,
    position: f64,
    delay: f64,
    since: f64,
    query: Option<&str>,
) -> Option<CString> {
    if !path.is_absolute() || !is_supported_subtitle_path(path) {
        return None;
    }
    let metadata = fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_BYTES {
        return None;
    }
    let mut text = String::new();
    fs::File::open(path)
        .ok()?
        .take(MAX_BYTES + 1)
        .read_to_string(&mut text)
        .ok()?;
    if text.len() as u64 > MAX_BYTES {
        return None;
    }
    let lyrics = path.extension()?.eq_ignore_ascii_case("lrc");
    // Repeated LRC stamps expand to copies of the text. Also cap malformed
    // single-line blocks before passing untrusted input to the parsers.
    let mut expanded = 0_u64;
    for line in text.split(['\r', '\n']) {
        if line.len() > 16 * 1024 {
            return None;
        }
        if lyrics {
            expanded += line.len() as u64 * line.matches('[').count().max(1) as u64;
            if expanded > 4 * MAX_BYTES {
                return None;
            }
        }
    }
    let index = SubtitleCueIndex::from_path_text(path, Some(text.trim_start_matches('\u{feff}')))?;
    if index.is_empty() {
        return None;
    }
    let report = scene_excerpt(&index, lyrics, position, delay, since, query)?;
    CString::new(serde_json::to_vec(&report).ok()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c_abi_excludes_a_partial_quote_and_returns_an_owned_delayed_match() {
        // Reuse the integration suite's synthetic 0–30 s position marker.
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../tests/OkPlayer.IntegrationTests/fixtures/subtest.srt");
        let file = CString::new(path.to_str().unwrap()).unwrap();
        let read = |position, query| unsafe {
            let reply = okp_scene_context(file.as_ptr(), position, 0.5, 0.0, query);
            assert!(!reply.is_null());
            let result =
                serde_json::from_slice::<serde_json::Value>(CStr::from_ptr(reply).to_bytes());
            crate::okp_string_free(reply);
            result.unwrap()
        };
        assert_eq!(read(30.499, ptr::null())["lines"], serde_json::json!([]));
        let exact = read(30.5, c"position test".as_ptr());
        assert_eq!(exact["lines"][0]["start_seconds"], 0.5);
        assert_eq!(exact["lines"][0]["end_seconds"], 30.5);
        assert_eq!(exact["picks"][0]["kind"], "phrase");
        assert_eq!(read(30.5, ptr::null())["picks"][0]["kind"], "quote");
    }

    #[test]
    fn only_absolute_local_subtitle_paths_are_accepted() {
        unsafe {
            for path in [
                ptr::null(),
                c"relative.srt".as_ptr(),
                c"https://example.invalid/file.srt".as_ptr(),
                c"/movie.mkv".as_ptr(),
                c"\xff".as_ptr(),
            ] {
                assert!(okp_scene_context(path, 20.0, 0.0, 0.0, ptr::null()).is_null());
            }
        }
    }
}
