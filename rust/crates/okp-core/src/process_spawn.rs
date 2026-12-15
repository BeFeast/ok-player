//! Starting an executable that may have just been written.

use std::io;
use std::process::{Child, Command};
use std::thread;
use std::time::Duration;

/// How many times [`spawn`] retries a busy executable.
const BUSY_RETRIES: u32 = 20;
/// The longest pause between two of those retries.
const BUSY_MAX_DELAY: Duration = Duration::from_millis(50);

/// `command.spawn()`, retried for up to about 0.8 s while the executable is
/// busy (`ETXTBSY`).
///
/// Linux refuses to exec a file while any process holds it open for writing.
/// Writing an executable and then running it from the same process leaves a
/// window: another thread can fork in between, and its child inherits the
/// write descriptor until it execs, because close-on-exec closes it only then.
/// A freshly installed managed `yt-dlp`, or a test's fake one, hits that
/// window when other threads start processes at the same time (#1220). The
/// descriptor goes away within milliseconds, so a short retry succeeds.
/// Every other error returns at once.
pub fn spawn(command: &mut Command) -> io::Result<Child> {
    let mut delay = Duration::from_millis(1);
    let mut retries = 0;
    loop {
        match command.spawn() {
            Err(error) if is_busy(&error) && retries < BUSY_RETRIES => {
                thread::sleep(delay);
                delay = (delay * 2).min(BUSY_MAX_DELAY);
                retries += 1;
            }
            result => return result,
        }
    }
}

fn is_busy(error: &io::Error) -> bool {
    #[cfg(unix)]
    {
        error.raw_os_error() == Some(libc::ETXTBSY)
    }
    #[cfg(not(unix))]
    {
        let _ = error;
        false
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::fs::{self, OpenOptions};
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::Stdio;
    use std::time::Instant;

    fn script(dir: &Path) -> PathBuf {
        let path = dir.join("busy-script");
        fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn an_executable_held_open_for_writing_starts_once_it_is_released() {
        let dir = tempfile::tempdir().unwrap();
        let path = script(dir.path());
        let writer = OpenOptions::new().append(true).open(&path).unwrap();
        // Exec sees the file busy while this process holds it for writing.
        let busy = Command::new(&path).stdout(Stdio::null()).spawn();
        assert_eq!(
            busy.map(|_| ()).unwrap_err().raw_os_error(),
            Some(libc::ETXTBSY)
        );

        let release = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            drop(writer);
        });
        let started = Instant::now();
        let mut child = spawn(Command::new(&path).stdout(Stdio::null()))
            .expect("the executable starts once the writer is gone");
        assert!(child.wait().unwrap().success());
        assert!(started.elapsed() >= Duration::from_millis(20));
        release.join().unwrap();
    }

    #[test]
    fn other_spawn_errors_return_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let started = Instant::now();
        let error = spawn(&mut Command::new(dir.path().join("missing")))
            .map(|_| ())
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(started.elapsed() < Duration::from_millis(100));
    }

    #[test]
    fn a_busy_executable_gives_up_after_the_retries() {
        let dir = tempfile::tempdir().unwrap();
        let path = script(dir.path());
        let _writer = OpenOptions::new().append(true).open(&path).unwrap();
        let error = spawn(&mut Command::new(&path)).map(|_| ()).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::ETXTBSY));
    }
}
