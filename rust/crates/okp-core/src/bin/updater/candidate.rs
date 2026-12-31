//! A build that went in when the last player closed, and has not opened a window yet.
//!
//! The link names the build that is known to open, and stays there. The launcher starts the candidate
//! from its own folder, and the link moves to it once it has shown its window. So whatever ends this, at
//! whatever step, the next click opens a player.
//!
//! Install & Relaunch goes the same way. There the updater starts the candidate at once, without a launcher.
//!
//! Everything here happens under the claim, a lock in the folder of the note.

use super::*;
use okp_core::signed_update_state::first_window::{ANSWER, Answer};
use std::os::fd::RawFd;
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
    /// The viewer has chosen it with Install & Relaunch, whatever Settings says of new builds.
    #[serde(default)]
    pub asked: bool,
    /// Only in the tests: how long it may take, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixture: Option<u64>,
}

impl Candidate {
    pub fn read(directory: &Path) -> Option<Self> {
        let note = fs::read(directory.join(FOLDER).join(NOTE)).ok()?;
        serde_json::from_slice(&note).ok()
    }

    pub fn image(&self) -> PathBuf {
        link_of(&self.build.to_string())
    }

    pub fn new(
        release: &Release,
        channel: Channel,
        previous: &str,
        asked: bool,
        fixture: bool,
    ) -> Result<Self> {
        let limit = env::var("OKP_TEST_FIRST_WINDOW_MS")
            .ok()
            .filter(|_| fixture);
        Ok(Self {
            build: number_of(release)?,
            source: release.source.clone(),
            sha256: release.sha256.clone(),
            size: release.size,
            channel: channel.name().to_owned(),
            previous: previous.to_owned(),
            asked,
            fixture: limit.and_then(|limit| limit.parse().ok()),
        })
    }

    /// Leave the note, and a copy of this updater, which is of the build that is known to work here. The
    /// candidate moves from the folder `from` to its place after that, so a move that was cut off can be
    /// told. Nobody else tries it before the claim that this returns is given back.
    pub fn leave(&self, directory: &Path, stage: &Path, from: &Path) -> Result<File> {
        let folder = stage.join(FOLDER);
        fs::DirBuilder::new().mode(0o700).create(&folder)?;
        let updater = folder.join(UPDATER);
        fs::copy("/proc/self/exe", &updater)?;
        fs::set_permissions(&updater, fs::Permissions::from_mode(0o700))?;
        File::open(&updater)?.sync_all()?;
        let mut note = File::create_new(folder.join(NOTE))?;
        serde_json::to_writer(&mut note, self)?;
        note.sync_all()?;
        let claim = lock_file(&folder.join(CLAIM))?;
        if !try_lock(&claim) {
            return Err("Another updater works with the new build.".into());
        }
        File::open(&folder)?.sync_all()?;
        forget(directory)?;
        fs::rename(folder, directory.join(FOLDER))?;
        File::open(directory)?.sync_all()?;
        self.step("noted");
        self.move_in(directory, from)?;
        self.step("moved");
        Ok(claim)
    }

    fn move_in(&self, directory: &Path, from: &Path) -> Result<()> {
        let builds = directory.join("builds");
        let place = builds.join(self.build.to_string());
        if place.symlink_metadata().is_err() {
            fs::rename(from, &place)?;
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
        for (what, signal) in [
            ("OKP_TEST_DIES_AFTER", libc::SIGKILL),
            ("OKP_TEST_STOPS_AFTER", libc::SIGSTOP),
        ] {
            if self.fixture.is_some() && env::var(what).is_ok_and(|it| it == name) {
                unsafe { libc::kill(process::id() as libc::pid_t, signal) };
            }
        }
    }
}

/// Remove the note, and nothing that is not of an updater.
fn forget(directory: &Path) -> Result<()> {
    const OURS: [&str; 4] = [UPDATER, CLAIM, STARTED, "started.new"];
    remove_ours(
        &directory.join(FOLDER),
        |entry| entry.file_name() == NOTE && is_file(entry) && Candidate::read(directory).is_some(),
        |entry| OURS.contains(&entry.file_name().to_str().unwrap_or_default()) && is_file(entry),
    )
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
    let place = directory.join("builds").join(candidate.build.to_string());
    if fs::read_link(directory.join(MANAGED_IMAGE))? == candidate.image() {
        candidate.was_installed_by_hand(directory)?;
    } else if is_our_build(&place) == Some(candidate.build)
        && !players::is_in_use(&directory.join(candidate.image()))
    {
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

/// What came of a start of the candidate.
pub enum Outcome {
    /// Its window is open.
    Opened(Child),
    /// It has ended, which says nothing of it, and there is nothing more to open.
    Ended(i32),
    /// The build before is to be opened, and the candidate is tried again.
    NotThisTime(&'static str),
    /// The build before is to be opened, and this is why.
    Refused(String),
}

/// The launcher has found a note. Try the candidate with what the viewer opens, and tell the launcher what
/// to do then: [`AS_ALWAYS`], [`NOT_OPENED`], or to end with this status.
pub fn first_start(root: &Path, args: &[OsString]) -> Result<i32> {
    let directory = root.canonicalize()?;
    require_owned_directory(&directory)?;
    let Some(candidate) = Candidate::read(&directory) else {
        return Ok(AS_ALWAYS);
    };
    // A second click waits for what comes of the first one, and its file opens in the player that is left.
    let mut claim = lock_file(&directory.join(FOLDER).join(CLAIM))?;
    let clicked = Instant::now();
    let deadline = clicked + candidate.limit() + Duration::from_secs(5);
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
    if clicked.elapsed() > candidate.limit() / 12 {
        // This click has waited for one first start, and does not wait for another.
        eprintln!("The new build has not opened yet. The next start tries it.");
        return Ok(AS_ALWAYS);
    }
    let has_opened = candidate.has_opened(&directory);
    // The link moves and old builds go below, so nobody may install one meanwhile. The next click does it.
    let nothing_goes_in = if has_opened {
        let held = players::let_nothing_in(&directory)?;
        if held.is_none() {
            eprintln!("Another updater is at work. The next start finishes the update.");
            return Ok(AS_ALWAYS);
        }
        held
    } else {
        None
    };
    let link = fs::read_link(directory.join(MANAGED_IMAGE))?;
    if link != link_of(&candidate.previous) {
        // Another build was installed since, or this was cut off after the link had moved.
        match (link == candidate.image(), has_opened) {
            (true, true) => candidate.has_become_the_next_start(&directory),
            (true, false) => candidate.was_installed_by_hand(&directory)?,
            // The old builds are not for this one to remove.
            (false, true) => Verdict::Opened.write(&directory, &candidate.sha256)?,
            (false, false) => {}
        }
        forget(&directory)?;
        return Ok(AS_ALWAYS);
    }
    let known = Verdict::read(&directory, &candidate.sha256);
    if matches!(known, Verdict::Refused | Verdict::Opened) {
        // The note could not be removed then. The build is refused, or the owner has gone back from it.
        forget(&directory)?;
        return Ok(AS_ALWAYS);
    }
    let waiting = directory.join(WAITING).join(candidate.build.to_string());
    let _ = candidate.move_in(&directory, &waiting);
    if has_opened {
        // Whoever watched it was ended right then.
        if !settle_opened(&directory, &candidate)? {
            remove_candidate(&directory, &candidate)?;
        }
        return Ok(AS_ALWAYS);
    }
    drop(nothing_goes_in);
    end_leftover(&mut claim);
    let is_wanted = candidate.asked
        || candidate
            .channel
            .parse()
            .is_ok_and(|channel| is_wanted(&directory, channel, candidate.build));
    if !is_wanted {
        remove_candidate(&directory, &candidate)?;
        return Ok(AS_ALWAYS);
    }
    candidate.step("wanted");
    // With a player open there is no first start: it gets the files.
    let Ok(players) = players::lock_out(&directory, Duration::ZERO) else {
        return Ok(AS_ALWAYS);
    };
    // Until now Install & Relaunch could go in. Then this is not the claim any more, and all is decided.
    let is_current = players::is_same(&claim.metadata()?, &directory.join(FOLDER).join(CLAIM))
        && Candidate::read(&directory).is_some_and(|it| it.sha256 == candidate.sha256)
        && !matches!(
            Verdict::read(&directory, &candidate.sha256),
            Verdict::Refused | Verdict::Opened
        );
    if !is_current {
        return Ok(AS_ALWAYS);
    }
    let mut command = Command::new(directory.join(candidate.image()));
    command.args(args);
    let (mut child, leader) = match candidate.open(&directory, &claim, players, command)? {
        Outcome::Opened(child) => {
            let leader = child.id() as libc::pid_t;
            (child, leader)
        }
        Outcome::Ended(code) => return Ok(not_a_word_of_ours(code)),
        Outcome::NotThisTime(_) => return Ok(AS_ALWAYS),
        Outcome::Refused(why) => {
            let problem = directory.join(PROBLEM);
            // What was said of another build is not said again when the disk is full.
            let _ = fs::remove_file(&problem);
            let _ = fs::write(problem, why + "\n");
            candidate.step("said");
            return Ok(NOT_OPENED);
        }
    };
    drop(claim); // the others that wait open their files in it
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(not_a_word_of_ours(exit_code(status)));
        }
        if let Some(signal) = signal() {
            unsafe { libc::kill(-leader, signal) };
            return Ok(128 + signal);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The launcher opens another player at some codes. A player that ends with one of these has been open.
fn not_a_word_of_ours(code: i32) -> i32 {
    // The last two are what a shell says of a program that it could not start.
    if [AS_ALWAYS, NOT_OPENED, 126, 127].contains(&code) {
        1
    } else {
        code
    }
}

impl Candidate {
    fn limit(&self) -> Duration {
        self.fixture.map_or(FIRST_WINDOW, Duration::from_millis)
    }

    fn answer(directory: &Path) -> PathBuf {
        directory.join(FOLDER).join(STARTED)
    }

    fn has_opened(&self, directory: &Path) -> bool {
        let opened = Answer::Opened {
            build: &self.build.to_string(),
            source: &self.source,
        };
        opened.is_in(&Self::answer(directory))
    }

    /// Start it, and wait for its window. Then the link moves to it. This has the claim, and `players` is
    /// locked for this alone: whoever has looked for the note too early waits there for what the link is
    /// then. The candidate does not get that lock. It waits for one of its own, like whoever else waits.
    pub fn open(
        &self,
        directory: &Path,
        claim: &File,
        players: players::LockedOut,
        command: Command,
    ) -> Result<Outcome> {
        let outcome = self.watch(directory, claim, command);
        drop(players);
        outcome
    }

    fn watch(&self, directory: &Path, claim: &File, mut command: Command) -> Result<Outcome> {
        let known = Verdict::read(directory, &self.sha256);
        let before = match known {
            Verdict::Opening(times) => times,
            _ => 0,
        };
        if before >= MOST_OPENINGS {
            return Ok(self.refuse(directory, "did not open"));
        }
        // Written down before, because nobody may be left to do it afterwards.
        if let Err(error) = Verdict::Opening(before + 1).write(directory, &self.sha256) {
            eprintln!(
                "Build {} is not tried this time, because that cannot be written down: {error}",
                self.build
            );
            return Ok(Outcome::NotThisTime("Nothing can be written to the disk."));
        }
        let does_not_count = || {
            let _ = known.write(directory, &self.sha256);
        };
        self.step("counted");
        let answer = Self::answer(directory);
        let _ = fs::remove_file(&answer);
        listen_for_signals();
        command.process_group(0).env(ANSWER, &answer);
        let claim = claim.as_raw_fd();
        // SAFETY: `begin` makes system calls only.
        unsafe { command.pre_exec(move || begin(claim)) };
        // The last thing before it runs, whoever has started this.
        if !self.is_whole(directory) {
            does_not_count();
            remove_candidate(directory, self)?;
            return Ok(Outcome::NotThisTime("Its file has changed."));
        }
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) if matches!(error.raw_os_error(), Some(libc::ENOEXEC | libc::ENOENT)) => {
                return Ok(self.refuse(directory, "does not start"));
            }
            Err(_) => return Ok(Outcome::NotThisTime("It could not be started.")),
        };
        self.step("started");
        let leader = child.id();
        let deadline = Instant::now() + self.limit();
        loop {
            // Asked in this order, so what it has said before its end is not missed.
            let ended = child.try_wait()?;
            if self.has_opened(directory) {
                break;
            }
            if let Some(status) = ended {
                let code = exit_code(status);
                if Answer::NoDisplay.is_in(&answer) {
                    does_not_count();
                    return Ok(Outcome::NotThisTime("No display has answered."));
                }
                // Somebody has ended it, or a player from elsewhere was open and has the files.
                if matches!(code, 129 | 130 | 137 | 143) || Answer::HandedOver.is_in(&answer) {
                    does_not_count();
                    return Ok(Outcome::Ended(code));
                }
                if code == 0 {
                    return Ok(Outcome::NotThisTime("It has ended without a window."));
                }
                return Ok(self.refuse(directory, "ended before its window"));
            }
            if let Some(signal) = signal() {
                end_check(&mut Some(leader));
                does_not_count();
                return Ok(Outcome::Ended(128 + signal));
            }
            if Instant::now() >= deadline {
                end_check(&mut Some(leader));
                return Ok(self.refuse(directory, "did not open a window"));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        self.step("opened");
        // It is open whatever comes of this. The next click tries again what could not be done.
        match settle_opened(directory, self) {
            Ok(true) => {}
            Ok(false) => eprintln!("The new build has changed, so it is not the next start."),
            Err(error) => eprintln!("Could not make the new build the next start: {error}"),
        }
        Ok(Outcome::Opened(child))
    }

    /// The link has never left the build before, so there is nothing to undo. What cannot be written down
    /// is no reason to keep the viewer from it.
    fn refuse(&self, directory: &Path, how: &str) -> Outcome {
        let _ = Verdict::Refused.write(directory, &self.sha256);
        self.step("refused");
        let _ = forget(directory);
        // The player shows this in one line.
        Outcome::Refused(format!(
            "Build {} {how}. You still have {}.",
            self.build, self.previous
        ))
    }

    /// The link names its place, and this updater has not moved it there: `ok-player --update` has. When the
    /// owner goes back from it, it is not to go in again. A build of somebody else with its number is not it.
    fn was_installed_by_hand(&self, directory: &Path) -> Result<()> {
        if self.is_whole(directory) {
            Verdict::Opened.write(directory, &self.sha256)?;
        }
        Ok(())
    }

    /// The link names it. None of this is needed for a start.
    fn has_become_the_next_start(&self, directory: &Path) {
        let _ = Verdict::Opened.write(directory, &self.sha256);
        self.step("judged");
        if let Ok(previous) = self.previous.parse() {
            remove_old_builds(directory, self.build, previous);
        }
    }
}

/// It has shown its window: from now on it is the next start. Not when its bytes have changed since.
fn settle_opened(directory: &Path, candidate: &Candidate) -> Result<bool> {
    if !candidate.is_whole(directory) {
        return Ok(false);
    }
    if fs::read_link(directory.join(MANAGED_IMAGE))? != link_of(&candidate.previous) {
        // The owner has installed another build since this one was started. That one is the next start.
        Verdict::Opened.write(directory, &candidate.sha256)?;
        forget(directory)?;
        return Ok(true);
    }
    let stage = stage_in(directory)?;
    point_at(&candidate.image(), directory, stage.path())?;
    File::open(directory)?.sync_all()?;
    candidate.step("linked");
    candidate.has_become_the_next_start(directory);
    forget(directory)?;
    Ok(true)
}

/// In the process of the candidate, before that is the candidate: write down which one it is. So there is
/// never one that nobody can end. The time when it began tells it from another one with its number later.
fn begin(claim: RawFd) -> io::Result<()> {
    let mut known = [0_u8; 1024];
    unsafe {
        let stat = libc::open(
            c"/proc/self/stat".as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC,
        );
        let length = libc::read(stat, known.as_mut_ptr().cast(), known.len());
        libc::close(stat);
        if length <= 0
            || libc::ftruncate(claim, 0) < 0
            || libc::pwrite(claim, known.as_ptr().cast(), length as usize, 0) != length
        {
            return Err(io::Error::from_raw_os_error(libc::EIO));
        }
    }
    Ok(())
}

/// Whoever watched a candidate was ended, and the candidate still hangs there.
fn end_leftover(claim: &mut File) {
    let mut known = String::new();
    if claim.read_to_string(&mut known).is_err() {
        return;
    }
    let leader = known.split(' ').next().and_then(|leader| {
        let leader: u32 = leader.parse().ok()?;
        let now = fs::read_to_string(format!("/proc/{leader}/stat")).ok()?;
        (began(&now)? == began(&known)?).then_some(leader)
    });
    end_check(&mut leader.filter(|leader| *leader > 1));
}

/// The moment when a process began, from its line in /proc.
fn began(stat: &str) -> Option<&str> {
    // The name in brackets can have anything in it.
    let (_, rest) = stat.rsplit_once(')')?;
    rest.split_whitespace().nth(19)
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
