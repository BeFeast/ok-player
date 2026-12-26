//! Naming a file without the `..` steps in its path.
//!
//! After a symbolic link `..` leads elsewhere than the text says, so the text
//! alone never decides: the file system is asked about the folder that the last
//! `..` leads to. Only [`folders`] and [`drop_parent_steps`] bound how long that
//! takes; the rest may wait for a slow volume.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// How long a list of files waits for the folders it is named through. Short
/// enough for a shell's own thread and for the save a shell makes when it closes.
///
/// A crate's own tests, which pass `cfg!(test)`, wait for the answer: a busy machine can
/// hold the thread that asks for longer than that. The wait ends with the last answer.
#[must_use]
pub const fn wait(in_tests: bool) -> Duration {
    if in_tests {
        Duration::from_secs(60)
    } else {
        Duration::from_millis(500)
    }
}

/// `path` cut after its last `..`, or `None` when it has none. Many files share
/// the first half, so a caller with a long list asks once per folder.
pub(crate) fn split(path: &Path) -> Option<(PathBuf, PathBuf)> {
    let parts: Vec<_> = path.components().collect();
    let last = parts
        .iter()
        .rposition(|part| *part == Component::ParentDir)?;
    let (steps, rest) = parts.split_at(last + 1);
    Some((steps.iter().collect(), rest.iter().collect()))
}

/// `steps` as its text reads.
pub(crate) fn as_written(steps: &Path) -> PathBuf {
    let mut plain = PathBuf::new();
    for part in steps.components() {
        if part == Component::ParentDir {
            plain.pop();
        } else {
            plain.push(part);
        }
    }
    plain
}

/// The folder `steps` leads to: as its text reads when that is the same folder,
/// otherwise its real path. `None` when it cannot be reached.
pub(crate) fn folder(steps: &Path) -> Option<PathBuf> {
    let real = steps.canonicalize().ok()?;
    let plain = as_written(steps);
    Some(if plain.canonicalize().is_ok_and(|folder| folder == real) {
        plain
    } else {
        real
    })
}

/// Where `steps` lead by `ask` (see [`folder`]), which is asked once per folder and
/// off the caller's thread. A folder that is gone, or that did not answer within
/// `wait`, is left out.
pub(crate) fn folders(
    steps: impl IntoIterator<Item = PathBuf>,
    wait: Duration,
    ask: impl Fn(&Path) -> Option<PathBuf> + Send + 'static,
) -> HashMap<PathBuf, PathBuf> {
    let mut seen = HashSet::new();
    let steps: Vec<PathBuf> = steps
        .into_iter()
        .filter(|steps| seen.insert(steps.clone()))
        .collect();
    let mut folders = HashMap::new();
    if steps.is_empty() {
        return folders;
    }
    let deadline = Instant::now() + wait;
    let (send, receive) = mpsc::channel();
    // Never joined: a dead network volume may keep it for good.
    let _ = thread::Builder::new()
        .name("parent-folders".into())
        .spawn(move || {
            for steps in steps {
                let found = ask(&steps);
                if send.send((steps, found)).is_err() {
                    return;
                }
            }
        });
    while let Ok((steps, found)) =
        receive.recv_timeout(deadline.saturating_duration_since(Instant::now()))
    {
        if let Some(found) = found {
            folders.insert(steps, found);
        }
        if Instant::now() >= deadline {
            break;
        }
    }
    folders
}

/// Name the same files without `..`: a path whose folder is gone, or does not answer
/// within `limit` (see [`wait`]), stays as it is.
pub fn drop_parent_steps<'a>(paths: impl IntoIterator<Item = &'a mut PathBuf>, limit: Duration) {
    // Windows itself reads `..` as text, and a real path there has another form.
    if !cfg!(windows) {
        drop_within(paths, limit, folder);
    }
}

fn drop_within<'a>(
    paths: impl IntoIterator<Item = &'a mut PathBuf>,
    wait: Duration,
    ask: impl Fn(&Path) -> Option<PathBuf> + Send + 'static,
) {
    let rows: Vec<_> = paths
        .into_iter()
        .filter(|path| path.is_absolute())
        .filter_map(|path| {
            let (steps, rest) = split(path)?;
            Some((path, steps, rest))
        })
        .collect();
    let folders = folders(rows.iter().map(|(_, steps, _)| steps.clone()), wait, ask);
    for (path, steps, rest) in rows {
        if let Some(folder) = folders.get(&steps) {
            *path = folder.join(rest);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn a_long_list_asks_once_per_folder_and_keeps_its_order() {
        let asked = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&asked);
        let mut paths: Vec<PathBuf> = (0..3_000)
            .map(|n| format!("/m/lists/{}/../{n}.mkv", n % 3).into())
            .collect();
        drop_within(&mut paths, Duration::from_secs(60), move |steps| {
            count.fetch_add(1, Ordering::SeqCst);
            Some(as_written(steps))
        });
        assert_eq!(asked.load(Ordering::SeqCst), 3);
        let expected: Vec<PathBuf> = (0..3_000)
            .map(|n| format!("/m/lists/{n}.mkv").into())
            .collect();
        assert_eq!(paths, expected);
    }

    #[test]
    fn a_folder_that_never_answers_leaves_its_files_as_they_are() {
        let mut paths: Vec<PathBuf> = ["/m/a/../1.mkv", "/dead/a/../2.mkv", "../3.mkv"]
            .map(PathBuf::from)
            .to_vec();
        let (release, held) = mpsc::channel::<()>();
        drop_within(&mut paths, Duration::from_millis(200), move |steps| {
            if steps.starts_with("/dead") {
                let _ = held.recv();
            }
            Some(as_written(steps))
        });
        assert_eq!(
            paths,
            ["/m/1.mkv", "/dead/a/../2.mkv", "../3.mkv"].map(PathBuf::from)
        );
        drop(release);
    }
}
