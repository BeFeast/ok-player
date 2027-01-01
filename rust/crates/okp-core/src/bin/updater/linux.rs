use super::*;
use std::cell::OnceCell;
use std::io::Read;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt, symlink};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

pub const PLATFORM: Platform = Platform::Linux;
const MANAGED_IMAGE: &str = "OK-Player.AppImage";
/// What the viewer reads. It says what to do.
const FOREIGN: &str = "OK Player on this computer was replaced by a file that is not its own, so it \
     cannot update itself. Download OK Player again and install it once.";
const NOTHING_OPENS: &str = "OK Player could not open again after the update. Download OK Player again and install it once.";
const MEANWHILE: &str =
    "Another update was installed just now. Close OK Player and open it again to use it.";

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
    /// The build the open player came from. The link can name another one: a second
    /// window updated it, or a build was installed while the player stayed open.
    running: String,
    /// The build that this updater started and that did not open.
    failed: OnceCell<PathBuf>,
}

pub fn installation(target: &Path, build: &str, _: &str, fixture: bool) -> Result<Installation> {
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
    let target = directory.join(MANAGED_IMAGE);
    let previous = fs::read_link(&target)?;
    managed_build(&directory, &previous)?;
    let inode = image_identity(&directory.join(&previous))?;
    require_as_installed(&directory.join(&previous))?;
    Ok(Installation {
        directory,
        target,
        previous,
        inode,
        running: build.to_owned(),
        failed: OnceCell::new(),
    })
}

fn image_link(build: &str) -> PathBuf {
    format!("builds/{build}/OK-Player-0.11.0-beta.0.{build}-x86_64.AppImage").into()
}

/// The build that the managed link names. The link must point at that build's own image.
fn managed_build(directory: &Path, link: &Path) -> Result<String> {
    let build = link
        .strip_prefix("builds")
        .ok()
        .and_then(|rest| rest.iter().next())
        .and_then(|name| name.to_str())
        .ok_or(FOREIGN)?;
    PLATFORM.build(build).map_err(|_| FOREIGN)?;
    if link != image_link(build) {
        return Err(FOREIGN.into());
    }
    let image = directory.join(link);
    if image.canonicalize()? != image {
        return Err(FOREIGN.into());
    }
    Ok(build.to_owned())
}

impl Installation {
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// The offered build, or a newer one, was installed while the player was open.
    /// Nothing is left to download: a restart opens it.
    pub fn only_needs_restart(&self, release: &Release) -> Result<bool> {
        let (installed, _) = self.installed()?;
        self.is_enough(&installed, release)
    }

    fn is_enough(&self, installed: &str, release: &Release) -> Result<bool> {
        Ok(installed != self.running
            && PLATFORM.build(installed)? >= PLATFORM.build(&release.build.to_string())?)
    }

    /// Open the build that was installed while the player was open. It did not come from
    /// this updater, so when it does not start, the build that was open comes back.
    pub fn open_installed(&self, release: &Release, stage: &Path) -> Result<()> {
        let opened = self.start_installed(release, &stage.join("started"));
        if let Err(error) = &opened {
            self.reopen_after_failure(&error.to_string())?;
        }
        opened
    }

    fn start_installed(&self, release: &Release, receipt: &Path) -> Result<()> {
        // What is opened is what was compared with the offer: the link is read once.
        let (build, image) = self.installed()?;
        if !self.is_enough(&build, release)? {
            return Err(MEANWHILE.into());
        }
        let started = self.launch(&image, Some(receipt), None).and_then(|child| {
            await_receipt(child, receipt, |text| {
                text.ends_with('\n') && text.lines().next() == Some(build.as_str())
            })
        });
        if started.is_err() {
            let _ = self.failed.set(image_link(&build));
        }
        started
    }

    /// The link names a build of this player, and its image is as it was installed.
    fn whole(&self, link: &Path) -> Result<PathBuf> {
        managed_build(&self.directory, link)?;
        let image = self.directory.join(link);
        image_identity(&image)?;
        require_as_installed(&image)?;
        Ok(image)
    }

    /// The build that was open, or else the newest one, that is whole and is not known to fail.
    fn another(&self, installed: Option<&Path>) -> Option<PathBuf> {
        let mut builds: Vec<_> = fs::read_dir(self.directory.join("builds"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter_map(|name| Some((PLATFORM.build(&name).ok()?, name)))
            .collect();
        builds.sort_by_key(|(number, _)| std::cmp::Reverse(*number));
        std::iter::once(self.running.clone())
            .chain(builds.into_iter().map(|(_, name)| name))
            .map(|build| image_link(&build))
            .find(|link| {
                Some(link.as_path()) != installed
                    && Some(link) != self.failed.get()
                    && self.whole(link).is_ok()
            })
    }

    /// Point the launcher at `link`, unless it was moved from `installed` meanwhile.
    fn point_to(&self, link: &Path, installed: Option<&Path>) -> Result<bool> {
        let _lock = install_lock(&self.directory.join(".appimage.lock"))?;
        if fs::read_link(&self.target).ok().as_deref() != installed {
            return Ok(false);
        }
        let stage = tempfile::Builder::new()
            .prefix(".okp-update-")
            .tempdir_in(&self.directory)?;
        self.set_current(link, stage.path())?;
        File::open(&self.directory)?.sync_all()?;
        Ok(true)
    }

    /// The build the managed link names now, and its image.
    fn installed(&self) -> Result<(String, PathBuf)> {
        let link = fs::read_link(&self.target)?;
        let build = managed_build(&self.directory, &link)?;
        let image = self.directory.join(link);
        image_identity(&image)?;
        require_as_installed(&image)?;
        Ok((build, image))
    }

    pub fn prepare(&self, payload: &Path, _: &Release) -> Result<PathBuf> {
        let mut header = [0_u8; 20];
        File::open(payload)?.read_exact(&mut header)?;
        if &header[..4] != b"\x7fELF" || &header[8..11] != b"AI\x02" || header[18..20] != [0x3e, 0]
        {
            return Err("The update is not an x86-64 type-2 AppImage.".into());
        }
        fs::set_permissions(payload, fs::Permissions::from_mode(0o755))?;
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
            let directory = stage.join("build");
            fs::DirBuilder::new().mode(0o700).create(&directory)?;
            fs::rename(payload, directory.join(&release.filename))?;
            let mut provenance = File::create_new(directory.join("release.json"))?;
            serde_json::to_writer(&mut provenance, release)?;
            provenance.sync_all()?;
            File::open(&directory)?.sync_all()?;
            fs::rename(directory, &archived)?;
            File::open(builds)?.sync_all()?;
        }
        let relative = image.strip_prefix(&self.directory)?;
        let next_inode = image_identity(&image)?;
        let previous_image = self.directory.join(&self.previous);
        if fs::read_link(&self.target)? != self.previous
            || image_identity(&previous_image)? != self.inode
        {
            return Err(MEANWHILE.into());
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
            let _ = self.failed.set(relative.to_owned());
            let _lock = install_lock(&self.directory.join(".appimage.lock"))?;
            if fs::read_link(&self.target)? == relative
                && image_identity(&image)? == next_inode
                && image_identity(&previous_image)? == self.inode
                && self.whole(&self.previous).is_ok()
            {
                self.set_current(&self.previous, stage)?;
                File::open(&self.directory)?.sync_all()?;
            }
            return Err(error);
        }
        Ok(())
    }

    fn set_current(&self, relative: &Path, stage: &Path) -> Result<()> {
        let link = stage.join("current");
        symlink(relative, &link)?;
        fs::rename(link, &self.target)?;
        Ok(())
    }

    /// The player has quit, so a player has to open again: the installed build, or when that one is
    /// not to be used another one, which the launcher then opens too.
    pub fn reopen_after_failure(&self, error: &str) -> Result<()> {
        note(error);
        self.reopen(error).inspect_err(|reason| {
            note(&reason.to_string());
            tell(NOTHING_OPENS);
        })
    }

    fn reopen(&self, error: &str) -> Result<()> {
        for _ in 0..3 {
            let installed = fs::read_link(&self.target).ok();
            if let Some(link) = installed
                .as_ref()
                .filter(|link| Some(*link) != self.failed.get())
            {
                match self.whole(link) {
                    Ok(image) => return self.reopen_image(&image, error),
                    Err(reason) => note(&reason.to_string()),
                }
            }
            let Some(other) = self.another(installed.as_deref()) else {
                break;
            };
            match self.point_to(&other, installed.as_deref()) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(reason) => note(&reason.to_string()),
            }
            return self.reopen_image(&self.directory.join(other), error);
        }
        Err("No whole build is left to open.".into())
    }

    /// A build from before there were receipts writes none here, so what is seen is that it did not end
    /// at once with an error.
    fn reopen_image(&self, image: &Path, error: &str) -> Result<()> {
        let mut child = self.launch(image, None, Some(error))?;
        std::thread::sleep(Duration::from_secs(1));
        match child.try_wait()? {
            Some(status) if !status.success() => Err(format!("No player opened: {status}.").into()),
            _ => Ok(()),
        }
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

/// The player that started the updater is gone, and with it the reader of its words, so they go to the
/// system log too. A write that fails must not end the updater before a player is open again.
fn note(reason: &str) {
    let _ = writeln!(io::stderr(), "{reason}");
    if let Ok(reason) = std::ffi::CString::new(reason) {
        unsafe {
            libc::openlog(c"okp-updater".as_ptr(), 0, libc::LOG_USER);
            libc::syslog(libc::LOG_WARNING, c"%s".as_ptr(), reason.as_ptr());
        }
    }
}

/// No player is left to say it, so the desktop does.
fn tell(message: &str) {
    let said = |program: &str, arguments: &[&str]| {
        Command::new(program)
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    };
    let _ = said(
        "notify-send",
        &[
            "--app-name=OK Player",
            "--urgency=critical",
            "OK Player",
            message,
        ],
    ) || said(
        "gdbus",
        &[
            "call",
            "--session",
            "--dest=org.freedesktop.Notifications",
            "--object-path=/org/freedesktop/Notifications",
            "--method=org.freedesktop.Notifications.Notify",
            "OK Player",
            "0",
            "",
            "OK Player",
            message,
            "[]",
            "{}",
            "0",
        ],
    );
}

/// The note beside an image has the sum of the bytes that were installed there. An image without one
/// is from before there were notes.
fn require_as_installed(image: &Path) -> Result<()> {
    let note = match fs::read(image.with_file_name("release.json")) {
        Ok(note) => note,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let note: serde_json::Value = serde_json::from_slice(&note)?;
    let sum = okp_core::sha256sums::sha256_hex(&fs::read(image)?);
    if note["sha256"] != sum.as_str() {
        return Err(FOREIGN.into());
    }
    Ok(())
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
