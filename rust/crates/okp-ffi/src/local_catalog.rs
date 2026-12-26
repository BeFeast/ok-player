//! Blocking, per-profile local folder access. The caller owns the background
//! queue. Changing privacy is safe while a request is running.

use okp_core::local_catalog::LocalCatalog;
use std::ffi::{CStr, CString, c_char};
use std::path::Path;
use std::ptr;

pub struct OkpLocalCatalog(LocalCatalog);

/// A new catalog defaults to private mode. No directories are scanned here.
///
/// # Safety
/// `config_dir` must be null or a valid NUL-terminated UTF-8 path.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_local_catalog_new(config_dir: *const c_char) -> *mut OkpLocalCatalog {
    if config_dir.is_null() {
        return ptr::null_mut();
    }
    let Some(catalog) = unsafe { CStr::from_ptr(config_dir) }
        .to_str()
        .ok()
        .and_then(|path| LocalCatalog::new(Path::new(path)))
    else {
        return ptr::null_mut();
    };
    Box::into_raw(Box::new(OkpLocalCatalog(catalog)))
}

/// # Safety
/// `catalog` must be null or a live handle. Only one caller may change privacy.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_local_catalog_set_private(
    catalog: *const OkpLocalCatalog,
    enabled: bool,
) {
    if let Some(catalog) = unsafe { catalog.as_ref() } {
        catalog.0.set_private(enabled);
    }
}

/// Serialize requests for a given profile. Never log the JSON. Free a
/// non-null response with `okp_string_free`.
///
/// # Safety
/// `catalog` must be null or a live handle, `request` null or a valid
/// NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_local_catalog_request(
    catalog: *const OkpLocalCatalog,
    request: *const c_char,
) -> *mut c_char {
    let Some(catalog) = (unsafe { catalog.as_ref() }) else {
        return ptr::null_mut();
    };
    if request.is_null() {
        return ptr::null_mut();
    }
    let bytes = unsafe { CStr::from_ptr(request) }.to_bytes();
    let response = catalog.0.request(bytes);
    CString::new(response.to_string()).map_or(ptr::null_mut(), CString::into_raw)
}

/// # Safety
/// `catalog` must be null or a live handle, with no calls still in flight.
/// Release each handle only once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_local_catalog_free(catalog: *mut OkpLocalCatalog) {
    if !catalog.is_null() {
        drop(unsafe { Box::from_raw(catalog) });
    }
}

/// Whether a single launch file should discover the rest of its series.
///
/// # Safety
/// `path` must be null or a valid NUL-terminated UTF-8 path.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_is_episode_path(path: *const c_char) -> bool {
    !path.is_null()
        && unsafe { CStr::from_ptr(path) }
            .to_str()
            .is_ok_and(|path| okp_core::local_catalog::is_episode_path(Path::new(path)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn episode_discovery_uses_the_file_name_and_ignores_the_parent_directory() {
        unsafe {
            assert!(okp_is_episode_path(c"/Show/S01E01.mp4".as_ptr()));
            assert!(okp_is_episode_path(c"/Show/Show - 2x03.mkv".as_ptr()));
            assert!(!okp_is_episode_path(c"/Show/S01E01/Film.mkv".as_ptr()));
            assert!(!okp_is_episode_path(c"/Movies/Film.1920x1080.mkv".as_ptr()));
            assert!(!okp_is_episode_path(ptr::null()));
        }
    }

    /// The answer to `action` for `folder`, as a shell gets it.
    fn ask(catalog: *const OkpLocalCatalog, action: &str, folder: &Path) -> serde_json::Value {
        let request = serde_json::json!({"action": action, "path": folder});
        let request = CString::new(request.to_string()).unwrap();
        unsafe {
            let reply = okp_local_catalog_request(catalog, request.as_ptr());
            let answer = serde_json::from_slice(CStr::from_ptr(reply).to_bytes()).unwrap();
            crate::okp_string_free(reply);
            answer
        }
    }

    #[test]
    fn folders_are_kept_outside_a_private_session_and_left_alone_in_one() {
        let root = tempfile::tempdir().unwrap();
        let [profile, films, secret] = ["profile", "films", "secret"].map(|name| {
            let folder = root.path().join(name);
            std::fs::create_dir(&folder).unwrap();
            // Windows keeps a folder as it was chosen, the others by its real path.
            if cfg!(windows) {
                folder
            } else {
                folder.canonicalize().unwrap()
            }
        });
        let profile = CString::new(profile.to_str().unwrap()).unwrap();
        let kept = |answer: &serde_json::Value| answer["folders"].as_array().map(Vec::len);
        unsafe {
            let catalog = okp_local_catalog_new(profile.as_ptr());
            assert!(ask(catalog, "choose", &films)["error"].is_string());
            okp_local_catalog_set_private(catalog, false);
            assert_eq!(kept(&ask(catalog, "choose", &films)), Some(1));

            okp_local_catalog_set_private(catalog, true);
            assert!(ask(catalog, "choose", &secret)["error"].is_string());
            assert!(ask(catalog, "forget", &films)["error"].is_string());
            okp_local_catalog_free(catalog);

            // The next start.
            let catalog = okp_local_catalog_new(profile.as_ptr());
            okp_local_catalog_set_private(catalog, false);
            let after = ask(catalog, "forget", &secret);
            assert_eq!(kept(&after), Some(1), "{after}");
            assert_eq!(after["folders"][0]["path"], serde_json::json!(films));
            okp_local_catalog_free(catalog);
        }
    }

    #[test]
    fn folder_access_requires_an_explicit_profile_and_handle() {
        unsafe {
            assert!(okp_local_catalog_new(ptr::null()).is_null());
            assert!(okp_local_catalog_new(c"relative".as_ptr()).is_null());
            assert!(okp_local_catalog_request(ptr::null(), c"{}".as_ptr()).is_null());
            okp_local_catalog_free(ptr::null_mut());
        }
    }
}
