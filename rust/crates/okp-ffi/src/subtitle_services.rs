//! The preview belongs to one subtitle window. Serialize all calls on its worker queue.
//! Only a cancel token may be used from another thread while a request runs.
use crate::session::OkpSession;
use okp_core::subtitle_services::SubtitleServices;
use std::ffi::{CStr, CString, c_char};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub struct OkpSubtitleServices(Mutex<SubtitleServices>);

/// Stops the running transcription audio fetch or upload of one window.
pub struct OkpTranscriptionCancel(Arc<AtomicBool>);

fn boxed(services: SubtitleServices) -> *mut OkpSubtitleServices {
    Box::into_raw(Box::new(OkpSubtitleServices(Mutex::new(services))))
}

#[unsafe(no_mangle)]
pub extern "C" fn okp_subtitle_services_new() -> *mut OkpSubtitleServices {
    boxed(SubtitleServices::default())
}

/// Bind a new window to the playing YouTube video for a transcription request.
/// The audio is fetched with the session's extractor, without cookies or a
/// sign-in. Returns null for anything but a single public video page.
///
/// # Safety
/// `session` must be live for this call. `page` and `title` must be null or
/// valid NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_subtitle_services_for_youtube(
    session: *const OkpSession,
    page: *const c_char,
    title: *const c_char,
) -> *mut OkpSubtitleServices {
    let Some(session) = (unsafe { session.as_ref() }) else {
        return ptr::null_mut();
    };
    if page.is_null() {
        return ptr::null_mut();
    }
    let Ok(page) = (unsafe { CStr::from_ptr(page) }).to_str() else {
        return ptr::null_mut();
    };
    let title = if title.is_null() {
        ""
    } else {
        (unsafe { CStr::from_ptr(title) }).to_str().unwrap_or("")
    };
    let tools = session.session().transcription_audio_tools();
    let audio = Box::new(
        move |page: &str, staging: &std::path::Path, cancel: &AtomicBool| {
            tools.fetch(page, staging, cancel)
        },
    );
    SubtitleServices::for_youtube(page, title, audio).map_or(ptr::null_mut(), boxed)
}

/// Keep the jobs of a YouTube window in `directory`, the player's settings. A video that was sent
/// is then found again instead of being sent twice.
///
/// # Safety
/// The handle must be null or live. `directory` must be null or a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_subtitle_services_remember(
    client: *const OkpSubtitleServices,
    directory: *const c_char,
) {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return;
    };
    if directory.is_null() {
        return;
    }
    if let Ok(directory) = (unsafe { CStr::from_ptr(directory) }).to_str() {
        client
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remember_in(std::path::Path::new(directory));
    }
}

/// Ask about the remembered Scribe jobs of the player in `directory`. Blocking, off the UI thread.
/// Never log requests or replies. Free the reply with `okp_string_free`. Cancel `stop` when a
/// private session begins: then nothing more is asked or written.
///
/// # Safety
/// Both strings must be null or valid and NUL-terminated, and `stop` null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_scribe_jobs_request(
    directory: *const c_char,
    request_json: *const c_char,
    stop: *const OkpTranscriptionCancel,
) -> *mut c_char {
    if directory.is_null() || request_json.is_null() {
        return ptr::null_mut();
    }
    let Ok(directory) = (unsafe { CStr::from_ptr(directory) }).to_str() else {
        return ptr::null_mut();
    };
    let request = unsafe { CStr::from_ptr(request_json) }.to_bytes();
    let never = AtomicBool::new(false);
    let stop = unsafe { stop.as_ref() }.map_or(&never, |stop| &*stop.0);
    let directory = std::path::Path::new(directory);
    let reply = okp_core::subtitle_services::jobs_request(directory, request, stop);
    CString::new(reply.to_string()).map_or(ptr::null_mut(), CString::into_raw)
}

/// A token that stays valid after the window is freed. Free it with
/// `okp_transcription_cancel_free`.
///
/// # Safety
/// The handle must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_subtitle_services_cancel_token(
    client: *const OkpSubtitleServices,
) -> *mut OkpTranscriptionCancel {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return ptr::null_mut();
    };
    let flag = client
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .cancel_flag();
    Box::into_raw(Box::new(OkpTranscriptionCancel(flag)))
}

/// A token of its own, for `okp_scribe_jobs_request`. Free it with
/// `okp_transcription_cancel_free`.
#[unsafe(no_mangle)]
pub extern "C" fn okp_transcription_cancel_new() -> *mut OkpTranscriptionCancel {
    Box::into_raw(Box::new(OkpTranscriptionCancel(Arc::default())))
}

/// Callable from any thread, also while a request blocks.
///
/// # Safety
/// The token must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_transcription_cancel(token: *const OkpTranscriptionCancel) {
    if let Some(token) = unsafe { token.as_ref() } {
        token.0.store(true, Ordering::Release);
    }
}

/// # Safety
/// Pass null or a live token exactly once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_transcription_cancel_free(token: *mut OkpTranscriptionCancel) {
    if !token.is_null() {
        drop(unsafe { Box::from_raw(token) });
    }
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
    boxed(SubtitleServices::for_stream(uri))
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
    let Some(client) = (unsafe { client.as_ref() }) else {
        return ptr::null_mut();
    };
    if request_json.is_null() {
        return ptr::null_mut();
    }
    let request = unsafe { CStr::from_ptr(request_json) }.to_bytes();
    let reply = client
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .request(request);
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

    #[test]
    fn a_cancel_token_outlives_its_window_and_reaches_the_core_flag() {
        let client = okp_subtitle_services_new();
        unsafe {
            assert!(
                okp_subtitle_services_for_youtube(ptr::null(), c"x".as_ptr(), ptr::null())
                    .is_null()
            );
            let token = okp_subtitle_services_cancel_token(client);
            let flag = (*client).0.lock().unwrap().cancel_flag();
            assert!(!flag.load(Ordering::Acquire));
            okp_subtitle_services_free(client);
            okp_transcription_cancel(token);
            assert!(flag.load(Ordering::Acquire));
            okp_transcription_cancel(ptr::null());
            okp_transcription_cancel_free(token);
            okp_transcription_cancel_free(ptr::null_mut());
            assert!(okp_subtitle_services_cancel_token(ptr::null()).is_null());
        }
    }
}
