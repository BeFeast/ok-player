//! UTF-16 subtitle files on the Mac.
//!
//! libmpv leaves UTF-16 to FFmpeg, whose text reader spoils the first letter of each line that is
//! not a Latin one: «Вы» comes out as «Ðы». Under this name of the encoding libmpv converts the
//! file itself. It reads the option when it opens a file, which `sub-add` does before it returns.

use std::ffi::CString;
use std::io::Read;
use std::path::Path;
use std::ptr;

use libc::c_int;
use okp_core::subtitle_sidecars;

use crate::ffi;
use crate::player::{MpvError, RawReader, TrackKind, path_to_cstring};

const OPTION: &str = "options/sub-codepage";

/// Run `add`, which opens the subtitle file at `path` before it returns.
pub(crate) fn adding<T>(reader: &RawReader, path: &Path, add: impl FnOnce() -> T) -> T {
    let usual = charset(path).and_then(|charset| {
        let usual = reader.get_string(OPTION).ok().flatten()?;
        reader.set_string_property(OPTION, charset).ok()?;
        Some(usual)
    });
    let result = add();
    if let Some(usual) = usual
        && let Err(error) = reader.set_string_property(OPTION, &usual)
    {
        eprintln!("[okp-mpv] could not restore the subtitle encoding: {error}");
    }
    result
}

/// The title and language of a file the viewer adds; no title leaves it to libmpv, which takes the
/// name of the file. Reads no file.
pub(crate) fn names(reader: &RawReader, path: &Path) -> (String, String) {
    let get = |name| reader.get_string(name).ok().flatten();
    let media = get("path");
    subtitle_sidecars::named(media.as_deref().map(Path::new), path).map_or_else(
        Default::default,
        |(title, language)| {
            let preferred = get("options/slang").unwrap_or_default();
            (title, language.code(&preferred).to_owned())
        },
    )
}

/// Add a file and select it, or select the track that is there from it.
pub(crate) fn add(reader: &RawReader, path: &Path) -> Result<c_int, MpvError> {
    let file = path_to_cstring(path)?;
    let (title, language) = names(reader, path);
    let (title, language) = (CString::new(title)?, CString::new(language)?);
    let mut args = [
        c"sub-add".as_ptr(),
        file.as_ptr(),
        c"cached".as_ptr(),
        title.as_ptr(),
        language.as_ptr(),
        ptr::null(),
    ];
    if title.is_empty() {
        args[3] = ptr::null();
    }
    Ok(adding(reader, path, || unsafe {
        ffi::mpv_command(reader.handle().as_ptr(), args.as_ptr())
    }))
}

/// libmpv has loaded a file it was asked for in the background, where the encoding cannot be named
/// for one file. A UTF-16 one is loaded once more.
pub(crate) fn loaded(reader: &RawReader, path: &Path) {
    if charset(path).is_none() {
        return;
    }
    let track = reader.tracks().ok().and_then(|tracks| {
        tracks.into_iter().find(|track| {
            track.kind == TrackKind::Subtitle
                && track.external_filename.as_deref().map(Path::new) == Some(path)
        })
    });
    let Some(track) = track else { return };
    let again = reader
        .command(&["sub-remove", &track.id.to_string()])
        .and_then(|()| add(reader, path));
    if !matches!(again, Ok(0..)) {
        eprintln!("[okp-mpv] could not load a UTF-16 subtitle file again");
    }
}

/// `+` tells libmpv not to look at the byte order mark again.
fn charset(path: &Path) -> Option<&'static str> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let mut mark = [0; 2];
    std::fs::File::open(path).ok()?.read_exact(&mut mark).ok()?;
    match mark {
        [0xff, 0xfe] => Some("+UCS-2LE"),
        [0xfe, 0xff] => Some("+UCS-2BE"),
        _ => None,
    }
}
