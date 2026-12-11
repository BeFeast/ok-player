//! The exact-volume field's input rules for the macOS shell: `okp_core::volume`.

use std::ffi::{CStr, c_char};

use okp_core::volume::{parse_readout, sanitize_entry};

use crate::c_text::copy_text;

/// Write what typing `text` leaves in the exact-volume field
/// ([`sanitize_entry`]) into `buffer`, NUL-terminated. Returns the bytes needed
/// including the NUL; 0 when `text` is null or not UTF-8.
///
/// # Safety
/// `text` must be a valid NUL-terminated C string and `buffer` must point to
/// `capacity` writable bytes (or be null with `capacity` 0).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_volume_entry_sanitize(
    text: *const c_char,
    buffer: *mut c_char,
    capacity: usize,
) -> usize {
    if text.is_null() {
        return 0;
    }
    let Ok(text) = (unsafe { CStr::from_ptr(text) }).to_str() else {
        return 0;
    };
    unsafe { copy_text(&sanitize_entry(text), buffer, capacity) }
}

/// The level a committed exact-volume entry asks for, clamped to the volume
/// range ([`parse_readout`]). Returns false, leaving `level` alone, for an entry
/// that is not a number.
///
/// # Safety
/// `text` must be a valid NUL-terminated C string and `level` a writable `f64`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_volume_entry_level(text: *const c_char, level: *mut f64) -> bool {
    if text.is_null() || level.is_null() {
        return false;
    }
    let Some(value) = (unsafe { CStr::from_ptr(text) })
        .to_str()
        .ok()
        .and_then(|text| parse_readout(&sanitize_entry(text)))
    else {
        return false;
    };
    unsafe { level.write(value) };
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    fn sanitized(text: &str) -> String {
        let text = CString::new(text).unwrap();
        let mut buffer = [0 as c_char; 16];
        let needed =
            unsafe { okp_volume_entry_sanitize(text.as_ptr(), buffer.as_mut_ptr(), buffer.len()) };
        assert!(needed <= buffer.len());
        unsafe { CStr::from_ptr(buffer.as_ptr()) }
            .to_str()
            .unwrap()
            .to_owned()
    }

    fn level(text: &str) -> Option<f64> {
        let text = CString::new(text).unwrap();
        let mut value = -1.0;
        unsafe { okp_volume_entry_level(text.as_ptr(), &mut value) }.then_some(value)
    }

    #[test]
    fn the_field_rules_cross_the_c_abi() {
        assert_eq!(sanitized("10dsd0"), "100");
        assert_eq!(sanitized("4x2,5"), "42.5");
        assert_eq!(level("42.5"), Some(42.5));
        assert_eq!(level("40%"), Some(40.0));
        assert_eq!(level("999"), Some(130.0), "clamped to the volume range");
        assert_eq!(level("loud"), None);
        assert_eq!(level(""), None);
    }
}
