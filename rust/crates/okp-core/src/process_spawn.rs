//! Starting another program: one that may have just been written, and one whose output
//! nobody else may hold open.

use std::io;
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

/// How long [`spawn`] keeps retrying a busy executable.
const BUSY_WAIT: Duration = Duration::from_millis(800);
/// The longest pause between two of those retries.
const BUSY_MAX_DELAY: Duration = Duration::from_millis(50);

/// Held while a program starts.
///
/// macOS makes a pipe first and marks it close-on-exec afterwards. A program that another
/// thread starts in between inherits the pipe, and whoever reads the output of the first
/// one to its end waits until the second one has ended too. A clip export would then hang
/// until an unrelated download is done.
#[cfg(target_os = "macos")]
static STARTING: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn start(command: &mut Command) -> io::Result<Child> {
    #[cfg(target_os = "macos")]
    let _alone = STARTING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    command.spawn()
}

/// `command.spawn()`, retried for up to about 0.8 s while the executable is
/// busy (`ETXTBSY`).
///
/// Linux refuses to exec a file while any process holds it open for writing.
/// Writing an executable and then running it from the same process leaves a
/// window: another thread can fork in between, and its child inherits the
/// write descriptor until it execs, because close-on-exec closes it only then.
/// A freshly installed managed `yt-dlp`, or a test's fake one, hits that
/// window when other threads start processes at the same time (#1220). The
/// descriptor usually goes away within milliseconds, so a short retry
/// succeeds. Every other error returns at once.
///
/// The core starts every program through here: on macOS one start must not
/// overlap another (see `STARTING`). The macOS app starts its own helpers
/// without this lock, with pipes that are closed on exec (`Pipe.forProcess`).
pub fn spawn(command: &mut Command) -> io::Result<Child> {
    spawn_waiting(command, BUSY_WAIT)
}

/// [`spawn`] with its own bound on the wait for a busy executable.
///
/// On a loaded machine the child that inherited the write descriptor can wait
/// for a CPU longer than [`spawn`]'s 0.8 s before it execs. Background work
/// with a budget of its own, such as the warm-up right after an install
/// (#1152), waits through that instead of giving up.
pub fn spawn_waiting(command: &mut Command, busy_wait: Duration) -> io::Result<Child> {
    let deadline = Instant::now() + busy_wait;
    let mut delay = Duration::from_millis(1);
    loop {
        match start(command) {
            Err(error) if is_busy(&error) && Instant::now() < deadline => {
                let left = deadline.saturating_duration_since(Instant::now());
                thread::sleep(delay.min(left));
                delay = (delay * 2).min(BUSY_MAX_DELAY);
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
    use std::fs::OpenOptions;
    use std::path::{Path, PathBuf};
    use std::process::Stdio;

    fn script(dir: &Path) -> PathBuf {
        let path = dir.join("busy-script");
        okp_test_fixtures::write_executable(&path, "#!/bin/sh\nexit 0\n");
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

    #[test]
    fn a_longer_wait_outlasts_a_writer_that_spawn_gives_up_on() {
        let dir = tempfile::tempdir().unwrap();
        let path = script(dir.path());
        let writer = OpenOptions::new().append(true).open(&path).unwrap();
        let release = thread::spawn(move || {
            thread::sleep(BUSY_WAIT + Duration::from_millis(400));
            drop(writer);
        });
        let started = Instant::now();
        let mut child = spawn_waiting(
            Command::new(&path).stdout(Stdio::null()),
            Duration::from_secs(10),
        )
        .expect("the executable starts once the writer is gone");
        assert!(child.wait().unwrap().success());
        assert!(started.elapsed() > BUSY_WAIT);
        release.join().unwrap();
    }
}

#[cfg(all(test, target_os = "macos"))]
mod macos_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::os::unix::process::CommandExt;
    use std::sync::mpsc;

    #[test]
    fn a_program_starts_only_after_the_one_before_it_has_started() {
        let (mut here, there) = UnixStream::pair().unwrap();
        there
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut held = Command::new("/usr/bin/true");
        // SAFETY: before it execs, the new process only writes to a socket and reads from it.
        unsafe {
            held.pre_exec(move || {
                (&there).write_all(b"!")?;
                (&there).read_exact(&mut [0])
            });
        }
        let first = thread::spawn(move || spawn(&mut held).unwrap().wait().unwrap());
        here.read_exact(&mut [0]).unwrap();

        let (sender, started) = mpsc::channel();
        let second = thread::spawn(move || {
            let mut child = spawn(&mut Command::new("/usr/bin/true")).unwrap();
            sender.send(()).unwrap();
            child.wait().unwrap()
        });
        assert!(
            started.recv_timeout(Duration::from_millis(300)).is_err(),
            "the second program started while the first one was starting"
        );

        here.write_all(b"!").unwrap();
        assert!(first.join().unwrap().success());
        assert!(second.join().unwrap().success());
    }
}
