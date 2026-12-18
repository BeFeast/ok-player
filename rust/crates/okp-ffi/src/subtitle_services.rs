//! The preview belongs to one subtitle window. Serialize all calls on its worker queue.
use okp_core::subtitle_services::SubtitleServices;
use std::ffi::{CStr, CString, c_char};
use std::ptr;

pub struct OkpSubtitleServices(SubtitleServices);

#[unsafe(no_mangle)]
pub extern "C" fn okp_subtitle_services_new() -> *mut OkpSubtitleServices {
    Box::into_raw(Box::new(OkpSubtitleServices(SubtitleServices::default())))
}

/// Bind a new window to the currently open Direct Play edition. The capability
/// stays out of all provider requests and responses.
///
/// # Safety
/// Pass null or a valid NUL-terminated stream locator.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_subtitle_services_for_stream(
    location: *const c_char,
) -> *mut OkpSubtitleServices {
    if location.is_null() {
        return ptr::null_mut();
    }
    let Ok(uri) = (unsafe { CStr::from_ptr(location) }).to_str() else {
        return ptr::null_mut();
    };
    Box::into_raw(Box::new(OkpSubtitleServices(SubtitleServices::for_stream(
        uri,
    ))))
}

/// Blocking. Never log requests or replies. Free the reply with `okp_string_free`.
///
/// # Safety
/// The handle must be null or live and exclusively borrowed for this call.
/// The request must be null or a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_subtitle_services_request(
    client: *mut OkpSubtitleServices,
    request_json: *const c_char,
) -> *mut c_char {
    let Some(client) = (unsafe { client.as_mut() }) else {
        return ptr::null_mut();
    };
    if request_json.is_null() {
        return ptr::null_mut();
    }
    let request = unsafe { CStr::from_ptr(request_json) }.to_bytes();
    let reply = client.0.request(request);
    CString::new(reply.to_string()).map_or(ptr::null_mut(), CString::into_raw)
}

/// # Safety
/// Pass null or a live handle from `okp_subtitle_services_new` exactly once,
/// after all requests have finished.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_subtitle_services_free(client: *mut OkpSubtitleServices) {
    if !client.is_null() {
        drop(unsafe { Box::from_raw(client) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_and_null_requests_fail_without_echoing_input() {
        let client = okp_subtitle_services_new();
        unsafe {
            assert!(okp_subtitle_services_request(client, ptr::null()).is_null());
            assert!(okp_subtitle_services_request(ptr::null_mut(), c"{}".as_ptr()).is_null());
            let reply = okp_subtitle_services_request(client, c"invalid input".as_ptr());
            assert!(!reply.is_null());
            let value: serde_json::Value =
                serde_json::from_slice(CStr::from_ptr(reply).to_bytes()).unwrap();
            assert_eq!(value["error"], "Check the subtitle request and try again.");
            crate::okp_string_free(reply);
            okp_subtitle_services_free(client);
            okp_subtitle_services_free(ptr::null_mut());
        }
    }
}
