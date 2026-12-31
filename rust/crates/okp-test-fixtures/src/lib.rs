//! Shared test fixtures and golden-test helpers for the OK Player Rust workspace.
//!
//! This is a `dev-dependency`-only crate (EPIC #134, item D13). It holds the small assertion
//! and fixture helpers that every crate's `#[cfg(test)]` module would otherwise re-implement,
//! so the ported golden tests compare floats and lay out temp files the same way everywhere.
//! Add media-specific helpers to a future `okp-media` crate only once the first one lands —
//! this crate stays engine- and media-free.

pub mod seek;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::{Builder, TempDir};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExactVideoFixture {
    pub codec: &'static str,
    pub profile: &'static str,
    pub pixel_format: &'static str,
    pub width: u32,
    pub height: u32,
    pub frame_rate: &'static str,
}

pub const HEVC_MAIN10_4K60: ExactVideoFixture = ExactVideoFixture {
    codec: "hevc",
    profile: "Main 10",
    pixel_format: "yuv420p10le",
    width: 3840,
    height: 2160,
    frame_rate: "60/1",
};

/// Assert that `actual` is within `tolerance` of `expected`, panicking with a message that
/// shows all three values.
///
/// The comparison is a strict `(actual - expected).abs() < tolerance`, so a difference exactly
/// equal to `tolerance` fails — this matches the hand-written checks it replaces across the
/// core's parser/geometry golden tests. `#[track_caller]` makes a failure point at the test
/// that called it, not at this helper.
#[track_caller]
pub fn assert_close(actual: f64, expected: f64, tolerance: f64) {
    assert!(
        (actual - expected).abs() < tolerance,
        "expected {expected} ± {tolerance}, got {actual}"
    );
}

/// An owned directory under the system temp directory for a filesystem fixture.
///
/// The directory is created immediately and removed when the returned guard is dropped, including
/// during panic unwind. The generated name begins with `{prefix}-`; give each test a distinct
/// prefix so a live fixture remains attributable while the test is running.
///
/// Destructors do not run after abort, `process::exit`, `SIGKILL`, or OOM termination. External
/// worker lease/runtime cleanup remains responsible for those cases.
pub fn unique_temp_dir(prefix: &str) -> TempDir {
    Builder::new()
        .prefix(&format!("{prefix}-"))
        .tempdir_in(std::env::temp_dir())
        .expect("temporary fixture directory should be created")
}

/// Wait until nothing listens at `address`, for a server that was just stopped.
///
/// Its port can take one more connection for a moment. A child that another test thread forks
/// while the server listens inherits the socket and keeps it until its own exec, and that takes
/// long enough on a loaded machine. Nobody answers there. A server that goes on listening fails.
#[track_caller]
pub fn assert_port_closes(address: impl ToSocketAddrs) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while TcpStream::connect(&address).is_ok() {
        assert!(Instant::now() < deadline, "the port is still open");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Write a script or program that the test starts afterwards, and make it executable.
///
/// Linux refuses to start a file that any process holds open for writing ("Text file busy").
/// With `fs::write` that process can be a stranger: a child that another test thread forks
/// while the file is open inherits the handle and keeps it until its own exec, however long
/// that takes on a loaded machine. Here a child process does the writing, so this process
/// never has a write handle to pass on, and the file can be started as soon as this returns.
#[track_caller]
pub fn write_executable(path: &Path, contents: impl AsRef<[u8]>) {
    let contents = contents.as_ref();
    #[cfg(unix)]
    {
        use std::io::Write;
        let mut writer = Command::new("/bin/sh")
            .args(["-c", r#"cat >"$1" && chmod 755 "$1""#, "sh"])
            .arg(path)
            // Some tests narrow PATH to their own fakes.
            .env("PATH", "/usr/bin:/bin")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .expect("start the writer of a test executable");
        let sent = writer.stdin.take().expect("piped").write_all(contents);
        let status = writer.wait().expect("wait for the writer");
        assert!(
            sent.is_ok() && status.success(),
            "could not write {}: {sent:?}, {status}",
            path.display()
        );
    }
    #[cfg(not(unix))]
    fs::write(path, contents).expect("write a test executable");
}

/// Output from a real Velopack pack invocation used by packaging contract
/// tests. Dropping the fixture removes its temporary package tree.
#[derive(Debug)]
pub struct VelopackPackFixture {
    _root: TempDir,
    pub output_dir: PathBuf,
}

/// Run the installed Velopack CLI against a minimal real Linux executable.
/// Callers opt in with `OKP_RUN_VELOPACK_PACK_TEST=1` so ordinary unit-test
/// loops do not require the external release CLI.
pub fn run_velopack_pack(
    package_id: &str,
    version: &str,
    channel: &str,
    icon: &Path,
) -> Result<VelopackPackFixture, String> {
    let root = unique_temp_dir("okp-real-velopack-pack");
    let pack_dir = root.path().join("pack");
    let output_dir = root.path().join("output");
    let fixture = VelopackPackFixture {
        _root: root,
        output_dir,
    };
    fs::create_dir_all(&pack_dir).map_err(|error| format!("{}: {error}", pack_dir.display()))?;
    fs::create_dir_all(&fixture.output_dir)
        .map_err(|error| format!("{}: {error}", fixture.output_dir.display()))?;
    let executable = pack_dir.join("ok-player");
    fs::copy("/bin/true", &executable)
        .map_err(|error| format!("{}: {error}", executable.display()))?;

    let vpk = velopack_cli().ok_or_else(|| {
        "vpk is required when OKP_RUN_VELOPACK_PACK_TEST=1; install Velopack CLI 1.2.0".to_owned()
    })?;
    let mut command = Command::new(&vpk);
    command.args([
        "pack",
        "--packId",
        package_id,
        "--packVersion",
        version,
        "--packDir",
    ]);
    command.arg(&pack_dir);
    command.args(["--mainExe", "ok-player", "--outputDir"]);
    command.arg(&fixture.output_dir);
    command.args([
        "--channel",
        channel,
        "--packTitle",
        "OK Player packaging contract",
        "--packAuthors",
        "BeFeast",
        "--icon",
    ]);
    command.arg(icon);
    command.args([
        "--categories",
        "AudioVideo;Player",
        "--skip-updates",
        "true",
    ]);
    if std::env::var_os("DOTNET_ROOT").is_none()
        && let Some(home) = std::env::var_os("HOME")
    {
        let dotnet_root = PathBuf::from(home).join(".dotnet");
        if dotnet_root.is_dir() {
            command.env("DOTNET_ROOT", dotnet_root);
        }
    }
    let output = command
        .output()
        .map_err(|error| format!("{}: {error}", vpk.display()))?;
    if !output.status.success() {
        return Err(format!(
            "vpk pack failed with {}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(fixture)
}

fn velopack_cli() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("VPK") {
        return Some(PathBuf::from(path));
    }
    if Command::new("vpk").arg("--help").output().is_ok() {
        return Some(PathBuf::from("vpk"));
    }
    let home = std::env::var_os("HOME")?;
    let path = PathBuf::from(home).join(".dotnet/tools/vpk");
    path.is_file().then_some(path)
}

type AnswerText = dyn Fn(&str) -> (u16, String) + Send + Sync;

/// A host on this computer that answers with a short text, and knows what it was asked for.
pub struct TextHost {
    port: u16,
    asked: Arc<Mutex<Vec<String>>>,
}

impl TextHost {
    /// `answer` has the path with its query, and gives the status and the body. It may wait.
    #[must_use]
    pub fn start(answer: impl Fn(&str) -> (u16, String) + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port on this computer");
        let port = listener.local_addr().expect("it has an address").port();
        let asked = Arc::<Mutex<Vec<String>>>::default();
        let (answer, notes): (Arc<AnswerText>, _) = (Arc::new(answer), Arc::clone(&asked));
        std::thread::spawn(move || {
            for socket in listener.incoming() {
                let Ok(socket) = socket else { return };
                let (answer, notes) = (Arc::clone(&answer), Arc::clone(&notes));
                std::thread::spawn(move || Self::answer(socket, &*answer, &notes));
            }
        });
        Self { port, asked }
    }

    fn answer(mut socket: TcpStream, answer: &AnswerText, notes: &Mutex<Vec<String>>) {
        let Ok(reader) = socket.try_clone() else {
            return;
        };
        let mut lines = BufReader::new(reader).lines().map_while(Result::ok);
        let first = lines.next().unwrap_or_default();
        while lines.next().is_some_and(|line| !line.is_empty()) {}
        let path = first.split(' ').nth(1).unwrap_or_default().to_owned();
        notes.lock().expect("no test has failed").push(path.clone());
        let (status, body) = answer(&path);
        let _ = write!(
            socket,
            "HTTP/1.1 {status} Answer\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    }

    /// An address of it with this query.
    #[must_use]
    pub fn address(&self, query: &str) -> String {
        format!("http://127.0.0.1:{}/api/timedtext?{query}", self.port)
    }

    /// The paths that were asked for so far.
    #[must_use]
    pub fn asked(&self) -> Vec<String> {
        self.asked.lock().expect("no test has failed").clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_child_that_did_not_start_yet_keeps_a_closed_port_open_and_the_wait_outlasts_it() {
        use std::io::{Read, Write};
        use std::os::unix::{net::UnixStream, process::CommandExt};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (mut here, there) = UnixStream::pair().unwrap();
        let mut child = Command::new("true");
        // SAFETY: between fork and exec the child only writes and reads one byte.
        unsafe {
            child.pre_exec(move || {
                (&there).write_all(b"f")?;
                (&there).read_exact(&mut [0])
            });
        }
        let child = std::thread::spawn(move || child.status().unwrap());
        here.read_exact(&mut [0]).unwrap(); // forked, and waits before its exec
        drop(listener);
        let held = TcpStream::connect(address).is_ok();

        let wait = std::thread::spawn(move || assert_port_closes(address));
        here.write_all(b"e").unwrap(); // before any assertion, or the child waits for ever
        assert!(child.join().unwrap().success());
        wait.join().unwrap();
        assert!(held, "the child had no copy");
    }

    #[test]
    fn assert_close_accepts_a_difference_inside_the_tolerance() {
        assert_close(1.0, 1.0 + 1e-10, 1e-9);
        assert_close(-3.5, -3.5, f64::EPSILON);
    }

    #[test]
    #[should_panic(expected = "expected 1.1 ± 0.000000001, got 1")]
    fn assert_close_rejects_a_difference_outside_the_tolerance() {
        assert_close(1.0, 1.1, 1e-9);
    }

    #[test]
    #[should_panic(expected = "got 1")]
    fn assert_close_rejects_a_difference_exactly_equal_to_the_tolerance() {
        // Strict `<`: a gap of exactly `tolerance` must fail.
        assert_close(1.0, 2.0, 1.0);
    }

    #[test]
    fn unique_temp_dir_sits_under_temp_with_the_prefix() {
        let dir = unique_temp_dir("okp-fixtures-selftest");

        assert!(dir.path().starts_with(std::env::temp_dir()));
        let name = dir
            .path()
            .file_name()
            .expect("has a file name")
            .to_string_lossy()
            .into_owned();
        assert!(
            name.starts_with("okp-fixtures-selftest-"),
            "unexpected name: {name}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_written_executable_starts_while_other_threads_are_forking() {
        use std::os::unix::process::CommandExt;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        let dir = unique_temp_dir("okp-fixtures-busy");
        // Long enough to write that several forks fall into it.
        let mut script = b"#!/bin/sh\nexit 0\n".to_vec();
        script.resize(8 << 20, b'\n');
        let done = AtomicBool::new(false);
        let busy = std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    while !done.load(Ordering::Relaxed) {
                        let mut child = Command::new("/bin/sh");
                        child.args(["-c", "exit 0"]);
                        // A child waiting for a CPU between fork and exec.
                        unsafe {
                            child.pre_exec(|| {
                                std::thread::sleep(Duration::from_millis(20));
                                Ok(())
                            });
                        }
                        child.status().expect("start a bystander");
                    }
                });
            }
            let busy: Vec<_> = (0..10)
                .filter_map(|round| {
                    let path = dir.path().join(format!("tool-{round}"));
                    write_executable(&path, &script);
                    Command::new(&path).status().err()
                })
                .collect();
            done.store(true, Ordering::Relaxed);
            busy
        });
        assert!(
            busy.is_empty(),
            "{} of 10 did not start: {busy:?}",
            busy.len()
        );
    }

    #[test]
    fn unique_temp_dir_cleans_up_after_normal_return() {
        let path = {
            let dir = unique_temp_dir("okp-fixtures-normal-cleanup");
            let path = dir.path().to_owned();
            assert!(path.is_dir());
            path
        };

        assert!(!path.exists(), "fixture should be removed after return");
    }

    #[test]
    fn unique_temp_dir_cleans_up_during_panic_without_masking_the_panic() {
        let mut path = None;
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let dir = unique_temp_dir("okp-fixtures-panic-cleanup");
            path = Some(dir.path().to_owned());
            panic!("fixture panic sentinel");
        }))
        .expect_err("fixture scope should panic");

        assert_eq!(
            panic.downcast_ref::<&str>(),
            Some(&"fixture panic sentinel"),
            "cleanup must not replace the original panic"
        );
        assert!(
            !path.expect("fixture path should be recorded").exists(),
            "fixture should be removed during panic unwind"
        );
    }

    #[test]
    fn live_wayland_fixture_contract_is_exact_4k_hevc_main10_60() {
        assert_eq!(HEVC_MAIN10_4K60.width, 3840);
        assert_eq!(HEVC_MAIN10_4K60.height, 2160);
        assert_eq!(HEVC_MAIN10_4K60.codec, "hevc");
        assert_eq!(HEVC_MAIN10_4K60.profile, "Main 10");
        assert_eq!(HEVC_MAIN10_4K60.pixel_format, "yuv420p10le");
        assert_eq!(HEVC_MAIN10_4K60.frame_rate, "60/1");
    }
}
