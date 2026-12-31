use super::*;
use candidate::Candidate;
use okp_core::signed_update_state::Mode;
use okp_core::signed_update_state::{first_window, launchers};
use std::ffi::OsString;
use std::io::Read;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt, symlink};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, Stdio};
use verdict::Verdict;

#[path = "candidate.rs"]
mod candidate;
#[path = "players.rs"]
mod players;
#[path = "verdict.rs"]
mod verdict;

use candidate::Outcome;
pub use candidate::{AS_ALWAYS, first_start, follow_channel};

pub const PLATFORM: Platform = Platform::Linux;
const MANAGED_IMAGE: &str = "OK-Player.AppImage";
/// Where one downloaded build waits for the last player to close.
const WAITING: &str = "waiting";
const STAGE_PREFIX: &str = ".okp-update-";
/// The mark of the folders that an updater makes and removes. Whoever works in one holds a lock on it.
const CLAIM: &str = "claim";
const MARK: &str = "Made by the updater of OK Player.\n";
/// In a stage: the folder of a start without a window, what that says, a build, and a link.
const PROFILE: &str = "profile";
const SAID: &str = "said";
const BUILD: &str = "build";
const LINK: &str = "current";
/// Something that is being removed.
const GONE: &str = "gone";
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
    /// The build that asks, which the link names.
    running: String,
    previous: PathBuf,
    inode: (u64, u64),
    fixture: bool,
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
    if next_start(&directory)? >= number_of(release)? {
        say("ready");
        return Ok(());
    }
    let build = &release.build;
    let known = Verdict::read(&directory, &release.sha256);
    if known == Verdict::Refused {
        remove_waiting(&waiting)?;
        return later(format!(
            "Build {build} does not start on this computer, so it is not installed. You keep the build you have."
        ));
    }
    if Candidate::waits(&directory, &release.sha256) {
        say("candidate");
        return Ok(());
    }
    if went_back(&directory, release, known) {
        remove_waiting(&waiting)?;
        return later(format!(
            "Build {build} was installed before, and you went back. Choose Install & Relaunch to have it again."
        ));
    }
    if !has_a_place(&directory, release) {
        return later(format!(
            "A build of your own has the number {build}, so the published one is not installed."
        ));
    }
    let is_there = is_whole(&place, release)?;
    if !is_there && !has_room_for(&directory, release, fixture)? {
        return later(format!(
            "There is not enough room on the disk for build {build}. OK Player tries again after its next start."
        ));
    }
    let mut preparing = guard.lock().unwrap_or_else(PoisonError::into_inner);
    let staging = stage_in(&directory)?;
    if let Stage::Preparing(path) = &mut *preparing {
        *path = Some(staging.path().to_owned());
    }
    drop(preparing);
    if !is_there {
        let payload = feed.stage(release, staging.path())?;
        make_runnable(&payload)?;
        let new = package(&payload, release, staging.path())?;
        // One that nobody installed is of no use any more.
        remove_waiting(&waiting)?;
        // It comes with its mark and with the build, or not at all.
        let whole = staging.path().join(WAITING);
        fs::DirBuilder::new().mode(0o700).create(&whole)?;
        drop(claim(&whole)?);
        fs::rename(new, whole.join(build.to_string()))?;
        File::open(&whole)?.sync_all()?;
        fs::rename(whole, &waiting)?;
        File::open(&directory)?.sync_all()?;
    }
    if !known.may_open() {
        let image = place.join(&release.filename);
        let now = match starts(&image, release, staging.path(), fixture)? {
            Some(true) => Verdict::Passed,
            Some(false) => Verdict::Refused,
            None => known.once_more_in_vain(),
        };
        now.write_checked(&directory, &release.sha256)?;
        match now {
            Verdict::Passed => {}
            Verdict::Refused => {
                remove_waiting(&waiting)?;
                return later(format!(
                    "Build {build} does not start on this computer, so it is not installed. You keep the build you have."
                ));
            }
            _ => {
                return later(format!(
                    "Build {build} could not be tried on this computer. OK Player tries it again after its next start."
                ));
            }
        }
    }
    say("ready");
    Ok(())
}

/// The player asks no more for this build until it is opened again.
fn later(why: String) -> Result<()> {
    say("later");
    Err(why.into())
}

fn remove_waiting(waiting: &Path) -> Result<()> {
    remove_ours(
        waiting,
        |entry| entry.file_name() == CLAIM && is_mark(&entry.path()),
        |entry| is_our_build(&entry.path()).is_some(),
    )
}

/// An updater makes no folder with the name of one of its files.
fn is_file(entry: &fs::DirEntry) -> bool {
    entry.file_type().is_ok_and(|it| it.is_file())
}

/// The name alone can be that of a file of somebody else.
fn is_mark(claim: &Path) -> bool {
    claim.symlink_metadata().is_ok_and(|info| info.is_file())
        && fs::read(claim).is_ok_and(|text| text == MARK.as_bytes())
}

/// Discard `folder`, when it has the mark of an updater and nothing in it but that and `ours`.
fn remove_ours(
    folder: &Path,
    mark: impl Fn(&fs::DirEntry) -> bool,
    ours: impl Fn(&fs::DirEntry) -> bool,
) -> Result<()> {
    if folder.symlink_metadata().is_err() {
        return Ok(());
    }
    require_owned_directory(folder)?;
    let mut is_marked = false;
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        if mark(&entry) {
            is_marked = true;
        } else if !ours(&entry) {
            return Err(
                format!("{} has a file that is not of an updater.", folder.display()).into(),
            );
        }
    }
    if !is_marked {
        return Err(format!("{} was not made by an updater.", folder.display()).into());
    }
    let directory = folder.parent().ok_or("A folder without a place.")?;
    discard(directory, folder)
}

/// It is gone in one step. Removing it takes longer, and what that leaves when it is cut off can still be
/// told from the folders of others.
fn discard(directory: &Path, folder: &Path) -> Result<()> {
    let stage = stage_in(directory)?;
    fs::rename(folder, stage.path().join(GONE))?;
    Ok(())
}

/// A folder to work in, which is removed with this. The mark is there from the first moment, so what is
/// left when this is ended can be told by the next updater.
fn stage_in(directory: &Path) -> Result<Workplace> {
    let folder = tempfile::Builder::new()
        .prefix(STAGE_PREFIX)
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(directory)?;
    let claim = claim(folder.path())?;
    Ok(Workplace {
        folder,
        _claim: claim,
    })
}

struct Workplace {
    folder: tempfile::TempDir,
    _claim: File,
}

impl Workplace {
    fn path(&self) -> &Path {
        self.folder.path()
    }
}

/// Start `image` once, without a window and with an empty profile of its own: its libraries load,
/// libmpv opens, and it says which build it is. None when that cannot be told: the computer may be
/// busy or its disk full, or somebody has ended it.
fn starts(image: &Path, release: &Release, stage: &Path, fixture: bool) -> Result<Option<bool>> {
    let profile = stage.join(PROFILE);
    fs::DirBuilder::new().mode(0o700).create(&profile)?;
    let said = stage.join(SAID);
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
        if check.is_none() {
            // The player has closed, and what ended the start ends this process too.
            if Instant::now() >= deadline {
                return Ok(None);
            }
            drop(check);
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }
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

/// `release` was the next start here before, and now it is an older one: the owner has gone back. The folder
/// tells it of a build that an earlier updater has installed, of which nothing else is known.
fn went_back(directory: &Path, release: &Release, known: Verdict) -> bool {
    let place = directory.join("builds").join(release.build.to_string());
    known == Verdict::Opened || known == Verdict::InVain(0) && place.symlink_metadata().is_ok()
}

/// Whether nothing else has the place of `release` among the builds.
fn has_a_place(directory: &Path, release: &Release) -> bool {
    let place = directory.join("builds").join(release.build.to_string());
    place.symlink_metadata().is_err() || is_whole(&place, release).unwrap_or(false)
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
    let mut claim = install_lock(&stage.join(CLAIM))?;
    claim.write_all(MARK.as_bytes())?;
    Ok(claim)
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
        if !name.is_some_and(|name| name.starts_with(STAGE_PREFIX)) {
            continue;
        }
        let claim = path.join(CLAIM);
        if !is_mark(&claim) {
            // Ended before it had its mark. This removes nothing but an empty folder, and none that
            // somebody is just making.
            let age = path.metadata()?.modified()?.elapsed().unwrap_or_default();
            if age > Duration::from_secs(24 * 60 * 60) {
                if claim
                    .symlink_metadata()
                    .is_ok_and(|it| it.is_file() && it.len() == 0)
                {
                    let _ = fs::remove_file(claim);
                }
                let _ = fs::remove_dir(&path);
            }
        } else if lock_file(&claim).is_ok_and(|claim| try_lock(&claim))
            && let Err(error) = remove_stage_of_another(&path)
        {
            eprintln!("Could not remove what an update left: {error}");
        }
    }
    Ok(())
}

fn remove_stage_of_another(stage: &Path) -> Result<()> {
    require_owned_directory(stage)?;
    let mut entries = fs::read_dir(stage)?.collect::<io::Result<Vec<_>>>()?;
    entries.retain(|entry| entry.file_name() != CLAIM);
    let is_ours = |entry: &fs::DirEntry| {
        let name = entry.file_name();
        let name = name.to_str().unwrap_or_default();
        [PROFILE, SAID, BUILD, LINK, GONE, WAITING, "first-start"].contains(&name)
            || name.starts_with("OK-Player-") && name.ends_with(".AppImage")
    };
    if !entries.iter().all(is_ours) {
        return Err(format!("{} has a file that is not of an updater.", stage.display()).into());
    }
    // The mark goes last.
    for entry in entries {
        if entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())?;
        } else {
            fs::remove_file(entry.path())?;
        }
    }
    fs::remove_dir_all(stage)?;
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
    unsafe { libc::kill(-leader, libc::SIGKILL) };
    // One that waits for a disk goes when that answers. A click does not wait for it.
    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline
        && unsafe { libc::waitpid(leader, std::ptr::null_mut(), libc::WNOHANG) } == 0
    {
        std::thread::sleep(Duration::from_millis(20));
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
        first_window::ANSWER,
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

/// The launchers that start the player of this installation are to try a build that goes in at a close.
fn is_watched(directory: &Path) -> bool {
    launchers::are_current(
        directory,
        &PathBuf::from(env::var_os("HOME").unwrap_or_default()),
    )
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

/// The player closes: when it has ended and no other one is open, the build that waits is the candidate for
/// the next start. The link does not move before the candidate has opened. `published` asks the channel.
pub fn switch(
    asked: &Switch,
    player: &OwnedFd,
    published: impl FnOnce() -> Result<Option<Release>>,
) -> Result<()> {
    let directory = managed_directory(asked.target, asked.fixture)?;
    let known = || Verdict::read(&directory, asked.expected);
    let has_started = || known().may_open();
    const NOT_YET: &str = "The downloaded build has not started here yet.";
    if !has_started() {
        return Err(NOT_YET.into());
    }
    if !wait_for_exit(player)? {
        return Err("OK Player did not quit in time. The update was left untouched.".into());
    }
    // Every open player holds this lock, and the last one to close gets it. It is given back for the
    // question to the channel: whoever opens the player meanwhile does not wait for the network.
    drop(players::lock_out(&directory, Duration::from_secs(15))?);
    let release = published()?
        .filter(|release| release.sha256 == asked.expected)
        .ok_or("The channel changed. Nothing was installed.")?;
    // The answer is good for a moment only, so there is no long wait any more. All that counts is read
    // from here on: other players and the owner may have changed it since this one closed.
    let _lock = players::lock_out(&directory, Duration::from_secs(2))?;
    if next_start(&directory)? >= number_of(&release)? {
        return Ok(());
    }
    if fs::read_link(directory.join(MANAGED_IMAGE))? != link_of(asked.running) {
        return Err("Another build was chosen for the next start.".into());
    }
    if !is_wanted(&directory, asked.channel, number_of(&release)?) {
        return Ok(());
    }
    if !is_watched(&directory) {
        return Err("The launcher of this installation does not try a new build.".into());
    }
    if !has_started() {
        return Err(NOT_YET.into());
    }
    if Candidate::waits(&directory, &release.sha256) {
        return Ok(()); // a player that closed at the same time has left it
    }
    let waiting = directory.join(WAITING).join(release.build.to_string());
    if !is_whole(&waiting, &release)? {
        return Err("The downloaded build is not the published one.".into());
    }
    if !has_a_place(&directory, &release) {
        return Err("Another build has its number.".into());
    }
    // A newer one takes its place, and does not stand beside it.
    candidate::drop_candidate(&directory)?;
    let stage = stage_in(&directory)?;
    Candidate::new(&release, asked.channel, asked.running, false, asked.fixture)?.leave(
        &directory,
        stage.path(),
        &waiting,
    )?;
    Ok(())
}

/// Keep the new build, the one before, and the last one between them that somebody went back from.
/// No player runs from the others: the new one has opened with no other beside it. What such a player has
/// left behind can still have its files mounted, and then that build stays too.
fn remove_old_builds(directory: &Path, new: u64, before: u64) {
    let builds = directory.join("builds");
    let ours: Vec<u64> = fs::read_dir(&builds)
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
        let folder = builds.join(build.to_string());
        // Whatever the numbers say, the build that the next start opens stays. Asked for each of them, because
        // the owner can install another one meanwhile.
        let Ok(next) = directory.join(MANAGED_IMAGE).canonicalize() else {
            return;
        };
        let is_kept = build == new || build == before || Some(build) == left;
        if !is_kept
            && !next.starts_with(&folder)
            && !players::is_in_use(&directory.join(link_of(&build.to_string())))
        {
            let _ = discard(directory, &folder);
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
    // Somebody has built that one and put it there, and no channel has it.
    let is_local = known["local"] == true;
    let image = link_of(name);
    let image = image.file_name()?;
    let nothing_else = fs::read_dir(folder).ok()?.all(|entry| {
        entry.is_ok_and(|it| {
            is_file(&it) && (it.file_name() == "release.json" || it.file_name() == image)
        })
    });
    (known["build"] == build && nothing_else && !is_local).then_some(build)
}

/// Whether the viewer still wants `build` by itself. The files are those of the page in Settings, which
/// another player may have changed since.
fn is_wanted(directory: &Path, channel: Channel, build: u64) -> bool {
    let chosen = |name: &str| {
        let text = fs::read_to_string(directory.join(name)).ok()?;
        Some(text.trim().to_owned())
    };
    let is = |name: &str, value: &str| chosen(name).is_none_or(|chosen| chosen == value);
    is("update-mode", Mode::Background.name())
        && is("update-channel", channel.name())
        && chosen(&format!("skipped-{}", channel.name())) != Some(build.to_string())
}

/// A folder in `stage` with the verified `payload` and what is known of it.
fn package(payload: &Path, release: &Release, stage: &Path) -> Result<PathBuf> {
    let directory = stage.join(BUILD);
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
    let link = stage.join(LINK);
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
        running: build.to_owned(),
        previous,
        inode,
        fixture,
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

    /// The player has gone. The new build goes the way of one that went in at a close, only that nobody
    /// has to click for its first start.
    pub fn apply(
        &self,
        payload: PathBuf,
        release: &Release,
        staging: tempfile::TempDir,
    ) -> Result<()> {
        let stage = staging.path();
        let directory = &self.directory;
        let players = players::lock_out(directory, Duration::from_secs(15))?;
        require_owned_directory(&directory.join("builds"))?;
        if !has_a_place(directory, release) {
            return Err("Different bytes already exist for the update build.".into());
        }
        if fs::read_link(&self.target)? != self.previous
            || image_identity(&directory.join(&self.previous))? != self.inode
        {
            return Err("The managed AppImage changed during the update.".into());
        }
        let candidate =
            Candidate::new(release, release.channel, &self.running, true, self.fixture)?;
        candidate::drop_candidate_but(directory, &release.sha256)?;
        // A click is a new chance, whatever has come of this build before.
        Verdict::Passed.write(directory, &release.sha256)?;
        let claim = candidate.leave(directory, stage, &package(&payload, release, stage)?)?;
        let command = a_player(&directory.join(candidate.image()));
        let build = &release.build;
        match candidate.open(directory, &claim, players, command)? {
            Outcome::Opened(_) | Outcome::Ended(_) => Ok(()),
            Outcome::NotThisTime(why) => Err(format!("Build {build} did not open. {why}").into()),
            Outcome::Refused(why) => Err(why.into()),
        }
    }

    pub fn reopen_after_failure(&self, error: &str) -> Result<()> {
        let previous_image = self.directory.join(&self.previous);
        if fs::read_link(&self.target)? != self.previous
            || image_identity(&previous_image)? != self.inode
        {
            return Ok(());
        }
        let mut command = a_player(&previous_image);
        command
            .process_group(0)
            .env("OKP_UPDATE_RESTART_ERROR", error);
        command.spawn()?;
        Ok(())
    }
}

/// The start of a player by this updater, and not by the launcher.
fn a_player(image: &Path) -> Command {
    let mut command = Command::new(image);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    as_a_new_start(&mut command);
    command
        .env("OKP_MANAGED_APPIMAGE", "1")
        .env_remove("OKP_SKIP_UPDATE_CHECK");
    command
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
