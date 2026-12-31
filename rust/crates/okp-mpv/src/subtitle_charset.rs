//! UTF-16 subtitle files on macOS and Linux.
//!
//! libmpv leaves UTF-16 to FFmpeg, whose text reader spoils the first letter of each line that is
//! not a Latin one: «Вы» comes out as «Ðы». Under this name of the encoding libmpv converts the
//! file itself. It reads the option when it opens a file, which `sub-add` does before it returns.

use std::ffi::{CStr, CString};
use std::io::Read;
use std::path::Path;
use std::ptr;

use libc::c_int;
use okp_core::subtitle_sidecars;

use crate::ffi;
use crate::player::{MpvError, RawReader, TrackKind, path_to_cstring};

const OPTION: &str = "options/sub-codepage";
/// More than any subtitle file has.
const LARGEST: u64 = 64 << 20;

/// On Linux the window can have several imports in flight. Changing the global
/// sub-codepage for one would also change how the others are read. Give mpv
/// an anonymous UTF-8 copy only for a regular UTF-16 SubRip file. A pipe must
/// have just one reader, libmpv. This function runs off the window and pump.
#[cfg(target_os = "linux")]
pub(crate) fn utf8_copy(path: &Path) -> std::io::Result<Option<(String, std::fs::File)>> {
    use std::io::Write;
    use std::os::fd::{AsRawFd, FromRawFd};

    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("srt"))
        || !std::fs::metadata(path).is_ok_and(|meta| meta.is_file())
    {
        return Ok(None);
    }
    let mut file = std::fs::File::open(path)?;
    let mut mark = [0; 2];
    if file.read_exact(&mut mark).is_err() || !matches!(mark, [0xff, 0xfe] | [0xfe, 0xff]) {
        return Ok(None);
    }
    let mut bytes = mark.to_vec();
    file.take(LARGEST).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LARGEST {
        return Err(std::io::Error::other("UTF-16 subtitle file too large"));
    }
    // SAFETY: the name is a static C string. A successful call returns a
    // fresh descriptor owned exclusively by the File below.
    let fd = unsafe { libc::memfd_create(c"subtitle.srt".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut copy = unsafe { std::fs::File::from_raw_fd(fd) };
    copy.write_all(okp_core::subtitle_text::decode(&bytes).as_bytes())?;
    Ok(Some((format!("/proc/self/fd/{}", copy.as_raw_fd()), copy)))
}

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
    if let Some((title, language)) = okp_core::youtube_captions::named(path) {
        return (title.to_owned(), language);
    }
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
    adding_as(reader, path, c"cached")
}

/// The track of a file that was added to this media before it was loaded once more. It is added
/// without a change of what is selected, unless it is there already. None when it does not open.
pub(crate) fn give_back(reader: &RawReader, path: &Path) -> Result<Option<i64>, MpvError> {
    let there = || -> Result<Option<i64>, MpvError> {
        let mut tracks = reader.tracks()?.into_iter();
        let track = tracks.find(|track| {
            track.kind == TrackKind::Subtitle
                && track.external_filename.as_deref().map(Path::new) == Some(path)
        });
        Ok(track.map(|track| track.id))
    };
    if let Some(id) = there()? {
        return Ok(Some(id));
    }
    adding_as(reader, path, c"auto")?;
    there()
}

fn adding_as(reader: &RawReader, path: &Path, flag: &CStr) -> Result<c_int, MpvError> {
    let file = path_to_cstring(path)?;
    let (title, language) = names(reader, path);
    let (title, language) = (CString::new(title)?, CString::new(language)?);
    let mut args = [
        c"sub-add".as_ptr(),
        file.as_ptr(),
        flag.as_ptr(),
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
/// for one file. A UTF-16 one is loaded once more, and only then the spoiled track goes. `cached`
/// would give that same track again.
///
/// The volume of the file can stop responding at any time, so this runs on a thread of its own.
pub(crate) fn load_again(reader: &RawReader, path: &Path, read: fn(&Path) -> bool) {
    if !read(path) {
        return;
    }
    let of_file = || {
        let tracks = reader.tracks().unwrap_or_default();
        tracks.into_iter().filter(|track| {
            track.kind == TrackKind::Subtitle
                && track.external_filename.as_deref().map(Path::new) == Some(path)
        })
    };
    // Another film may play by now, or the viewer may have turned to another track.
    let Some(spoiled) = of_file().next() else {
        return;
    };
    let flag = if spoiled.selected { c"select" } else { c"auto" };
    let added = adding_as(reader, path, flag);
    if matches!(added, Ok(0..)) && of_file().count() > 1 {
        let _ = reader.command(&["sub-remove", &spoiled.id.to_string()]);
    } else {
        eprintln!("[okp-mpv] could not load a UTF-16 subtitle file again");
    }
}

/// Whether the file is in UTF-16. It is read to its end, so a volume that does not respond holds
/// this read and not the one of libmpv, during which the encoding is named for every file.
pub(crate) fn is_utf_16(path: &Path) -> bool {
    charset(path).is_some()
        && std::fs::File::open(path)
            .and_then(|file| std::io::copy(&mut file.take(LARGEST), &mut std::io::sink()))
            .is_ok()
}

/// `+` tells libmpv not to look at the byte order mark again.
fn charset(path: &Path) -> Option<&'static str> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    // Opening a pipe would wait for its writer.
    std::fs::metadata(path).ok().filter(|file| file.is_file())?;
    let mut mark = [0; 2];
    std::fs::File::open(path).ok()?.read_exact(&mut mark).ok()?;
    match mark {
        [0xff, 0xfe] => Some("+UCS-2LE"),
        [0xfe, 0xff] => Some("+UCS-2BE"),
        _ => None,
    }
}
