//! Give the engine the shared core's `okpjellyfin://` stream protocol.

use super::{MpvError, RawReader, check};
use crate::ffi;
use ffi::mpv_handle;
use okp_core::jellyfin::mpv_stream::{self, OpenReadOnly};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr::{self, NonNull};

#[cfg_attr(windows, link(name = "libmpv-2", kind = "raw-dylib"))]
unsafe extern "C" {
    fn mpv_stream_cb_add_ro(
        ctx: *mut c_void,
        protocol: *const c_char,
        user_data: *mut c_void,
        open_fn: OpenReadOnly,
    ) -> c_int;
}

pub(super) fn register(handle: NonNull<mpv_handle>) -> Result<(), MpvError> {
    // SAFETY: the instance is live and comes from the libmpv linked here.
    check(unsafe { mpv_stream::register(handle.as_ptr().cast(), mpv_stream_cb_add_ro) })
}

// A separate hook from on_preloaded, which runs after mpv has read the
// options for loading external audio and subtitles.
pub(crate) const LOAD_HOOK: u64 = 8;

pub(super) fn register_load_hook(handle: NonNull<mpv_handle>) {
    let result = unsafe { ffi::mpv_hook_add(handle.as_ptr(), LOAD_HOOK, c"on_load".as_ptr(), 0) };
    if result < 0 {
        eprintln!("[okp-mpv] could not register Jellyfin load hook ({result})");
    }
}

pub(crate) fn prepare_load(reader: &RawReader) {
    let Some(path) = reader.path() else {
        return;
    };
    if !okp_core::jellyfin::is_saved_playlist_stream(&path) {
        return;
    }
    let options = okp_core::jellyfin::load_options(&path, None);
    // The hook holds this load. A result for an entry that was replaced
    // must never write its options onto the replacement.
    if reader.path().as_deref() != Some(&path) {
        return;
    }
    for (name, value) in options {
        let result = match name {
            "aid" => reader.set_string_property("file-local-options/aid", &value),
            "sid" => reader.set_string_property("file-local-options/sid", &value),
            "audio-file" => set_file(reader, c"file-local-options/audio-files", &value),
            "sub-file" => set_file(reader, c"file-local-options/sub-files", &value),
            _ => continue,
        };
        if let Err(error) = result {
            eprintln!("[okp-mpv] could not apply Jellyfin track option {name}: {error}");
        }
    }
}

/// Use a list with one entry so mpv cannot split an opaque URL or a local path
/// at a path-list separator.
fn set_file(reader: &RawReader, property: &CStr, path: &str) -> Result<(), MpvError> {
    let path = CString::new(path)?;
    let mut value = ffi::mpv_node {
        value: ffi::mpv_node_value {
            string: path.as_ptr().cast_mut(),
        },
        format: ffi::MPV_FORMAT_STRING,
    };
    let mut list = ffi::mpv_node_list {
        num: 1,
        values: &mut value,
        keys: ptr::null_mut(),
    };
    let mut node = ffi::mpv_node {
        value: ffi::mpv_node_value { list: &mut list },
        format: ffi::MPV_FORMAT_NODE_ARRAY,
    };
    // SAFETY: the property and the entire node tree outlive this synchronous call.
    check(unsafe {
        ffi::mpv_set_property(
            reader.handle().as_ptr(),
            property.as_ptr(),
            ffi::MPV_FORMAT_NODE,
            (&mut node as *mut ffi::mpv_node).cast(),
        )
    })
}
