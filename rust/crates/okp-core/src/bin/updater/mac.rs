use super::*;
use std::ffi::CString;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::MutexGuard;

pub const PLATFORM: Platform = Platform::Mac;
const APP_NAME: &str = "OK Player.app";
const BUNDLE_ID: &str = "uk.oklabs.ok-player";
const EXECUTABLE: &str = "Contents/MacOS/ok-player";
const STAGE_PREFIX: &str = ".okp-update-";
const CLAIM: &str = ".claim";
/// Has a build prove itself without its app. Builds that do not know the argument
/// refuse everything that begins with `--verify-` before they become an app.
const PROOF_ARGUMENT: &str = "--verify-update-starts=";

pub fn watch_process(pid: libc::pid_t) -> io::Result<OwnedFd> {
    let fd = unsafe { libc::kqueue() };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let queue = unsafe { OwnedFd::from_raw_fd(fd) };
    let subscription = libc::kevent {
        ident: pid as libc::uintptr_t,
        filter: libc::EVFILT_PROC,
        flags: libc::EV_ADD | libc::EV_ONESHOT,
        fflags: libc::NOTE_EXIT,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0
        || unsafe {
            libc::kevent(
                fd,
                &subscription,
                1,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        } < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(queue)
}

pub fn wait_for_exit(player: &OwnedFd) -> io::Result<bool> {
    let timeout = libc::timespec {
        tv_sec: 45,
        tv_nsec: 0,
    };
    let mut event = std::mem::MaybeUninit::<libc::kevent>::uninit();
    let count = unsafe {
        libc::kevent(
            player.as_raw_fd(),
            std::ptr::null(),
            0,
            event.as_mut_ptr(),
            1,
            &timeout,
        )
    };
    if count < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(count == 1 && unsafe { event.assume_init() }.fflags & libc::NOTE_EXIT != 0)
}

pub struct Installation {
    target: PathBuf,
    directory: PathBuf,
    inode: (u64, u64),
    requirement: String,
    fixture: bool,
}

/// What became of the exchange after a quit.
pub enum Exchange {
    Done,
    /// The update is in place, but a player was opened just before it and runs from the
    /// previous bundle, and another from the new one. Neither may be moved or removed.
    PreviousRuns,
}

pub fn validate_fixture(target: &Path, key: &Path) -> Result<()> {
    require_fixture_target(target, key)
}

/// The folder of an app that this updater may replace.
fn installation_directory(target: &Path, fixture: bool) -> Result<PathBuf> {
    let directory = target
        .parent()
        .ok_or("The app has no installation directory.")?
        .canonicalize()?;
    if !fixture {
        let installed = PathBuf::from(env::var_os("HOME").ok_or("No user home directory.")?)
            .canonicalize()?
            .join("Applications");
        if directory != installed {
            return Err(
                "Move OK Player.app to ~/Applications to install updates in the app.".into(),
            );
        }
    }
    require_owned_directory(&directory)?;
    Ok(directory)
}

/// Mark a stage as in use for as long as this process lives.
pub fn claim(stage: &Path) -> Result<File> {
    install_lock(&stage.join(CLAIM))
}

/// Remove what an updater that was ended in the middle has left next to the app. Only
/// folders with a claim that nobody holds, and nothing that runs.
pub fn remove_abandoned_stages(target: &Path, fixture: bool) -> Result<()> {
    let directory = installation_directory(target, fixture)?;
    for entry in fs::read_dir(&directory)? {
        let entry = entry?;
        let path = entry.path();
        if !entry
            .file_name()
            .as_bytes()
            .starts_with(STAGE_PREFIX.as_bytes())
            || require_owned_directory(&path).is_err()
        {
            continue;
        }
        let Ok(claim) = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path.join(CLAIM))
        else {
            continue;
        };
        if unsafe { libc::flock(claim.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0
            || runs_from(&path.join(APP_NAME))?
        {
            continue;
        }
        fs::remove_dir_all(&path)?;
    }
    Ok(())
}

pub fn installation(
    target: &Path,
    build: &str,
    source: &str,
    fixture: bool,
) -> Result<Installation> {
    let directory = installation_directory(target, fixture)?;
    if target.file_name().is_none_or(|name| name != APP_NAME) {
        return Err("The downloaded player has an unexpected bundle name.".into());
    }
    let target = directory.join(APP_NAME);
    require_owned_directory(&target)?;
    validate_bundle(&target, build, source)?;
    let requirement = run(Command::new("/usr/bin/codesign")
        .args(["-d", "-r-"])
        .arg(&target))?
    .lines()
    .find_map(|line| line.strip_prefix("designated => "))
    .filter(|line| {
        line.contains("identifier \"uk.oklabs.ok-player\"") && line.contains("certificate")
    })
    .ok_or("The installed app has no persistent code-signing identity.")?
    .to_owned();
    validate_signature(&target, &requirement)?;
    Ok(Installation {
        inode: identity(&target)?,
        target,
        directory,
        requirement,
        fixture,
    })
}

impl Installation {
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn prepare(&self, payload: &Path, release: &Release) -> Result<PathBuf> {
        check_zip(payload)?;
        let stage = payload
            .parent()
            .ok_or("The ZIP has no staging directory.")?;
        run(Command::new("/usr/bin/ditto")
            .args(["-x", "-k"])
            .arg(payload)
            .arg(stage))?;
        let candidate = stage.join(APP_NAME);
        require_owned_directory(&candidate)?;
        validate_bundle(&candidate, &release.build.to_string(), &release.source)?;
        validate_signature(&candidate, &self.requirement).map_err(|error| {
            format!("The update does not satisfy the installed code-signing requirement: {error}")
        })?;

        // Keep the quarantine decision for the user's installed bundle. Fresh
        // update downloads are admitted by the detached signature and codesign.
        let quarantine = run_child(
            Command::new("/usr/bin/xattr")
                .args(["-px", "com.apple.quarantine"])
                .arg(&self.target),
        )?;
        if quarantine.status.success() {
            run(Command::new("/usr/bin/xattr")
                .args(["-wx", "com.apple.quarantine"])
                .arg(
                    String::from_utf8(quarantine.stdout)?
                        .split_whitespace()
                        .collect::<String>(),
                )
                .arg(&candidate))?;
        }
        Ok(candidate)
    }

    pub fn apply(
        &self,
        candidate: PathBuf,
        release: &Release,
        staging: tempfile::TempDir,
    ) -> Result<()> {
        let _lock = install_lock(&self.directory.join(".ok-player-update.lock"))?;
        if identity(&self.target)? != self.inode {
            return Err("The installed app changed during the update.".into());
        }
        validate_signature(&self.target, &self.requirement)?;
        validate_signature(&candidate, &self.requirement)?;
        swap(&candidate, &self.target)?;
        let receipt = staging.path().join("started");
        let started = launch(&self.target, Some(&receipt))
            .and_then(|child| await_startup(child, &receipt, release));
        if let Err(error) = started {
            if let Err(rollback) = swap(&candidate, &self.target) {
                // Skip automatic staging cleanup so it cannot delete the
                // previous bundle if the system refused the reverse exchange.
                let backup = staging.keep().join(APP_NAME);
                return Err(format!(
                    "{error} Rollback failed: {rollback}. Previous bundle is at {}.",
                    backup.display(),
                )
                .into());
            }
            return Err(error);
        }
        Ok(())
    }

    /// Put CANDIDATE in place of the installed app without opening either. The candidate
    /// proves first, in the stage, that it starts: what cannot start never gets into the
    /// place, and an updater that is ended in the middle leaves one whole bundle there.
    /// The error is the reason for the system log, without paths.
    pub fn install_unopened(
        &self,
        candidate: &Path,
        release: &Release,
        stage: &Mutex<Stage>,
    ) -> std::result::Result<Exchange, String> {
        let _lock = install_lock(&self.directory.join(".ok-player-update.lock"))
            .map_err(|_| "another updater is at work")?;
        self.require_unchanged()?;
        self.require_no_quarantine(candidate)?;
        validate_signature(&self.target, &self.requirement)
            .map_err(|_| "the signature of the installed app is not valid")?;
        validate_signature(candidate, &self.requirement)
            .map_err(|_| "the signature of the update is not valid")?;
        prove(candidate, release)?;
        let mut stage: MutexGuard<Stage> = stage.lock().unwrap_or_else(PoisonError::into_inner);
        self.require_unchanged()?;
        let unknown = "the running programs could not be listed";
        if runs_from(&self.target).map_err(|_| unknown)? {
            return Err("the player was opened again".into());
        }
        self.pause("before");
        self.require_no_quarantine(candidate)?;
        swap(candidate, &self.target).map_err(|_| "the bundles could not be exchanged")?;
        self.pause("after");
        *stage = Stage::Committed;
        // Someone may have opened the player between the look and the exchange. That one
        // runs from the previous bundle, which is in the stage now: give it its place back.
        // One that was opened after the exchange is the new build, proved and in its place.
        match (runs_from(candidate), runs_from(&self.target)) {
            (Ok(false), _) => Ok(Exchange::Done),
            (Ok(true), Ok(false)) if swap(candidate, &self.target).is_ok() => {
                Err("the player was opened again".into())
            }
            // Also when it cannot go back: the folder must not go from under that player.
            _ => Ok(Exchange::PreviousRuns),
        }
    }

    /// The new build takes over the quarantine attribute of the installed app. macOS may
    /// stop such a build at its first start and ask in a window. A proof that runs here
    /// would show that window or, without the attribute, prove nothing, and after a quit
    /// nobody is left to go back. Restart Now starts the build as it is and can go back.
    fn require_no_quarantine(&self, candidate: &Path) -> std::result::Result<(), String> {
        if is_quarantined(&self.target) || is_quarantined(candidate) {
            return Err("the installed app is in quarantine, only Restart Now installs it".into());
        }
        Ok(())
    }

    /// A test opens a player at the two moments that decide who runs from which bundle.
    fn pause(&self, moment: &str) {
        if let Some(hook) = env::var_os("OKP_TEST_EXCHANGE_HOOK").filter(|_| self.fixture) {
            let _ = Command::new(hook).arg(moment).status();
        }
    }

    /// A test may ask for less than a minute.
    pub fn quit_limit(&self) -> Duration {
        env::var("OKP_TEST_QUIT_LIMIT_MS")
            .ok()
            .filter(|_| self.fixture)
            .and_then(|limit| limit.parse().ok())
            .map_or(Duration::from_secs(60), Duration::from_millis)
    }

    fn require_unchanged(&self) -> std::result::Result<(), String> {
        match identity(&self.target) {
            Ok(inode) if inode == self.inode => Ok(()),
            _ => Err("the installed app has changed".into()),
        }
    }

    pub fn reopen_after_failure(&self, error: &str) -> Result<()> {
        if identity(&self.target)? == self.inode {
            Command::new(self.target.join(EXECUTABLE))
                .env("OKP_UPDATE_RESTART_ERROR", error)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
        }
        Ok(())
    }
}

fn check_zip(payload: &Path) -> Result<()> {
    let mut archive = zip::ZipArchive::new(File::open(payload)?)?;
    let mut size = 0_u64;
    for index in 0..archive.len() {
        let entry = archive.by_index(index)?;
        let path = entry
            .enclosed_name()
            .ok_or("The update ZIP contains an unsafe path.")?;
        if !(path.starts_with(APP_NAME) || path.starts_with("__MACOSX"))
            || entry
                .unix_mode()
                .is_some_and(|mode| !matches!(mode & 0o170000, 0 | 0o040000 | 0o100000))
        {
            return Err("The update ZIP contains an unexpected file or link.".into());
        }
        size = size
            .checked_add(entry.size())
            .ok_or("The expanded ZIP is too large.")?;
        if size > 2 * 1024 * 1024 * 1024 {
            return Err("The expanded ZIP is too large.".into());
        }
    }
    Ok(())
}

fn validate_bundle(app: &Path, build: &str, source: &str) -> Result<()> {
    for (key, expected) in [
        ("CFBundleIdentifier", BUNDLE_ID),
        ("CFBundleVersion", build),
        ("OKPSourceSHA", source),
    ] {
        let value = run(Command::new("/usr/bin/plutil")
            .args(["-extract", key, "raw", "-o", "-"])
            .arg(app.join("Contents/Info.plist")))?;
        if value.trim() != expected {
            return Err(format!("The app bundle does not match its expected {key}.").into());
        }
    }
    Ok(())
}

fn validate_signature(app: &Path, requirement: &str) -> Result<()> {
    run(Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(format!("-R={requirement}"))
        .arg(app))?;
    Ok(())
}

fn identity(path: &Path) -> Result<(u64, u64)> {
    let info = path.symlink_metadata()?;
    Ok((info.dev(), info.ino()))
}

fn swap(left: &Path, right: &Path) -> Result<()> {
    let left = CString::new(left.as_os_str().as_bytes())?;
    let right = CString::new(right.as_os_str().as_bytes())?;
    if unsafe { libc::renamex_np(left.as_ptr(), right.as_ptr(), libc::RENAME_SWAP) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

/// Whether macOS may ask in a window before it runs this bundle. What cannot be read
/// counts as yes.
fn is_quarantined(app: &Path) -> bool {
    let Ok(app) = CString::new(app.as_os_str().as_bytes()) else {
        return true;
    };
    let name = c"com.apple.quarantine";
    let size = unsafe {
        let nothing = std::ptr::null_mut();
        libc::getxattr(
            app.as_ptr(),
            name.as_ptr(),
            nothing,
            0,
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    size >= 0 || io::Error::last_os_error().raw_os_error() != Some(libc::ENOATTR)
}

/// Have APP start its engine with an empty profile, write the receipt and end, all
/// before it becomes an app: no window, no Dock icon and no sound. Its home is a folder
/// in the stage, so nothing of the viewer is in reach. The limit after a quit also ends
/// a build that hangs here.
fn prove(app: &Path, release: &Release) -> std::result::Result<(), String> {
    let failed = |_| "its start could not be tried".to_owned();
    let folder = tempfile::Builder::new()
        .prefix("proof-")
        .tempdir_in(app.parent().unwrap_or(app))
        .map_err(failed)?;
    let mut argument = std::ffi::OsString::from(PROOF_ARGUMENT);
    argument.push(folder.path());
    let output = run_child(
        Command::new(app.join(EXECUTABLE))
            .arg(argument)
            .current_dir(folder.path())
            .env("HOME", folder.path())
            .env("CFFIXED_USER_HOME", folder.path())
            .env_remove("OKP_UPDATE_RESTART_RECEIPT")
            .env_remove("OKP_UPDATE_RESTART_ERROR"),
    )
    .map_err(failed)?;
    let expected = format!("{}\n{}\n", release.build, release.source);
    if !output.status.success() {
        // The words of the build may name paths. The status is enough to look further.
        return Err(format!("it did not start ({})", output.status));
    }
    if fs::read_to_string(folder.path().join("started")).is_ok_and(|value| value == expected) {
        Ok(())
    } else {
        Err("it started without saying which build it is".into())
    }
}

/// One line in the system log. The player is gone, and Settings of the next one knows
/// nothing of this.
pub fn log_not_installed(build: &str, reason: &str) {
    let line = format!("OK Player update {build} was not installed at quit: {reason}");
    if let Ok(line) = CString::new(line) {
        unsafe { libc::syslog(libc::LOG_NOTICE, c"%s".as_ptr(), line.as_ptr()) };
    }
}

/// Whether a player runs from the bundle at APP. A process is found by the file it
/// executes, where that is now, also after its bundle was moved.
fn runs_from(app: &Path) -> Result<bool> {
    let executable = app.join(EXECUTABLE);
    let mut pids = vec![0 as libc::pid_t; 4096];
    loop {
        let size = libc::c_int::try_from(std::mem::size_of_val(pids.as_slice()))?;
        let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), size) };
        if count <= 0 {
            return Err(io::Error::last_os_error().into());
        }
        // A full list may be a cut one.
        if (count as usize) < pids.len() {
            pids.truncate(count as usize);
            break;
        }
        pids.resize(pids.len() * 2, 0);
    }
    let mut path = vec![0_u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    Ok(pids.into_iter().any(|pid| {
        let length =
            unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
        length > 0 && path[..length as usize] == *executable.as_os_str().as_bytes()
    }))
}

fn launch(app: &Path, receipt: Option<&Path>) -> Result<Child> {
    let mut command = Command::new(app.join(EXECUTABLE));
    command
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(receipt) = receipt {
        command.env("OKP_UPDATE_RESTART_RECEIPT", receipt);
    }
    Ok(command.spawn()?)
}

fn run(command: &mut Command) -> Result<String> {
    let output = run_child(command)?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        return Err(format!(
            "{} failed: {stderr}",
            command.get_program().to_string_lossy()
        )
        .into());
    }
    Ok(format!(
        "{}{stderr}",
        String::from_utf8_lossy(&output.stdout)
    ))
}
