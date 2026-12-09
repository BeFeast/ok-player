//! Local paths on the session's JSON wire.
//!
//! The wire carries a path as a UTF-8 string. On Unix a file or folder name may
//! hold bytes that are not UTF-8: libmpv still plays such a file, but its string
//! form is lossy, so a session that turns the string back into a path looks next
//! to a file that does not exist (#1052). Such a path therefore travels as its
//! lossy display string plus its exact bytes, and [`decode`] rebuilds the
//! original path from the bytes. A path that is valid UTF-8 carries no bytes, so
//! the wire stays unchanged for it (macOS paths are always UTF-8).

use std::path::{Path, PathBuf};

/// The display string of `path` and, only when the path is not valid UTF-8,
/// its exact bytes.
pub fn encode(path: &Path) -> (String, Option<Vec<u8>>) {
    match path.to_str() {
        Some(text) => (text.to_owned(), None),
        None => (path.to_string_lossy().into_owned(), exact_bytes(path)),
    }
}

/// The path [`encode`] described: the exact bytes when present, otherwise the
/// display string.
pub fn decode(display: &str, bytes: Option<&[u8]>) -> PathBuf {
    bytes
        .and_then(path_from_bytes)
        .unwrap_or_else(|| PathBuf::from(display))
}

#[cfg(unix)]
fn exact_bytes(path: &Path) -> Option<Vec<u8>> {
    use std::os::unix::ffi::OsStrExt;
    Some(path.as_os_str().as_bytes().to_vec())
}

#[cfg(not(unix))]
fn exact_bytes(_path: &Path) -> Option<Vec<u8>> {
    None
}

#[cfg(unix)]
fn path_from_bytes(bytes: &[u8]) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
}

#[cfg(not(unix))]
fn path_from_bytes(bytes: &[u8]) -> Option<PathBuf> {
    std::str::from_utf8(bytes).ok().map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_path_carries_no_bytes() {
        let path = Path::new("/media/Песни/track.flac");
        let (display, bytes) = encode(path);
        assert_eq!(display, "/media/Песни/track.flac");
        assert_eq!(bytes, None);
        assert_eq!(decode(&display, bytes.as_deref()), path);
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_path_round_trips_through_its_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let raw: &[u8] = b"/media/caf\xe9/song.flac";
        let path = Path::new(std::ffi::OsStr::from_bytes(raw));
        let (display, bytes) = encode(path);
        assert_eq!(display, "/media/caf\u{fffd}/song.flac");
        assert_eq!(bytes.as_deref(), Some(raw));
        assert_eq!(decode(&display, bytes.as_deref()), path);
        // The display string alone names another file.
        assert_ne!(decode(&display, None), path);
    }
}
