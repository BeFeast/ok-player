//! Blocking projection of the per-profile playlist library. The core owns
//! validation, canonical identities, concurrent edits and atomic persistence.
use okp_core::playlist_library::{
    PlaylistEntry, PlaylistLibrary, preview_original, refused_entries, valid_label,
};
use okp_core::url_resolver::ResolveControl;
use serde_json::Value;
use std::ffi::{CStr, CString, c_char};
use std::io::{self, ErrorKind};
use std::path::Path;
use std::ptr;

fn perform(library: &PlaylistLibrary, bytes: &[u8]) -> io::Result<Vec<u8>> {
    let mut request: Value = serde_json::from_slice(bytes).map_err(|_| ErrorKind::InvalidInput)?;
    let fields = request.as_object().ok_or(ErrorKind::InvalidInput)?.len();
    let entries = |value: &mut Value| {
        serde_json::from_value::<Vec<PlaylistEntry>>(value.take())
            .map_err(|_| ErrorKind::InvalidInput)
    };
    let id = |value: &Value| {
        value
            .as_str()
            .ok_or(ErrorKind::InvalidInput)?
            .parse()
            .map_err(|_| ErrorKind::InvalidInput)
    };
    let invalid = ErrorKind::InvalidInput;
    match request["op"].as_str() {
        Some("load") if fields == 1 => Ok(serde_json::to_vec(&library.list()?)?),
        Some("saveOriginal") if fields == 3 => {
            let label = request["label"].as_str().ok_or(invalid)?;
            let url = request["url"].as_str().ok_or(invalid)?;
            Ok(serde_json::to_vec(&library.save_original(label, url)?)?)
        }
        Some("saveSnapshot") if fields == 3 => {
            let items = entries(&mut request["entries"])?;
            let label = request["label"].as_str().ok_or(invalid)?;
            Ok(serde_json::to_vec(&library.save_snapshot(label, &items)?)?)
        }
        Some("replaceSnapshot") if fields == 3 => {
            let items = entries(&mut request["entries"])?;
            library.replace_snapshot(id(&request["id"])?, &items)?;
            Ok(b"true".to_vec())
        }
        Some("appendSnapshot") if fields == 3 => {
            let items = entries(&mut request["entries"])?;
            library.append_snapshot(id(&request["id"])?, &items)?;
            Ok(b"true".to_vec())
        }
        Some("rename") if fields == 3 => {
            let label = request["label"].as_str().ok_or(invalid)?;
            library.rename(id(&request["id"])?, label)?;
            Ok(b"true".to_vec())
        }
        Some("refusedEntries") if fields == 2 => {
            let items = entries(&mut request["entries"])?;
            Ok(serde_json::to_vec(&refused_entries(&items))?)
        }
        Some("remove") if fields == 2 => {
            library.remove(id(&request["id"])?)?;
            Ok(b"true".to_vec())
        }
        _ => Err(invalid.into()),
    }
}

/// Whether a candidate display label can be saved in the playlist library.
///
/// # Safety
/// `label` must be null or a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_playlist_valid_label(label: *const c_char) -> bool {
    !label.is_null()
        && unsafe { CStr::from_ptr(label) }
            .to_str()
            .is_ok_and(valid_label)
}

/// Execute one explicit playlist operation on a background worker. Load returns
/// an array, each save a UUID, replace, append, rename and remove true, refusedEntries
/// the positions of the entries a save would be rejected for. Errors return a JSON
/// object with a stable code. Never log the request or response. Release any
/// non-null response with `okp_string_free`.
///
/// # Safety
/// Each pointer must be null or a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_playlist_library_request(
    config_dir: *const c_char,
    request: *const c_char,
) -> *mut c_char {
    if config_dir.is_null() || request.is_null() {
        return ptr::null_mut();
    }
    let Some(library) = unsafe { CStr::from_ptr(config_dir) }
        .to_str()
        .ok()
        .and_then(|path| PlaylistLibrary::new(Path::new(path)))
    else {
        return ptr::null_mut();
    };
    let bytes = unsafe { CStr::from_ptr(request) }.to_bytes();
    let reply = perform(&library, bytes).unwrap_or_else(|error| {
        let code = match error.kind() {
            ErrorKind::InvalidInput => "invalidInput",
            ErrorKind::InvalidData => "invalidData",
            ErrorKind::NotFound => "missing",
            _ => "unavailable",
        };
        serde_json::json!({ "error": code })
            .to_string()
            .into_bytes()
    });
    CString::new(reply).map_or(ptr::null_mut(), CString::into_raw)
}

pub struct OkpPlaylistPreview(pub(crate) ResolveControl);

/// A single cancelable lookup, independent of the active playback session.
#[unsafe(no_mangle)]
pub extern "C" fn okp_playlist_preview_new() -> *mut OkpPlaylistPreview {
    Box::into_raw(Box::new(OkpPlaylistPreview(ResolveControl::new())))
}

/// Read the current entries in a public or unlisted playlist. Run on a
/// worker. The data directory is the app's own session data folder. Never
/// log the result. Free non-null JSON with `okp_string_free`.
///
/// # Safety
/// `preview` must be null or a live, single-use handle. The other pointers
/// must be null or valid NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_playlist_preview_request(
    preview: *const OkpPlaylistPreview,
    data_dir: *const c_char,
    url: *const c_char,
) -> *mut c_char {
    let Some(preview) = (unsafe { preview.as_ref() }) else {
        return ptr::null_mut();
    };
    if data_dir.is_null() || url.is_null() || preview.0.is_cancelled() {
        return ptr::null_mut();
    }
    let Ok(directory) = unsafe { CStr::from_ptr(data_dir) }.to_str() else {
        return ptr::null_mut();
    };
    let Ok(url) = unsafe { CStr::from_ptr(url) }.to_str() else {
        return ptr::null_mut();
    };
    let reply = match preview_original(Path::new(directory), url, &preview.0) {
        Ok(entries) => serde_json::to_vec(&entries),
        Err(error) => serde_json::to_vec(&serde_json::json!({ "error": error })),
    };
    reply
        .ok()
        .and_then(|bytes| CString::new(bytes).ok())
        .map_or(ptr::null_mut(), CString::into_raw)
}

/// # Safety
/// A null or live handle. May overlap its request.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_playlist_preview_cancel(preview: *const OkpPlaylistPreview) {
    if let Some(preview) = unsafe { preview.as_ref() } {
        preview.0.cancel();
    }
}

/// # Safety
/// A null or live handle with no callers remaining. Release only once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_playlist_preview_free(preview: *mut OkpPlaylistPreview) {
    if !preview.is_null() {
        drop(unsafe { Box::from_raw(preview) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn null_and_relative_profiles_cannot_mutate_the_library() {
        let cmd = cr#"{"op":"load"}"#.as_ptr();
        unsafe {
            assert!(okp_playlist_library_request(ptr::null(), cmd).is_null());
            assert!(okp_playlist_library_request(c"relative".as_ptr(), cmd).is_null());
            assert!(okp_playlist_library_request(c".".as_ptr(), ptr::null()).is_null());
        }
    }

    #[test]
    fn cancelled_preview_ignores_even_a_valid_page() {
        unsafe {
            let handle = okp_playlist_preview_new();
            okp_playlist_preview_cancel(handle);
            assert!(
                okp_playlist_preview_request(
                    handle,
                    c".".as_ptr(),
                    c"https://www.youtube.com/playlist?list=PL123".as_ptr(),
                )
                .is_null()
            );
            okp_playlist_preview_free(handle);
        }
    }

    #[test]
    fn invalid_requests_return_owned_redacted_error_codes() {
        let path = std::env::current_dir().unwrap();
        let dir = CString::new(path.to_str().unwrap()).unwrap();
        for cmd in [
            c"\xff",
            cr#"{"op":"remove","id":"broken"}"#,
            cr#"{"op":"saveOriginal","label":"Secret","url":"file://private"}"#,
            cr#"{"op":"saveSnapshot","label":"Secret","entries":[{"token":"private"}]}"#,
            cr#"{"op":"load","unexpected":true}"#,
        ] {
            unsafe {
                let reply = okp_playlist_library_request(dir.as_ptr(), cmd.as_ptr());
                assert!(!reply.is_null());
                assert_eq!(CStr::from_ptr(reply), cr#"{"error":"invalidInput"}"#);
                crate::okp_string_free(reply);
            }
        }
    }

    #[test]
    fn playlist_label_check_uses_the_storage_rules() {
        for rejected in [
            c"What does https:// mean?",
            c"token=example",
            c"Password=example",
            c"title\nnext",
        ] {
            assert!(!unsafe { okp_playlist_valid_label(rejected.as_ptr()) });
        }
        let long = CString::new("x".repeat(513)).unwrap();
        assert!(!unsafe { okp_playlist_valid_label(long.as_ptr()) });
        assert!(!unsafe { okp_playlist_valid_label(ptr::null()) });
        assert!(unsafe { okp_playlist_valid_label(c"First video".as_ptr()) });
    }
}
