//! The lock that says that a player is open.
//!
//! The launcher holds it for the player that it starts. A player takes one of its own and gives that back, so
//! nothing that it leaves behind has it. The builds before did not: their lock lives on in the process that
//! has mounted the AppImage, and in programs that they have started. That process ends itself with SIGTERM,
//! and stays for good where the player was started with SIGTERM blocked.
//!
//! Nobody can take a lock away from another process. So when only such leftovers have it, an updater goes on
//! without it. They are not ended, and the file stays the same one for everybody: a player that came to
//! another file in between would be seen by nobody.

use super::*;

const LOCK: &str = ".appimage.lock";
/// Only one updater at a time, also when it goes on without the other lock. `ok-player --update` and the
/// installer of a downloaded AppImage know only that one, and do nothing while anybody has it: an updater, or
/// a leftover.
const UPDATERS: &str = ".updater.lock";

/// No player is open. None opens as long as this is held, unless leftovers have the lock: then one can, and
/// it stays the build that it is. A program that is started meanwhile gets neither lock, so both end with
/// this process at the latest.
pub struct LockedOut {
    _players: Option<File>,
    _updaters: File,
}

/// Wait until no player is open.
pub fn lock_out(directory: &Path, limit: Duration) -> Result<LockedOut> {
    const LOOK_AGAIN: Duration = Duration::from_secs(1);
    let players = lock_file(&directory.join(LOCK))?;
    let updaters = lock_file(&directory.join(UPDATERS))?;
    let deadline = Instant::now() + limit;
    let mut looked: Option<Instant> = None;
    loop {
        // Nobody waits for the one while they have the other.
        if try_lock(&updaters) {
            if try_lock(&players) {
                return Ok(LockedOut {
                    _players: Some(players),
                    _updaters: updaters,
                });
            }
            if looked.is_none_or(|it| it.elapsed() >= LOOK_AGAIN) {
                looked = Some(Instant::now());
                if only_leftovers_have(&players) {
                    // They can end meanwhile, and `ok-player --update` is to keep out after that too.
                    let shared = try_share(&players);
                    return Ok(LockedOut {
                        _players: shared.then_some(players),
                        _updaters: updaters,
                    });
                }
            }
            unsafe { libc::flock(updaters.as_raw_fd(), libc::LOCK_UN) };
        }
        if Instant::now() >= deadline {
            return Err("Another OK Player process is using the installation.".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Nobody installs a build as long as this is held. Players may be open, and open.
pub struct NothingGoesIn {
    _players: File,
    _updaters: File,
}

/// What a first start that was cut off has left is put in order with this. None while somebody installs.
pub fn let_nothing_in(directory: &Path) -> Result<Option<NothingGoesIn>> {
    let players = lock_file(&directory.join(LOCK))?;
    let updaters = lock_file(&directory.join(UPDATERS))?;
    let is_held = try_lock(&updaters) && try_share(&players);
    Ok(is_held.then_some(NothingGoesIn {
        _players: players,
        _updaters: updaters,
    }))
}

fn try_share(file: &File) -> bool {
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) == 0 }
}

pub fn is_same(file: &fs::Metadata, path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|it| (it.dev(), it.ino()) == (file.dev(), file.ino()))
}

/// Somebody has `lock` open, and each of them is a leftover. Whatever cannot be told counts as a player. One
/// that /proc does not show, from another sandbox, is missed: then a build goes in beside it, and it keeps its own.
fn only_leftovers_have(lock: &File) -> bool {
    let Ok(lock) = lock.metadata() else {
        return false;
    };
    let mut some = false;
    for process in processes() {
        // The name first: to ask for the file itself can take long on a network disk.
        let Some((at, _)) = open_files(&process).find(|(at, file)| {
            file.file_name().is_some_and(|name| name == LOCK) && is_same(&lock, at)
        }) else {
            continue;
        };
        if is_updater_that_waits(&process, &at) {
            continue;
        }
        if !is_leftover(&process) {
            return false;
        }
        some = true;
    }
    some
}

/// Another updater has the file open, and no lock on it.
fn is_updater_that_waits(process: &Path, at: &Path) -> bool {
    let is_updater = fs::read_link(process.join("exe")).is_ok_and(|program| {
        program
            .file_name()
            .is_some_and(|name| name == "okp-updater")
    });
    let file = at.file_name().unwrap_or_default();
    is_updater
        && fs::read_to_string(process.join("fdinfo").join(file))
            .is_ok_and(|info| !info.contains("FLOCK"))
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
