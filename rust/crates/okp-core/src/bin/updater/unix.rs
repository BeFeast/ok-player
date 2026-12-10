use okp_core::signed_update_state::Revalidation;
use okp_core::signed_updates::{Channel, Feed, Platform, Release};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{self, Child};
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

    let mut args = env::args().skip(1);
    let mode = args.next().ok_or("Missing updater operation.")?;
    let (operation, fixture) = match mode.as_str() {
        "check" => ("check", false),
        "install" => ("install", false),
        "fixture-check" => ("check", true),
        "fixture-install" => ("install", true),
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
    if operation == "check" {
        if args.next().is_some() {
            return Err("Unexpected check arguments.".into());
        }
        let release = feed.check(adapter::PLATFORM, channel, &build, &source)?;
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
    let (commands, staging_guard) = watch_input();
    let release = feed
        .check(adapter::PLATFORM, channel, &build, &source)?
        .ok_or("This build is already current.")?;
    if release.sha256 != expected {
        return Err("The channel changed. Check for updates again.".into());
    }
    let old = adapter::installation(&target, &build, &source, fixture)?;
    let staging = tempfile::Builder::new()
        .prefix(".okp-update-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(old.directory())?;
    if let Stage::Preparing(path) =
        &mut *staging_guard.lock().unwrap_or_else(PoisonError::into_inner)
    {
        *path = Some(staging.path().to_owned());
    }
    let payload = feed.stage(&release, staging.path())?;
    let prepared = old.prepare(&payload, &release)?;
    // From here the player's commands decide; closing stdin no longer aborts at once.
    *staging_guard.lock().unwrap_or_else(PoisonError::into_inner) = Stage::Staged;
    println!("ready");
    io::stdout().flush()?;
    loop {
        match commands.recv() {
            // The first-generation protocol: relaunch at once.
            Ok(command) if command == "relaunch" => break,
            // Restart Now: install only if the channel still offers exactly this release.
            Ok(command) if command == "confirm" => {
                let fresh = match feed.check(adapter::PLATFORM, channel, &build, &source) {
                    Ok(fresh) => fresh,
                    Err(error) => {
                        // A transient failure keeps the stage; the player may ask again.
                        say(&format!("retry {}", error.to_string().replace('\n', " ")));
                        continue;
                    }
                };
                let outcome = Revalidation::of(fresh.as_ref(), &release);
                say(outcome.line());
                if outcome != Revalidation::Current {
                    return Ok(());
                }
                break;
            }
            // Quit, a crash or an unknown command: leave the app untouched.
            _ => return Ok(()),
        }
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

/// What closing stdin means: before the stage is complete the player has gone,
/// so the helper removes its staging directory and stops at once.
enum Stage {
    Preparing(Option<PathBuf>),
    Staged,
}

/// Read the player's commands on a separate thread, so that its exit (stdin
/// closes) cancels a download in progress instead of after the whole transfer.
fn watch_input() -> (mpsc::Receiver<String>, Arc<Mutex<Stage>>) {
    let stage = Arc::new(Mutex::new(Stage::Preparing(None)));
    let (sender, receiver) = mpsc::channel();
    let watched = Arc::clone(&stage);
    std::thread::spawn(move || {
        let mut input = io::stdin().lock();
        loop {
            let mut line = String::new();
            if matches!(input.read_line(&mut line), Ok(count) if count > 0) {
                if sender.send(line.trim_end().to_owned()).is_err() {
                    return;
                }
                continue;
            }
            let stage = watched.lock().unwrap_or_else(PoisonError::into_inner);
            if let Stage::Preparing(path) = &*stage {
                if let Some(path) = path {
                    let _ = fs::remove_dir_all(path);
                }
                process::exit(0);
            }
            return;
        }
    });
    (receiver, stage)
}

/// Report to the player; it may already have gone, which is not an error here.
fn say(line: &str) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

fn install_lock(path: &Path) -> Result<File> {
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
    let deadline = Instant::now() + Duration::from_secs(15);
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
