//! Caller owns one serial background queue and never passes a persistent URL.
use okp_core::album_queue::AlbumEdit;
use okp_mpv::AlbumPlayer;
use serde_json::{Value, json};
use std::ffi::{CStr, CString, c_char};
use std::ptr;

pub struct OkpMusic(AlbumPlayer);

/// # Safety
/// Stream must be null or a valid NUL-terminated one-use music grant.
/// Use silent output for isolated decoder tests only.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_music_new(
    stream: *const c_char,
    start: usize,
    count: usize,
    silent: bool,
    volume: f64,
) -> *mut OkpMusic {
    if stream.is_null() || !volume.is_finite() {
        return ptr::null_mut();
    }
    let Ok(url) = unsafe { CStr::from_ptr(stream) }.to_str() else {
        return ptr::null_mut();
    };
    AlbumPlayer::open(url, start, count, silent, volume)
        .map_or(ptr::null_mut(), |p| Box::into_raw(Box::new(OkpMusic(p))))
}

/// Open a freshly authorized recording paused at the public queue's position.
///
/// # Safety
/// Stream must be null or a valid NUL-terminated one-use music grant.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_music_open_paused(
    stream: *const c_char,
    start: usize,
    count: usize,
    position: f64,
    volume: f64,
) -> *mut OkpMusic {
    if stream.is_null() || !volume.is_finite() {
        return ptr::null_mut();
    }
    let Ok(url) = unsafe { CStr::from_ptr(stream) }.to_str() else {
        return ptr::null_mut();
    };
    AlbumPlayer::open_at(url, start, count, false, volume, Some(position))
        .map_or(ptr::null_mut(), |p| Box::into_raw(Box::new(OkpMusic(p))))
}

fn perform(p: &mut AlbumPlayer, req: &Value) -> Option<Value> {
    let op = req["op"].as_str()?;
    match op {
        "append" => {
            let index = usize::try_from(req["index"].as_u64()?).ok()?;
            let stream = req["stream"].as_str()?;
            // A grant can arrive behind a queue change on the serial worker.
            if p.next_request() != Some(index) {
                okp_core::jellyfin::discard_music_stream(stream);
            } else if !p.append(index, stream) {
                okp_core::jellyfin::discard_music_stream(stream);
                return None;
            }
        }
        "retry" => {
            let stream = req["stream"].as_str()?;
            // The listener can have gone on before this grant arrived.
            if !p.retry(stream) {
                okp_core::jellyfin::discard_music_stream(stream);
            }
        }
        "edit" => {
            let edit = match req["action"].as_str()? {
                "playNext" => AlbumEdit::PlayNext,
                "moveToEnd" => AlbumEdit::MoveToEnd,
                "remove" => AlbumEdit::Remove,
                _ => return None,
            };
            p.edit(
                usize::try_from(req["current"].as_u64()?).ok()?,
                usize::try_from(req["target"].as_u64()?).ok()?,
                edit,
            )
            .ok()?;
        }
        "pause" => p.set_paused(req["paused"].as_bool()?).ok()?,
        "toggle" => p.toggle().ok()?,
        "seek" => p.seek(req["seconds"].as_f64()?).ok()?,
        "volume" => p.set_volume(req["volume"].as_f64()?).ok()?,
        "state" => {}
        _ => return None,
    }
    let s = p.state().ok()?;
    let order = matches!(op, "edit" | "pause").then(|| p.queue().order());
    Some(
        json!({"order":order,"prepared":p.queue().prepared(),"index":s.index,"next":s.next,"position":s.position,"paused":s.paused,
        "codec":s.codec,"finished":s.finished,"failed":s.failed,"broken":s.broken.then_some(okp_core::jellyfin::SONG_BROKE_OFF)}),
    )
}

/// # Safety
/// Caller must serialize use of the live player, including destruction.
/// Request must be null or valid NUL-terminated JSON. Free with okp_string_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_music_request(
    player: *mut OkpMusic,
    request: *const c_char,
) -> *mut c_char {
    let Some(p) = (unsafe { player.as_mut() }) else {
        return ptr::null_mut();
    };
    if request.is_null() {
        return ptr::null_mut();
    }
    let bytes = unsafe { CStr::from_ptr(request) }.to_bytes();
    serde_json::from_slice(bytes)
        .ok()
        .and_then(|r| perform(&mut p.0, &r))
        .and_then(|v| CString::new(v.to_string()).ok())
        .map_or(ptr::null_mut(), CString::into_raw)
}

/// Give back a grant that no player was given: the listener has gone on before it arrived.
///
/// # Safety
/// Stream must be null or valid NUL-terminated text.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_music_discard(stream: *const c_char) {
    if !stream.is_null()
        && let Ok(stream) = unsafe { CStr::from_ptr(stream) }.to_str()
    {
        okp_core::jellyfin::discard_music_stream(stream);
    }
}

/// # Safety
/// Player must be null or an exclusively owned handle from okp_music_new.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_music_free(player: *mut OkpMusic) {
    if !player.is_null() {
        drop(unsafe { Box::from_raw(player) });
    }
}

/// Exchange an album checkpoint with the main session. No decoder URL is stored.
///
/// # Safety
/// The live session must outlast the call. Request is NUL-terminated JSON.
/// Free a non-null reply with okp_string_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_session_album_handoff(
    session: *const crate::session::OkpSession,
    request: *const c_char,
) -> *mut c_char {
    if session.is_null() || request.is_null() {
        return ptr::null_mut();
    }
    let bytes = unsafe { CStr::from_ptr(request) }.to_bytes();
    unsafe { &*session }
        .session()
        .album_handoff(bytes)
        .and_then(|s| CString::new(s).ok())
        .map_or(ptr::null_mut(), CString::into_raw)
}
