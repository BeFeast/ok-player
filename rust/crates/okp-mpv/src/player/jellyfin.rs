//! Give the engine the shared core's `okpjellyfin://` stream protocol.

use super::{MpvError, check};
use crate::ffi::mpv_handle;
use okp_core::jellyfin::mpv_stream::{self, OpenReadOnly};
use std::ffi::{c_char, c_int, c_void};
use std::ptr::NonNull;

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
