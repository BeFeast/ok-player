use okp_core::library_navigation::library_navigation;
use std::ffi::{CStr, CString, c_char};
use std::ptr;

/// Filter a profile's libraries and optionally toggle a favorite by ID.
/// Input contains libraries (id, title), favorites, query and optional toggle.
/// Returns JSON with favorites, pinned and others, or null for invalid input.
/// Release a non-null response with `okp_string_free`.
///
/// # Safety
/// `json` must be null or point to a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_library_navigation(json: *const c_char) -> *mut c_char {
    if json.is_null() {
        return ptr::null_mut();
    }
    let bytes = unsafe { CStr::from_ptr(json) }.to_bytes();
    let Ok(request) = serde_json::from_slice(bytes) else {
        return ptr::null_mut();
    };
    library_navigation(&request)
        .and_then(|result| serde_json::to_vec(&result).ok())
        .and_then(|bytes| CString::new(bytes).ok())
        .map_or(ptr::null_mut(), CString::into_raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn navigate(input: &CStr) -> Value {
        unsafe {
            let reply = crate::okp_library_navigation(input.as_ptr());
            assert!(!reply.is_null());
            let actual = serde_json::from_slice(CStr::from_ptr(reply).to_bytes()).unwrap();
            crate::okp_string_free(reply);
            actual
        }
    }

    #[test]
    fn library_navigation_returns_owned_filtered_json() {
        let input = cr#"{
            "libraries":[{"id":"a","title":"Jazz"},{"id":"b","title":"Live music"}],
            "favorites":["a","gone"],"query":"MUSIC","toggle":"b"
        }"#;
        assert_eq!(
            navigate(input),
            json!({"favorites":["a","b"],"pinned":["b"],"others":[]})
        );
        let no_toggle = cr#"{"libraries":[{"id":"a","title":"Jazz"}],"favorites":[],"query":""}"#;
        assert_eq!(
            navigate(no_toggle),
            json!({"favorites":[],"pinned":[],"others":["a"]})
        );
    }

    #[test]
    fn library_navigation_rejects_invalid_input() {
        for input in [
            ptr::null(),
            c"\xff".as_ptr(),
            c"{".as_ptr(),
            c"{}".as_ptr(),
            cr#"{"libraries":[{"id":" ","title":"Music"}],"favorites":[],"query":""}"#.as_ptr(),
            cr#"{"libraries":[],"favorites":[],"query":"","toggle":1}"#.as_ptr(),
        ] {
            assert!(unsafe { okp_library_navigation(input) }.is_null());
        }
    }
}
