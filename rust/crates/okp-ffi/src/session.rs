//! JSON session C ABI over `okp-session`.
//!
//! Every function exchanges UTF-8, nul-terminated JSON documents (see
//! `docs/session-abi.md` for the envelope, `schema_version`, threading and
//! ownership rules). Strings returned here are owned by the caller and must be
//! released with [`crate::okp_string_free`]. The render calls draw video frames into the
//! shell's OpenGL framebuffer; frames never travel as JSON.

use std::ffi::{CStr, CString, c_char, c_void};
use std::ptr;
use std::sync::Arc;

use okp_session::protocol::{
    RejectReason, dispatch_rejection_json, empty_event_batch_json, query_rejection_json,
};
use okp_session::{JellyfinAuthorizer, Session};

use crate::c_text::copy_text;
use crate::jellyfin::OkpJellyfin;

/// Whether a viewer leaving during a seek should keep its target. The shell times
/// the pending target with its monotonic clock, in seconds.
#[unsafe(no_mangle)]
pub extern "C" fn okp_seek_is_place_on_leaving(elapsed_seconds: f64) -> bool {
    use std::time::{Duration, Instant};

    let now = Instant::now();
    Duration::try_from_secs_f64(elapsed_seconds)
        .ok()
        .and_then(|elapsed| now.checked_sub(elapsed))
        .is_some_and(|since| okp_mpv::SeekUnderWay::since(since).is_place_on_leaving(now))
}

/// Opaque session handle. Create with [`okp_session_new`], release with
/// [`okp_session_free`].
pub struct OkpSession {
    inner: Session,
}

impl OkpSession {
    pub(crate) fn session(&self) -> &Session {
        &self.inner
    }
}

/// Called from the session's event thread when a batch of events is ready to
/// drain. `ctx` is the pointer given to [`okp_session_set_wakeup`].
pub type OkpSessionWakeup = Option<unsafe extern "C" fn(ctx: *mut c_void)>;

/// Create a session from a config document. On failure returns null and, when
/// `error_buffer` is non-null and `error_capacity` nonzero, copies a nul-terminated
/// message into it.
///
/// # Safety
/// `config_json` must be null or a valid nul-terminated string. `error_buffer`, when
/// non-null, must identify writable storage of at least `error_capacity` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_session_new(
    config_json: *const c_char,
    error_buffer: *mut c_char,
    error_capacity: usize,
) -> *mut OkpSession {
    let result = match unsafe { utf8(config_json) } {
        Some(text) => Session::from_config_json(text),
        None => Err("the session config must be non-null UTF-8 text".to_owned()),
    };
    match result {
        Ok(inner) => Box::into_raw(Box::new(OkpSession { inner })),
        Err(message) => {
            unsafe { copy_text(&message, error_buffer, error_capacity) };
            ptr::null_mut()
        }
    }
}

/// Stop the session and release it. Undrained events are discarded. When this
/// returns, the wakeup is not running and will not be called again. Must not be
/// called concurrently with any other call on the same session.
///
/// # Safety
/// `session` must be null or a pointer returned by [`okp_session_new`] that has not
/// been freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_session_free(session: *mut OkpSession) {
    if !session.is_null() {
        drop(unsafe { Box::from_raw(session) });
    }
}

/// Dispatch a command document; returns a reply document. Never returns null.
///
/// # Safety
/// `session` must be null or live. `command_json` must be null or a valid
/// nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_session_dispatch(
    session: *const OkpSession,
    command_json: *const c_char,
) -> *mut c_char {
    let reply = match (unsafe { session.as_ref() }, unsafe { utf8(command_json) }) {
        (Some(session), Some(text)) => session.inner.dispatch_json(text),
        _ => dispatch_rejection_json(RejectReason::InvalidArgument),
    };
    into_c_string(reply)
}

/// Let the session authorize the Jellyfin rows of a restored queue with
/// `client`. Call it when the client becomes ready (after a sign-in and its
/// `visibility` reply) and when it is known to be signed out. It may come
/// after `restore_queue`. The session asks on its own worker and does not keep
/// a freed client alive. A null `client` removes the previous one.
///
/// # Safety
/// `session` and `client` must each be null or live. May overlap
/// `okp_jellyfin_request`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_session_set_jellyfin(
    session: *const OkpSession,
    client: *const OkpJellyfin,
) {
    let Some(session) = (unsafe { session.as_ref() }) else {
        return;
    };
    let authorizer = unsafe { client.as_ref() }.map(|client| {
        let client = Arc::downgrade(&client.client);
        let authorizer: JellyfinAuthorizer = Arc::new(move |refs| {
            let client = client.upgrade()?;
            let mut client = client.lock().ok()?;
            client.authorize_resume_pins(refs)
        });
        authorizer
    });
    session.inner.set_jellyfin_authorizer(authorizer);
}

/// Commit a video release and return whether the shell should toggle fullscreen.
/// Count zero cancels the gesture without sending any playback command.
///
/// # Safety
/// `session` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_session_video_click(session: *const OkpSession, count: i32) -> bool {
    unsafe { session.as_ref() }.is_some_and(|session| session.inner.video_click(count))
}

/// Answer a query document; returns a reply document. Never returns null.
///
/// # Safety
/// `session` must be null or live. `query_json` must be null or a valid
/// nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_session_query(
    session: *const OkpSession,
    query_json: *const c_char,
) -> *mut c_char {
    let reply = match (unsafe { session.as_ref() }, unsafe { utf8(query_json) }) {
        (Some(session), Some(text)) => session.inner.query_json(text),
        _ => query_rejection_json(RejectReason::InvalidArgument),
    };
    into_c_string(reply)
}

/// Install (or, with a null `callback`, remove) the wakeup. It is called from the
/// session's event thread once per batch: after it fires, it fires again only
/// after [`okp_session_drain_events`] has taken the batch. When this returns, a
/// replaced wakeup is not running and will not be called again. The wakeup must
/// not call this function or [`okp_session_free`].
///
/// # Safety
/// `session` must be null or live. `ctx` must stay valid for use from another
/// thread until the wakeup is replaced or the session is freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_session_set_wakeup(
    session: *const OkpSession,
    callback: OkpSessionWakeup,
    ctx: *mut c_void,
) {
    let Some(session) = (unsafe { session.as_ref() }) else {
        return;
    };
    let wakeup = callback.map(|callback| CCallback { callback, ctx });
    session.inner.set_wakeup(
        wakeup.map(|wakeup| Box::new(move || wakeup.call()) as Box<dyn Fn() + Send + Sync>),
    );
}

/// Take every queued event as one batch document. Never returns null.
///
/// # Safety
/// `session` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_session_drain_events(session: *const OkpSession) -> *mut c_char {
    let batch = match unsafe { session.as_ref() } {
        Some(session) => session.inner.drain_events_json(),
        None => empty_event_batch_json(),
    };
    into_c_string(batch)
}

/// Called from an engine thread when the render context has work for the
/// shell's render thread. `ctx` is the pointer given to
/// [`okp_session_render_create`]. It must only wake the render thread, which then
/// calls [`okp_session_render_update`]; it must not call any `okp_session_*`
/// function itself.
pub type OkpSessionRenderUpdate = Option<unsafe extern "C" fn(ctx: *mut c_void)>;

/// Create the session's OpenGL render context, with libmpv's advanced control,
/// and install `update` before returning. Call it on the shell's render thread
/// with the shell's OpenGL context current; a second call while the context
/// exists does nothing. Returns false on failure (a null `update` is refused) and,
/// when `error_buffer` is non-null and `error_capacity` nonzero, copies a
/// nul-terminated message into it. Free the context with
/// [`okp_session_render_destroy`] before [`okp_session_free`].
///
/// Advanced control binds the render thread: it must call
/// [`okp_session_render_update`] promptly whenever `update` fires, and it must
/// never wait for a thread that is inside another `okp_session_*` call.
///
/// # Safety
/// `session` must be null or live. `update_ctx` must stay valid for use from
/// another thread until [`okp_session_render_destroy`] returns. `error_buffer`, when non-null, must identify writable storage of at
/// least `error_capacity` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_session_render_create(
    session: *const OkpSession,
    update: OkpSessionRenderUpdate,
    update_ctx: *mut c_void,
    error_buffer: *mut c_char,
    error_capacity: usize,
) -> bool {
    let result = match (unsafe { session.as_ref() }, update) {
        (None, _) => Err("the session is null".to_owned()),
        (Some(_), None) => Err("the render update callback is required".to_owned()),
        (Some(session), Some(callback)) => {
            let update = CCallback {
                callback,
                ctx: update_ctx,
            };
            session.inner.render_create(Box::new(move || update.call()))
        }
    };
    match result {
        Ok(()) => true,
        Err(message) => {
            unsafe { copy_text(&message, error_buffer, error_capacity) };
            false
        }
    }
}

/// Serve libmpv's pending render-thread work after the update callback fired,
/// and return true when a new frame is due. Call it every time the callback
/// fires, even when nothing will be drawn. False without a render context.
///
/// # Safety
/// `session` must be null or live. The OpenGL context the render context was
/// created under must be current on the calling thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_session_render_update(session: *const OkpSession) -> bool {
    unsafe { session.as_ref() }.is_some_and(|session| session.inner.render_update())
}

/// Draw the due video frame, or redraw the current one, into the bound
/// framebuffer of `width` by `height` pixels. It does not report the swap: call
/// [`okp_session_render_report_swap`] after the shell has flushed the frame.
/// Returns false if there is no render context or libmpv failed to draw.
///
/// # Safety
/// `session` must be null or live. The OpenGL context the render context was
/// created under must be current on the calling thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_session_render(
    session: *const OkpSession,
    width: i32,
    height: i32,
) -> bool {
    unsafe { session.as_ref() }.is_some_and(|session| session.inner.render(width, height).is_ok())
}

/// Tell libmpv that the frame drawn last has been presented, after the shell's
/// flush, so it can time the next one. Returns the number of swaps reported to
/// the current render context so far, this one included, so the shell can check
/// that every frame it presented reached libmpv. Does nothing and returns 0
/// without a render context.
///
/// # Safety
/// `session` must be null or live. The OpenGL context the render context was
/// created under must be current on the calling thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_session_render_report_swap(session: *const OkpSession) -> u64 {
    unsafe { session.as_ref() }.map_or(0, |session| session.inner.render_report_swap())
}

/// Free the render context, if there is one. When this returns, the update
/// callback is not running and is never called again.
///
/// # Safety
/// `session` must be null or live. The OpenGL context the render context was
/// created under must be current on the calling thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_session_render_destroy(session: *const OkpSession) {
    if let Some(session) = unsafe { session.as_ref() } {
        session.inner.render_destroy();
    }
}

/// Queue subtitle clearance for shell controls overlapping the video surface.
/// Both heights use the same unit. Pass zero clearance to restore the baseline.
/// # Safety
/// `session` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_session_set_subtitle_clearance(
    session: *const OkpSession,
    surface_height: f64,
    obscured_bottom: f64,
) -> bool {
    unsafe { session.as_ref() }.is_some_and(|session| {
        session
            .inner
            .set_subtitle_clearance(surface_height, obscured_bottom)
    })
}

/// Queue secondary subtitle clearance. Both measurements use the same unit.
/// Pass zero clearance to restore the configured margin.
/// # Safety
/// `session` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_session_set_secondary_subtitle_clearance(
    session: *const OkpSession,
    reference_height: f64,
    obscured_top: f64,
) -> bool {
    unsafe { session.as_ref() }.is_some_and(|session| {
        session
            .inner
            .set_secondary_subtitle_clearance(reference_height, obscured_top)
    })
}

/// Copy one cached 160×90 native-order BGRx seek-preview frame for `key` into
/// `output` (`160 * 90 * 4` bytes). Returns false when the session is null,
/// `key` is invalid, the buffer size is wrong, or the frame is not cached for
/// the active source generation.
///
/// # Safety
/// `session` must be null or live. `key` must be null or a valid nul-terminated
/// UTF-8 string. `output` must point to `output_len` writable bytes when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_session_copy_preview_frame(
    session: *const OkpSession,
    key: *const c_char,
    output: *mut u8,
    output_len: usize,
) -> bool {
    let (Some(session), Some(key)) = (unsafe { session.as_ref() }, unsafe { utf8(key) }) else {
        return false;
    };
    if output.is_null() || output_len != okp_session::seek_details::PREVIEW_FRAME_BYTES {
        return false;
    }
    let slice = unsafe { std::slice::from_raw_parts_mut(output, output_len) };
    session.inner.copy_preview_frame(key, slice)
}

/// A C callback and its context: the wakeup or the render update callback.
struct CCallback {
    callback: unsafe extern "C" fn(*mut c_void),
    ctx: *mut c_void,
}

// SAFETY: the callers of `okp_session_set_wakeup` and `okp_session_render_create`
// guarantee that `ctx` may be used from the session's threads for as long as the
// callback is installed.
unsafe impl Send for CCallback {}
unsafe impl Sync for CCallback {}

impl CCallback {
    fn call(&self) {
        unsafe { (self.callback)(self.ctx) }
    }
}

/// # Safety
/// `text` must be null or a valid nul-terminated string.
unsafe fn utf8<'a>(text: *const c_char) -> Option<&'a str> {
    if text.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(text) }.to_str().ok()
}

fn into_c_string(text: String) -> *mut c_char {
    // JSON escapes control characters, so a document never contains a nul byte.
    CString::new(text)
        .unwrap_or_else(|error| {
            let bytes = error.into_vec().into_iter().filter(|byte| *byte != 0);
            CString::new(bytes.collect::<Vec<u8>>()).expect("nul bytes were removed")
        })
        .into_raw()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::okp_string_free;

    #[test]
    fn seek_on_leaving_uses_the_engine_deadline() {
        let limit = okp_mpv::SeekUnderWay::ANSWERS_WITHIN.as_secs_f64();
        assert!(okp_seek_is_place_on_leaving(0.0));
        assert!(okp_seek_is_place_on_leaving(limit - 0.001));
        assert!(!okp_seek_is_place_on_leaving(limit));
        assert!(!okp_seek_is_place_on_leaving(f64::NAN));
        assert!(!okp_seek_is_place_on_leaving(-1.0));
    }

    unsafe extern "C" fn ignore_update(_ctx: *mut c_void) {}

    fn take(text: *mut c_char) -> String {
        assert!(!text.is_null());
        let owned = unsafe { CStr::from_ptr(text) }
            .to_str()
            .expect("replies are UTF-8")
            .to_owned();
        unsafe { okp_string_free(text) };
        owned
    }

    #[test]
    fn calls_without_a_session_answer_with_documents_not_null() {
        let command = CString::new(r#"{"schema_version":1,"command":{"close":{}}}"#).unwrap();
        let reply = take(unsafe { okp_session_dispatch(ptr::null(), command.as_ptr()) });
        assert!(reply.contains(r#""reason":"invalid_argument""#), "{reply}");

        let query = CString::new(r#"{"schema_version":1,"query":{"snapshot":{}}}"#).unwrap();
        let reply = take(unsafe { okp_session_query(ptr::null(), query.as_ptr()) });
        assert!(reply.contains(r#""reason":"invalid_argument""#), "{reply}");

        let batch = take(unsafe { okp_session_drain_events(ptr::null()) });
        assert_eq!(batch, r#"{"schema_version":1,"events":[]}"#);

        unsafe {
            okp_session_set_wakeup(ptr::null(), None, ptr::null_mut());
            okp_string_free(ptr::null_mut());
            okp_session_free(ptr::null_mut());
        }

        let mut buffer = [0 as c_char; 64];
        assert!(!unsafe {
            okp_session_render_create(
                ptr::null(),
                Some(ignore_update),
                ptr::null_mut(),
                buffer.as_mut_ptr(),
                64,
            )
        });
        let message = unsafe { CStr::from_ptr(buffer.as_ptr()) }.to_str().unwrap();
        assert_eq!(message, "the session is null");
        assert!(!unsafe { okp_session_render_update(ptr::null()) });
        assert!(!unsafe { okp_session_render(ptr::null(), 16, 16) });
        assert_eq!(unsafe { okp_session_render_report_swap(ptr::null()) }, 0);
        unsafe { okp_session_render_destroy(ptr::null()) };
        let key = CString::new("g1:t1000").unwrap();
        let mut frame = vec![7u8; okp_session::seek_details::PREVIEW_FRAME_BYTES];
        assert!(!unsafe {
            okp_session_copy_preview_frame(
                ptr::null(),
                key.as_ptr(),
                frame.as_mut_ptr(),
                frame.len(),
            )
        });
        assert!(frame.iter().all(|&b| b == 7));
    }

    #[test]
    fn a_rejected_config_returns_null_and_explains_why() {
        let config = CString::new(r#"{"schema_version":2}"#).unwrap();
        let mut buffer = [0 as c_char; 160];
        let session =
            unsafe { okp_session_new(config.as_ptr(), buffer.as_mut_ptr(), buffer.len()) };
        assert!(session.is_null());
        let message = unsafe { CStr::from_ptr(buffer.as_ptr()) }.to_str().unwrap();
        assert!(message.contains("schema_version 2"), "{message}");

        let session = unsafe { okp_session_new(ptr::null(), ptr::null_mut(), 0) };
        assert!(session.is_null());
    }
}
