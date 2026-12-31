use okp_core::signed_update_state::Revalidation;
use okp_core::signed_updates::{Channel, Feed, Platform, Release};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::process::Child;
use std::process::{self, Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod linux;
#[cfg(target_os = "linux")]
use linux as adapter;
#[cfg(target_os = "macos")]
#[path = "mac.rs"]
mod mac;
#[cfg(target_os = "macos")]
use mac as adapter;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub fn run() -> Result<()> {
    // The first-generation launch wrapper passes its AppImage flock to the app.
    // The helper must release its own copy before it can take the exclusive lock.
    #[cfg(target_os = "linux")]
    if unsafe { libc::syscall(libc::SYS_close_range, 3_u32, u32::MAX, 0_u32) } < 0 {
        return Err(io::Error::last_os_error().into());
    }

    #[cfg(target_os = "linux")]
    {
        // Before the others, which are text: the player also opens files whose names are none.
        let args: Vec<_> = env::args_os().skip(1).collect();
        if args
            .first()
            .is_some_and(|operation| operation == "first-start")
        {
            let root = args.get(1).ok_or("Missing installation folder.")?;
            let status = adapter::first_start(Path::new(root), &args[2..]);
            process::exit(status.unwrap_or_else(|error| {
                eprintln!("Could not try the new build: {error}");
                adapter::AS_ALWAYS
            }));
        }
    }
    let mut args = env::args().skip(1);
    let mode = args.next().ok_or("Missing updater operation.")?;
    let (operation, fixture) = match mode.as_str() {
        "check" => ("check", false),
        "install" => ("install", false),
        "fixture-check" => ("check", true),
        "fixture-install" => ("install", true),
        #[cfg(target_os = "linux")]
        "keep" => ("keep", false),
        #[cfg(target_os = "linux")]
        "fixture-keep" => ("keep", true),
        #[cfg(target_os = "linux")]
        "switch" => ("switch", false),
        #[cfg(target_os = "linux")]
        "fixture-switch" => ("switch", true),
        #[cfg(target_os = "macos")]
        "clean" => ("clean", false),
        #[cfg(target_os = "macos")]
        "fixture-clean" => ("clean", true),
        #[cfg(target_os = "macos")]
        "back" => ("back", false),
        #[cfg(target_os = "macos")]
        "fixture-back" => ("back", true),
        _ => return Err("Unknown updater operation.".into()),
    };
    let channel: Channel = args.next().ok_or("Missing release channel.")?.parse()?;
    let build = args.next().ok_or("Missing running build.")?;
    let source = args.next().ok_or("Missing running revision.")?;
    let target = PathBuf::from(args.next().ok_or("Missing installation path.")?);
    let feed = if fixture {
        let port = args.next().ok_or("Missing fixture port.")?.parse()?;
        let key = PathBuf::from(args.next().ok_or("Missing fixture key.")?);
        adapter::validate_fixture(&target, &key)?;
        Feed::fixture(port, &fs::read(key)?)?
    } else {
        Feed::production()?
    };
    #[cfg(target_os = "macos")]
    if operation == "clean" {
        return adapter::remove_abandoned_stages(&target, fixture);
    }
    #[cfg(target_os = "macos")]
    if operation == "back" {
        let player = args.next().ok_or("Missing player process ID.")?.parse()?;
        if args.next().is_some() || (!fixture && player != unsafe { libc::getppid() }) {
            return Err("Invalid request to go back.".into());
        }
        adapter::go_back(&target, &build, &source, player, fixture)?;
        println!("back");
        return Ok(());
    }
    if operation == "check" {
        if args.next().is_some() {
            return Err("Unexpected check arguments.".into());
        }
        #[cfg(target_os = "linux")]
        let _ = adapter::remove_abandoned_stages(&target, fixture);
        let release = feed.check(adapter::PLATFORM, channel, &build, &source)?;
        #[cfg(target_os = "linux")]
        adapter::follow_channel(&target, fixture, channel, &build, release.as_ref());
        println!("{}", serde_json::to_string(&release)?);
        return Ok(());
    }
    let expected = args.next().ok_or("Missing confirmed release digest.")?;
    let parent = args
        .next()
        .ok_or("Missing player process ID.")?
        .parse::<libc::pid_t>()?;
    if args.next().is_some()
        || parent <= 1
        || parent == process::id() as libc::pid_t
        || (!fixture && parent != unsafe { libc::getppid() })
    {
        return Err("Invalid restart request.".into());
    }
    let player = adapter::watch_process(parent)?;
    #[cfg(target_os = "linux")]
    if operation == "switch" {
        // The player may end now: its end is seen from here.
        say("watching");
        let asked = adapter::Switch {
            channel,
            running: &build,
            expected: &expected,
            target: &target,
            fixture,
        };
        return adapter::switch(&asked, &player, || {
            Ok(feed.check(adapter::PLATFORM, channel, &build, &source)?)
        });
    }
    let (commands, staging_guard) = watch_input(adapter::quit_limit(fixture));
    let release = feed
        .check(adapter::PLATFORM, channel, &build, &source)?
        .ok_or("This build is already current.")?;
    if release.sha256 != expected {
        return Err("The channel changed. Check for updates again.".into());
    }
    #[cfg(target_os = "linux")]
    if operation == "keep" {
        return adapter::keep(&feed, &release, &target, fixture, &staging_guard);
    }
    let old = adapter::installation(&target, &build, &source, fixture)?;
    // Create and register the staging directory under one lock, so the player's
    // exit cannot land in between and leave it behind.
    let mut preparing = staging_guard.lock().unwrap_or_else(PoisonError::into_inner);
    let staging = tempfile::Builder::new()
        .prefix(".okp-update-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(old.directory())?;
    if let Stage::Preparing(path) = &mut *preparing {
        *path = Some(staging.path().to_owned());
    }
    // Held until this process ends, whatever ends it: a stage nobody holds is abandoned.
    let _claim = adapter::claim(staging.path())?;
    drop(preparing);
    let payload = match adapter::kept(old.directory(), &release, staging.path())? {
        Some(payload) => payload,
        None => feed.stage(&release, staging.path())?,
    };
    let prepared = old.prepare(&payload, &release)?;
    // From here the player's commands decide; closing stdin no longer aborts at once.
    *staging_guard.lock().unwrap_or_else(PoisonError::into_inner) =
        Stage::Staged(staging.path().to_owned(), release.build.to_string());
    println!("ready");
    io::stdout().flush()?;
    loop {
        // Every install is authorized by a fresh signed check that still points at
        // exactly the staged release. `confirm` waits for the verdict before the
        // player quits. `relaunch` (first-generation shells) quits at once, so a
        // refusal reopens the installed app instead of leaving the user without one.
        // `quit` (macOS) comes with an ordinary quit: the player does not wait, so the
        // check follows its end.
        let legacy = match commands.recv() {
            #[cfg(target_os = "macos")]
            Ok(command) if command == "quit" => {
                let check = || feed.check(adapter::PLATFORM, channel, &build, &source);
                return install_after_quit(
                    check,
                    &old,
                    &prepared,
                    &release,
                    &player,
                    &staging_guard,
                    staging,
                );
            }
            Ok(command) if command == "confirm" => false,
            Ok(command) if command == "relaunch" => true,
            // Quit, a crash or an unknown command: leave the app untouched.
            _ => return Ok(()),
        };
        let refusal = match feed.check(adapter::PLATFORM, channel, &build, &source) {
            Ok(fresh) => {
                let outcome = Revalidation::of(fresh.as_ref(), &release);
                say(outcome.line());
                // The player quit meanwhile, so the refusal is for the log and not for it.
                let quits = matches!(
                    *staging_guard.lock().unwrap_or_else(PoisonError::into_inner),
                    Stage::Leaving(..)
                );
                if let Some(reason) = why_not(outcome).filter(|_| quits) {
                    adapter::log_not_installed(&release.build.to_string(), reason);
                    return Err(reason.into());
                }
                match outcome {
                    Revalidation::Current if legacy => break,
                    // The new protocol commits only on the player's `commit`, sent
                    // after it received `confirmed`. A quit or crash while the
                    // re-check ran closes stdin instead, and nothing is installed.
                    Revalidation::Current => match commands.recv() {
                        Ok(command) if command == "commit" => break,
                        // The viewer quit instead of waiting for the verdict.
                        #[cfg(target_os = "macos")]
                        Ok(command) if command == "quit" => {
                            let check = || feed.check(adapter::PLATFORM, channel, &build, &source);
                            return install_after_quit(
                                check,
                                &old,
                                &prepared,
                                &release,
                                &player,
                                &staging_guard,
                                staging,
                            );
                        }
                        _ => return Ok(()),
                    },
                    Revalidation::Superseded => "A newer build replaced this update.".to_owned(),
                    Revalidation::Withdrawn => "This update was withdrawn.".to_owned(),
                }
            }
            Err(error) => {
                let detail = error.to_string().replace('\n', " ");
                say(&format!("retry {detail}"));
                // A transient failure keeps the stage; the player may ask again.
                if !legacy {
                    continue;
                }
                format!("Could not confirm the update. {detail}")
            }
        };
        if legacy && adapter::wait_for_exit(&player)? {
            old.reopen_after_failure(&refusal)?;
        }
        return if legacy { Err(refusal.into()) } else { Ok(()) };
    }
    if !adapter::wait_for_exit(&player)? {
        return Err("OK Player did not quit in time. The update was left untouched.".into());
    }
    if let Err(error) = old.apply(prepared, &release, staging) {
        old.reopen_after_failure(&error.to_string())?;
        return Err(error);
    }
    Ok(())
}

/// The words of the system log for a check after which nothing is installed.
fn why_not(outcome: Revalidation) -> Option<&'static str> {
    match outcome {
        Revalidation::Current => None,
        Revalidation::Superseded => Some("a newer build replaced it"),
        Revalidation::Withdrawn => Some("it was withdrawn"),
    }
}

/// The player was closed in the ordinary way. Wait for its end, ask the channel once
/// more, and install without opening anything. Whatever is not certain leaves the
/// installed app as it is, and the reason in the system log: nobody listens any more.
#[cfg(target_os = "macos")]
fn install_after_quit(
    check: impl FnOnce() -> std::result::Result<Option<Release>, String>,
    old: &adapter::Installation,
    prepared: &Path,
    release: &Release,
    player: &std::os::fd::OwnedFd,
    stage: &Arc<Mutex<Stage>>,
    staging: tempfile::TempDir,
) -> Result<()> {
    let installed = (|| {
        if !matches!(adapter::wait_for_exit(player), Ok(true)) {
            return Err("the player did not end".to_owned());
        }
        let fresh = check().map_err(|_| "the channel could not be checked".to_owned())?;
        if let Some(reason) = why_not(Revalidation::of(fresh.as_ref(), release)) {
            return Err(reason.to_owned());
        }
        old.install_unopened(prepared, release, stage)
    })();
    // The previous bundle stays in the stage until the new one has started once.
    let stage = staging.keep();
    installed.map_err(|reason| {
        adapter::remove_stage(&stage);
        adapter::log_not_installed(&release.build.to_string(), &reason);
        reason.into()
    })
}

/// End this process when the time after `quit` is over, whatever the player, the
/// network, the tools or the new build do.
fn limit(stage: &Arc<Mutex<Stage>>, limit: Duration) {
    let stage = Arc::clone(stage);
    std::thread::spawn(move || {
        std::thread::sleep(limit);
        let stage = stage.lock().unwrap_or_else(PoisonError::into_inner);
        if let Stage::Leaving(path, build) = &*stage {
            let reason = "it took too long";
            adapter::log_not_installed(build, reason);
            let _ = writeln!(io::stderr(), "{reason}");
            abandon(Some(path), 1);
        }
    });
}

/// What closing stdin means. Until the player authorizes the install (`commit`,
/// or the first-generation `relaunch`), it has gone or given up: the helper stops
/// any tool it runs, removes its staging directory and exits at once, even while
/// a download or the channel re-check is still in flight. After that, the main
/// thread owns the install.
enum Stage {
    Preparing(Option<PathBuf>),
    /// The folder, and the build that waits in it.
    Staged(PathBuf, String),
    /// The player quits and has authorized the install with `quit`. The main thread
    /// goes on, but not for longer than `limit` allows. The exchange of the two bundles
    /// happens under the lock of this value, so the limit cannot fall into it.
    Leaving(PathBuf, String),
    Committed,
}

/// Stop any tool still writing into the stage, remove it and end this process.
fn abandon(path: Option<&Path>, status: i32) -> ! {
    #[cfg(target_os = "linux")]
    adapter::end_first_start();
    let children = CHILDREN.lock().unwrap_or_else(PoisonError::into_inner);
    for &pid in children.iter() {
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
    }
    if let Some(path) = path {
        adapter::remove_stage(path);
        if !children.is_empty() {
            std::thread::sleep(Duration::from_millis(200));
            adapter::remove_stage(path);
        }
    }
    process::exit(status)
}

/// Read the player's commands on a separate thread, so that its exit (stdin
/// closes) cancels a download in progress instead of after the whole transfer.
fn watch_input(quit_limit: Duration) -> (mpsc::Receiver<String>, Arc<Mutex<Stage>>) {
    let stage = Arc::new(Mutex::new(Stage::Preparing(None)));
    let (sender, receiver) = mpsc::channel();
    let watched = Arc::clone(&stage);
    std::thread::spawn(move || {
        let mut input = io::stdin().lock();
        loop {
            let mut line = String::new();
            if matches!(input.read_line(&mut line), Ok(count) if count > 0) {
                let command = line.trim_end();
                if command == "commit" || command == "relaunch" {
                    // Mark the authorization before the main thread can see it,
                    // so a close right after it cannot discard the stage.
                    let mut stage = watched.lock().unwrap_or_else(PoisonError::into_inner);
                    if matches!(*stage, Stage::Staged(..)) {
                        *stage = Stage::Committed;
                    }
                }
                if command == "quit" && cfg!(target_os = "macos") {
                    let mut stage = watched.lock().unwrap_or_else(PoisonError::into_inner);
                    if let Stage::Staged(path, build) = &*stage {
                        *stage = Stage::Leaving(path.clone(), build.clone());
                        // From here, also while a check for Restart Now is still running.
                        limit(&watched, quit_limit);
                    }
                }
                if sender.send(command.to_owned()).is_err() {
                    return;
                }
                continue;
            }
            let stage = watched.lock().unwrap_or_else(PoisonError::into_inner);
            match &*stage {
                Stage::Preparing(path) => abandon(path.as_deref(), 0),
                Stage::Staged(path, _) => abandon(Some(path), 0),
                Stage::Leaving(..) | Stage::Committed => {}
            }
            return;
        }
    });
    (receiver, stage)
}

/// Tools the updater is running; cancelled with the stage when the player exits.
static CHILDREN: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// `Command::output`, with the child registered for cancellation.
///
/// A registered PID is always this process's unreaped child: the output is
/// drained outside the lock, the exit is awaited without reaping (`WNOWAIT`),
/// and the PID leaves the registry under the lock in the same step that reaps
/// it. So the cancel path, which signals under that lock, can never reach a
/// recycled PID.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn run_child(command: &mut Command) -> io::Result<std::process::Output> {
    let mut child = {
        let mut children = CHILDREN.lock().unwrap_or_else(PoisonError::into_inner);
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        children.push(child.id());
        child
    };
    let pid = child.id();
    let mut stderr = child.stderr.take().expect("piped stderr");
    let errors = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).map(|_| bytes)
    });
    let mut stdout = Vec::new();
    let read = child
        .stdout
        .take()
        .expect("piped stdout")
        .read_to_end(&mut stdout);
    let stderr = errors
        .join()
        .unwrap_or_else(|_| Err(io::Error::other("The output reader stopped.")));
    await_exit(pid)?;
    let status = {
        let mut children = CHILDREN.lock().unwrap_or_else(PoisonError::into_inner);
        children.retain(|&running| running != pid);
        child.wait()
    }?;
    read?;
    Ok(std::process::Output {
        status,
        stdout,
        stderr: stderr?,
    })
}

/// Wait until the child has exited, leaving it unreaped so its PID stays reserved.
fn await_exit(pid: u32) -> io::Result<()> {
    loop {
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let flags = libc::WEXITED | libc::WNOWAIT;
        if unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, flags) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// Report to the player; it may already have gone, which is not an error here.
fn say(line: &str) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

fn install_lock(path: &Path) -> Result<File> {
    install_lock_within(path, Duration::from_secs(15))
}

fn install_lock_within(path: &Path, limit: Duration) -> Result<File> {
    let file = lock_file(path)?;
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(file);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::WouldBlock {
            return Err(error.into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err("Another OK Player process is using the installation.".into())
}

fn lock_file(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let info = file.metadata()?;
    if !info.is_file() || info.nlink() != 1 || info.uid() != unsafe { libc::geteuid() } {
        return Err("The update lock has an unexpected owner or type.".into());
    }
    Ok(file)
}

#[cfg(target_os = "macos")]
fn await_startup(mut child: Child, receipt: &Path, release: &Release) -> Result<()> {
    let expected = format!("{}\n{}\n", release.build, release.source);
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if fs::read_to_string(receipt).is_ok_and(|value| value == expected) {
            return Ok(());
        }
        if child.try_wait()?.is_some() {
            return Err("The updated app exited before confirming startup.".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
    child.wait()?;
    Err("The updated app did not confirm startup.".into())
}

fn require_owned_directory(path: &Path) -> Result<()> {
    let info = path.symlink_metadata()?;
    if !info.is_dir() || info.uid() != unsafe { libc::geteuid() } || info.mode() & 0o022 != 0 {
        return Err("The update directory must be a user-owned directory without group or world write access.".into());
    }
    Ok(())
}

fn require_fixture_target(target: &Path, key: &Path) -> Result<()> {
    let root = env::temp_dir().canonicalize()?;
    let dir = target
        .parent()
        .ok_or("Fixture target has no parent.")?
        .canonicalize()?;
    if dir == root || !dir.starts_with(&root) || !key.canonicalize()?.starts_with(&dir) {
        return Err(
            "The update fixture and key must be in the isolated temporary installation.".into(),
        );
    }
    require_owned_directory(&dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// True while PID is a child of this process that has not been reaped.
    fn unreaped(pid: u32) -> bool {
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let flags = libc::WEXITED | libc::WNOWAIT | libc::WNOHANG;
        unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, flags) == 0 }
    }

    #[test]
    fn a_registered_child_is_never_already_reaped() {
        // The cancel path signals registered PIDs under the registry lock. Every
        // PID it can see there must still belong to an unreaped child, or a
        // recycled PID could be killed.
        let runner = std::thread::spawn(|| {
            for _ in 0..300 {
                let output =
                    run_child(Command::new("/bin/sh").args(["-c", "echo out; echo err >&2"]))
                        .unwrap();
                assert!(output.status.success());
                assert_eq!(
                    (&output.stdout[..], &output.stderr[..]),
                    (&b"out\n"[..], &b"err\n"[..])
                );
            }
        });
        let mut observed = 0;
        while !runner.is_finished() {
            let children = CHILDREN.lock().unwrap_or_else(PoisonError::into_inner);
            for &pid in children.iter() {
                observed += 1;
                assert!(unreaped(pid), "registered PID {pid} was already reaped");
            }
        }
        runner.join().unwrap();
        assert!(observed > 0);
        assert!(CHILDREN.lock().unwrap().is_empty());
    }
}
