//! A file with something of the viewer's that is read at the start and later replaced as a whole.
//! What could not be read is never lost to such a replacement: a file that cannot be read now, or
//! that a newer player wrote, is left alone, and a damaged one is copied beside itself first.

use std::cmp::Reverse;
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

/// How many copies of damaged files stay beside one file: the largest and the latest. A file that
/// is damaged at every start leaves small copies, and the first one had all of the viewer's.
const COPIES: usize = 10;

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
            Ok(_) => {
                drop_old_copies(path, &parent.join(&candidate), parent);
                return Ok(());
            }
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

/// Remove the oldest copies of `path` above [`COPIES`]. Only names that [`keep_copy`] gives count.
/// `made` is the new one. It stays, for the clock may have been ahead when the others were made.
fn drop_old_copies(path: &Path, made: &Path, parent: &Path) {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return;
    };
    let age = |copy: &str| {
        let number = copy.strip_prefix(name)?.strip_prefix(".unreadable-")?;
        let (seconds, count) = number.split_once('-').unwrap_or((number, "0"));
        Some((seconds.parse::<u64>().ok()?, count.parse::<u64>().ok()?))
    };
    let mut copies: Vec<_> = fs::read_dir(parent)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let age = age(entry.file_name().to_str()?)?;
            Some((age, entry.metadata().ok()?.len(), entry.path()))
        })
        .filter(|(_, _, copy)| copy != made)
        .collect();
    copies.sort();
    // Of several of one size, the first that was made.
    let largest = copies
        .iter()
        .enumerate()
        .max_by_key(|(place, (_, size, _))| (*size, Reverse(*place)))
        .map(|(place, _)| place);
    if let Some(largest) = largest {
        copies.remove(largest);
    }
    for (_, _, old) in &copies[..copies.len().saturating_sub(COPIES - 2)] {
        let _ = fs::remove_file(old); // the next copy tries again
    }
}
