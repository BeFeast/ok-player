//! Installing the downloaded AppImage into the user's managed location, and keeping the
//! installed launcher icon current (#1332).
//!
//! A user who downloads `OK-Player-*.AppImage` and runs it from `Downloads` gets no menu entry,
//! no `Open With`, and loses the player when the download is deleted. The AppImage installs
//! itself instead: it copies its own image into the layout the signed updater already manages
//! (`<data>/ok-player/builds/<build>/<name>` behind the `OK-Player.AppImage` link), writes a
//! launcher next to it, the launcher icons, and one user desktop entry, then refreshes the
//! desktop database. In-app updates replace only the link target, so the desktop entry, the
//! MIME associations, settings and history stay where they are.
//!
//! Icons are written only where no file exists yet, or where the file is a stock icon this
//! project shipped earlier (recognised by its SHA-256). Any other file at those paths is the
//! user's own and is never touched.

use super::*;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt, symlink};

/// The link the signed updater swaps on every update.
pub(crate) const MANAGED_IMAGE: &str = "OK-Player.AppImage";
/// The launcher the installed desktop entry runs.
pub(crate) const MANAGED_LAUNCHER: &str = "ok-player-launcher";
const LOCK_FILE: &str = ".appimage.lock";
const BUILD_PREFIX: &str = "0.11.0-beta.0.";

/// Runs the managed AppImage the way the in-app updater relaunches it: it marks the run as a
/// managed install (so updates replace the link, not a file in `Downloads`), falls back to
/// extract-and-run where FUSE is unavailable, and holds the shared install lock so an update
/// never swaps the image under a running player. `--close` keeps the lock with `flock`: what the
/// player starts can outlive it, and would stop every update (#1951).
const LAUNCHER_SCRIPT: &str = r#"#!/bin/sh
# OK Player launcher, written by the AppImage's own installer.
root=${0%/*}
if [ ! -c /dev/fuse ]; then
    APPIMAGE_EXTRACT_AND_RUN=1
    export APPIMAGE_EXTRACT_AND_RUN
fi
OKP_MANAGED_APPIMAGE=1
OKP_SKIP_UPDATE_CHECK=1
export OKP_MANAGED_APPIMAGE OKP_SKIP_UPDATE_CHECK
for flock in /usr/bin/flock /bin/flock; do
    if [ -x "$flock" ]; then
        exec "$flock" --close --shared "$root/.appimage.lock" "$root/OK-Player.AppImage" "$@"
    fi
done
exec "$root/OK-Player.AppImage" "$@"
"#;

/// The launcher that the install script puts on the `PATH`.
const SCRIPT_LAUNCHER: &str = include_str!("../../../../scripts/launch-linux-appimage.sh");

/// Renew the launchers of earlier builds, which passed the install lock on to everything the
/// player started (#1951). Only the exact text that OK Player wrote is replaced.
fn renew_launchers(data_home: &Path, home: &Path) -> Vec<PathBuf> {
    let root = data_home.join("ok-player");
    if !matches!(managed_image(&root), ManagedImage::Build(_)) {
        return Vec::new();
    }
    [
        (root.join(MANAGED_LAUNCHER), LAUNCHER_SCRIPT),
        (home.join(".local/bin/ok-player"), SCRIPT_LAUNCHER),
    ]
    .into_iter()
    .filter(|(path, current)| {
        let earlier = current.replacen("--close ", "", 1);
        fs::symlink_metadata(path).is_ok_and(|info| info.is_file())
            && fs::read(path).is_ok_and(|text| text == earlier.as_bytes())
    })
    .filter_map(
        |(path, current)| match write_atomically(&path, current.as_bytes(), 0o755, true) {
            Ok(()) => Some(path),
            Err(error) => {
                eprintln!("Could not renew {}: {error}", path.display());
                None
            }
        },
    )
    .collect()
}

/// One launcher icon in the user's hicolor theme.
pub(crate) struct LauncherIcon {
    /// Path below `<data>/icons/hicolor`.
    pub(crate) relative: &'static str,
    /// The icon this build ships.
    pub(crate) current: &'static [u8],
    /// SHA-256 of stock icons earlier builds shipped at this path. Only these are replaced.
    pub(crate) legacy_sha256: &'static [&'static str],
}

/// The green stock scalable icon of Linux builds up to and including Beta 1001.
pub(crate) const LEGACY_SCALABLE_SHA256: &str =
    "604237b31bcb2ce9efd40453dcf358ff17d761cb8c82cb61dbb081a557856d0f";

pub(crate) const LAUNCHER_ICONS: [LauncherIcon; 6] = [
    LauncherIcon {
        relative: "scalable/apps/com.befeast.okplayer.svg",
        current: include_bytes!("../../../packaging/linux/com.befeast.okplayer.svg"),
        legacy_sha256: &[LEGACY_SCALABLE_SHA256],
    },
    LauncherIcon {
        relative: "16x16/apps/com.befeast.okplayer.svg",
        current: include_bytes!(
            "../../../packaging/linux/icons/hicolor/16x16/apps/com.befeast.okplayer.svg"
        ),
        legacy_sha256: &["83506ad10c5a3fe8d592bce4cad20e22648363ac88cfd1d28c2da3f480d597ef"],
    },
    LauncherIcon {
        relative: "24x24/apps/com.befeast.okplayer.svg",
        current: include_bytes!(
            "../../../packaging/linux/icons/hicolor/24x24/apps/com.befeast.okplayer.svg"
        ),
        legacy_sha256: &["92245bdf757932ad58a74f34362a28944d209a75d1762f10a3470ed3ddbedb42"],
    },
    LauncherIcon {
        relative: "32x32/apps/com.befeast.okplayer.svg",
        current: include_bytes!(
            "../../../packaging/linux/icons/hicolor/32x32/apps/com.befeast.okplayer.svg"
        ),
        legacy_sha256: &["07c3b7a8b244dc6e29cbdc619c4427a0d0e4dee3bb5e7daf5f1a386baa555e0e"],
    },
    LauncherIcon {
        relative: "48x48/apps/com.befeast.okplayer.svg",
        current: include_bytes!(
            "../../../packaging/linux/icons/hicolor/48x48/apps/com.befeast.okplayer.svg"
        ),
        legacy_sha256: &["73761ee4f45049bf34c5684dba4c14d0c3e8d5ef843bf4d8dfbe1cded5828cc0"],
    },
    LauncherIcon {
        relative: "64x64/apps/com.befeast.okplayer.svg",
        current: include_bytes!(
            "../../../packaging/linux/icons/hicolor/64x64/apps/com.befeast.okplayer.svg"
        ),
        legacy_sha256: &["be2d02352dd950bfdc577a93b03d8236d831f7b3fabc739af4d008b60e263046"],
    },
];

/// Whether a missing icon is written, or only stock legacy icons are replaced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IconMode {
    /// The installer: write missing icons and replace stock legacy ones.
    Install,
    /// Startup and in-place updates: replace stock legacy icons only.
    MigrateOnly,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct IconReport {
    /// Icons written where none existed.
    pub(crate) written: Vec<PathBuf>,
    /// Stock legacy icons replaced with the current one.
    pub(crate) migrated: Vec<PathBuf>,
    /// Files left alone because they are not a stock icon: the user's own.
    pub(crate) preserved: Vec<PathBuf>,
}

impl IconReport {
    pub(crate) fn changed(&self) -> bool {
        !self.written.is_empty() || !self.migrated.is_empty()
    }
}

/// Bring the launcher icons under `<data_home>/icons/hicolor` up to date (see [`IconMode`]).
pub(crate) fn update_launcher_icons(data_home: &Path, mode: IconMode) -> IconReport {
    let theme = data_home.join("icons/hicolor");
    let mut report = IconReport::default();
    for icon in &LAUNCHER_ICONS {
        let path = theme.join(icon.relative);
        let replace = match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if mode == IconMode::MigrateOnly {
                    continue;
                }
                false
            }
            Err(error) => {
                eprintln!("Launcher icon {}: {error}", path.display());
                report.preserved.push(path);
                continue;
            }
            Ok(metadata) if !metadata.is_file() => {
                report.preserved.push(path);
                continue;
            }
            Ok(_) => match fs::read(&path) {
                Ok(bytes) if bytes == icon.current => continue,
                Ok(bytes)
                    if icon
                        .legacy_sha256
                        .contains(&okp_core::sha256sums::sha256_hex(&bytes).as_str()) =>
                {
                    true
                }
                Ok(_) => {
                    report.preserved.push(path);
                    continue;
                }
                Err(error) => {
                    eprintln!("Launcher icon {}: {error}", path.display());
                    report.preserved.push(path);
                    continue;
                }
            },
        };
        match write_atomically(&path, icon.current, 0o644, replace) {
            Ok(()) if replace => report.migrated.push(path),
            Ok(()) => report.written.push(path),
            Err(error) => {
                eprintln!("Could not write launcher icon {}: {error}", path.display());
                report.preserved.push(path);
            }
        }
    }
    report
}

/// After icons changed: let GTK see them. The theme directory's mtime tells GTK to rescan;
/// an icon cache that already exists has to be rebuilt or it hides the new files. A cache is
/// never created where none was, since nothing else would keep it current.
pub(crate) fn refresh_icon_theme(data_home: &Path) {
    let theme = data_home.join("icons/hicolor");
    if let Ok(dir) = fs::File::open(&theme) {
        let _ = dir.set_modified(std::time::SystemTime::now());
    }
    if theme.join("icon-theme.cache").is_file()
        && let Some(tool) = find_executable("gtk-update-icon-cache")
    {
        match Command::new(tool)
            .args(["-q", "-t", "-f"])
            .arg(&theme)
            .stdout(Stdio::null())
            .status()
        {
            Ok(status) if status.success() => {}
            Ok(status) => eprintln!("gtk-update-icon-cache failed: {status}"),
            Err(error) => eprintln!("gtk-update-icon-cache failed: {error}"),
        }
    }
}

/// At startup: replace stock legacy launcher icons the user's data directory still holds (an
/// AppImage or script install of Beta 1001 or older), leaving any other icon alone, and renew the
/// launchers.
pub(crate) fn migrate_launcher_on_startup() {
    if flatpak_install_detected(
        env::var_os("FLATPAK_ID").as_deref(),
        Path::new("/.flatpak-info").is_file(),
    ) {
        return;
    }
    let Some(data_home) = user_data_home() else {
        return;
    };
    std::thread::spawn(move || {
        if let Some(home) = env::var_os("HOME") {
            for launcher in renew_launchers(&data_home, Path::new(&home)) {
                eprintln!("Renewed the launcher {}", launcher.display());
            }
        }
        let report = update_launcher_icons(&data_home, IconMode::MigrateOnly);
        if report.changed() {
            eprintln!(
                "Replaced {} stock launcher icon(s) with the current icon",
                report.migrated.len()
            );
            refresh_icon_theme(&data_home);
        }
    });
}

/// What `<root>/OK-Player.AppImage` is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ManagedImage {
    Absent,
    /// The updater's link to `builds/<build>/OK-Player-0.11.0-beta.0.<build>-x86_64.AppImage`.
    Build(u64),
    /// Anything else: a plain file, a foreign link, a dangling link. Never replaced.
    Foreign,
}

pub(crate) fn image_name(build: u64) -> String {
    format!("OK-Player-{BUILD_PREFIX}{build}-x86_64.AppImage")
}

pub(crate) fn managed_image(root: &Path) -> ManagedImage {
    let path = root.join(MANAGED_IMAGE);
    let Ok(metadata) = fs::symlink_metadata(&path) else {
        return ManagedImage::Absent;
    };
    if !metadata.file_type().is_symlink() {
        return ManagedImage::Foreign;
    }
    let Ok(link) = fs::read_link(&path) else {
        return ManagedImage::Foreign;
    };
    let build = link
        .parent()
        .and_then(|parent| parent.file_name())
        .and_then(|name| name.to_str())
        .filter(|name| !name.starts_with('0'))
        .and_then(|name| name.parse::<u64>().ok());
    match build {
        Some(build)
            if link
                == Path::new("builds")
                    .join(build.to_string())
                    .join(image_name(build))
                && path.is_file() =>
        {
            ManagedImage::Build(build)
        }
        _ => ManagedImage::Foreign,
    }
}

/// The build number of a managed-channel version (`0.11.0-beta.0.<build>`).
pub(crate) fn managed_build(version: &str) -> Option<u64> {
    let build = version.strip_prefix(BUILD_PREFIX)?;
    if build.is_empty() || build.starts_with('0') || !build.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    build.parse().ok()
}

/// What installing the running AppImage would do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InstallPlan {
    /// The running AppImage file.
    pub(crate) source: PathBuf,
    pub(crate) build: u64,
    /// `<data>/ok-player`.
    pub(crate) root: PathBuf,
    pub(crate) data_home: PathBuf,
    /// The build already installed, when this replaces an older one.
    pub(crate) upgrades: Option<u64>,
}

/// Everything the offer depends on, read from the process environment by
/// [`InstallContext::current`] and supplied directly by tests.
#[derive(Clone, Debug, Default)]
pub(crate) struct InstallContext {
    pub(crate) package_kind: String,
    pub(crate) version: String,
    /// `$APPIMAGE`.
    pub(crate) appimage: Option<PathBuf>,
    /// `$OKP_MANAGED_APPIMAGE`: started by the managed launcher or the updater.
    pub(crate) managed_launch: bool,
    pub(crate) flatpak: bool,
    pub(crate) data_home: Option<PathBuf>,
    /// A desktop entry for OK Player outside the user's data directory: a system package owns
    /// the integration, and a user entry would shadow it.
    pub(crate) system_entry: bool,
    /// `$OKP_SKIP_OPEN_INSTALLER` or `$OKP_SKIP_APPIMAGE_INSTALL_OFFER`: an automated run that
    /// must not get the startup install dialog. `--install-appimage` still installs.
    pub(crate) skip_startup_offer: bool,
}

impl InstallContext {
    pub(crate) fn current() -> Self {
        let data_home = user_data_home();
        let user_applications = data_home.as_ref().map(|home| home.join("applications"));
        let system_entry = linux_desktop_entry_paths()
            .into_iter()
            .filter(|path| path.parent() != user_applications.as_deref())
            .any(|path| path.is_file());
        Self {
            package_kind: APP_PACKAGE_KIND.to_owned(),
            version: APP_BUILD_VERSION.to_owned(),
            appimage: env::var_os("APPIMAGE")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from),
            managed_launch: env::var_os("OKP_MANAGED_APPIMAGE").is_some(),
            flatpak: flatpak_install_detected(
                env::var_os("FLATPAK_ID").as_deref(),
                Path::new("/.flatpak-info").is_file(),
            ),
            data_home,
            system_entry,
            skip_startup_offer: env::var_os("OKP_SKIP_OPEN_INSTALLER").is_some()
                || env::var_os("OKP_SKIP_APPIMAGE_INSTALL_OFFER").is_some(),
        }
    }

    /// The install to offer in the startup dialog: [`Self::plan`], unless the run asked for no
    /// install dialog.
    pub(crate) fn startup_plan(&self) -> Option<InstallPlan> {
        if self.skip_startup_offer {
            return None;
        }
        self.plan()
    }

    /// The install to offer, if any: an AppImage build of the managed channel, started from
    /// outside the managed location, that is newer than what is installed there.
    pub(crate) fn plan(&self) -> Option<InstallPlan> {
        if self.package_kind != "appimage"
            || self.managed_launch
            || self.flatpak
            || self.system_entry
        {
            return None;
        }
        let build = managed_build(&self.version)?;
        let source = self.appimage.as_ref().filter(|path| path.is_absolute())?;
        let source = source.canonicalize().ok().filter(|path| path.is_file())?;
        let data_home = self.data_home.clone().filter(|path| path.is_absolute())?;
        let root = data_home.join("ok-player");
        if root
            .canonicalize()
            .is_ok_and(|root| source.starts_with(root))
        {
            return None;
        }
        let upgrades = match managed_image(&root) {
            ManagedImage::Absent => None,
            ManagedImage::Build(installed) if installed < build => Some(installed),
            ManagedImage::Build(_) | ManagedImage::Foreign => return None,
        };
        Some(InstallPlan {
            source,
            build,
            root,
            data_home,
            upgrades,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InstallOutcome {
    /// The launcher the desktop entry runs.
    pub(crate) launcher: PathBuf,
    pub(crate) desktop_entry: DesktopEntryOutcome,
    pub(crate) icons: IconReport,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DesktopEntryOutcome {
    Written(PathBuf),
    Unchanged(PathBuf),
    /// An entry the user or another installer wrote; left as it is.
    KeptExisting(PathBuf),
}

/// Install `plan.source` as the managed AppImage. `refresh` runs the desktop tools afterwards
/// (the app passes [`refresh_desktop_caches`]; tests pass a no-op).
pub(crate) fn install(
    plan: &InstallPlan,
    refresh: impl FnOnce(&Path),
) -> Result<InstallOutcome, String> {
    install_image(plan).map_err(|error| format!("Could not install the AppImage: {error}"))?;
    let launcher = plan.root.join(MANAGED_LAUNCHER);
    if fs::read(&launcher).ok().as_deref() != Some(LAUNCHER_SCRIPT.as_bytes()) {
        write_atomically(&launcher, LAUNCHER_SCRIPT.as_bytes(), 0o755, true)
            .map_err(|error| format!("Could not write the launcher: {error}"))?;
    }
    let icons = update_launcher_icons(&plan.data_home, IconMode::Install);
    let desktop_entry = write_installed_desktop_entry(&plan.data_home, &launcher)?;
    refresh(&plan.data_home);
    Ok(InstallOutcome {
        launcher,
        desktop_entry,
        icons,
    })
}

/// Run `update-desktop-database` on the user's application directory and refresh the icon
/// theme, so the menu entry, its icon and `Open With` appear without logging out.
pub(crate) fn refresh_desktop_caches(data_home: &Path) {
    let applications = data_home.join("applications");
    if let Some(tool) = find_executable("update-desktop-database") {
        match Command::new(tool)
            .arg(&applications)
            .stdout(Stdio::null())
            .status()
        {
            Ok(status) if status.success() => {}
            Ok(status) => eprintln!("update-desktop-database failed: {status}"),
            Err(error) => eprintln!("update-desktop-database failed: {error}"),
        }
    }
    refresh_icon_theme(data_home);
}

fn install_image(plan: &InstallPlan) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};

    private_directory(&plan.root)?;
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(plan.root.join(LOCK_FILE))?;
    // SAFETY: flock on a descriptor this function owns; released when `lock` drops.
    if unsafe {
        libc::flock(
            std::os::fd::AsRawFd::as_raw_fd(&lock),
            libc::LOCK_EX | libc::LOCK_NB,
        )
    } != 0
    {
        return Err(Error::new(
            ErrorKind::WouldBlock,
            "the installed OK Player is running; close it and try again. If you see none, restart the computer",
        ));
    }
    match managed_image(&plan.root) {
        ManagedImage::Build(installed) if installed >= plan.build => return Ok(()),
        ManagedImage::Foreign => {
            return Err(Error::new(
                ErrorKind::AlreadyExists,
                format!(
                    "{} is not an installation this AppImage manages",
                    plan.root.join(MANAGED_IMAGE).display()
                ),
            ));
        }
        ManagedImage::Absent | ManagedImage::Build(_) => {}
    }
    check_appimage_header(&plan.source)?;

    let builds = plan.root.join("builds");
    private_directory(&builds)?;
    let name = image_name(plan.build);
    let archived = builds.join(plan.build.to_string());
    let image = archived.join(&name);
    let staging = tempfile::Builder::new()
        .prefix(".okp-install-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(&plan.root)?;
    if archived.exists() {
        // An earlier install or update left this build behind: reuse it only when it is
        // byte-identical to the running image.
        if fs::read(&image)? != fs::read(&plan.source)? {
            return Err(Error::new(
                ErrorKind::AlreadyExists,
                format!("{} holds different bytes for this build", image.display()),
            ));
        }
    } else {
        let directory = staging.path().join("build");
        fs::DirBuilder::new().mode(0o700).create(&directory)?;
        let copy = directory.join(&name);
        fs::copy(&plan.source, &copy)?;
        fs::set_permissions(&copy, fs::Permissions::from_mode(0o755))?;
        fs::File::open(&copy)?.sync_all()?;
        fs::File::open(&directory)?.sync_all()?;
        fs::rename(&directory, &archived)?;
        fs::File::open(&builds)?.sync_all()?;
    }
    let link = staging.path().join("current");
    symlink(
        Path::new("builds").join(plan.build.to_string()).join(&name),
        &link,
    )?;
    fs::rename(&link, plan.root.join(MANAGED_IMAGE))?;
    fs::File::open(&plan.root)?.sync_all()?;
    drop(lock);
    Ok(())
}

/// The updater requires its directories to be the user's own and not group- or world-writable.
fn private_directory(path: &Path) -> std::io::Result<()> {
    match fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
    {
        Ok(()) => {}
        Err(error) => return Err(error),
    }
    let metadata = fs::symlink_metadata(path)?;
    // SAFETY: geteuid has no preconditions.
    if !metadata.is_dir() || metadata.uid() != unsafe { libc::geteuid() } {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("{} is not a directory this user owns", path.display()),
        ));
    }
    if metadata.mode() & 0o022 != 0 {
        fs::set_permissions(path, fs::Permissions::from_mode(metadata.mode() & 0o7755))?;
    }
    Ok(())
}

fn check_appimage_header(path: &Path) -> std::io::Result<()> {
    let mut header = [0_u8; 20];
    fs::File::open(path)?.read_exact(&mut header)?;
    if &header[..4] != b"\x7fELF" || &header[8..11] != b"AI\x02" || header[18..20] != [0x3e, 0] {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "the running file is not an x86-64 type-2 AppImage",
        ));
    }
    Ok(())
}

/// Write the user desktop entry that runs `launcher`, unless an entry the app did not generate
/// is already there.
pub(crate) fn write_installed_desktop_entry(
    data_home: &Path,
    launcher: &Path,
) -> Result<DesktopEntryOutcome, String> {
    let entry = data_home.join("applications").join(LINUX_DESKTOP_ID);
    let contents = generated_desktop_entry(&MediaDesktopLauncher::managed(launcher.to_owned()))?;
    let replace = match fs::symlink_metadata(&entry) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(format!("Could not read the desktop entry: {error}")),
        Ok(metadata) if !metadata.is_file() => return Ok(DesktopEntryOutcome::KeptExisting(entry)),
        Ok(_) => {
            let existing = fs::read_to_string(&entry)
                .map_err(|error| format!("Could not read the desktop entry: {error}"))?;
            if !is_generated_desktop_entry(&existing) {
                return Ok(DesktopEntryOutcome::KeptExisting(entry));
            }
            // A generated entry that already runs the launcher stays as it is, with any edit
            // the user made to it. One that runs something else (a download, from Make
            // Default in a portable run) would break once that file goes, so it is replaced.
            let exec = |text: &str| {
                text.lines()
                    .find(|line| line.starts_with("Exec="))
                    .map(str::to_owned)
            };
            if exec(&existing) == exec(&contents) {
                return Ok(DesktopEntryOutcome::Unchanged(entry));
            }
            true
        }
    };
    write_atomically(&entry, contents.as_bytes(), 0o644, replace)
        .map_err(|error| format!("Could not write the desktop entry: {error}"))?;
    Ok(DesktopEntryOutcome::Written(entry))
}

/// Write `bytes` to `path` through a temporary file in the same directory. Without `replace`
/// an existing file wins and the write fails.
fn write_atomically(path: &Path, bytes: &[u8], mode: u32, replace: bool) -> std::io::Result<()> {
    let dir = path.parent().expect("an install path has a parent");
    fs::create_dir_all(dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(bytes)?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(mode))?;
    temp.as_file().sync_all()?;
    if replace {
        temp.persist(path)?;
    } else {
        temp.persist_noclobber(path)?;
    }
    Ok(())
}

/// The installed launcher, when this user has a managed install: Make Default points the
/// desktop entry at it rather than at the versioned image or a download.
pub(crate) fn managed_launcher(data_home: &Path) -> Option<PathBuf> {
    let root = data_home.join("ok-player");
    let launcher = root.join(MANAGED_LAUNCHER);
    (matches!(managed_image(&root), ManagedImage::Build(_))
        && fs::metadata(&launcher).is_ok_and(|meta| meta.is_file() && meta.mode() & 0o111 != 0))
    .then_some(launcher)
}

/// `ok-player --install-appimage`: the same install, without the window, for a terminal or a
/// test. Returns the process exit code.
pub(crate) fn install_from_command_line() -> i32 {
    let context = InstallContext::current();
    let Some(plan) = context.plan() else {
        if let Some(root) = context.data_home.map(|home| home.join("ok-player"))
            && let ManagedImage::Build(build) = managed_image(&root)
        {
            println!(
                "OK Player build {build} is already installed at {}",
                root.join(MANAGED_IMAGE).display()
            );
            return 0;
        }
        eprintln!("Run --install-appimage from a downloaded OK Player AppImage.");
        return 2;
    };
    match install(&plan, refresh_desktop_caches) {
        Ok(outcome) => {
            println!(
                "Installed OK Player build {} at {}",
                plan.build,
                plan.root.join(MANAGED_IMAGE).display()
            );
            println!("Launcher: {}", outcome.launcher.display());
            println!("Desktop entry: {:?}", outcome.desktop_entry);
            println!(
                "Icons: {} written, {} migrated, {} preserved",
                outcome.icons.written.len(),
                outcome.icons.migrated.len(),
                outcome.icons.preserved.len()
            );
            0
        }
        Err(error) => {
            eprintln!("{error}");
            1
        }
    }
}

/// The user-facing summary of a finished install.
pub(crate) fn install_summary(plan: &InstallPlan, outcome: &InstallOutcome) -> String {
    let mut text = String::from(
        "OK Player is now in your applications menu and in Open With for media files. \
         Updates install in place. You can delete the downloaded file.",
    );
    if let DesktopEntryOutcome::KeptExisting(path) = &outcome.desktop_entry {
        text.push_str(&format!(
            "\n\nYour existing desktop entry {} was kept as it is.",
            path.display()
        ));
    }
    if plan.upgrades.is_some() {
        text.push_str("\n\nRestart OK Player from the applications menu to use this version.");
    }
    text
}

/// After the first window is shown: offer to install a downloaded AppImage.
pub(crate) fn offer_install_on_startup(window: &gtk::ApplicationWindow) {
    let Some(plan) = InstallContext::current().startup_plan() else {
        return;
    };
    let window = window.downgrade();
    glib::timeout_add_local_once(Duration::from_millis(600), move || {
        if let Some(window) = window.upgrade() {
            ask_to_install(&window, plan);
        }
    });
}

fn ask_to_install(window: &gtk::ApplicationWindow, plan: InstallPlan) {
    let (message, detail) = match plan.upgrades {
        None => (
            "Install OK Player?".to_owned(),
            "OK Player is running from the downloaded file. Install it to add it to your \
             applications menu and to Open With for media files, and to keep it up to date. \
             Your settings and history are kept."
                .to_owned(),
        ),
        Some(installed) => (
            "Update the installed OK Player?".to_owned(),
            format!(
                "Build {installed} is installed. Replace it with this build ({})? Your settings, \
                 history and file associations are kept.",
                plan.build
            ),
        ),
    };
    let dialog = gtk::AlertDialog::builder()
        .modal(true)
        .message(message)
        .detail(detail)
        .buttons(["Not Now", "Install"])
        .cancel_button(0)
        .default_button(1)
        .build();
    let parent = window.downgrade();
    dialog.choose(
        Some(window),
        None::<&gtk::gio::Cancellable>,
        move |choice| {
            if choice != Ok(1) {
                return;
            }
            run_install(parent, plan);
        },
    );
}

fn run_install(parent: glib::WeakRef<gtk::ApplicationWindow>, plan: InstallPlan) {
    let (sender, receiver) = mpsc::channel();
    let worker_plan = plan.clone();
    std::thread::spawn(move || {
        let _ = sender.send(install(&worker_plan, refresh_desktop_caches));
    });
    glib::timeout_add_local(Duration::from_millis(100), move || {
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => Err("The installer stopped.".to_owned()),
        };
        let (message, detail) = match result {
            Ok(outcome) => ("OK Player is installed", install_summary(&plan, &outcome)),
            Err(error) => ("Could not install OK Player", error),
        };
        if let Some(window) = parent.upgrade() {
            gtk::AlertDialog::builder()
                .modal(true)
                .message(message)
                .detail(detail)
                .build()
                .show(Some(&window));
        }
        glib::ControlFlow::Break
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEGACY_SCALABLE: &[u8] =
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128">
  <defs>
    <linearGradient id="tile" x1="21.13%" y1="0%" x2="78.87%" y2="100%">
      <stop offset="0" stop-color="#15a89d"/>
      <stop offset="1" stop-color="#0a655f"/>
    </linearGradient>
  </defs>
  <rect width="128" height="128" rx="30" fill="url(#tile)"/>
  <g transform="translate(22 41.91) scale(0.4772727273)" fill="#ffffff" stroke="#ffffff">
    <circle cx="46" cy="48" r="33" fill="none" stroke-width="15"/>
    <rect x="92" y="12" width="15" height="72" rx="4" stroke="none"/>
    <path d="M111 14 L111 82 L161 48 Z" stroke-width="6" stroke-linejoin="round"/>
  </g>
</svg>
"##;

    /// A file the AppImage runtime would accept: an ELF header with the type-2 magic.
    fn fake_appimage(path: &Path, payload: &[u8]) {
        let mut bytes = vec![0_u8; 64];
        bytes[..4].copy_from_slice(b"\x7fELF");
        bytes[8..11].copy_from_slice(b"AI\x02");
        bytes[18..20].copy_from_slice(&[0x3e, 0]);
        bytes.extend_from_slice(payload);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        okp_test_fixtures::write_executable(path, bytes);
    }

    fn context(home: &Path, appimage: &Path, build: u64) -> InstallContext {
        InstallContext {
            package_kind: "appimage".to_owned(),
            version: format!("0.11.0-beta.0.{build}"),
            appimage: Some(appimage.to_owned()),
            managed_launch: false,
            flatpak: false,
            data_home: Some(home.join(".local/share")),
            system_entry: false,
            skip_startup_offer: false,
        }
    }

    #[test]
    fn the_legacy_hash_is_the_green_icon_beta_1001_shipped() {
        assert_eq!(
            okp_core::sha256sums::sha256_hex(LEGACY_SCALABLE),
            LEGACY_SCALABLE_SHA256
        );
        assert_ne!(
            okp_core::sha256sums::sha256_hex(LAUNCHER_ICONS[0].current),
            LEGACY_SCALABLE_SHA256
        );
    }

    #[test]
    fn shipped_launcher_icons_are_flat_svg_documents_in_the_blue_identity() {
        for icon in &LAUNCHER_ICONS {
            let text = std::str::from_utf8(icon.current).unwrap();
            // QtSvg renders a nested <svg> element as nothing.
            assert_eq!(text.matches("<svg").count(), 1, "{}", icon.relative);
            assert!(text.contains("#2563EB"), "{}", icon.relative);
            assert!(!text.contains("#15a89d"), "{}", icon.relative);
            assert!(!text.contains("<text"), "{}", icon.relative);
            let sha = okp_core::sha256sums::sha256_hex(icon.current);
            assert!(!icon.legacy_sha256.contains(&sha.as_str()));
        }
    }

    #[test]
    fn a_downloaded_appimage_installs_into_the_managed_layout_once() {
        let home = tempfile::tempdir().unwrap();
        let download = home
            .path()
            .join("Downloads/OK-Player-0.11.0-beta.0.1400-x86_64.AppImage");
        fake_appimage(&download, b"build 1400");
        let context = context(home.path(), &download, 1400);
        let plan = context.plan().expect("a download is offered for install");
        assert_eq!(plan.upgrades, None);

        let mut refreshed = Vec::new();
        let outcome = install(&plan, |home| refreshed.push(home.to_owned())).unwrap();
        assert_eq!(refreshed, std::slice::from_ref(&plan.data_home));

        let root = home.path().join(".local/share/ok-player");
        assert_eq!(managed_image(&root), ManagedImage::Build(1400));
        let installed = root.join("builds/1400").join(image_name(1400));
        assert_eq!(fs::read(&installed).unwrap(), fs::read(&download).unwrap());
        let meta = fs::metadata(&installed).unwrap();
        assert_eq!(meta.mode() & 0o777, 0o755);
        assert_eq!(meta.nlink(), 1);
        assert_eq!(
            fs::metadata(&root).unwrap().mode() & 0o777,
            0o700,
            "the updater refuses a group- or world-writable directory"
        );

        // The menu entry runs the launcher, not the download.
        let entry_path = plan.data_home.join("applications").join(LINUX_DESKTOP_ID);
        assert_eq!(
            outcome.desktop_entry,
            DesktopEntryOutcome::Written(entry_path.clone())
        );
        let entry = fs::read_to_string(&entry_path).unwrap();
        let exec = entry
            .lines()
            .find(|line| line.starts_with("Exec="))
            .unwrap();
        assert!(
            exec.contains(&*root.join(MANAGED_LAUNCHER).to_string_lossy()),
            "{exec}"
        );
        assert!(exec.ends_with(" %U"), "{exec}");
        assert!(!entry.contains("Downloads"));
        assert!(
            entry
                .lines()
                .any(|line| line == "Icon=com.befeast.okplayer")
        );
        assert_eq!(
            count_registered_key_media_mimes(&entry),
            LINUX_KEY_MEDIA_MIME_TYPES.len()
        );
        assert_eq!(outcome.icons.written.len(), LAUNCHER_ICONS.len());

        // Deleting the download leaves a working install.
        fs::remove_file(&download).unwrap();
        assert!(fs::metadata(root.join(MANAGED_IMAGE)).unwrap().is_file());

        // The installed copy is not offered again: neither from the launcher...
        let mut installed_launch = context.clone();
        installed_launch.appimage = Some(installed.clone());
        installed_launch.managed_launch = true;
        assert_eq!(installed_launch.plan(), None);
        // ...nor when the image itself is started without the launcher.
        installed_launch.managed_launch = false;
        assert_eq!(installed_launch.plan(), None);
        // A second download of the same build is not offered either.
        fake_appimage(&download, b"build 1400");
        assert_eq!(context.plan(), None);

        // Installing again changes nothing and still leaves one entry.
        let again = install(&plan, |_| {}).unwrap();
        assert_eq!(
            again.desktop_entry,
            DesktopEntryOutcome::Unchanged(entry_path)
        );
        let entries: Vec<_> = fs::read_dir(plan.data_home.join("applications"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries, [std::ffi::OsString::from(LINUX_DESKTOP_ID)]);
    }

    #[test]
    fn a_newer_download_replaces_only_the_link_and_keeps_user_files() {
        let home = tempfile::tempdir().unwrap();
        let old = home.path().join("Downloads/old.AppImage");
        fake_appimage(&old, b"build 1400");
        let plan = context(home.path(), &old, 1400).plan().unwrap();
        install(&plan, |_| {}).unwrap();

        // The user customises the entry and an icon after installing.
        let entry = plan.data_home.join("applications").join(LINUX_DESKTOP_ID);
        let customised = fs::read_to_string(&entry)
            .unwrap()
            .replace("Name=OK Player", "Name=My Player");
        fs::write(&entry, &customised).unwrap();
        let custom_icon = plan
            .data_home
            .join("icons/hicolor")
            .join(LAUNCHER_ICONS[0].relative);
        fs::write(&custom_icon, b"<svg>mine</svg>").unwrap();

        let new = home.path().join("Downloads/new.AppImage");
        fake_appimage(&new, b"build 1401");
        let plan = context(home.path(), &new, 1401).plan().unwrap();
        assert_eq!(plan.upgrades, Some(1400));
        let outcome = install(&plan, |_| {}).unwrap();
        assert_eq!(managed_image(&plan.root), ManagedImage::Build(1401));
        // The old build stays for the updater's rollback.
        assert!(
            plan.root
                .join("builds/1400")
                .join(image_name(1400))
                .is_file()
        );
        // The user's edit to the entry and their own icon are both kept.
        assert_eq!(
            outcome.desktop_entry,
            DesktopEntryOutcome::Unchanged(entry.clone())
        );
        assert_eq!(fs::read_to_string(&entry).unwrap(), customised);
        assert_eq!(fs::read(&custom_icon).unwrap(), b"<svg>mine</svg>");
        assert!(outcome.icons.preserved.contains(&custom_icon));
        // An older download is never offered over a newer install.
        assert_eq!(context(home.path(), &old, 1400).plan(), None);
    }

    #[test]
    fn an_entry_the_app_did_not_generate_is_kept() {
        let home = tempfile::tempdir().unwrap();
        let data = home.path().join(".local/share");
        let entry = data.join("applications").join(LINUX_DESKTOP_ID);
        fs::create_dir_all(entry.parent().unwrap()).unwrap();
        let own = "[Desktop Entry]\nType=Application\nName=Mine\nExec=my-player %U\n";
        fs::write(&entry, own).unwrap();
        let outcome =
            write_installed_desktop_entry(&data, &data.join("ok-player").join(MANAGED_LAUNCHER))
                .unwrap();
        assert_eq!(outcome, DesktopEntryOutcome::KeptExisting(entry.clone()));
        assert_eq!(fs::read_to_string(&entry).unwrap(), own);
    }

    #[test]
    fn startup_migrates_only_stock_legacy_icons() {
        let home = tempfile::tempdir().unwrap();
        let theme = home.path().join("icons/hicolor");
        let scalable = theme.join(LAUNCHER_ICONS[0].relative);
        let custom = theme.join(LAUNCHER_ICONS[3].relative);
        fs::create_dir_all(scalable.parent().unwrap()).unwrap();
        fs::create_dir_all(custom.parent().unwrap()).unwrap();
        fs::write(&scalable, LEGACY_SCALABLE).unwrap();
        fs::write(&custom, b"<svg>custom</svg>").unwrap();

        let report = update_launcher_icons(home.path(), IconMode::MigrateOnly);
        assert_eq!(report.migrated, std::slice::from_ref(&scalable));
        assert_eq!(report.preserved, std::slice::from_ref(&custom));
        assert!(report.written.is_empty(), "migration never adds icons");
        assert_eq!(fs::read(&scalable).unwrap(), LAUNCHER_ICONS[0].current);
        assert_eq!(fs::read(&custom).unwrap(), b"<svg>custom</svg>");
        assert!(!theme.join(LAUNCHER_ICONS[1].relative).exists());

        // A second start finds nothing to do.
        assert!(!update_launcher_icons(home.path(), IconMode::MigrateOnly).changed());

        // A link the user placed is theirs too.
        fs::remove_file(&scalable).unwrap();
        let target = home.path().join("elsewhere.svg");
        fs::write(&target, LEGACY_SCALABLE).unwrap();
        symlink(&target, &scalable).unwrap();
        let report = update_launcher_icons(home.path(), IconMode::MigrateOnly);
        assert_eq!(report.preserved, [scalable, custom]);
        assert_eq!(fs::read(&target).unwrap(), LEGACY_SCALABLE);
    }

    #[test]
    fn the_offer_needs_a_managed_channel_appimage_outside_the_install() {
        let home = tempfile::tempdir().unwrap();
        let download = home.path().join("Downloads/ok.AppImage");
        fake_appimage(&download, b"x");
        let base = context(home.path(), &download, 1400);
        assert!(base.plan().is_some());

        for (label, context) in [
            (
                "deb",
                InstallContext {
                    package_kind: "deb".to_owned(),
                    ..base.clone()
                },
            ),
            (
                "dev version",
                InstallContext {
                    version: "0.1.0-linux-alpha.7".to_owned(),
                    ..base.clone()
                },
            ),
            (
                "flatpak",
                InstallContext {
                    flatpak: true,
                    ..base.clone()
                },
            ),
            (
                "system package entry",
                InstallContext {
                    system_entry: true,
                    ..base.clone()
                },
            ),
            (
                "no $APPIMAGE",
                InstallContext {
                    appimage: None,
                    ..base.clone()
                },
            ),
        ] {
            assert_eq!(context.plan(), None, "{label}");
        }

        // A plain file where the link belongs is someone else's; it is never replaced.
        let root = home.path().join(".local/share/ok-player");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join(MANAGED_IMAGE), b"mine").unwrap();
        assert_eq!(managed_image(&root), ManagedImage::Foreign);
        assert_eq!(base.plan(), None);
    }

    #[test]
    fn automated_runs_skip_the_startup_offer_but_not_the_explicit_install() {
        let home = tempfile::tempdir().unwrap();
        let download = home.path().join("Downloads/ok.AppImage");
        fake_appimage(&download, b"x");
        let base = context(home.path(), &download, 1400);
        assert!(base.startup_plan().is_some());
        assert_eq!(base.startup_plan(), base.plan());

        let skipped = InstallContext {
            skip_startup_offer: true,
            ..base.clone()
        };
        assert_eq!(skipped.startup_plan(), None);
        assert!(skipped.plan().is_some());
    }

    #[test]
    fn a_running_install_blocks_the_swap() {
        let home = tempfile::tempdir().unwrap();
        let download = home.path().join("Downloads/ok.AppImage");
        fake_appimage(&download, b"x");
        let plan = context(home.path(), &download, 1400).plan().unwrap();
        fs::create_dir_all(&plan.root).unwrap();
        let held = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(plan.root.join(LOCK_FILE))
            .unwrap();
        // The launcher holds the lock shared while the installed player runs.
        assert_eq!(
            unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&held), libc::LOCK_SH) },
            0
        );
        let error = install(&plan, |_| {}).unwrap_err();
        assert!(error.contains("close it and try again"), "{error}");
        assert_eq!(managed_image(&plan.root), ManagedImage::Absent);
    }

    #[test]
    fn the_launcher_runs_the_managed_link_under_the_shared_lock() {
        let root = tempfile::tempdir().unwrap();
        let launcher = root.path().join(MANAGED_LAUNCHER);
        okp_test_fixtures::write_executable(&launcher, LAUNCHER_SCRIPT);
        let image = root.path().join(MANAGED_IMAGE);
        okp_test_fixtures::write_executable(
            &image,
            // An install takes the lock exclusively, which must fail while the player runs.
            r#"#!/bin/sh
printf '%s|%s|%s\n' "$OKP_MANAGED_APPIMAGE" "$OKP_SKIP_UPDATE_CHECK" "$*"
flock --nonblock "${0%/*}/.appimage.lock" true || echo locked
for held in /proc/$$/fd/*; do
    case $(readlink "$held") in *.appimage.lock) echo inherited ;; esac
done
"#,
        );
        let output = Command::new(&launcher)
            .args(["/media/a b.mkv", "--x"])
            .env_remove("OKP_MANAGED_APPIMAGE")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "1|1|/media/a b.mkv --x\nlocked\n"
        );
    }

    #[test]
    fn launchers_of_earlier_builds_are_renewed_and_no_others() {
        let home = tempfile::tempdir().unwrap();
        let data = home.path().join(".local/share");
        let root = data.join("ok-player");
        let menu = root.join(MANAGED_LAUNCHER);
        let terminal = home.path().join(".local/bin/ok-player");
        fs::create_dir_all(terminal.parent().unwrap()).unwrap();
        fs::create_dir_all(root.join("builds/1400")).unwrap();
        let earlier = |script: &str| script.replace("--close --shared", "--shared");
        okp_test_fixtures::write_executable(&menu, earlier(LAUNCHER_SCRIPT));
        okp_test_fixtures::write_executable(&terminal, earlier(SCRIPT_LAUNCHER));
        // These are the very texts that were released.
        for (script, released) in [
            (
                LAUNCHER_SCRIPT,
                "a21ca4cd166de1e6d15d6c85a6c8acf6a7b69f318f797221b88734c9d92441f8",
            ),
            (
                SCRIPT_LAUNCHER,
                "f39d3fcb518d49b89306f43326f1ede1f3d672ca2fbc1e8ab42e35f870d7a3f8",
            ),
        ] {
            assert_eq!(
                okp_core::sha256sums::sha256_hex(earlier(script).as_bytes()),
                released
            );
        }
        // Without an installation of its own OK Player writes nothing.
        assert!(renew_launchers(&data, home.path()).is_empty());

        let image = Path::new("builds/1400").join(image_name(1400));
        fs::write(root.join(&image), b"x").unwrap();
        symlink(&image, root.join(MANAGED_IMAGE)).unwrap();
        assert_eq!(
            renew_launchers(&data, home.path()),
            [menu.clone(), terminal.clone()]
        );
        for (path, script) in [(&menu, LAUNCHER_SCRIPT), (&terminal, SCRIPT_LAUNCHER)] {
            assert_eq!(fs::read_to_string(path).unwrap(), script);
            assert_eq!(fs::metadata(path).unwrap().mode() & 0o777, 0o755);
        }
        assert!(renew_launchers(&data, home.path()).is_empty());

        // One that somebody changed is theirs, and so is what a link leads to.
        let own = format!("{}# mine\n", earlier(LAUNCHER_SCRIPT));
        fs::write(&menu, &own).unwrap();
        let elsewhere = home.path().join("elsewhere");
        fs::write(&elsewhere, earlier(SCRIPT_LAUNCHER)).unwrap();
        fs::remove_file(&terminal).unwrap();
        symlink(&elsewhere, &terminal).unwrap();
        assert!(renew_launchers(&data, home.path()).is_empty());
        assert_eq!(fs::read_to_string(&menu).unwrap(), own);
        assert!(fs::symlink_metadata(&terminal).unwrap().is_symlink());
    }
}
