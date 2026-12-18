use okp_core::visual_search::{Search, frame_times};
use std::ffi::{CStr, CString, c_char};
use std::ptr;

fn json(values: serde_json::Value) -> *mut c_char {
    CString::new(values.to_string()).map_or(ptr::null_mut(), CString::into_raw)
}

/// Sample playback times in seconds. Free the JSON array with okp_string_free.
#[unsafe(no_mangle)]
pub extern "C" fn okp_picture_times(through: f64, recent: bool) -> *mut c_char {
    json(serde_json::json!(frame_times(through, recent)))
}

/// Indices of the matching observations. Free a non-null result with okp_string_free.
///
/// # Safety
/// The input must be null or a valid NUL-terminated JSON string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_picture_results(input: *const c_char) -> *mut c_char {
    if input.is_null() {
        return ptr::null_mut();
    }
    let bytes = unsafe { CStr::from_ptr(input) }.to_bytes();
    if bytes.len() > 2 * 1024 * 1024 {
        return ptr::null_mut();
    }
    let Ok(search) = serde_json::from_slice::<Search>(bytes) else {
        return ptr::null_mut();
    };
    json(serde_json::json!(search.results()))
}
