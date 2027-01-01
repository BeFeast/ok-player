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
/// Lies beside a previous bundle that is kept until the new one has started once. The
/// app takes it away then, and writes `TRIED` beside it at the beginning of every start.
const PREVIOUS: &str = ".previous";
const TRIED: &str = ".tried";
/// Has a build prove itself without its app. Builds that do not know the argument
/// refuse everything that begins with `--verify-` before they become an app.
const PROOF_ARGUMENT: &str = "--verify-update-starts=";

fn install_lock(path: &Path) -> Result<File> {
    let file = open_lock(path)?;
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if try_lock(&file, libc::LOCK_EX)? {
            return Ok(file);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err("Another OK Player process is using the installation.".into())
}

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
    build: String,
    source: String,
    requirement: String,
    fixture: bool,
}

/// What the updater leaves beside the previous bundle.
#[derive(serde::Deserialize, serde::Serialize)]
struct Previous {
    /// The build that was put in its place and has to start once.
    build: String,
    source: String,
    previous_build: String,
    previous_source: String,
    /// The signature both have. The bundle that failed is not asked about anything.
    requirement: String,
}

impl Previous {
    /// `None` when there is no note. A note that cannot be read is an error.
    fn read(stage: &Path) -> Result<Option<Self>> {
        match fs::read(stage.join(PREVIOUS)) {
            Ok(note) => Ok(Some(serde_json::from_slice(&note)?)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Whether the bundle beside this note is still wanted: the build it waits for is
    /// the installed one.
    fn waits_for(&self, installed: &Path) -> Result<bool> {
        Ok(bundle_value(installed, "CFBundleVersion")? == self.build
            && bundle_value(installed, "OKPSourceSHA")? == self.source)
    }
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

/// The staging folders next to the app that nobody holds, with their locks.
fn free_stages(directory: &Path) -> Result<Vec<(PathBuf, File)>> {
    let mut free = Vec::new();
    for entry in fs::read_dir(directory)? {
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
        if unsafe { libc::flock(claim.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            free.push((path, claim));
        }
    }
    Ok(free)
}

/// Remove what nobody needs any more next to the app: the folder of an updater that was
/// ended in the middle, and a previous bundle once the new one has started.
pub fn remove_abandoned_stages(target: &Path, fixture: bool) -> Result<()> {
    let directory = installation_directory(target, fixture)?;
    for (stage, _claim) in free_stages(&directory)? {
        let installed = directory.join(APP_NAME);
        let waits = Previous::read(&stage)
            .and_then(|note| note.map_or(Ok(false), |note| note.waits_for(&installed)));
        // What could not be found out is no reason to remove the only way back.
        if matches!(waits, Ok(false)) {
            remove_stage(&stage);
        }
    }
    Ok(())
}

/// Remove a staging folder, but never from under a program that runs from it, nor when
/// that cannot be found out. The next start of the app tries again.
pub fn remove_stage(stage: &Path) {
    let app = stage.join(APP_NAME);
    // A program that was just ended is listed for a moment longer.
    for _ in 0..20 {
        if matches!(runs_from(&app, None), Ok(false)) {
            let _ = remove_claim_last(stage);
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A folder without its claim is nobody's, so the claim goes when all else is gone. If
/// this is cut off, the next start finds the rest.
fn remove_claim_last(stage: &Path) -> io::Result<()> {
    for entry in fs::read_dir(stage)? {
        let entry = entry?;
        if entry.file_name() == CLAIM {
            continue;
        }
        if entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())?;
        } else {
            fs::remove_file(entry.path())?;
        }
    }
    let claim = stage.join(CLAIM);
    if claim.exists() {
        fs::remove_file(claim)?;
    }
    fs::remove_dir(stage)
}

/// The installed build was tried once and did not get through its start. Give the place
/// back to the previous one. PLAYER is the failed build at its second start: it becomes
/// the previous one right after this.
pub fn go_back(
    target: &Path,
    build: &str,
    source: &str,
    player: libc::pid_t,
    fixture: bool,
) -> Result<()> {
    let directory = installation_directory(target, fixture)?;
    let target = directory.join(APP_NAME);
    validate_bundle(&target, build, source)?;
    for (stage, _claim) in free_stages(&directory)? {
        let Ok(Some(previous)) = Previous::read(&stage) else {
            continue;
        };
        if (previous.build.as_str(), previous.source.as_str()) != (build, source)
            || !stage.join(TRIED).exists()
        {
            continue;
        }
        let app = stage.join(APP_NAME);
        validate_bundle(&app, &previous.previous_build, &previous.previous_source)?;
        validate_signature(&app, &previous.requirement)?;
        let _lock = install_lock(&directory.join(".ok-player-update.lock"))?;
        if runs_from(&target, Some(player))? {
            return Err("Another player runs from this build.".into());
        }
        swap(&app, &target)?;
        // What failed is in the folder now. The next start of the app removes it.
        fs::remove_file(stage.join(PREVIOUS))?;
        return Ok(());
    }
    Err("There is no previous build to go back to.".into())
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
        build: build.to_owned(),
        source: source.to_owned(),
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
                let stage = staging.keep();
                // Without a claim no clean-up takes this only copy for an abandoned one.
                let _ = fs::remove_file(stage.join(CLAIM));
                let backup = stage.join(APP_NAME);
                return Err(format!(
                    "{error} Rollback failed: {rollback}. Previous bundle is at {}.",
                    backup.display(),
                )
                .into());
            }
            remove_stage(&staging.keep());
            return Err(error);
        }
        remove_stage(&staging.keep());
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
    ) -> std::result::Result<(), String> {
        let _lock = install_lock(&self.directory.join(".ok-player-update.lock"))
            .map_err(|_| "another updater is at work")?;
        self.require_unchanged()?;
        self.require_no_quarantine(candidate)?;
        let bad_update = "the signature of the update is not valid";
        validate_signature(&self.target, &self.requirement)
            .map_err(|_| "the signature of the installed app is not valid")?;
        validate_signature(candidate, &self.requirement).map_err(|_| bad_update)?;
        self.prove(candidate, release)?;
        // Before the exchange, so there is no moment without a way back.
        self.keep_way_back(candidate, release)
            .map_err(|_| "the way back could not be prepared")?;
        // After a power loss right after the exchange the new build has to be whole: a cut
        // one could not even note that it was tried. SAFETY: takes nothing, returns nothing.
        unsafe { libc::sync() };
        self.pause("proved");
        // Not under the lock: the limit needs it, and must not wait for a tool that hangs.
        validate_signature(candidate, &self.requirement).map_err(|_| bad_update)?;
        let mut stage: MutexGuard<Stage> = stage.lock().unwrap_or_else(PoisonError::into_inner);
        self.require_unchanged()?;
        let unknown = "the running programs could not be listed";
        if runs_from(&self.target, None).map_err(|_| unknown)? {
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
        if matches!(runs_from(candidate, None), Ok(true))
            && matches!(runs_from(&self.target, None), Ok(false))
        {
            self.pause("back");
            if swap(candidate, &self.target).is_ok() {
                return Err("the player was opened again".into());
            }
        }
        Ok(())
    }

    /// What the new build needs to go back when it does not get through its first start.
    fn keep_way_back(&self, candidate: &Path, release: &Release) -> Result<()> {
        let stage = candidate
            .parent()
            .ok_or("The update has no staging directory.")?;
        let mut file = File::create_new(stage.join(PREVIOUS))?;
        file.write_all(&serde_json::to_vec(&Previous {
            build: release.build.to_string(),
            source: release.source.clone(),
            previous_build: self.build.clone(),
            previous_source: self.source.clone(),
            requirement: self.requirement.clone(),
        })?)?;
        file.sync_all()?;
        // Only the bundle is kept, not the archive it came from.
        for entry in fs::read_dir(stage)?.flatten() {
            if entry.path().extension().is_some_and(|kind| kind == "zip") {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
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

    /// Have APP start its engine with an empty profile, write the receipt and end, all
    /// before it becomes an app: no window, no Dock icon and no sound. Its home is a
    /// folder in the stage, so nothing of the viewer is in reach. It has a time of its
    /// own, from before its first line, so it also ends when this updater was killed.
    fn prove(&self, app: &Path, release: &Release) -> std::result::Result<(), String> {
        let failed = |_| "its start could not be tried".to_owned();
        let folder = tempfile::Builder::new()
            .prefix("proof-")
            .tempdir_in(app.parent().unwrap_or(app))
            .map_err(failed)?;
        let mut argument = std::ffi::OsString::from(PROOF_ARGUMENT);
        argument.push(folder.path());
        let seconds = test_value("OKP_TEST_PROOF_LIMIT_S", self.fixture).unwrap_or(30);
        let mut command = Command::new(app.join(EXECUTABLE));
        command
            .arg(argument)
            .current_dir(folder.path())
            .env("HOME", folder.path())
            .env("CFFIXED_USER_HOME", folder.path())
            .env_remove("OKP_UPDATE_RESTART_RECEIPT")
            .env_remove("OKP_UPDATE_RESTART_ERROR");
        // SAFETY: alarm(2) may be called between fork and exec, and exec keeps the alarm.
        unsafe {
            command.pre_exec(move || {
                libc::alarm(seconds);
                Ok(())
            });
        }
        let output = run_child(&mut command).map_err(failed)?;
        if !output.status.success() {
            // The words of the build may name paths. The status is enough to look further.
            return Err(format!("it did not start ({})", output.status));
        }
        let expected = format!("{}\n{}\n", release.build, release.source);
        if fs::read_to_string(folder.path().join("started")).is_ok_and(|value| value == expected) {
            Ok(())
        } else {
            Err("it started without saying which build it is".into())
        }
    }

    /// A test opens a player at the moments that decide who runs from which bundle.
    fn pause(&self, moment: &str) {
        if let Some(hook) = env::var_os("OKP_TEST_EXCHANGE_HOOK").filter(|_| self.fixture) {
            let _ = Command::new(hook).arg(moment).status();
        }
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
                .env_remove("OKP_UPDATE_RESTART_RECEIPT")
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

fn bundle_value(app: &Path, key: &str) -> Result<String> {
    let value = run(Command::new("/usr/bin/plutil")
        .args(["-extract", key, "raw", "-o", "-"])
        .arg(app.join("Contents/Info.plist")))?;
    Ok(value.trim().to_owned())
}

fn validate_bundle(app: &Path, build: &str, source: &str) -> Result<()> {
    for (key, expected) in [
        ("CFBundleIdentifier", BUNDLE_ID),
        ("CFBundleVersion", build),
        ("OKPSourceSHA", source),
    ] {
        if bundle_value(app, key)? != expected {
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

/// A number that a test sets in the environment. Never outside a fixture.
fn test_value<T: std::str::FromStr>(name: &str, fixture: bool) -> Option<T> {
    env::var(name).ok().filter(|_| fixture)?.parse().ok()
}

/// How long the updater may live after the word `quit`.
pub fn quit_limit(fixture: bool) -> Duration {
    test_value("OKP_TEST_QUIT_LIMIT_MS", fixture)
        .map_or(Duration::from_secs(60), Duration::from_millis)
}

/// One line in the system log. The player is gone, and Settings of the next one knows
/// nothing of this.
pub fn log_not_installed(build: &str, reason: &str) {
    let line = format!("OK Player update {build} was not installed at quit: {reason}");
    if let Ok(line) = CString::new(line) {
        unsafe { libc::syslog(libc::LOG_NOTICE, c"%s".as_ptr(), line.as_ptr()) };
    }
}

/// Whether a player other than EXCEPT runs from the bundle at APP. A process is found by the file it
/// executes, where that is now, also after its bundle was moved.
fn runs_from(app: &Path, except: Option<libc::pid_t>) -> Result<bool> {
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
    Ok(pids
        .into_iter()
        .filter(|&pid| Some(pid) != except)
        .any(|pid| {
            let length =
                unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
            length > 0 && path[..length as usize] == *executable.as_os_str().as_bytes()
        }))
}

fn launch(app: &Path, receipt: Option<&Path>) -> Result<Child> {
    let mut command = Command::new(app.join(EXECUTABLE));
    command
        .process_group(0)
        // A player that took over after a build that failed still has its words.
        .env_remove("OKP_UPDATE_RESTART_RECEIPT")
        .env_remove("OKP_UPDATE_RESTART_ERROR")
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_removal_that_is_cut_off_leaves_the_claim_for_the_next_one() {
        let home = tempfile::tempdir().unwrap();
        let stage = home.path().join(".okp-update-x");
        for number in 0..40 {
            fs::create_dir_all(stage.join(format!("folder {number}/Contents"))).unwrap();
        }
        for name in [CLAIM, PREVIOUS, TRIED] {
            fs::write(stage.join(name), "").unwrap();
        }
        // One that a removal in the order of the disk reaches only after the claim.
        let listed: Vec<_> = fs::read_dir(&stage)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        let claim = listed
            .iter()
            .position(|path| path.ends_with(CLAIM))
            .unwrap();
        let locked = listed[claim..]
            .iter()
            .rfind(|path| path.is_dir())
            .expect("a folder that is listed after the claim")
            .clone();
        let allow = |mode| fs::set_permissions(&locked, fs::Permissions::from_mode(mode)).unwrap();
        allow(0o500);
        assert!(remove_claim_last(&stage).is_err());
        assert!(stage.join(CLAIM).exists());
        allow(0o700);
        remove_claim_last(&stage).unwrap();
        assert!(!stage.exists());
    }
}
