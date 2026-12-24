//! The YouTube page of [`okp_core::youtube_page`] behind one JSON request call.
use okp_core::url_start::split_start_time;
use okp_core::youtube_page::YoutubePage;
use std::ffi::{CStr, CString, c_char};
use std::ptr;

pub struct OkpYoutube(YoutubePage);

/// Open the page's saved lists in `directory`.
///
/// # Safety
/// `directory` must be null or a valid NUL-terminated path.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_youtube_new(
    directory: *const c_char,
    private_session: bool,
) -> *mut OkpYoutube {
    if directory.is_null() {
        return ptr::null_mut();
    }
    match unsafe { CStr::from_ptr(directory) }.to_str() {
        Ok(path) if !path.is_empty() => Box::into_raw(Box::new(OkpYoutube(YoutubePage::new(
            path,
            private_session,
        )))),
        _ => ptr::null_mut(),
    }
}

/// Answer one request. `fetch` waits for the network; calls may overlap.
///
/// # Safety
/// `page` must be null or a live handle, not freed during the call. `request`
/// must be null or valid NUL-terminated JSON. Free the reply with okp_string_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_youtube_request(
    page: *const OkpYoutube,
    request: *const c_char,
) -> *mut c_char {
    let Some(page) = (unsafe { page.as_ref() }) else {
        return ptr::null_mut();
    };
    if request.is_null() {
        return ptr::null_mut();
    }
    let reply = page
        .0
        .request(unsafe { CStr::from_ptr(request) }.to_bytes());
    CString::new(reply.to_string()).map_or(ptr::null_mut(), CString::into_raw)
}

/// # Safety
/// `page` must be null or a handle from okp_youtube_new that no call still uses.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_youtube_free(page: *mut OkpYoutube) {
    if !page.is_null() {
        drop(unsafe { Box::from_raw(page) });
    }
}

/// The second a page address asks to start at (`t=`, `start=`, `#t=`), as
/// [`split_start_time`] reads it. Returns false, leaving `seconds` alone, for an
/// address without one.
///
/// # Safety
/// `url` must be null or a valid NUL-terminated string, and `seconds` null or a
/// writable `f64`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_url_start_time(url: *const c_char, seconds: *mut f64) -> bool {
    if url.is_null() || seconds.is_null() {
        return false;
    }
    let Some(start) = (unsafe { CStr::from_ptr(url) })
        .to_str()
        .ok()
        .and_then(|url| split_start_time(url).start)
    else {
        return false;
    };
    unsafe { seconds.write(start) };
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_start_time_of_an_address_crosses_the_c_abi() {
        let mut seconds = -1.0;
        let mut start = |url: &CStr| {
            unsafe { okp_url_start_time(url.as_ptr(), &mut seconds) }.then_some(seconds)
        };
        assert_eq!(
            start(c"https://youtu.be/fixture0001?t=1h2m3s"),
            Some(3723.0)
        );
        assert_eq!(start(c"https://youtu.be/fixture0001"), None);
        assert_eq!(start(c"\xff"), None);
        assert!(!unsafe { okp_url_start_time(ptr::null(), ptr::null_mut()) });
    }
}
