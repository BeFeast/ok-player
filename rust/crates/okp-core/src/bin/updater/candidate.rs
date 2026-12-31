//! A build that went in when the last player closed, and has not opened a window yet.
//!
//! The link names the build that is known to open, and stays there. The launcher starts the candidate
//! from its own folder, and the link moves to it once it has shown its window. So whatever ends this, at
//! whatever step, the next click opens a player.
//!
//! Everything here happens under the claim, a lock in the folder of the note.

use super::*;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixStream};
use std::sync::atomic::{AtomicI32, Ordering};

const FOLDER: &str = "first-start";
const NOTE: &str = "note.json";
const UPDATER: &str = "okp-updater";
const STARTED: &str = "started";
/// What the build before is to say when it opens instead. The launcher passes it on.
const PROBLEM: &str = "update-problem";
/// How long a candidate may take until its window.
const FIRST_WINDOW: Duration = Duration::from_secs(60);
/// So many starts that never came to an end are enough. They can have taken the session with them.
const MOST_OPENINGS: u8 = 2;

/// For the launcher: it opens the player as always.
pub const AS_ALWAYS: i32 = 113;
/// The same, and there is a line to say.
pub const NOT_OPENED: i32 = 114;

#[derive(serde::Deserialize, serde::Serialize)]
pub struct Candidate {
    pub build: u64,
    pub source: String,
    pub sha256: String,
    pub size: u64,
    pub channel: String,
    /// The build that the link names.
    pub previous: String,
    /// Only in the tests: how long it may take, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixture: Option<u64>,
}

impl Candidate {
    pub fn read(directory: &Path) -> Option<Self> {
        let note = fs::read(directory.join(FOLDER).join(NOTE)).ok()?;
        serde_json::from_slice(&note).ok()
    }

    fn image(&self) -> PathBuf {
        link_of(&self.build.to_string())
    }

    /// Leave the note, and a copy of this updater, which is of the build that is known to work here. The
    /// candidate moves from `waiting` to its place after that, so a move that was cut off can be told.
    pub fn leave(&self, directory: &Path, stage: &Path) -> Result<()> {
        let folder = stage.join(FOLDER);
        fs::DirBuilder::new().mode(0o700).create(&folder)?;
        let updater = folder.join(UPDATER);
        fs::copy("/proc/self/exe", &updater)?;
        fs::set_permissions(&updater, fs::Permissions::from_mode(0o700))?;
        File::open(&updater)?.sync_all()?;
        let mut note = File::create_new(folder.join(NOTE))?;
        serde_json::to_writer(&mut note, self)?;
        note.sync_all()?;
        File::open(&folder)?.sync_all()?;
        forget(directory)?;
        fs::rename(folder, directory.join(FOLDER))?;
        File::open(directory)?.sync_all()?;
        self.step("noted");
        self.move_in(directory)?;
        self.step("moved");
        Ok(())
    }

    fn move_in(&self, directory: &Path) -> Result<()> {
        let number = self.build.to_string();
        let builds = directory.join("builds");
        let place = builds.join(&number);
        if place.symlink_metadata().is_err() {
            fs::rename(directory.join(WAITING).join(&number), &place)?;
            File::open(&builds)?.sync_all()?;
        }
        Ok(())
    }

    /// Whether its place has exactly the bytes that were published.
    fn is_whole(&self, directory: &Path) -> bool {
        let image = directory.join(self.image());
        image_identity(&image).is_ok()
            && image.metadata().is_ok_and(|info| info.len() == self.size)
            && fs::read(&image)
                .is_ok_and(|bytes| okp_core::sha256sums::sha256_hex(&bytes) == self.sha256)
    }

    /// Whether the next start through the launcher is to try it.
    pub fn waits(directory: &Path, sha256: &str) -> bool {
        Self::read(directory).is_some_and(|it| {
            it.sha256 == sha256 && directory.join(it.image()).symlink_metadata().is_ok()
        })
    }

    fn step(&self, name: &str) {
        if self.fixture.is_some() && env::var("OKP_TEST_DIES_AFTER").is_ok_and(|it| it == name) {
            unsafe { libc::kill(process::id() as libc::pid_t, libc::SIGKILL) };
        }
    }
}

/// Remove the note, and nothing that is not of an updater.
fn forget(directory: &Path) -> Result<()> {
    remove_ours(&directory.join(FOLDER), NOTE, |entry| {
        [UPDATER, CLAIM, STARTED].contains(&entry.file_name().to_str().unwrap_or_default())
    })
}

/// Somebody installs the build with `sha256` by hand. Its bytes stay when it is the candidate itself.
pub fn drop_candidate_but(directory: &Path, sha256: &str) -> Result<()> {
    if Candidate::read(directory).is_some_and(|candidate| candidate.sha256 == sha256) {
        return forget(directory);
    }
    drop_candidate(directory)
}

/// The candidate is of no use any more: another one has come, or nobody wants it.
pub fn drop_candidate(directory: &Path) -> Result<()> {
    let Some(candidate) = Candidate::read(directory) else {
        return Ok(());
    };
    let claim = lock_file(&directory.join(FOLDER).join(CLAIM))?;
    if !try_lock(&claim) {
        return Err("The build before is being opened.".into());
    }
    remove_candidate(directory, &candidate)
}

fn remove_candidate(directory: &Path, candidate: &Candidate) -> Result<()> {
    let is_linked = fs::read_link(directory.join(MANAGED_IMAGE))? == candidate.image();
    let place = directory.join("builds").join(candidate.build.to_string());
    if !is_linked && is_our_build(&place) == Some(candidate.build) {
        discard(directory, &place)?;
    }
    forget(directory)
}

/// The channel was asked for a player of build `running`, and `offered` is what it has. A candidate that it
/// has withdrawn goes.
pub fn follow_channel(
    target: &Path,
    fixture: bool,
    channel: Channel,
    running: &str,
    offered: Option<&Release>,
) {
    let Ok(directory) = managed_directory(target, fixture) else {
        return;
    };
    let withdrawn = Candidate::read(&directory).is_some_and(|candidate| {
        let newer = offered.and_then(|release| release.build.number());
        candidate.channel == channel.name()
            && candidate.previous == running
            && offered.is_none_or(|release| release.sha256 != candidate.sha256)
            && newer.is_none_or(|newer| newer <= candidate.build)
    });
    if withdrawn && let Err(error) = drop_candidate(&directory) {
        eprintln!("Could not remove a build that was withdrawn: {error}");
    }
}

/// The launcher has found a note. Try the candidate with what the viewer opens, and tell the launcher what
/// to do then: [`AS_ALWAYS`], [`NOT_OPENED`], or to end with this status.
pub fn first_start(root: &Path, args: &[OsString]) -> Result<i32> {
    let directory = root.canonicalize()?;
    require_owned_directory(&directory)?;
    let Some(candidate) = Candidate::read(&directory) else {
        return Ok(AS_ALWAYS);
    };
    let limit = candidate
        .fixture
        .map_or(FIRST_WINDOW, Duration::from_millis);
    // A second click waits for what comes of the first one, and its file opens in the player that is left.
    let mut claim = lock_file(&directory.join(FOLDER).join(CLAIM))?;
    let deadline = Instant::now() + limit + Duration::from_secs(5);
    while !try_lock(&claim) {
        if Instant::now() >= deadline {
            return Ok(AS_ALWAYS);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let Some(candidate) = Candidate::read(&directory).filter(|it| it.sha256 == candidate.sha256)
    else {
        return Ok(AS_ALWAYS); // that is decided
    };
    let new = candidate.image();
    let receipt = directory.join(FOLDER).join(STARTED);
    let has_opened = || {
        let expected = format!("{}\n{}\n", candidate.build, candidate.source);
        fs::read_to_string(&receipt).is_ok_and(|said| said == expected)
    };
    let is_linked =
        |link: &Path| fs::read_link(directory.join(MANAGED_IMAGE)).is_ok_and(|it| it == link);
    if !is_linked(&link_of(&candidate.previous)) {
        // Another build was installed since, or this was cut off after the link had moved.
        if has_opened() {
            let _ = Verdict::Opened.write(&directory, &candidate.sha256);
        }
        forget(&directory)?;
        return Ok(AS_ALWAYS);
    }
    let _ = candidate.move_in(&directory);
    if has_opened() {
        // Whoever watched it was ended right then.
        settle_opened(&directory, &candidate)?;
        return Ok(AS_ALWAYS);
    }
    end_leftover(&mut claim);
    let is_wanted = candidate
        .channel
        .parse()
        .is_ok_and(|channel| is_wanted(&directory, channel, candidate.build));
    if !is_wanted || !candidate.is_whole(&directory) {
        remove_candidate(&directory, &candidate)?;
        return Ok(AS_ALWAYS);
    }
    let before = match Verdict::read(&directory, &candidate.sha256) {
        Verdict::Opening(times) => times,
        _ => 0,
    };
    if before >= MOST_OPENINGS {
        return refuse(&directory, &candidate, "did not open");
    }
    // No build can open a window without a display, and with a player open there is no first one.
    let players = lock_file(&directory.join(".appimage.lock"))?;
    if !has_display() || !try_lock(&players) {
        return Ok(AS_ALWAYS);
    }
    // The candidate keeps this lock as long as it is open, like every player.
    unsafe {
        libc::flock(players.as_raw_fd(), libc::LOCK_SH);
        libc::fcntl(players.as_raw_fd(), libc::F_SETFD, 0);
    }
    // Written down before, because nobody may be left to do it afterwards.
    if Verdict::Opening(before + 1)
        .write(&directory, &candidate.sha256)
        .is_err()
    {
        return Ok(AS_ALWAYS);
    }
    let does_not_count = || {
        let _ = Verdict::Opening(before).write(&directory, &candidate.sha256);
    };
    candidate.step("counted");
    let _ = fs::remove_file(&receipt);
    listen_for_signals();
    let spawned = Command::new(directory.join(&new))
        .args(args)
        .process_group(0)
        .env("OKP_UPDATE_RESTART_RECEIPT", &receipt)
        .spawn();
    drop(players);
    let mut child = match spawned {
        Ok(child) => child,
        Err(_) => return refuse(&directory, &candidate, "does not start"),
    };
    let leader = child.id();
    let _ = remember_leader(&mut claim, leader);
    candidate.step("started");
    let deadline = Instant::now() + limit;
    loop {
        if has_opened() {
            break;
        }
        if let Some(status) = child.try_wait()? {
            let code = exit_code(status);
            if code == 0 {
                does_not_count(); // it had nothing to show, or was closed at once
                return Ok(0);
            }
            if matches!(code, 129 | 130 | 137 | 143) {
                does_not_count(); // somebody has ended it
                return Ok(code);
            }
            return refuse(&directory, &candidate, "ended before its first window");
        }
        if let Some(signal) = signal() {
            end_check(&mut Some(leader));
            does_not_count();
            return Ok(128 + signal);
        }
        if Instant::now() >= deadline {
            end_check(&mut Some(leader));
            return refuse(&directory, &candidate, "did not open a window");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    candidate.step("opened");
    // It is open whatever comes of this. The next click tries again what could not be done.
    if let Err(error) = settle_opened(&directory, &candidate) {
        eprintln!("Could not make the new build the next start: {error}");
    }
    drop(claim); // the others that wait open their files in it
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(exit_code(status));
        }
        if let Some(signal) = signal() {
            unsafe { libc::kill(-(leader as libc::pid_t), signal) };
            return Ok(128 + signal);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// It has shown its window: from now on it is the next start.
fn settle_opened(directory: &Path, candidate: &Candidate) -> Result<()> {
    let stage = stage_in(directory)?;
    point_at(&candidate.image(), directory, stage.path())?;
    File::open(directory)?.sync_all()?;
    candidate.step("linked");
    let _ = Verdict::Opened.write(directory, &candidate.sha256);
    candidate.step("judged");
    forget(directory)
}

/// The link has never left the build before, so there is nothing to undo. What cannot be written down is no
/// reason to keep the viewer from it.
fn refuse(directory: &Path, candidate: &Candidate, how: &str) -> Result<i32> {
    let _ = Verdict::Refused.write(directory, &candidate.sha256);
    candidate.step("refused");
    let _ = fs::write(
        directory.join(PROBLEM),
        format!(
            "Build {} {how}, so you still have build {}. It does not go in by itself any more.\n",
            candidate.build, candidate.previous
        ),
    );
    candidate.step("said");
    let _ = forget(directory);
    Ok(NOT_OPENED)
}

/// The process that leads the candidate, with the moment it began: a number alone can be another one's.
fn remember_leader(claim: &mut File, leader: u32) -> Result<()> {
    let began = began(leader).ok_or("The candidate is gone.")?;
    claim.set_len(0)?;
    io::Seek::rewind(claim)?;
    write!(claim, "{leader} {began}")?;
    Ok(())
}

/// Whoever watched a candidate was ended, and the candidate still hangs there.
fn end_leftover(claim: &mut File) {
    let mut known = String::new();
    if claim.read_to_string(&mut known).is_err() {
        return;
    }
    let leader = known.split_once(' ').and_then(|(leader, began_then)| {
        let leader: u32 = leader.parse().ok()?;
        (began(leader)? == began_then).then_some(leader)
    });
    end_check(&mut leader.filter(|leader| *leader > 1));
}

fn began(process: u32) -> Option<String> {
    let known = fs::read_to_string(format!("/proc/{process}/stat")).ok()?;
    // The name in brackets can have anything in it.
    let (_, rest) = known.rsplit_once(')')?;
    rest.split_whitespace().nth(19).map(str::to_owned)
}

/// Whether a display answers. The names can be those of a session that is over.
fn has_display() -> bool {
    let value = |name: &str| env::var(name).ok().filter(|value| !value.is_empty());
    let wayland = value("WAYLAND_DISPLAY").is_some_and(|name| {
        let folder = PathBuf::from(value("XDG_RUNTIME_DIR").unwrap_or_default());
        UnixStream::connect(folder.join(name)).is_ok()
    });
    wayland || value("DISPLAY").is_some_and(|name| has_x_display(&name))
}

fn has_x_display(name: &str) -> bool {
    let Some((host, number)) = name.rsplit_once(':') else {
        return false;
    };
    if !matches!(host, "" | "unix") {
        return true; // on another computer: the player finds out
    }
    let number = number.split('.').next().unwrap_or_default();
    let path = format!("/tmp/.X11-unix/X{number}");
    UnixStream::connect(&path).is_ok()
        || SocketAddr::from_abstract_name(&path)
            .is_ok_and(|address| UnixStream::connect_addr(&address).is_ok())
}

static SIGNAL: AtomicI32 = AtomicI32::new(0);

extern "C" fn note_signal(signal: libc::c_int) {
    SIGNAL.store(signal, Ordering::Relaxed);
}

fn signal() -> Option<i32> {
    Some(SIGNAL.swap(0, Ordering::Relaxed)).filter(|signal| *signal != 0)
}

/// The candidate has a group of its own, so a Ctrl+C in the terminal comes only to this.
fn listen_for_signals() {
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        unsafe {
            let before = libc::signal(signal, note_signal as *const () as libc::sighandler_t);
            if before == libc::SIG_IGN {
                libc::signal(signal, libc::SIG_IGN); // as with nohup
            }
        }
    }
}

fn exit_code(status: std::process::ExitStatus) -> i32 {
    let ended = status.signal().map(|signal| 128 + signal);
    status.code().or(ended).unwrap_or(1)
}
