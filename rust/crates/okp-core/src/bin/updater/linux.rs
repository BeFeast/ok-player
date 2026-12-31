use super::*;
use okp_core::signed_update_state::Mode;
use std::ffi::OsString;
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
/// Beside a build that went in at a close and has not opened a window yet: what is needed to go back.
const FIRST_START_FOLDER: &str = "first-start";
const NOTE: &str = "note.json";
/// How long a build that went in at a close may take until its first window.
const FIRST_WINDOW: Duration = Duration::from_secs(60);
const STAGE_PREFIX: &str = ".okp-update-";
const CLAIM: &str = "claim";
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
        let went_back = went_back(&directory, release);
        let tried = Tried::read(&directory, &release.sha256);
        if tried == Tried::Refused {
            remove_waiting(&waiting)?;
            return tried_in_vain(&tried, release);
        }
        if went_back {
            remove_waiting(&waiting)?;
            say("later");
            return Err(format!(
                "Build {} was installed before, and you went back. Choose Install & Relaunch to have it again.",
                release.build
            )
            .into());
        }
        let is_there = is_whole(&place, release)?;
        if !is_there && !has_room_for(&directory, release, fixture)? {
            say("later");
            return Err(format!(
                "There is not enough room on the disk for build {}. OK Player tries again after its next start.",
                release.build
            )
            .into());
        }
        let mut preparing = guard.lock().unwrap_or_else(PoisonError::into_inner);
        let staging = tempfile::Builder::new()
            .prefix(STAGE_PREFIX)
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&directory)?;
        if let Stage::Preparing(path) = &mut *preparing {
            *path = Some(staging.path().to_owned());
        }
        let _claim = claim(staging.path())?;
        drop(preparing);
        if !is_there {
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
            now.write(&directory, &release.sha256, staging.path())?;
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

    fn read(directory: &Path, sha256: &str) -> Self {
        let note = fs::read_to_string(directory.join(CHECKED)).unwrap_or_default();
        let known = note.strip_prefix(sha256).map_or("", str::trim);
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

    fn write(self, directory: &Path, sha256: &str, stage: &Path) -> Result<()> {
        let known = match self {
            Self::InVain(count) => count.to_string(),
            Self::Passed => "passed".to_owned(),
            Self::Refused => "refused".to_owned(),
        };
        let note = stage.join(CHECKED);
        fs::write(&note, format!("{sha256}\n{known}\n"))?;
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

/// Someone installed `release` here already, and the next start is an older one all the same: the owner
/// or a failed start has gone back.
fn went_back(directory: &Path, release: &Release) -> bool {
    let place = directory.join("builds").join(release.build.to_string());
    place.symlink_metadata().is_ok()
}

fn free_space(path: &Path) -> Result<u64> {
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let mut disk: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut disk) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(disk.f_bavail.saturating_mul(disk.f_frsize))
}

fn has_fuse() -> bool {
    fs::metadata("/dev/fuse").is_ok_and(|info| info.file_type().is_char_device())
}

/// Whether a download and its first start leave room for what the viewer does meanwhile.
fn has_room_for(directory: &Path, release: &Release, fixture: bool) -> Result<bool> {
    const REST: u64 = 64 << 20;
    // Without FUSE the build unpacks itself for its first start, to some three times its size.
    let times = if has_fuse() { 1 } else { 4 };
    let test = env::var("OKP_TEST_FREE_BYTES").ok().filter(|_| fixture);
    let free = match test.and_then(|bytes| bytes.parse().ok()) {
        Some(bytes) => bytes,
        None => free_space(directory)?,
    };
    Ok(free > release.size.saturating_mul(times).saturating_add(REST))
}

/// Mark a stage as in use for as long as this process lives.
pub fn claim(stage: &Path) -> Result<File> {
    install_lock(&stage.join(CLAIM))
}

/// Remove the folders of helpers that were ended in the middle.
pub fn remove_abandoned_stages(target: &Path, fixture: bool) -> Result<()> {
    let directory = managed_directory(target, fixture)?;
    // A download that is under way has this lock.
    let downloads = lock_file(&directory.join(".waiting.lock"))?;
    if !try_lock(&downloads) {
        return Ok(());
    }
    for entry in fs::read_dir(&directory)? {
        let path = entry?.path();
        let name = path.file_name().and_then(|name| name.to_str());
        if !name.is_some_and(|name| name.starts_with(STAGE_PREFIX))
            || require_owned_directory(&path).is_err()
        {
            continue;
        }
        let claim = path.join(CLAIM);
        let is_free = if claim.symlink_metadata().is_ok() {
            lock_file(&claim).is_ok_and(|claim| try_lock(&claim))
        } else {
            // Of an updater that made no claim, or it is about to.
            let age = path.metadata()?.modified()?.elapsed().unwrap_or_default();
            age > Duration::from_secs(24 * 60 * 60)
        };
        if is_free {
            let _ = fs::remove_dir_all(&path);
        }
    }
    Ok(())
}

fn try_lock(file: &File) -> bool {
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
}

/// Whether the disk had room for a start: unpacked, a build is some three times its size.
fn has_room(stage: &Path, release: &Release) -> Result<bool> {
    // What it unpacked can still be there, so this is no more than the margin it needs.
    Ok(free_space(stage)? > release.size)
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
    if !has_fuse() {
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

/// What a player that closes leaves to the helper.
pub struct Switch<'a> {
    pub channel: Channel,
    /// The build of that player, and the digest of the one that waits.
    pub running: &'a str,
    pub expected: &'a str,
    pub target: &'a Path,
    pub fixture: bool,
}

/// The player closes: when it has ended and no other one is open, the next start is the build that
/// waits. Nothing is opened, and the build before stays where it is. `published` asks the channel.
pub fn switch(
    asked: &Switch,
    player: &OwnedFd,
    published: impl FnOnce() -> Result<Option<Release>>,
) -> Result<()> {
    let directory = managed_directory(asked.target, asked.fixture)?;
    let has_started = || Tried::read(&directory, asked.expected) == Tried::Passed;
    const NOT_YET: &str = "The downloaded build has not started here yet.";
    if !has_started() {
        return Err(NOT_YET.into());
    }
    if !wait_for_exit(player)? {
        return Err("OK Player did not quit in time. The update was left untouched.".into());
    }
    // Every open player holds this lock, and the last one to close gets it. It is given back for the
    // question to the channel: whoever opens the player meanwhile does not wait for the network.
    let players = directory.join(".appimage.lock");
    drop(install_lock(&players)?);
    let release = published()?
        .filter(|release| release.sha256 == asked.expected)
        .ok_or("The channel changed. Nothing was installed.")?;
    // The answer is good for a moment only, so there is no long wait any more. All that counts is read
    // from here on: other players and the owner may have changed it since this one closed.
    let _lock = install_lock_within(&players, Duration::from_secs(2))?;
    if next_start(&directory)? >= number_of(&release)? {
        return Ok(());
    }
    if fs::read_link(directory.join(MANAGED_IMAGE))? != link_of(asked.running) {
        return Err("Another build was chosen for the next start.".into());
    }
    if !is_wanted(&directory, asked.channel, &release) {
        return Ok(());
    }
    if !has_started() {
        return Err(NOT_YET.into());
    }
    if went_back(&directory, &release) {
        return Err("This build was installed before, and somebody went back.".into());
    }
    let number = release.build.to_string();
    let waiting = directory.join(WAITING).join(&number);
    let builds = directory.join("builds");
    require_owned_directory(&builds)?;
    if !is_whole(&waiting, &release)? {
        return Err("The downloaded build is not the published one.".into());
    }
    let stage = tempfile::Builder::new()
        .prefix(STAGE_PREFIX)
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(&directory)?;
    let note = FirstStart {
        build: number_of(&release)?,
        source: release.source.clone(),
        sha256: release.sha256.clone(),
        previous: asked.running.to_owned(),
        limit_ms: test_limit("OKP_TEST_FIRST_WINDOW_MS", asked.fixture),
    };
    note.leave(&directory, stage.path())?;
    fs::rename(&waiting, builds.join(&number))?;
    File::open(&builds)?.sync_all()?;
    point_at(&link_of(&number), &directory, stage.path())?;
    File::open(&directory)?.sync_all()?;
    remove_old_builds(&builds, note.build, asked.running.parse()?);
    Ok(())
}

/// Keep the new build, the one before, and the last one between them that somebody went back from.
/// Nobody runs any of the others: this has the lock of every open player.
fn remove_old_builds(builds: &Path, new: u64, before: u64) {
    let ours: Vec<u64> = fs::read_dir(builds)
        .into_iter()
        .flatten()
        .filter_map(|entry| is_our_build(&entry.ok()?.path()))
        .collect();
    let left = ours
        .iter()
        .copied()
        .filter(|it| (before + 1..new).contains(it));
    let left = left.max();
    for build in ours {
        if build != new && build != before && Some(build) != left {
            let _ = fs::remove_dir_all(builds.join(build.to_string()));
        }
    }
}

/// The number of the build in `folder`, when an updater or the installer has put it there: nothing but
/// the image and what is known of it.
fn is_our_build(folder: &Path) -> Option<u64> {
    let name = folder.file_name()?.to_str()?;
    let build = name
        .parse::<u64>()
        .ok()
        .filter(|it| it.to_string() == name)?;
    require_owned_directory(folder).ok()?;
    let known: serde_json::Value =
        serde_json::from_slice(&fs::read(folder.join("release.json")).ok()?).ok()?;
    let image = link_of(name);
    let image = image.file_name()?;
    let nothing_else = fs::read_dir(folder).ok()?.all(|entry| {
        entry.is_ok_and(|it| it.file_name() == "release.json" || it.file_name() == image)
    });
    (known["build"] == build && nothing_else).then_some(build)
}

fn test_limit(name: &str, fixture: bool) -> Option<u64> {
    env::var(name).ok().filter(|_| fixture)?.parse().ok()
}

/// What the launcher needs for the first start of a build that went in at a close.
#[derive(serde::Deserialize, serde::Serialize)]
struct FirstStart {
    build: u64,
    source: String,
    sha256: String,
    previous: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    limit_ms: Option<u64>,
}

impl FirstStart {
    /// With a copy of this updater, which is of the build before: that one is known to work here.
    fn leave(&self, directory: &Path, stage: &Path) -> Result<()> {
        let folder = stage.join(FIRST_START_FOLDER);
        fs::DirBuilder::new().mode(0o700).create(&folder)?;
        let updater = folder.join("okp-updater");
        fs::copy("/proc/self/exe", &updater)?;
        fs::set_permissions(&updater, fs::Permissions::from_mode(0o700))?;
        File::open(&updater)?.sync_all()?;
        let mut note = File::create_new(folder.join(NOTE))?;
        serde_json::to_writer(&mut note, self)?;
        note.sync_all()?;
        File::open(&folder)?.sync_all()?;
        let place = directory.join(FIRST_START_FOLDER);
        if place.symlink_metadata().is_ok() {
            require_owned_directory(&place)?;
            fs::remove_dir_all(&place)?;
        }
        fs::rename(folder, place)?;
        Ok(())
    }
}

/// The launcher starts a build that went in at a close for the first time. When it does not open a
/// window, the build before is the next start again, and opens at once with a line that says so.
/// Returns the exit status of the player.
pub fn first_start(root: &Path, args: &[OsString]) -> Result<i32> {
    let directory = root.canonicalize()?;
    require_owned_directory(&directory)?;
    let folder = directory.join(FIRST_START_FOLDER);
    let start = || {
        let mut command = Command::new("/usr/bin/flock");
        command
            .arg("--shared")
            .arg(directory.join(".appimage.lock"))
            .arg(directory.join(MANAGED_IMAGE))
            .args(args);
        command
    };
    // A second click while the first start is under way opens the player as always.
    let claim = lock_file(&folder.join(CLAIM)).ok().filter(try_lock);
    let note = fs::read(folder.join(NOTE)).ok();
    let note = note.and_then(|note| serde_json::from_slice::<FirstStart>(&note).ok());
    let (Some(_claim), Some(note)) = (claim, note) else {
        return Err(start().exec().into());
    };
    let new = link_of(&note.build.to_string());
    if fs::read_link(directory.join(MANAGED_IMAGE))? != new {
        let _ = fs::remove_dir_all(&folder); // the owner has chosen another one since
        return Err(start().exec().into());
    }
    let has_display = ["WAYLAND_DISPLAY", "DISPLAY"]
        .iter()
        .any(|name| env::var_os(name).is_some_and(|value| !value.is_empty()));
    if !has_display {
        return Err(start().exec().into()); // no build could open a window here
    }
    let receipt = folder.join("started");
    let _ = fs::remove_file(&receipt);
    let mut child = start()
        .process_group(0)
        .env("OKP_UPDATE_RESTART_RECEIPT", &receipt)
        .spawn()?;
    let expected = format!("{}\n{}\n", note.build, note.source);
    let limit = note.limit_ms.map_or(FIRST_WINDOW, Duration::from_millis);
    let deadline = Instant::now() + limit;
    let problem = loop {
        if fs::read_to_string(&receipt).is_ok_and(|value| value == expected) {
            let _ = Tried::Passed.write(&directory, &note.sha256, &folder);
            let _ = fs::remove_dir_all(&folder);
            return Ok(exit_code(child.wait()?));
        }
        if let Some(status) = child.try_wait()? {
            let code = exit_code(status);
            // It gave its work to an open player, or somebody has ended it: that says nothing of it.
            if matches!(code, 0 | 129 | 130 | 137 | 143) {
                return Ok(code);
            }
            break "ended before its first window";
        }
        if Instant::now() >= deadline {
            end_check(&mut Some(child.id()));
            break "did not open a window";
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let _ = Tried::Refused.write(&directory, &note.sha256, &folder);
    let previous = link_of(&note.previous);
    image_identity(&directory.join(&previous))?;
    {
        let _lock = install_lock(&directory.join(".appimage.lock"))?;
        if fs::read_link(directory.join(MANAGED_IMAGE))? == new {
            point_at(&previous, &directory, &folder)?;
            File::open(&directory)?.sync_all()?;
        }
    }
    let _ = fs::remove_dir_all(&folder);
    let said = format!(
        "Build {} {problem}, so you have build {} again. It is not installed by itself any more.",
        note.build, note.previous
    );
    Err(start().env("OKP_UPDATE_RESTART_ERROR", said).exec().into())
}

fn exit_code(status: std::process::ExitStatus) -> i32 {
    let ended = status.signal().map(|signal| 128 + signal);
    status.code().or(ended).unwrap_or(1)
}

/// Whether the viewer still wants `release` at the close. The files are those of the page in Settings,
/// which another player may have changed since.
fn is_wanted(directory: &Path, channel: Channel, release: &Release) -> bool {
    let chosen = |name: &str| {
        let text = fs::read_to_string(directory.join(name)).ok()?;
        Some(text.trim().to_owned())
    };
    let is = |name: &str, value: &str| chosen(name).is_none_or(|chosen| chosen == value);
    is("update-mode", Mode::Background.name())
        && is("update-channel", channel.name())
        && chosen(&format!("skipped-{}", channel.name())) != Some(release.build.to_string())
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
        // Whatever ends this from here on, the build has not started until it says so.
        Tried::InVain(0).write(&self.directory, &release.sha256, stage)?;
        self.set_current(relative, stage)?;
        let synchronized = File::open(&self.directory).and_then(|directory| directory.sync_all());
        drop(lock);

        let receipt = stage.join("started");
        let entered = synchronized
            .map_err(Into::into)
            .and_then(|()| self.launch(&image, Some(&receipt), None))
            .and_then(|child| await_startup(child, &receipt, release));
        if let Err(error) = entered {
            // The close of a player does not bring it back.
            Tried::Refused.write(&self.directory, &release.sha256, stage)?;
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
        Tried::Passed.write(&self.directory, &release.sha256, stage)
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
