//! The shell serializes requests for each client on a background queue.

use okp_core::jellyfin::{
    Jellyfin, News, Places, ReportCancellation, ScenePermission, SignOut, mpv_stream,
};
use okp_core::remote::LocalLibrary;
use okp_core::seek_preview::{PREVIEW_THUMB_HEIGHT, PREVIEW_THUMB_WIDTH};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr;
use std::sync::{Arc, Mutex};

const MPV_INVALID_PARAMETER: c_int = -4;
const FRAME_BYTES: usize = PREVIEW_THUMB_WIDTH * PREVIEW_THUMB_HEIGHT * 4;

pub struct OkpJellyfin {
    pub(crate) client: Arc<Mutex<Jellyfin>>,
    reports: ReportCancellation,
    places: Places,
    scenes: ScenePermission,
    sign_out: SignOut,
    news: News,
    library: LocalLibrary,
}

/// Create an independent, in-memory Jellyfin catalogue session.
#[unsafe(no_mangle)]
pub extern "C" fn okp_jellyfin_new() -> *mut OkpJellyfin {
    let client = Jellyfin::default();
    let (reports, places) = (client.report_cancellation(), client.places());
    let (scenes, sign_out) = (client.scene_permission(), client.sign_out());
    let news = client.news();
    let client = Arc::new(Mutex::new(client));
    Box::into_raw(Box::new(OkpJellyfin {
        reports,
        places,
        scenes,
        sign_out,
        news,
        library: LocalLibrary::new(&client),
        client,
    }))
}

/// Cancel progress reports for current readers, including one waiting on
/// server validation. This does not wait for a request or change saved consent.
///
/// # Safety
/// `client` must be null or a live handle. May overlap `okp_jellyfin_request`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_jellyfin_cancel_reports(client: *const OkpJellyfin) {
    if let Some(client) = unsafe { client.as_ref() } {
        client.reports.cancel();
    }
}

/// The viewer leaves the account: what it has given out opens nothing from now on, whatever the client
/// waits for. The request that leaves it, `logout`, `disconnect`, `connect` or `login`, follows. Add the number
/// that this returns as `after` to every `connect`, `login` and `restore` that is made later. Not for a
/// shell that uses `okp_jellyfin_ahead`: that does all of this. This does not wait for a request.
///
/// # Safety
/// `client` must be null or a live handle. May overlap `okp_jellyfin_request`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_jellyfin_sign_out(client: *const OkpJellyfin) -> u64 {
    unsafe { client.as_ref() }.map_or(0, |client| client.sign_out.now())
}

/// A number that grows when titles came to the server or went from it, and the client has read what
/// is new. Take it with the request `news` then. It needs `"live": true` in `visibility`, never gets
/// smaller and never waits. Null gives 0.
///
/// # Safety
/// `client` must be null or a live handle. Any thread may call this, also while
/// `okp_jellyfin_request` runs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_jellyfin_news(client: *const OkpJellyfin) -> u64 {
    unsafe { client.as_ref() }.map_or(0, |client| client.news.number())
}

/// The network is back or another one, or the computer woke up: connect for `okp_jellyfin_news`
/// again now, and not after the pause. It never waits.
///
/// # Safety
/// The same as for `okp_jellyfin_news`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_jellyfin_network_changed(client: *const OkpJellyfin) {
    if let Some(client) = unsafe { client.as_ref() } {
        client.news.network_changed();
    }
}

/// Let this client work out who is on screen, or stop it at once: the download
/// of the recognizer, the walk through the library and the work for an open
/// film. Allowed until told otherwise, for every sign-in of the client. This
/// does not wait for a request.
///
/// # Safety
/// `client` must be null or a live handle. May overlap `okp_jellyfin_request`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_jellyfin_allow_scenes(client: *const OkpJellyfin, allowed: bool) {
    if let Some(client) = unsafe { client.as_ref() } {
        client.scenes.allow(allowed);
    }
}

/// Tell what happens to a film whose place may have to stay out of the history: it begins, it is
/// open in a private session, that session is over, or the viewer cleared the history. See
/// `okp_core::jellyfin::film_event`. Needs no client and waits for no server.
///
/// # Safety
/// `event_json` must be null or a valid nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_jellyfin_film_event(event_json: *const c_char) -> bool {
    !event_json.is_null()
        && okp_core::jellyfin::film_event(unsafe { CStr::from_ptr(event_json) }.to_bytes())
}

/// Whether a song that a `queuemusic` request returned opens no more: its folder was refused, or a
/// content policy or a sign-out has withdrawn it. Needs no client and waits for no server.
///
/// # Safety
/// `location` must be null or a valid nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_jellyfin_song_withdrawn(location: *const c_char) -> bool {
    if location.is_null() {
        return false;
    }
    let location = unsafe { CStr::from_ptr(location) };
    location
        .to_str()
        .is_ok_and(okp_core::jellyfin::is_withdrawn_song)
}

/// Whether what plays from `location` goes on when a new content policy is applied. Needs no client
/// and waits for no server.
///
/// # Safety
/// `location` must be null or a valid nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_jellyfin_outlives_policy(location: *const c_char) -> bool {
    if location.is_null() {
        return false;
    }
    let location = unsafe { CStr::from_ptr(location) };
    location
        .to_str()
        .is_ok_and(okp_core::jellyfin::outlives_policy)
}

/// Blocking request. Release a non-null JSON response with `okp_string_free`.
/// No request or response should be logged.
///
/// # Safety
/// `client` must be null or a live handle. Serialize requests for each client.
/// Only `okp_jellyfin_cancel_reports`, `okp_jellyfin_sign_out`, `okp_jellyfin_allow_scenes` and
/// `okp_jellyfin_ahead` may overlap this call.
/// `request_json` must be null or a valid nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_jellyfin_request(
    client: *mut OkpJellyfin,
    request_json: *const c_char,
) -> *mut c_char {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return ptr::null_mut();
    };
    if request_json.is_null() {
        return ptr::null_mut();
    }
    let request = unsafe { CStr::from_ptr(request_json) }.to_bytes();
    let response = Jellyfin::shared_request(&client.client, request);
    CString::new(response.to_string()).map_or(ptr::null_mut(), CString::into_raw)
}

/// The library as a paired phone sees it, for an app that plays it on this device itself:
/// `{"browse":{"node":null,"cursor":null}}`, `{"search":{"text":"…"}}`,
/// `{"artwork":{"path":"…"}}` or `{"choose":{"item":"…"}}`. See `okp_core::remote::LocalLibrary`.
/// Nothing is listed before `okp_jellyfin_request` has applied a content policy.
/// Waits for that request and for the server: call it on a worker.
/// Release a non-null JSON reply with `okp_string_free`. Never log the question or the reply.
///
/// # Safety
/// `client` must be null or a live handle. May overlap `okp_jellyfin_request` and itself.
/// `question_json` must be null or a valid nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_jellyfin_library(
    client: *const OkpJellyfin,
    question_json: *const c_char,
) -> *mut c_char {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return ptr::null_mut();
    };
    if question_json.is_null() {
        return ptr::null_mut();
    }
    let question = unsafe { CStr::from_ptr(question_json) }.to_bytes();
    let reply = client.library.answer(question);
    CString::new(reply.to_string()).map_or(ptr::null_mut(), CString::into_raw)
}

/// YouTube for a phone that plays it itself, without an account: `{"search":{"text":"…"}}` or
/// `{"jumps":{"video":"…"}}`. See `okp_core::remote::answer_web_video`. Waits for YouTube: call it
/// on a worker. Release a non-null JSON reply with `okp_string_free`.
///
/// # Safety
/// `question_json` must be null or a valid nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_web_video(question_json: *const c_char) -> *mut c_char {
    if question_json.is_null() {
        return ptr::null_mut();
    }
    let question = unsafe { CStr::from_ptr(question_json) }.to_bytes();
    let reply = okp_core::remote::answer_web_video(question);
    CString::new(reply.to_string()).map_or(ptr::null_mut(), CString::into_raw)
}

/// Pass every request here first, one after another in the order they are made, then send it to
/// `okp_jellyfin_request` in the same order. The place in a film is written here, so that it does
/// not wait for a server that another request asks. This waits for the disk: call it on a worker.
///
/// Null: send the request unchanged. A reply without `ask` is the final one, and the request is
/// not sent. With `ask`, add that number to the request as `ask` and send it: the reply to that
/// one counts. A shell that never calls this keeps sending every request as it is.
/// Release a non-null JSON reply with `okp_string_free`. Never log the request or the reply.
///
/// # Safety
/// `client` must be null or a live handle. Serialize these calls for each client. They may
/// overlap `okp_jellyfin_request`. `request_json` must be null or a valid nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_jellyfin_ahead(
    client: *const OkpJellyfin,
    request_json: *const c_char,
) -> *mut c_char {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return ptr::null_mut();
    };
    if request_json.is_null() {
        return ptr::null_mut();
    }
    let request = unsafe { CStr::from_ptr(request_json) }.to_bytes();
    client
        .places
        .ahead(request)
        .map_or(ptr::null_mut(), |reply| {
            CString::new(reply.to_string()).map_or(ptr::null_mut(), CString::into_raw)
        })
}

/// Pass -1 to list external SRT tracks for an open Direct Play location.
/// Pass a listed stream index on a worker to download the viewer's choice.
/// Release non-null JSON with `okp_string_free`. Never log either value.
///
/// # Safety
/// `location` must be null or a valid nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_jellyfin_subtitles(
    location: *const c_char,
    index: i32,
) -> *mut c_char {
    if location.is_null() || index < -1 {
        return ptr::null_mut();
    }
    let Ok(location) = unsafe { CStr::from_ptr(location) }.to_str() else {
        return ptr::null_mut();
    };
    okp_core::jellyfin::subtitles(location, (index >= 0).then_some(index))
        .and_then(|value| CString::new(value.to_string()).ok())
        .map_or(ptr::null_mut(), CString::into_raw)
}

/// One track that [`okp_jellyfin_subtitles`] listed, for an engine that draws ASS: such a file
/// comes as it was written, as `{"ass":"…"}`. Everything else, and an ASS file that cannot be read
/// as one, comes as `{"srt":"…"}`. Blocks for the network. Release a non-null reply with
/// `okp_string_free`.
///
/// # Safety
/// `location` must be null or a valid nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_jellyfin_subtitle_as_written(
    location: *const c_char,
    index: i32,
) -> *mut c_char {
    if location.is_null() || index < 0 {
        return ptr::null_mut();
    }
    let Ok(location) = unsafe { CStr::from_ptr(location) }.to_str() else {
        return ptr::null_mut();
    };
    okp_core::jellyfin::subtitle_as_written(location, Some(index))
        .and_then(|value| CString::new(value.to_string()).ok())
        .map_or(ptr::null_mut(), CString::into_raw)
}

/// Blocking, read-only cast and chapter lookup for an open Jellyfin stream.
/// Use -1 for the cast or a zero-based actor index for related movies.
/// Release the returned JSON with `okp_string_free`. Never log either value.
///
/// # Safety
/// `location` must be null or a valid nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_jellyfin_focus(location: *const c_char, actor: i32) -> *mut c_char {
    if location.is_null() || actor < -1 {
        return ptr::null_mut();
    }
    let Ok(location) = unsafe { CStr::from_ptr(location) }.to_str() else {
        return ptr::null_mut();
    };
    okp_core::jellyfin::focus(location, usize::try_from(actor).ok())
        .and_then(|value| CString::new(value.to_string()).ok())
        .map_or(ptr::null_mut(), CString::into_raw)
}

/// Read the base64 JPEG for a member of the already-displayed cast on a worker.
/// Release a non-null result with `okp_string_free`.
///
/// # Safety
/// `location` must be null or a valid nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_jellyfin_focus_portrait(
    location: *const c_char,
    actor: i32,
) -> *mut c_char {
    if location.is_null() || actor < 0 {
        return ptr::null_mut();
    }
    let Ok(location) = unsafe { CStr::from_ptr(location) }.to_str() else {
        return ptr::null_mut();
    };
    okp_core::jellyfin::focus_portrait(location, actor as usize)
        .and_then(|bytes| CString::new(bytes).ok())
        .map_or(ptr::null_mut(), CString::into_raw)
}

/// «Skip intro» for the film that is open at `location`. Ask with the clock of the film while it plays,
/// a few times a second and after each seek. Returns the second that the button goes to, or -1 when no
/// button is there. Draw the button for as long as the answer is not negative.
///
/// When the viewer presses it, ask once more with `pressed` and seek to the answer, unless that is -1:
/// an exact seek, not to a keyframe. Nothing else has to be kept: when the button goes away, when it
/// comes back, which mark counts and what becomes of a late answer are decided here. Never seek without
/// a press.
///
/// `location`: what a `play` request returned as `stream`, also for a row of Up Next, or what `tvplay`
/// returned as `stream`. `seconds` and `length`: the place in the film and the length of it, as the
/// engine has them. While the length is not known, pass 0.
///
/// The first question makes the core ask the server, on a thread of its own. This waits for nobody and
/// may be called on the main thread, next to any other call. Only one shell may ask for one location.
///
/// # Safety
/// `location` must be null or a valid nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_jellyfin_skip_intro(
    location: *const c_char,
    seconds: f64,
    length: f64,
    pressed: bool,
) -> f64 {
    if location.is_null() {
        return -1.0;
    }
    let location = unsafe { CStr::from_ptr(location) };
    let skip = |location| okp_core::jellyfin::skip_intro(location, seconds, length, pressed);
    location.to_str().ok().and_then(skip).unwrap_or(-1.0)
}

/// On a worker, read the first Trickplay sample at or after `start` and
/// strictly before `end` in seconds. Use zero for an unknown end. Writes
/// one 160×90 BGRx frame on success and leaves the buffer untouched on failure.
///
/// # Safety
/// `location` must be null or a valid nul-terminated string. `pixels` must
/// be null or point to `capacity` writable bytes separate from `location`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_jellyfin_chapter_frame(
    location: *const c_char,
    start: f64,
    end: f64,
    pixels: *mut u8,
    capacity: usize,
) -> bool {
    if location.is_null() || pixels.is_null() || capacity < FRAME_BYTES {
        return false;
    }
    let Ok(location) = unsafe { CStr::from_ptr(location) }.to_str() else {
        return false;
    };
    let end = (end != 0.0).then_some(end);
    let Some(frame) = okp_core::jellyfin::chapter_frame(location, start, end) else {
        return false;
    };
    if frame.len() != FRAME_BYTES {
        return false;
    }
    unsafe { ptr::copy_nonoverlapping(frame.as_ptr(), pixels, FRAME_BYTES) };
    true
}

/// Let a libmpv engine the shell created open the `okpjellyfin://` locations a
/// `play` request returns. Call it once for each engine; the protocol lasts until
/// that engine is destroyed. `okp_session_*` engines already have it.
///
/// `add_read_only` is the address of `mpv_stream_cb_add_ro`, so this library does
/// not need libmpv to load. Returns the mpv error code: 0 on success, -4 (invalid
/// parameter) for a null argument or an engine that already has the protocol.
///
/// A location opens once, within a minute, and only while the client that gave it
/// is signed in. Freeing that client ends the stream with a read error.
///
/// # Safety
/// `mpv` must be null or a live `mpv_handle*`, and `add_read_only` null or the
/// `mpv_stream_cb_add_ro` of the libmpv that created it. Do not unload this
/// library before the engine is destroyed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_jellyfin_add_stream_protocol(
    mpv: *mut c_void,
    add_read_only: Option<
        unsafe extern "C" fn(
            mpv: *mut c_void,
            protocol: *const c_char,
            user_data: *mut c_void,
            open_fn: unsafe extern "C" fn(*mut c_void, *mut c_char, *mut c_void) -> c_int,
        ) -> c_int,
    >,
) -> c_int {
    match add_read_only {
        Some(add) if !mpv.is_null() => unsafe { mpv_stream::register(mpv, add) },
        _ => MPV_INVALID_PARAMETER,
    }
}

/// Discard a client locally. Issue `logout` first for remote sign-out.
///
/// # Safety
/// `client` must be null or a live handle from `okp_jellyfin_new` without
/// any in-flight calls. The handle must never be used after this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_jellyfin_free(client: *mut OkpJellyfin) {
    if !client.is_null() {
        drop(unsafe { Box::from_raw(client) });
    }
}

/// Read only the reference edit fingerprint on a background worker.
/// Release the result with okp_string_free.
///
/// # Safety
/// Path must be null or a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_local_scene_movie(path: *const c_char) -> *mut c_char {
    if path.is_null() {
        return ptr::null_mut();
    }
    let Ok(path) = unsafe { CStr::from_ptr(path) }.to_str() else {
        return ptr::null_mut();
    };
    okp_core::jellyfin::local_scene_movie(path)
        .and_then(|v| CString::new(v.to_string()).ok())
        .map_or(ptr::null_mut(), CString::into_raw)
}

/// Who is on screen at `seconds` of an open Jellyfin film: positions in the
/// cast from `okp_jellyfin_focus`, and whether they are still being prepared.
/// Reads memory only. Null when nothing is known. Free with okp_string_free.
///
/// # Safety
/// `location` must be null or a valid nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_jellyfin_people(location: *const c_char, seconds: f64) -> *mut c_char {
    if location.is_null() {
        return ptr::null_mut();
    }
    let Ok(location) = unsafe { CStr::from_ptr(location) }.to_str() else {
        return ptr::null_mut();
    };
    okp_core::jellyfin::people_on_screen(location, seconds)
        .and_then(|value| CString::new(value.to_string()).ok())
        .map_or(ptr::null_mut(), CString::into_raw)
}

/// In-memory projection for a verified reference edit. Free with okp_string_free.
#[unsafe(no_mangle)]
pub extern "C" fn okp_reference_scene_at(seconds: f64, original_audio: bool) -> *mut c_char {
    okp_core::jellyfin::scene_at(seconds, original_audio)
        .and_then(|v| CString::new(v.to_string()).ok())
        .map_or(ptr::null_mut(), CString::into_raw)
}

#[cfg(test)]
mod stream_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtitles_require_an_open_reader_and_a_valid_index() {
        unsafe {
            for location in [
                ptr::null(),
                c"\xff".as_ptr(),
                c"movie.mkv".as_ptr(),
                c"okpjellyfin://missing".as_ptr(),
            ] {
                for index in [-2, -1, 0, i32::MAX] {
                    assert!(okp_jellyfin_subtitles(location, index).is_null());
                    assert!(okp_jellyfin_subtitle_as_written(location, index).is_null());
                }
            }
        }
    }

    #[test]
    fn focus_requires_an_active_stream_and_a_valid_selection() {
        unsafe {
            assert!(okp_jellyfin_focus(ptr::null(), -1).is_null());
            assert!(okp_jellyfin_focus(c"movie.mkv".as_ptr(), -1).is_null());
            assert!(okp_jellyfin_focus(c"okpjellyfin://missing".as_ptr(), 0).is_null());
            assert!(okp_jellyfin_focus(c"okpjellyfin://missing".as_ptr(), -2).is_null());
            assert!(okp_jellyfin_focus_portrait(ptr::null(), 0).is_null());
            assert!(okp_jellyfin_focus_portrait(c"movie.mkv".as_ptr(), 0).is_null());
            assert!(okp_jellyfin_focus_portrait(c"movie.mkv".as_ptr(), -1).is_null());
        }
    }

    #[test]
    fn chapter_frame_rejects_invalid_buffers_and_locations_without_writing() {
        let uri = c"okpjellyfin://missing".as_ptr();
        let mut bytes = vec![7u8; FRAME_BYTES];
        let out = bytes.as_mut_ptr();
        unsafe {
            assert!(!okp_jellyfin_chapter_frame(
                uri,
                0.0,
                1.0,
                ptr::null_mut(),
                FRAME_BYTES
            ));
            assert!(!okp_jellyfin_chapter_frame(
                uri,
                0.0,
                1.0,
                out,
                FRAME_BYTES - 1
            ));
            for location in [ptr::null(), c"\xff".as_ptr(), c"movie.mkv".as_ptr(), uri] {
                assert!(!okp_jellyfin_chapter_frame(
                    location,
                    0.0,
                    0.0,
                    out,
                    FRAME_BYTES
                ));
            }
        }
        assert!(bytes.iter().all(|&byte| byte == 7));
    }

    #[test]
    fn cancellation_and_the_scene_switch_do_not_need_the_worker_lock() {
        let handle = okp_jellyfin_new();
        unsafe {
            okp_jellyfin_cancel_reports(ptr::null());
            okp_jellyfin_allow_scenes(ptr::null(), false);
            assert_eq!(okp_jellyfin_sign_out(ptr::null()), 0);
            let client = &*handle;
            std::thread::scope(|scope| {
                let (tx, rx) = std::sync::mpsc::channel();
                let worker = client.client.lock().unwrap();
                scope.spawn(move || {
                    okp_jellyfin_cancel_reports(client);
                    okp_jellyfin_allow_scenes(client, false);
                    assert_eq!(okp_jellyfin_sign_out(client), 1);
                    tx.send(()).unwrap();
                });
                let cancelled = rx.recv_timeout(std::time::Duration::from_secs(3));
                drop(worker);
                cancelled.unwrap();
                let client = client.client.lock().unwrap();
                assert!(!client.scene_permission().is_given());
            });
            okp_jellyfin_free(handle);
        }
    }

    #[test]
    fn a_place_does_not_need_the_worker_lock() {
        let handle = okp_jellyfin_new();
        unsafe {
            assert!(okp_jellyfin_ahead(ptr::null(), c"{}".as_ptr()).is_null());
            assert!(okp_jellyfin_ahead(handle, ptr::null()).is_null());
            assert!(okp_jellyfin_ahead(handle, cr#"{"action":"recent"}"#.as_ptr()).is_null());
            let client = &*handle;
            std::thread::scope(|scope| {
                let (tx, rx) = std::sync::mpsc::channel();
                let worker = client.client.lock().unwrap();
                scope.spawn(move || {
                    let sample = cr#"{"action":"observe","stream":"okpjellyfin://film",
                        "position":4.0,"duration":7200.0,"playing":true,"stopped":false,
                        "finished":false}"#;
                    let reply = okp_jellyfin_ahead(client, sample.as_ptr());
                    let text = CStr::from_ptr(reply).to_str().unwrap().to_owned();
                    crate::okp_string_free(reply);
                    tx.send(text).unwrap();
                });
                let reply = rx.recv_timeout(std::time::Duration::from_secs(3));
                drop(worker);
                assert_eq!(reply.unwrap(), r#"{"ask":1}"#);
            });
            okp_jellyfin_free(handle);
        }
    }

    #[test]
    fn the_library_of_this_device_answers_without_a_sign_in() {
        let client = okp_jellyfin_new();
        let ask = |question: &CStr| unsafe {
            let reply = okp_jellyfin_library(client, question.as_ptr());
            let value: serde_json::Value =
                serde_json::from_slice(CStr::from_ptr(reply).to_bytes()).unwrap();
            crate::okp_string_free(reply);
            value
        };
        let top = ask(cr#"{"browse":{}}"#);
        let sources: Vec<_> = top["items"].as_array().unwrap().iter().collect();
        assert_eq!(sources.len(), 3);
        assert!(sources.iter().all(|item| item["source"] == "jellyfin"));
        let films = ask(cr#"{"browse":{"node":"jellyfin.movies"}}"#);
        assert_eq!(films["error"]["code"], "unavailable");
        assert_eq!(ask(c"{}")["error"]["code"], "bad_request");
        unsafe {
            assert!(okp_jellyfin_library(ptr::null(), c"{}".as_ptr()).is_null());
            assert!(okp_jellyfin_library(client, ptr::null()).is_null());
            okp_jellyfin_free(client);
        }
    }

    #[test]
    fn jellyfin_handles_null_and_releases_owned_replies() {
        let client = okp_jellyfin_new();
        unsafe {
            assert!(okp_jellyfin_request(ptr::null_mut(), ptr::null()).is_null());
            assert!(okp_jellyfin_request(client, ptr::null()).is_null());
            let reply = okp_jellyfin_request(client, cr#"{"action":"recent"}"#.as_ptr());
            assert!(!reply.is_null());
            let response: serde_json::Value =
                serde_json::from_slice(CStr::from_ptr(reply).to_bytes()).unwrap();
            assert_eq!(response["expired"], true);
            crate::okp_string_free(reply);
            okp_jellyfin_free(client);
            okp_jellyfin_free(ptr::null_mut());
        }
    }
}
