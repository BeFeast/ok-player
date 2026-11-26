//! Main-thread JSON bridge for the signed ZIP lifecycle.
use okp_core::signed_update_state::{Action, Config, ZipUpdateLifecycle};
use std::ffi::{CStr, CString, c_char};
use std::ptr;

pub struct OkpZipUpdates(ZipUpdateLifecycle);

/// Create an owned lifecycle from a JSON configuration.
///
/// # Safety
/// `config` must be null or valid nul-terminated UTF-8.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_zip_updates_new(config: *const c_char) -> *mut OkpZipUpdates {
    if config.is_null() {
        return ptr::null_mut();
    }
    let bytes = unsafe { CStr::from_ptr(config) }.to_bytes();
    let Ok(config) = serde_json::from_slice::<Config>(bytes) else {
        return ptr::null_mut();
    };
    Box::into_raw(Box::new(OkpZipUpdates(ZipUpdateLifecycle::new(config))))
}

/// Read the view, or dispatch one action and return the resulting view. Invalid
/// or unavailable actions return null. Free the result with `okp_string_free`.
///
/// # Safety
/// `updates` must be null or a live handle used exclusively by this call.
/// `action` must be null for a read or valid nul-terminated UTF-8.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_zip_updates_view(
    updates: *mut OkpZipUpdates,
    action: *const c_char,
) -> *mut c_char {
    let Some(updates) = (unsafe { updates.as_mut() }) else {
        return ptr::null_mut();
    };
    if !action.is_null() {
        let bytes = unsafe { CStr::from_ptr(action) }.to_bytes();
        let Ok(action) = serde_json::from_slice::<Action>(bytes) else {
            return ptr::null_mut();
        };
        if !updates.0.dispatch(action) {
            return ptr::null_mut();
        }
    }
    serde_json::to_vec(&updates.0.view())
        .ok()
        .and_then(|bytes| CString::new(bytes).ok())
        .map_or(ptr::null_mut(), CString::into_raw)
}

/// Release a lifecycle.
///
/// # Safety
/// `updates` must be null or a live handle returned by `okp_zip_updates_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_zip_updates_free(updates: *mut OkpZipUpdates) {
    if !updates.is_null() {
        drop(unsafe { Box::from_raw(updates) });
    }
}
