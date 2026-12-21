//! JSON bridge for the shared feedback outbox.
use okp_core::feedback::{Outbox, Progress, SendFailure, Submission, Video};
use serde_json::{Value, json};
use std::{
    ffi::{CStr, CString, c_char},
    path::Path,
};

/// Read the feedback form, including a pending report, as an owned JSON string.
///
/// # Safety
/// Directory is a valid NUL-terminated UTF-8 string. Release the result with
/// `okp_feedback_free`. A nonzero port selects an isolated loopback test queue.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_feedback_form(
    directory: *const c_char,
    test_port: u16,
) -> *mut c_char {
    let result = unsafe { input(directory) }
        .and_then(|dir| outbox(dir, test_port).form())
        .map(|form| json!(form));
    output(result)
}

/// Inspect an explicitly selected recording off the UI thread. The returned
/// description contains no source path. Submit it with the picker path as source.
///
/// # Safety
/// Pass a NUL-terminated UTF-8 path. Release the result with okp_feedback_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_feedback_select_video(path: *const c_char) -> *mut c_char {
    output(
        unsafe { input(path) }
            .and_then(|s| Video::select(Path::new(s)))
            .map(|v| json!(v)),
    )
}

/// Submit a JSON-encoded report. Blocks during the network request.
///
/// # Safety
/// Both inputs are valid NUL-terminated UTF-8 strings. Release the result with
/// `okp_feedback_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_feedback_submit(
    directory: *const c_char,
    test_port: u16,
    submission: *const c_char,
) -> *mut c_char {
    let result = (|| -> Result<_, SendFailure> {
        let directory = unsafe { input(directory) }?;
        let data: Submission = serde_json::from_str(unsafe { input(submission) }?)
            .map_err(|_| "Could not read the feedback form.")?;
        outbox(directory, test_port).submit(data.token, data.report)
    })();
    match result {
        Ok(receipt) => output(Ok(json!(receipt))),
        Err(failure) => {
            into_c_string(json!({ "error": failure.message, "retry_token": failure.token }))
        }
    }
}

/// Check for unannounced releases off the UI thread. Returns only public progress fields.
///
/// # Safety
/// Directory is a valid NUL-terminated UTF-8 string. Free with okp_feedback_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_feedback_release_notices(
    directory: *const c_char,
    test_port: u16,
) -> *mut c_char {
    output(
        unsafe { input(directory) }
            .and_then(|dir| outbox(dir, test_port).release_notices())
            .map(|items| json!(items)),
    )
}

/// Acknowledge a displayed list of release revisions on this device.
///
/// # Safety
/// Both inputs are NUL-terminated UTF-8 strings. Free with okp_feedback_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_feedback_releases_seen(
    directory: *const c_char,
    test_port: u16,
    shown: *const c_char,
) -> *mut c_char {
    output((|| {
        let dir = unsafe { input(directory) }?;
        let items: Vec<Progress> = serde_json::from_str(unsafe { input(shown) }?)
            .map_err(|_| "Invalid feedback status.")?;
        outbox(dir, test_port).releases_seen(&items)?;
        Ok(json!(true))
    })())
}

/// Refresh an owned receipt by issue number. Blocks during the network request.
///
/// # Safety
/// Directory is a valid NUL-terminated UTF-8 string. Release the result with
/// `okp_feedback_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_feedback_refresh(
    directory: *const c_char,
    test_port: u16,
    issue: u64,
) -> *mut c_char {
    output(
        unsafe { input(directory) }
            .and_then(|dir| outbox(dir, test_port).refresh_progress(issue))
            .map(|progress| json!(progress)),
    )
}

/// Answer the exact available release shown by the shell. Blocks on network I/O.
/// Pass the progress JSON returned by refresh, never a ticket or report ID.
///
/// # Safety
/// Both inputs are valid NUL-terminated UTF-8 strings. Release the result with
/// `okp_feedback_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_feedback_answer(
    directory: *const c_char,
    test_port: u16,
    shown: *const c_char,
    fixed: bool,
) -> *mut c_char {
    let result = (|| {
        let dir = unsafe { input(directory) }?;
        let item: Progress = serde_json::from_str(unsafe { input(shown) }?)
            .map_err(|_| "Invalid feedback status.")?;
        outbox(dir, test_port)
            .answer(&item, fixed)
            .map(|progress| json!(progress))
    })();
    output(result)
}

/// Forget the local receipt without changing the original report.
///
/// # Safety
/// Directory is a valid NUL-terminated UTF-8 string. Release the result with
/// `okp_feedback_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_feedback_forget(
    directory: *const c_char,
    test_port: u16,
    issue: u64,
) -> *mut c_char {
    output(
        unsafe { input(directory) }
            .and_then(|dir| outbox(dir, test_port).forget_receipt(issue))
            .map(|()| json!(true)),
    )
}

/// Detach only the private recording and return the current draft token.
///
/// # Safety
/// Both inputs are valid NUL-terminated UTF-8 strings. Release the result with okp_feedback_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_feedback_detach_video(
    directory: *const c_char,
    test_port: u16,
    token: *const c_char,
) -> *mut c_char {
    let result = (|| {
        let directory = unsafe { input(directory) }?;
        let token = unsafe { input(token) }?
            .parse()
            .map_err(|_| "Invalid draft token.")?;
        outbox(directory, test_port)
            .detach_video(token)
            .map(|next| json!(next))
    })();
    output(result)
}

/// Discard the pending report identified by the form's token.
///
/// # Safety
/// Both inputs are valid NUL-terminated UTF-8 strings. Release the result with
/// `okp_feedback_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_feedback_discard(
    directory: *const c_char,
    test_port: u16,
    token: *const c_char,
) -> *mut c_char {
    let result = (|| {
        let directory = unsafe { input(directory) }?;
        let token = unsafe { input(token) }?
            .parse()
            .map_err(|_| "Invalid draft token.")?;
        outbox(directory, test_port)
            .discard(token)
            .map(|()| json!(true))
    })();
    output(result)
}

/// Release a feedback JSON string.
///
/// # Safety
/// Pass a live allocation returned by a feedback function, exactly once, or NULL.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_feedback_free(response: *mut c_char) {
    if !response.is_null() {
        drop(unsafe { CString::from_raw(response) });
    }
}

unsafe fn input<'a>(value: *const c_char) -> Result<&'a str, &'static str> {
    if value.is_null() {
        return Err("Missing feedback input.");
    }
    unsafe { CStr::from_ptr(value) }
        .to_str()
        .map_err(|_| "Invalid feedback input.")
}

fn outbox(directory: &str, test_port: u16) -> Outbox {
    if test_port == 0 {
        Outbox::new(Path::new(directory))
    } else {
        Outbox::loopback(Path::new(directory), test_port)
    }
}

fn output(value: Result<Value, &'static str>) -> *mut c_char {
    let response = match value {
        Ok(value) => json!({ "value": value }),
        Err(error) => json!({ "error": error }),
    };
    into_c_string(response)
}

fn into_c_string(response: Value) -> *mut c_char {
    CString::new(response.to_string())
        .expect("JSON escapes interior NULs")
        .into_raw()
}
