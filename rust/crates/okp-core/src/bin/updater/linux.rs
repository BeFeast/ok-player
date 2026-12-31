use super::*;
use std::io::Read;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt, symlink};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Command, Stdio};

pub const PLATFORM: Platform = Platform::Linux;
const MANAGED_IMAGE: &str = "OK-Player.AppImage";
/// Where one downloaded build waits for the last player to close.
const WAITING: &str = "waiting";
/// The digest of the build that was downloaded last, and how its first start here went.
const CHECKED: &str = "update-check";
/// A cold disk and a busy computer are slow, and nobody waits for this.
const FIRST_START: Duration = Duration::from_secs(60);

pub fn watch_process(pid: libc::pid_t) -> io::Result<OwnedFd> {
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0_u32) } as libc::c_int;
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Linux knows no install at an ordinary quit.
pub fn quit_limit(_fixture: bool) -> Duration {
    Duration::MAX
}

pub fn log_not_installed(_build: &str, _reason: &str) {}

pub fn remove_stage(path: &Path) {
    let _ = fs::remove_dir_all(path);
}

pub fn wait_for_exit(player: &OwnedFd) -> io::Result<bool> {
    let mut event = libc::pollfd {
        fd: player.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    if unsafe { libc::poll(&mut event, 1, 45_000) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(event.revents & libc::POLLIN != 0)
}

pub fn managed_root() -> Result<PathBuf> {
    let data = env::var_os("XDG_DATA_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env::var_os("HOME").unwrap_or_default()).join(".local/share")
        });
    if !data.is_absolute() {
        return Err("The AppImage data directory must be absolute.".into());
    }
    Ok(data.join("ok-player"))
}

pub fn validate_fixture(target: &Path, key: &Path) -> Result<()> {
    require_fixture_target(target, key)
}

pub struct Installation {
    directory: PathBuf,
    target: PathBuf,
    previous: PathBuf,
    inode: (u64, u64),
}

fn managed_directory(target: &Path, fixture: bool) -> Result<PathBuf> {
    let directory = target
        .parent()
        .ok_or("No managed AppImage installation directory.")?
        .canonicalize()?;
    if target.file_name().is_none_or(|name| name != MANAGED_IMAGE)
        || (!fixture && directory != managed_root()?.canonicalize()?)
    {
        return Err(
            "Use the managed OK Player AppImage launcher to install in-app updates.".into(),
        );
    }
    require_owned_directory(&directory)?;
    Ok(directory)
}

fn link_of(build: &str) -> PathBuf {
    PathBuf::from(format!(
        "builds/{build}/OK-Player-0.11.0-beta.0.{build}-x86_64.AppImage"
    ))
}

fn number_of(release: &Release) -> Result<u64> {
    let number = release.build.number();
    number.ok_or_else(|| "The release is not a Linux build.".into())
}

/// The number of the build that the next start opens.
fn next_start(directory: &Path) -> Result<u64> {
    let link = fs::read_link(directory.join(MANAGED_IMAGE))?;
    link.parent()
        .and_then(|build| build.file_name()?.to_str())
        .filter(|build| link == link_of(build))
        .and_then(|build| build.parse().ok())
        .ok_or_else(|| "The managed AppImage is not a published build.".into())
}

/// Download and verify `release`, and put it beside the installed builds. The installed one
/// stays what it is, so this also works while players are open.
pub fn keep(
    feed: &Feed,
    release: &Release,
    target: &Path,
    fixture: bool,
    guard: &Arc<Mutex<Stage>>,
) -> Result<()> {
    let directory = managed_directory(target, fixture)?;
    // Another player may be at the same download. This one waits, and finds it done.
    let lock = lock_file(&directory.join(".waiting.lock"))?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } < 0 {
        return Err(io::Error::last_os_error().into());
    }
    let waiting = directory.join(WAITING);
    let place = waiting.join(release.build.to_string());
    if next_start(&directory)? < number_of(release)? {
        let tried = Tried::read(&directory, release);
        if tried == Tried::Refused {
            return tried_in_vain(&tried, release);
        }
        let mut preparing = guard.lock().unwrap_or_else(PoisonError::into_inner);
        let staging = tempfile::Builder::new()
            .prefix(".okp-update-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&directory)?;
        if let Stage::Preparing(path) = &mut *preparing {
            *path = Some(staging.path().to_owned());
        }
        drop(preparing);
        if !is_whole(&place, release)? {
            let payload = feed.stage(release, staging.path())?;
            make_runnable(&payload)?;
            let build = package(&payload, release, staging.path())?;
            // One that nobody installed is of no use any more.
            remove_waiting(&waiting)?;
            fs::DirBuilder::new().mode(0o700).create(&waiting)?;
            fs::rename(build, &place)?;
            File::open(&waiting)?.sync_all()?;
        }
        if tried != Tried::Passed {
            let image = place.join(&release.filename);
            let now = match starts(&image, release, staging.path(), fixture)? {
                Some(true) => Tried::Passed,
                Some(false) => Tried::Refused,
                None => tried.once_more(),
            };
            now.write(&directory, release, staging.path())?;
            if now == Tried::Refused {
                remove_waiting(&waiting)?;
            }
            if now != Tried::Passed {
                return tried_in_vain(&now, release);
            }
        }
    }
    say("ready");
    Ok(())
}

fn remove_waiting(waiting: &Path) -> Result<()> {
    if waiting.symlink_metadata().is_ok() {
        require_owned_directory(waiting)?;
        fs::remove_dir_all(waiting)?;
    }
    Ok(())
}

/// The player asks no more for this build until it is opened again.
fn tried_in_vain(tried: &Tried, release: &Release) -> Result<()> {
    say("later");
    let build = &release.build;
    Err(match tried {
        Tried::Refused => format!(
            "Build {build} does not start on this computer, so it is not installed. You keep the build you have."
        ),
        _ => format!(
            "Build {build} could not be tried on this computer. OK Player tries it again after its next start."
        ),
    }
    .into())
}

/// What is known of the start of one downloaded build here.
#[derive(Clone, Copy, PartialEq)]
enum Tried {
    /// So often it could not be found out.
    InVain(u8),
    Passed,
    /// It fell, or it is another build than it should be. Or nobody could find out three times.
    Refused,
}

impl Tried {
    const MOST: u8 = 3;

    fn read(directory: &Path, release: &Release) -> Self {
        let note = fs::read_to_string(directory.join(CHECKED)).unwrap_or_default();
        let known = note
            .strip_prefix(release.sha256.as_str())
            .map_or("", str::trim);
        match known {
            "passed" => Self::Passed,
            "refused" => Self::Refused,
            count => Self::InVain(count.parse().unwrap_or(0)),
        }
    }

    fn once_more(self) -> Self {
        match self {
            Self::InVain(count) if count + 1 < Self::MOST => Self::InVain(count + 1),
            _ => Self::Refused,
        }
    }

    fn write(self, directory: &Path, release: &Release, stage: &Path) -> Result<()> {
        let known = match self {
            Self::InVain(count) => count.to_string(),
            Self::Passed => "passed".to_owned(),
            Self::Refused => "refused".to_owned(),
        };
        let note = stage.join(CHECKED);
        fs::write(&note, format!("{}\n{known}\n", release.sha256))?;
        fs::rename(note, directory.join(CHECKED))?;
        Ok(())
    }
}

/// Start `image` once, without a window and with an empty profile of its own: its libraries load,
/// libmpv opens, and it says which build it is. None when that cannot be told: the computer may be
/// busy or its disk full, or somebody has ended it.
fn starts(image: &Path, release: &Release, stage: &Path, fixture: bool) -> Result<Option<bool>> {
    let profile = stage.join("first-start");
    fs::DirBuilder::new().mode(0o700).create(&profile)?;
    let said = stage.join("first-start.out");
    let mut command = Command::new(image);
    command
        .arg("--self-check")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(File::create_new(&said)?)
        .stderr(Stdio::null());
    for name in ["DISPLAY", "WAYLAND_DISPLAY", "DBUS_SESSION_BUS_ADDRESS"] {
        command.env_remove(name);
    }
    for name in [
        "HOME",
        "XDG_CACHE_HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_RUNTIME_DIR",
        "XDG_STATE_HOME",
    ] {
        command.env(name, &profile);
    }
    // Where there is no FUSE it unpacks itself.
    command.env("TMPDIR", &profile);
    as_a_new_start(&mut command);
    let mut check = CHECK.lock().unwrap_or_else(PoisonError::into_inner);
    let mut child = match command.spawn() {
        Ok(child) => child,
        // Not a program for this computer, or its loader is not here.
        Err(error) if matches!(error.raw_os_error(), Some(libc::ENOEXEC | libc::ENOENT)) => {
            return Ok(Some(false));
        }
        Err(error) => return Err(error.into()),
    };
    *check = Some(child.id());
    drop(check);
    let limit = env::var("OKP_TEST_FIRST_START_MS")
        .ok()
        .filter(|_| fixture)
        .and_then(|limit| limit.parse().ok())
        .map_or(FIRST_START, Duration::from_millis);
    let deadline = Instant::now() + limit;
    let status = loop {
        let mut check = CHECK.lock().unwrap_or_else(PoisonError::into_inner);
        // It leaves `CHECK` in the step that reaps it, so nobody ends another process in its place.
        if let Some(status) = child.try_wait()? {
            *check = None;
            break status;
        }
        if Instant::now() >= deadline {
            end_check(&mut check);
            return Ok(None);
        }
        drop(check);
        std::thread::sleep(Duration::from_millis(50));
    };
    let expected = format!("{}\n{}\n", release.build, release.source);
    let right = fs::read_to_string(said).is_ok_and(|said| said == expected);
    let ended = matches!(
        status.signal(),
        Some(libc::SIGKILL | libc::SIGTERM | libc::SIGINT | libc::SIGHUP)
    );
    Ok(if status.success() {
        Some(right)
    } else if ended || !has_room(stage, release)? {
        None
    } else {
        Some(false)
    })
}

/// Whether the disk had room for a start: unpacked, a build is some three times its size.
fn has_room(stage: &Path, release: &Release) -> Result<bool> {
    let path = std::ffi::CString::new(stage.as_os_str().as_bytes())?;
    let mut disk: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut disk) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    // What it unpacked can still be there, so this is no more than the margin it needs.
    Ok(disk.f_bavail.saturating_mul(disk.f_frsize) > release.size)
}

/// The first start that is under way, which leads a group of processes of its own.
static CHECK: Mutex<Option<u32>> = Mutex::new(None);

/// The player goes: a first start that is under way ends, and all that it has started.
pub fn end_first_start() {
    end_check(&mut CHECK.lock().unwrap_or_else(PoisonError::into_inner));
}

fn end_check(check: &mut Option<u32>) {
    let Some(leader) = check.take().map(|leader| leader as libc::pid_t) else {
        return;
    };
    // Asked first: an AppImage takes its mount away then.
    unsafe { libc::kill(-leader, libc::SIGTERM) };
    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline {
        // Without this the leader would stay in the group.
        unsafe { libc::waitpid(leader, std::ptr::null_mut(), libc::WNOHANG) };
        if unsafe { libc::kill(-leader, 0) } != 0 {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    unsafe {
        libc::kill(-leader, libc::SIGKILL);
        libc::waitpid(leader, std::ptr::null_mut(), 0);
    }
}

/// Without what the environment has of the build that runs now.
fn as_a_new_start(command: &mut Command) {
    for name in [
        "APPIMAGE",
        "APPDIR",
        "ARGV0",
        "OWD",
        "LD_LIBRARY_PATH",
        "LD_PRELOAD",
        "OKP_UPDATE_RESTART_RECEIPT",
        "OKP_UPDATE_RESTART_ERROR",
    ] {
        command.env_remove(name);
    }
    if !fs::metadata("/dev/fuse").is_ok_and(|info| info.file_type().is_char_device()) {
        command.env("APPIMAGE_EXTRACT_AND_RUN", "1");
    }
}

/// Whether `build` is a folder of ours with exactly the file of `release`.
fn is_whole(build: &Path, release: &Release) -> Result<bool> {
    if build.symlink_metadata().is_err() {
        return Ok(false);
    }
    require_owned_directory(build)?;
    let image = build.join(&release.filename);
    Ok(image_identity(&image).is_ok()
        && okp_core::signed_updates::matches_payload(release, &image)?)
}

/// A copy of the build that waits, for Restart Now.
pub fn kept(directory: &Path, release: &Release, stage: &Path) -> Result<Option<PathBuf>> {
    let build = directory.join(WAITING).join(release.build.to_string());
    if !is_whole(&build, release)? {
        return Ok(None);
    }
    let copy = stage.join(&release.filename);
    fs::copy(build.join(&release.filename), &copy)?;
    File::open(&copy)?.sync_all()?;
    Ok(okp_core::signed_updates::matches_payload(release, &copy)?.then_some(copy))
}

/// The player closes: when it has ended and no other one is open, the next start is `release`.
/// Nothing is opened, and the build before stays where it is.
pub fn switch(release: &Release, target: &Path, fixture: bool, player: &OwnedFd) -> Result<()> {
    let directory = managed_directory(target, fixture)?;
    let number = release.build.to_string();
    let waiting = directory.join(WAITING).join(&number);
    let builds = directory.join("builds");
    require_owned_directory(&builds)?;
    let place = builds.join(&number);
    // Read before the player ends, so that whoever opens it again at once does not wait.
    let from = [&place, &waiting]
        .into_iter()
        .find(|build| build.symlink_metadata().is_ok())
        .ok_or("The downloaded build is gone.")?;
    if !is_whole(from, release)? {
        return Err("The downloaded build is not the published one.".into());
    }
    if from == &waiting && Tried::read(&directory, release) != Tried::Passed {
        return Err("The downloaded build has not started here yet.".into());
    }
    let inode = image_identity(&from.join(&release.filename))?;
    if !wait_for_exit(player)? {
        return Err("OK Player did not quit in time. The update was left untouched.".into());
    }
    // Every open player holds this lock, and the last one to close gets it.
    let _lock = install_lock(&directory.join(".appimage.lock"))?;
    if next_start(&directory)? >= number_of(release)? {
        return Ok(());
    }
    if from == &waiting && place.symlink_metadata().is_err() {
        fs::rename(&waiting, &place)?;
        File::open(&builds)?.sync_all()?;
    }
    if image_identity(&place.join(&release.filename))? != inode {
        return Err("The downloaded build changed during the update.".into());
    }
    let stage = tempfile::Builder::new()
        .prefix(".okp-update-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(&directory)?;
    point_at(&link_of(&number), &directory, stage.path())?;
    File::open(&directory)?.sync_all()?;
    Ok(())
}

/// A folder in `stage` with the verified `payload` and what is known of it.
fn package(payload: &Path, release: &Release, stage: &Path) -> Result<PathBuf> {
    let directory = stage.join("build");
    fs::DirBuilder::new().mode(0o700).create(&directory)?;
    fs::rename(payload, directory.join(&release.filename))?;
    let mut provenance = File::create_new(directory.join("release.json"))?;
    serde_json::to_writer(&mut provenance, release)?;
    provenance.sync_all()?;
    File::open(&directory)?.sync_all()?;
    Ok(directory)
}

fn make_runnable(payload: &Path) -> Result<()> {
    let mut header = [0_u8; 20];
    File::open(payload)?.read_exact(&mut header)?;
    if &header[..4] != b"\x7fELF" || &header[8..11] != b"AI\x02" || header[18..20] != [0x3e, 0] {
        return Err("The update is not an x86-64 type-2 AppImage.".into());
    }
    fs::set_permissions(payload, fs::Permissions::from_mode(0o755))?;
    Ok(())
}

fn point_at(relative: &Path, directory: &Path, stage: &Path) -> Result<()> {
    let link = stage.join("current");
    symlink(relative, &link)?;
    fs::rename(link, directory.join(MANAGED_IMAGE))?;
    Ok(())
}

pub fn installation(target: &Path, build: &str, _: &str, fixture: bool) -> Result<Installation> {
    let directory = managed_directory(target, fixture)?;
    let target = directory.join(MANAGED_IMAGE);
    let previous = fs::read_link(&target)?;
    if previous != link_of(build) {
        return Err("The managed AppImage has changed since this instance was launched.".into());
    }
    let previous_image = directory.join(&previous);
    if previous_image.canonicalize()? != previous_image {
        return Err("The installed AppImage path contains an unexpected link.".into());
    }
    let inode = image_identity(&previous_image)?;
    Ok(Installation {
        directory,
        target,
        previous,
        inode,
    })
}

impl Installation {
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn prepare(&self, payload: &Path, _: &Release) -> Result<PathBuf> {
        make_runnable(payload)?;
        Ok(payload.to_path_buf())
    }

    pub fn apply(
        &self,
        payload: PathBuf,
        release: &Release,
        staging: tempfile::TempDir,
    ) -> Result<()> {
        let stage = staging.path();
        let lock = install_lock(&self.directory.join(".appimage.lock"))?;
        let builds = self.directory.join("builds");
        require_owned_directory(&builds)?;
        let archived = builds.join(release.build.to_string());
        let image = archived.join(&release.filename);
        if archived.exists() {
            require_owned_directory(&archived)?;
            image_identity(&image)?;
            if !okp_core::signed_updates::matches_payload(release, &image)? {
                return Err("Different bytes already exist for the update build.".into());
            }
        } else {
            fs::rename(package(&payload, release, stage)?, &archived)?;
            File::open(builds)?.sync_all()?;
        }
        let relative = image.strip_prefix(&self.directory)?;
        let next_inode = image_identity(&image)?;
        let previous_image = self.directory.join(&self.previous);
        if fs::read_link(&self.target)? != self.previous
            || image_identity(&previous_image)? != self.inode
        {
            return Err("The managed AppImage changed during the update.".into());
        }
        self.set_current(relative, stage)?;
        let synchronized = File::open(&self.directory).and_then(|directory| directory.sync_all());
        drop(lock);

        let receipt = stage.join("started");
        let entered = synchronized
            .map_err(Into::into)
            .and_then(|()| self.launch(&image, Some(&receipt), None))
            .and_then(|child| await_startup(child, &receipt, release));
        if let Err(error) = entered {
            let _lock = install_lock(&self.directory.join(".appimage.lock"))?;
            if fs::read_link(&self.target)? == relative
                && image_identity(&image)? == next_inode
                && image_identity(&previous_image)? == self.inode
            {
                self.set_current(&self.previous, stage)?;
                File::open(&self.directory)?.sync_all()?;
            }
            return Err(error);
        }
        Ok(())
    }

    fn set_current(&self, relative: &Path, stage: &Path) -> Result<()> {
        point_at(relative, &self.directory, stage)
    }

    pub fn reopen_after_failure(&self, error: &str) -> Result<()> {
        let previous_image = self.directory.join(&self.previous);
        if fs::read_link(&self.target)? == self.previous
            && image_identity(&previous_image)? == self.inode
        {
            self.launch(&previous_image, None, Some(error))?;
        }
        Ok(())
    }

    fn launch(&self, image: &Path, receipt: Option<&Path>, failure: Option<&str>) -> Result<Child> {
        let lock = self.directory.join(".appimage.lock");
        let mut command = Command::new("/usr/bin/flock");
        command
            .process_group(0)
            .args(["--close", "--shared"])
            .arg(lock)
            .arg(image)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        as_a_new_start(&mut command);
        command
            .env("OKP_MANAGED_APPIMAGE", "1")
            .env_remove("OKP_SKIP_UPDATE_CHECK");
        if let Some(path) = receipt {
            command.env("OKP_UPDATE_RESTART_RECEIPT", path);
        }
        if let Some(message) = failure {
            command.env("OKP_UPDATE_RESTART_ERROR", message);
        }
        Ok(command.spawn()?)
    }
}

fn image_identity(path: &Path) -> Result<(u64, u64)> {
    let info = path.symlink_metadata()?;
    if !info.is_file()
        || info.nlink() != 1
        || info.uid() != unsafe { libc::geteuid() }
        || info.mode() & 0o022 != 0
        || info.mode() & 0o100 == 0
    {
        return Err("The installed AppImage is not a private executable file.".into());
    }
    Ok((info.dev(), info.ino()))
}
