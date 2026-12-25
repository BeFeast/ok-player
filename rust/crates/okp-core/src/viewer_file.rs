//! A file with something of the viewer's that is read at the start and later replaced as a whole.
//! What could not be read is never lost to such a replacement: a file that cannot be read now, or
//! that a newer player wrote, is left alone, and a damaged one is copied beside itself first.

use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// Why the player runs with defaults although the file is there.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileProblem {
    /// It cannot be read now. It may be later.
    Unread,
    /// What is in it makes no sense.
    Damaged,
    /// A newer player wrote it.
    Newer,
}

/// What is in a file. An error of reading it stays an [`io::Error`].
#[derive(Debug)]
pub(crate) enum Found<T> {
    Missing,
    Known(T),
    Damaged,
    Newer,
}

/// Read `path` and let `parse` say what its bytes are.
pub(crate) fn read<T>(path: &Path, parse: impl FnOnce(&[u8]) -> Found<T>) -> io::Result<Found<T>> {
    let mut tries = 0;
    loop {
        return match fs::read(path) {
            // An editor may have put a byte order mark before the text.
            Ok(bytes) => Ok(parse(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))),
            // A link whose target is away is not a first start.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if path.symlink_metadata().is_ok() {
                    Err(error)
                } else {
                    Ok(Found::Missing)
                }
            }
            Err(error) if crate::queue_resume::refused_for_now(&error, &mut tries) => continue,
            Err(error) => Err(error),
        };
    }
}

pub(crate) fn written_by_a_newer_player() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "the file was written by a newer OK Player",
    )
}

/// Copy a damaged file to `name.unreadable-seconds`, the name History uses too. A copy with the
/// same bytes is enough, and an earlier one is never replaced. On an error the file must stay.
pub(crate) fn keep_copy(path: &Path) -> io::Result<()> {
    let bytes = fs::read(path)?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".unreadable-");
    let kept = fs::read_dir(parent).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            entry
                .file_name()
                .as_encoded_bytes()
                .starts_with(name.as_encoded_bytes())
                && fs::read(entry.path()).is_ok_and(|copy| copy == bytes)
        })
    });
    if kept {
        return Ok(());
    }
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |age| age.as_secs());
    name.push(seconds.to_string());
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    staged.write_all(&bytes)?;
    staged.as_file().sync_all()?;
    let mut candidate = name.clone();
    for number in 1.. {
        match staged.persist_noclobber(parent.join(&candidate)) {
            Ok(_) => return Ok(()),
            Err(refusal) if refusal.error.kind() == io::ErrorKind::AlreadyExists => {
                staged = refusal.file;
                candidate.clone_from(&name);
                candidate.push(format!("-{number}"));
            }
            Err(refusal) => return Err(refusal.error),
        }
    }
    unreachable!("the numbers do not end")
}
