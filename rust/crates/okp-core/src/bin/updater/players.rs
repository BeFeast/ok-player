//! The lock that says that a player is open.
//!
//! The launcher holds it for the player that it starts. A player takes one of its own and gives that back, so
//! nothing that it leaves behind has it. The builds before did not: their lock lives on in the process that
//! has mounted the AppImage, and in programs that they have started. That process ends itself with SIGTERM,
//! and stays for good where the player was started with SIGTERM blocked.
//!
//! Nobody can take a lock away from another process. So when only such leftovers have it, a new file takes
//! the place of the old one, and theirs says nothing any more. They are not ended.

use super::*;

pub const LOCK: &str = ".appimage.lock";

/// Wait until no player is open, and keep every other one from opening as long as this is held.
pub fn lock_out(directory: &Path, limit: Duration) -> Result<File> {
    const LOOK_AGAIN: Duration = Duration::from_secs(1);
    let path = directory.join(LOCK);
    let deadline = Instant::now() + limit;
    let mut looked: Option<Instant> = None;
    loop {
        // Opened each time, because another updater can have put a new one there.
        let lock = lock_file(&path)?;
        if try_lock(&lock) {
            if is_same(&lock.metadata()?, &path) {
                return Ok(lock);
            }
            continue;
        }
        if looked.is_none_or(|it| it.elapsed() >= LOOK_AGAIN) {
            looked = Some(Instant::now());
            if only_leftovers_have(&lock)
                && let Some(new) = put_a_new_one(directory, &lock)?
            {
                return Ok(new);
            }
        }
        if Instant::now() >= deadline {
            return Err("Another OK Player process is using the installation.".into());
        }
        // Another updater that waits is not to take this one for a player.
        drop(lock);
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn is_same(file: &fs::Metadata, path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|it| (it.dev(), it.ino()) == (file.dev(), file.ino()))
}

/// None when a player has come meanwhile, or when this disk cannot exchange two files: then this waits, as
/// for a player.
fn put_a_new_one(directory: &Path, old: &File) -> Result<Option<File>> {
    let stage = stage_in(directory)?;
    let (path, aside) = (directory.join(LOCK), stage.path().join(LOCK));
    let new = lock_file(&aside)?;
    if !try_lock(&new) || exchange(&aside, &path).is_err() {
        return Ok(None);
    }
    // A launcher may have opened the old one right before. Its player would hold a lock that nobody asks.
    if is_same(&old.metadata()?, &aside) && only_leftovers_have(old) {
        return Ok(Some(new));
    }
    exchange(&aside, &path)?;
    Ok(None)
}

fn exchange(one: &Path, other: &Path) -> Result<()> {
    let one = std::ffi::CString::new(one.as_os_str().as_bytes())?;
    let other = std::ffi::CString::new(other.as_os_str().as_bytes())?;
    let here = libc::AT_FDCWD;
    let done = unsafe {
        libc::renameat2(
            here,
            one.as_ptr(),
            here,
            other.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    };
    if done != 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

/// Somebody has `lock` open, and each of them is a leftover. Whatever cannot be told counts as a player.
fn only_leftovers_have(lock: &File) -> bool {
    let Ok(lock) = lock.metadata() else {
        return false;
    };
    let mut some = false;
    for process in processes() {
        // The name first: to ask for the file itself can take long on a network disk.
        let has_it = open_files(&process)
            .any(|(at, file)| file.file_name().is_some_and(is_lock) && is_same(&lock, &at));
        if has_it {
            some = true;
            if !is_leftover(&process) {
                return false;
            }
        }
    }
    some
}

/// The kernel adds a word to the name of a file that is gone.
fn is_lock(name: &std::ffi::OsStr) -> bool {
    name == LOCK || name == ".appimage.lock (deleted)"
}

/// Every other process.
fn processes() -> impl Iterator<Item = PathBuf> {
    let all = fs::read_dir("/proc").into_iter().flatten().flatten();
    all.filter(|entry| {
        let name = entry.file_name();
        let pid = name.to_str().and_then(|name| name.parse::<u32>().ok());
        pid.is_some_and(|pid| pid != process::id())
    })
    .map(|entry| entry.path())
}

/// Each file that `process` has open: its place in /proc, and its name.
fn open_files(process: &Path) -> impl Iterator<Item = (PathBuf, PathBuf)> {
    let open = fs::read_dir(process.join("fd"));
    let open = open.into_iter().flatten().flatten();
    open.filter_map(|entry| Some((entry.path(), fs::read_link(entry.path()).ok()?)))
}

/// A player, and whatever is about to become one, has the lock itself. So these two never stand for it.
fn is_leftover(process: &Path) -> bool {
    let Ok(program) = fs::read_link(process.join("exe")) else {
        return false;
    };
    let program = program.to_string_lossy();
    let program = program.trim_end_matches(" (deleted)");
    let name = program.rsplit('/').next().unwrap_or_default();
    if name.ends_with(".AppImage") {
        // It has mounted the AppImage and serves its files through /dev/fuse. The one that becomes the player
        // never has that open.
        return open_files(process)
            .any(|(_, file)| file.file_name().is_some_and(|name| name == "fuse"));
    }
    // A program that a player has started, such as a browser: from elsewhere, and in the environment of the
    // AppImage. The way to a player goes through flock and a shell.
    const ON_THE_WAY: [&str; 9] = [
        "flock",
        "sh",
        "bash",
        "dash",
        "ash",
        "busybox",
        "zsh",
        "ksh",
        "okp-updater",
    ];
    let is_from_elsewhere = !program.contains("/.mount_")
        && !program.contains("/appimage_extracted_")
        && !["ok-player", "okp-linux-gtk"].contains(&name)
        && !ON_THE_WAY.contains(&name)
        && !name.starts_with("ld-");
    is_from_elsewhere && is_of_our_appimage(process)
}

fn is_of_our_appimage(process: &Path) -> bool {
    fs::read(process.join("environ")).is_ok_and(|environment| {
        environment.split(|byte| *byte == 0).any(|variable| {
            variable
                .strip_prefix(b"APPIMAGE=")
                .and_then(|image| image.rsplit(|byte| *byte == b'/').next())
                .is_some_and(|name| name.starts_with(b"OK-Player"))
        })
    })
}

/// Whether some process has `image` open: it runs from there, or its files are still mounted.
pub fn is_in_use(image: &Path) -> bool {
    processes().any(|process| {
        fs::read_link(process.join("exe")).is_ok_and(|program| program == image)
            || open_files(&process).any(|(_, file)| file == image)
    })
}
