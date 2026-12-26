//! The player's own copies of `yt-dlp` and of the JavaScript runtime it needs
//! for YouTube (#1117).
//!
//! YouTube changes faster than a system package of `yt-dlp` follows, and an old
//! extractor is one way into "Sign in to confirm you're not a bot". yt-dlp also
//! needs an external JavaScript runtime for full YouTube support: without one it
//! falls back to the clients that need none and warns that formats may be
//! missing. Only Deno is enabled by default (yt-dlp's EJS guide), so the player
//! keeps that one.
//!
//! Each tool is the official release binary for this platform, kept in the
//! player's data directory, verified against the release's published SHA-256,
//! staged next to its target and renamed into place, so a failed or tampered
//! download never replaces a working copy. On macOS and Linux `yt-dlp` is the
//! unpacked ("onedir") build, `yt-dlp_macos.zip` / `yt-dlp_linux.zip`: the
//! single-file build unpacks its whole Python runtime to a temporary folder on
//! every run. That measured about 5.9 s before `--version` printed on a Mac,
//! against 0.2 s unpacked; on Linux every run of a YouTube open paid it again
//! (#1250). A single-file copy an earlier version installed keeps working
//! until the unpacked release replaces it. Windows gets the unpacked builds too.
//! There a program that runs cannot be replaced and links need a privilege, so
//! every release of either tool keeps its own folder and a small file names the
//! one in use; the player bundles both tools and falls back to those copies.
//!
//! The player checks for a new release on a schedule ([`CHECK_INTERVAL`]) and
//! after a bot-wall failure ([`BOT_WALL_RECHECK`]). Discovery prefers the
//! managed `yt-dlp` over `PATH` (`url_resolver`); an explicit executable path
//! still wins over both.
//!
//! The macOS and Linux shells both keep the copies (#1230: a Linux AppImage
//! bundles neither tool, so without them a host with no system `yt-dlp` could
//! not open YouTube at all). An open that arrives while the first copies are
//! still being installed waits for them (`okp_session::url_resolve`).
//!
//! The network is behind [`ReleaseSource`], so install, verification and
//! schedule are tested without one.

use std::fs;
use std::io::{self, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::sha256sums::{self, Sha256Sums};

/// How often the player looks for a new release.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

/// After a bot-wall failure the player looks again, but not more often than this.
pub const BOT_WALL_RECHECK: Duration = Duration::from_secs(60 * 60);

/// The largest download the player accepts for one tool.
pub const MAX_DOWNLOAD_BYTES: u64 = 256 * 1024 * 1024;

/// How long the first run of a new release may take on Windows, where a virus
/// scanner looks at every file of it.
const FIRST_RUN_LIMIT: Duration = Duration::from_secs(120);

/// How often a release may be kept from its first run, as by that scanner, before
/// it counts as one that does not run on this machine.
const FIRST_RUN_TRIES: u32 = 3;

/// The most an unpacked directory release may hold.
pub const MAX_UNPACKED_BYTES: u64 = 768 * 1024 * 1024;

/// Under a [`Packaging::ZipDir`] tool's folder: the unpacked releases, and the
/// link (on Windows a file) naming the one in use.
const RELEASES_DIR: &str = "releases";
/// Digits of a release's digest in the name of its folder.
const RELEASE_NAME_LEN: usize = 16;
const CURRENT_LINK: &str = "current";

const STATE_FILE: &str = "state.json";

/// Where a release publishes the SHA-256 of its file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Checksums {
    /// One GNU `sha256sum` manifest for the whole release (`SHA2-256SUMS`).
    Manifest(&'static str),
    /// A `<asset>.sha256sum` file next to the asset.
    PerAsset,
}

/// How the binary ships.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Packaging {
    /// The asset is the executable itself.
    Binary,
    /// The asset is a zip holding the executable as `entry`.
    Zip { entry: &'static str },
    /// The asset is a zip of a whole program directory (a PyInstaller
    /// "onedir" build); `entry` is its executable. It is unpacked to
    /// `releases/<digest>/` and `current` links to the release in use (on
    /// Windows it is a file that names it).
    ZipDir { entry: &'static str },
}

/// One managed tool on this platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolSpec {
    /// The tool's folder under `tools/` and its executable's stem.
    pub name: &'static str,
    /// The release's download base (`…/releases/latest/download`).
    pub base_url: &'static str,
    pub asset: &'static str,
    pub checksums: Checksums,
    pub packaging: Packaging,
}

impl ToolSpec {
    /// `yt-dlp`'s standalone release for this platform.
    #[must_use]
    pub fn yt_dlp() -> Option<Self> {
        Self::yt_dlp_for(std::env::consts::OS, std::env::consts::ARCH)
    }

    /// `yt-dlp`'s standalone release for `os` and `arch` (as
    /// [`std::env::consts`] names them).
    #[must_use]
    pub fn yt_dlp_for(os: &str, arch: &str) -> Option<Self> {
        let (asset, packaging) = match (os, arch) {
            // The unpacked builds: the single-file ones spend seconds
            // unpacking themselves on every run (module docs).
            ("macos", _) => (
                "yt-dlp_macos.zip",
                Packaging::ZipDir {
                    entry: "yt-dlp_macos",
                },
            ),
            ("linux", "x86_64") => (
                "yt-dlp_linux.zip",
                Packaging::ZipDir {
                    entry: "yt-dlp_linux",
                },
            ),
            ("linux", "aarch64") => (
                "yt-dlp_linux_aarch64.zip",
                Packaging::ZipDir {
                    entry: "yt-dlp_linux_aarch64",
                },
            ),
            ("windows", "x86_64") => (
                "yt-dlp_win.zip",
                Packaging::ZipDir {
                    entry: "yt-dlp.exe",
                },
            ),
            ("windows", "aarch64") => (
                "yt-dlp_win_arm64.zip",
                Packaging::ZipDir {
                    entry: "yt-dlp_arm64.exe",
                },
            ),
            _ => return None,
        };
        Some(Self {
            name: "yt-dlp",
            base_url: "https://github.com/yt-dlp/yt-dlp/releases/latest/download",
            asset,
            checksums: Checksums::Manifest("SHA2-256SUMS"),
            packaging,
        })
    }

    /// Deno's release zip for this platform: the JavaScript runtime yt-dlp
    /// enables by default.
    #[must_use]
    pub fn deno() -> Option<Self> {
        Self::deno_for(std::env::consts::OS, std::env::consts::ARCH)
    }

    /// Deno's release zip for `os` and `arch`.
    #[must_use]
    pub fn deno_for(os: &str, arch: &str) -> Option<Self> {
        let asset = match (os, arch) {
            ("macos", "aarch64") => "deno-aarch64-apple-darwin.zip",
            ("macos", "x86_64") => "deno-x86_64-apple-darwin.zip",
            ("linux", "x86_64") => "deno-x86_64-unknown-linux-gnu.zip",
            ("linux", "aarch64") => "deno-aarch64-unknown-linux-gnu.zip",
            ("windows", "x86_64") => "deno-x86_64-pc-windows-msvc.zip",
            ("windows", "aarch64") => "deno-aarch64-pc-windows-msvc.zip",
            _ => return None,
        };
        Some(Self {
            name: "deno",
            base_url: "https://github.com/denoland/deno/releases/latest/download",
            asset,
            checksums: Checksums::PerAsset,
            // A folder for each release on Windows, where a file that runs
            // cannot be replaced.
            packaging: if os == "windows" {
                Packaging::ZipDir { entry: "deno.exe" }
            } else {
                Packaging::Zip { entry: "deno" }
            },
        })
    }

    fn checksum_file(&self) -> String {
        match self.checksums {
            Checksums::Manifest(name) => name.to_owned(),
            Checksums::PerAsset => format!("{}.sha256sum", self.asset),
        }
    }
}

/// Fetches release files. The real one speaks HTTPS; tests pass a fake.
pub trait ReleaseSource {
    /// The bytes of `name` under `base_url`, at most `limit` of them.
    fn fetch(&self, base_url: &str, name: &str, limit: u64) -> io::Result<Vec<u8>>;
}

/// The official GitHub releases, over HTTPS.
#[derive(Debug, Default, Clone, Copy)]
pub struct GithubRelease;

impl ReleaseSource for GithubRelease {
    fn fetch(&self, base_url: &str, name: &str, limit: u64) -> io::Result<Vec<u8>> {
        let agent = ureq::Agent::new_with_config(
            ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(300)))
                .timeout_connect(Some(Duration::from_secs(10)))
                .max_redirects(5)
                .http_status_as_error(true)
                .build(),
        );
        let response = agent
            .get(&format!("{base_url}/{name}"))
            .call()
            .map_err(|error| io::Error::other(error.to_string()))?;
        let mut body = Vec::new();
        response
            .into_body()
            .into_reader()
            .take(limit + 1)
            .read_to_end(&mut body)?;
        if body.len() as u64 > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{name} is larger than {limit} bytes"),
            ));
        }
        Ok(body)
    }
}

/// Release files from a local folder laid out as `<folder>/<file name>`, for
/// offline QA and smokes ([`ManagedToolsSetting::Directory`]). The files go
/// through the same checksum verification as a download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryRelease {
    dir: PathBuf,
}

impl DirectoryRelease {
    #[must_use]
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }
}

impl ReleaseSource for DirectoryRelease {
    fn fetch(&self, _base_url: &str, name: &str, limit: u64) -> io::Result<Vec<u8>> {
        let file = fs::File::open(self.dir.join(name))?;
        let mut body = Vec::new();
        file.take(limit + 1).read_to_end(&mut body)?;
        if body.len() as u64 > limit {
            return Err(invalid(format!("{name} is larger than {limit} bytes")));
        }
        Ok(body)
    }
}

/// Whether a shell keeps the managed copies, and where their releases come
/// from: `OKP_MANAGED_TOOLS=off` turns them off, `OKP_MANAGED_TOOLS_SOURCE`
/// names a local release folder instead of the official releases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManagedToolsSetting {
    Off,
    Github,
    Directory(PathBuf),
}

impl ManagedToolsSetting {
    /// The setting this process was started with.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_values(
            std::env::var_os("OKP_MANAGED_TOOLS").as_deref(),
            std::env::var_os("OKP_MANAGED_TOOLS_SOURCE").as_deref(),
        )
    }

    /// The setting for these values of `OKP_MANAGED_TOOLS` and
    /// `OKP_MANAGED_TOOLS_SOURCE`. A relative or empty source is ignored.
    #[must_use]
    pub fn from_values(switch: Option<&std::ffi::OsStr>, source: Option<&std::ffi::OsStr>) -> Self {
        let off = switch
            .and_then(std::ffi::OsStr::to_str)
            .map(str::trim)
            .is_some_and(|value| {
                ["0", "off", "false", "no"]
                    .iter()
                    .any(|word| value.eq_ignore_ascii_case(word))
            });
        if off {
            return Self::Off;
        }
        match source.map(PathBuf::from) {
            Some(dir) if dir.is_absolute() => Self::Directory(dir),
            _ => Self::Github,
        }
    }

    /// The release source for this setting; `None` when the copies are off.
    #[must_use]
    pub fn release_source(&self) -> Option<std::sync::Arc<dyn ReleaseSource + Send + Sync>> {
        match self {
            Self::Off => None,
            Self::Github => Some(std::sync::Arc::new(GithubRelease)),
            Self::Directory(dir) => Some(std::sync::Arc::new(DirectoryRelease::new(dir.clone()))),
        }
    }
}

/// What the player remembers about its copy.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedState {
    /// SHA-256 of the installed release asset.
    #[serde(default)]
    pub sha256: Option<String>,
    /// When the player last looked for a release (Unix seconds).
    #[serde(default)]
    pub checked_at: Option<u64>,
    /// When the player last started to download a release (Unix seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempted_at: Option<u64>,
    /// SHA-256 of a release asset whose program does not run on this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejected: Option<String>,
    /// The release asset whose program was kept from its first run last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<HeldRelease>,
}

/// A release that was downloaded but could not be tried.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldRelease {
    /// SHA-256 of its asset.
    pub sha256: String,
    pub times: u32,
}

/// What one update check did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateOutcome {
    /// The installed copy is the latest release.
    UpToDate,
    /// A new, verified copy replaced the old one (or the first was installed).
    Installed { sha256: String },
}

/// One managed tool in `<data dir>/tools/<name>`.
#[derive(Debug, Clone)]
pub struct ManagedTool {
    dir: PathBuf,
    spec: ToolSpec,
}

impl ManagedTool {
    /// `spec` under the player's data directory.
    #[must_use]
    pub fn new(data_dir: &Path, spec: ToolSpec) -> Self {
        Self::in_dir(data_dir.join("tools").join(spec.name), spec)
    }

    #[must_use]
    pub fn in_dir(dir: PathBuf, spec: ToolSpec) -> Self {
        Self { dir, spec }
    }

    #[must_use]
    pub fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    /// Where the executable lives once installed.
    #[must_use]
    pub fn executable_path(&self) -> PathBuf {
        if let Packaging::ZipDir { entry } = self.spec.packaging {
            return match self.named_release().filter(|_| self.names_current()) {
                Some(release) => self.dir.join(RELEASES_DIR).join(release).join(entry),
                None => self.dir.join(CURRENT_LINK).join(entry),
            };
        }
        self.single_file_path()
    }

    /// Where a single-file copy lives: [`Self::executable_path`] for every
    /// packaging but [`Packaging::ZipDir`], whose tool kept one there before.
    fn single_file_path(&self) -> PathBuf {
        let windows = self.spec.asset.ends_with(".exe")
            || matches!(self.spec.packaging, Packaging::Zip { entry } | Packaging::ZipDir { entry }
                if entry.ends_with(".exe"));
        let name = if windows {
            format!("{}.exe", self.spec.name)
        } else {
            self.spec.name.to_owned()
        };
        self.dir.join(name)
    }

    /// The installed executable, if there is one the player can run. Until a
    /// [`Packaging::ZipDir`] release is unpacked, the single-file copy an
    /// earlier version installed still runs.
    #[must_use]
    pub fn installed(&self) -> Option<PathBuf> {
        let path = self.executable_path();
        if crate::url_resolver::is_executable_file(&path) {
            return Some(path);
        }
        let legacy = self.single_file_path();
        (matches!(self.spec.packaging, Packaging::ZipDir { .. })
            && crate::url_resolver::is_executable_file(&legacy))
        .then_some(legacy)
    }

    /// True when this release's own executable is in place (not a fallback).
    fn current_installed(&self) -> bool {
        crate::url_resolver::is_executable_file(&self.executable_path())
    }

    #[must_use]
    pub fn state(&self) -> ManagedState {
        fs::read(self.dir.join(STATE_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn save_state(&self, state: &ManagedState) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        let bytes = serde_json::to_vec_pretty(state).map_err(io::Error::other)?;
        let mut file = tempfile::NamedTempFile::new_in(&self.dir)?;
        file.write_all(&bytes)?;
        file.persist(self.dir.join(STATE_FILE))
            .map_err(|error| error.error)?;
        Ok(())
    }

    /// True when a check is due at `now` (Unix seconds): never checked, the
    /// copy is missing, or the last check is `interval` old.
    #[must_use]
    pub fn check_due(&self, now: u64, interval: Duration) -> bool {
        if !self.current_installed() {
            return true;
        }
        self.state()
            .checked_at
            .is_none_or(|checked| now.saturating_sub(checked) >= interval.as_secs())
    }

    /// [`Self::check_due`] for a player that bundles the tool as well: without a
    /// copy of its own it still has one that works, so a download that failed is
    /// not repeated at every start but after [`BOT_WALL_RECHECK`].
    #[must_use]
    pub fn check_due_beside_bundled(&self, now: u64, interval: Duration) -> bool {
        if self.current_installed() {
            return self.check_due(now, interval);
        }
        let state = self.state();
        state
            .attempted_at
            .max(state.checked_at)
            .is_none_or(|tried| now.saturating_sub(tried) >= BOT_WALL_RECHECK.as_secs())
    }

    /// The SHA-256 the release publishes for its asset.
    fn expected_digest(&self, source: &dyn ReleaseSource) -> io::Result<String> {
        let name = self.spec.checksum_file();
        let text = source.fetch(self.spec.base_url, &name, 1024 * 1024)?;
        let text = String::from_utf8(text).map_err(|_| invalid(format!("{name} is not text")))?;
        match self.spec.checksums {
            Checksums::Manifest(_) => Sha256Sums::parse(&text)
                .map_err(|error| invalid(error.to_string()))?
                .expected_hex(self.spec.asset)
                .map(str::to_owned)
                .ok_or_else(|| invalid(format!("{name} lists no {}", self.spec.asset))),
            // A per-asset file holds the one digest (GNU or PowerShell layout).
            Checksums::PerAsset => text
                .split(|character: char| !character.is_ascii_hexdigit())
                .find(|token| token.len() == 64)
                .map(str::to_ascii_lowercase)
                .ok_or_else(|| invalid(format!("{name} holds no SHA-256"))),
        }
    }

    /// Look for the latest release and install it when it differs from the
    /// installed copy. The download must match the published SHA-256 for this
    /// platform's asset, or nothing changes.
    pub fn update(&self, source: &dyn ReleaseSource, now: u64) -> io::Result<UpdateOutcome> {
        let expected = self.expected_digest(source)?;
        let mut state = self.state();
        if self.current_installed() && state.sha256.as_deref() == Some(expected.as_str()) {
            state.checked_at = Some(now);
            self.save_state(&state)?;
            if let Packaging::ZipDir { entry } = self.spec.packaging
                && self.names_current()
            {
                self.discard_other_releases(entry, &[self.named_release()]);
            }
            return Ok(UpdateOutcome::UpToDate);
        }
        if state.rejected.as_deref() == Some(expected.as_str()) {
            state.checked_at = Some(now);
            self.save_state(&state)?;
            return Err(io::Error::other(format!(
                "{} does not run on this machine",
                self.spec.asset
            )));
        }
        state.attempted_at = Some(now);
        self.save_state(&state)?;
        let download = source.fetch(self.spec.base_url, self.spec.asset, MAX_DOWNLOAD_BYTES)?;
        let actual = sha256sums::sha256_hex(&download);
        if actual != expected {
            return Err(invalid(format!(
                "sha256 mismatch for {}: expected {expected}, got {actual}",
                self.spec.asset
            )));
        }
        let binary = match self.spec.packaging {
            Packaging::Binary => download,
            Packaging::Zip { entry } => unzip_entry(&download, entry)?,
            Packaging::ZipDir { entry } => {
                if self.names_current() {
                    self.install_named_release(&download, entry, &expected)?;
                } else {
                    self.install_dir_release(&download, entry, &expected)?;
                }
                state.rejected = None;
                state.held = None;
                state.sha256 = Some(expected.clone());
                state.checked_at = Some(now);
                self.save_state(&state)?;
                return Ok(UpdateOutcome::Installed { sha256: expected });
            }
        };
        fs::create_dir_all(&self.dir)?;
        let mut staged = tempfile::Builder::new()
            .prefix(&format!(".{}-", self.spec.name))
            .tempfile_in(&self.dir)?;
        staged.write_all(&binary)?;
        staged.flush()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(staged.path(), fs::Permissions::from_mode(0o755))?;
        }
        staged
            .persist(self.executable_path())
            .map_err(|error| error.error)?;
        state.sha256 = Some(expected.clone());
        state.checked_at = Some(now);
        self.save_state(&state)?;
        Ok(UpdateOutcome::Installed { sha256: expected })
    }
}

impl ManagedTool {
    /// Unpack a verified directory release beside the current one, then point
    /// `current` at it in one rename. The release before stays on disk (a
    /// resolve may still be running from it); older ones and a single-file
    /// copy are removed.
    #[cfg(not(unix))]
    fn install_dir_release(&self, archive: &[u8], entry: &str, digest: &str) -> io::Result<()> {
        self.install_named_release(archive, entry, digest)
    }

    #[cfg(unix)]
    fn install_dir_release(&self, archive: &[u8], entry: &str, digest: &str) -> io::Result<()> {
        let releases = self.dir.join(RELEASES_DIR);
        fs::create_dir_all(&releases)?;
        let staging = tempfile::Builder::new()
            .prefix(".unpack-")
            .tempdir_in(&releases)?;
        unzip_dir(archive, staging.path())?;
        if !crate::url_resolver::is_executable_file(&staging.path().join(entry)) {
            return Err(invalid(format!("the archive holds no executable {entry}")));
        }
        let name: String = digest.chars().take(RELEASE_NAME_LEN).collect();
        let target = releases.join(&name);
        if target.exists() {
            fs::remove_dir_all(&target)?;
        }
        let unpacked = staging.keep();
        if let Err(error) = fs::rename(&unpacked, &target) {
            let _ = fs::remove_dir_all(&unpacked);
            return Err(error);
        }
        let previous = fs::read_link(self.dir.join(CURRENT_LINK))
            .ok()
            .and_then(|link| link.file_name().map(ToOwned::to_owned));
        let link = tempfile::Builder::new()
            .prefix(".current-")
            .make_in(&self.dir, |path| {
                std::os::unix::fs::symlink(Path::new(RELEASES_DIR).join(&name), path)
            })?;
        link.persist(self.dir.join(CURRENT_LINK))
            .map_err(|error| error.error)?;
        for old in fs::read_dir(&releases)?.filter_map(Result::ok) {
            let file_name = old.file_name();
            if file_name == name.as_str() || previous.as_deref() == Some(file_name.as_os_str()) {
                continue;
            }
            let _ = fs::remove_dir_all(old.path());
        }
        let legacy = self.single_file_path();
        if legacy.is_file() {
            let _ = fs::remove_file(legacy);
        }
        Ok(())
    }

    /// Whether `current` is a file that names the release in use instead of a
    /// link to it: links need a privilege on Windows.
    fn names_current(&self) -> bool {
        cfg!(not(unix))
            || matches!(self.spec.packaging, Packaging::ZipDir { entry } if entry.ends_with(".exe"))
    }

    /// The folder name of the release that the `current` file names.
    fn named_release(&self) -> Option<String> {
        let name = fs::read_to_string(self.dir.join(CURRENT_LINK)).ok()?;
        (name.len() == RELEASE_NAME_LEN && name.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .then_some(name)
    }

    /// [`Self::install_dir_release`] for Windows. A running program cannot be
    /// replaced there, so nothing ever is: the release gets a folder of its own
    /// and only the `current` file changes, in one rename. The program must run
    /// once before that, which also warms it up.
    fn install_named_release(&self, archive: &[u8], entry: &str, digest: &str) -> io::Result<()> {
        let releases = self.dir.join(RELEASES_DIR);
        fs::create_dir_all(&releases)?;
        let staging = tempfile::Builder::new()
            .prefix(".unpack-")
            .tempdir_in(&releases)?;
        unzip_dir(archive, staging.path())?;
        let staged = staging.path().join(entry);
        if !crate::url_resolver::is_executable_file(&staged) {
            return Err(invalid(format!("the archive holds no executable {entry}")));
        }
        let first = first_run(&staged, FIRST_RUN_LIMIT);
        if first != FirstRun::Good {
            let _ = self.save_state(&after_first_run(self.state(), first, digest));
            return Err(io::Error::other(format!("the new {entry} does not run")));
        }
        let name: String = digest.chars().take(RELEASE_NAME_LEN).collect();
        let target = releases.join(&name);
        discard_release(&target, entry);
        // What cannot be discarded runs, and is this same release.
        if !target.join(entry).exists() {
            rename_settled(staging.path(), &target)?;
        }
        let previous = self.named_release();
        let mut current = tempfile::NamedTempFile::new_in(&self.dir)?;
        current.write_all(name.as_bytes())?;
        current
            .persist(self.dir.join(CURRENT_LINK))
            .map_err(|error| error.error)?;
        self.discard_other_releases(entry, &[Some(name), previous]);
        Ok(())
    }

    /// Remove every release that is not among `kept`. One that still runs stays
    /// until a later check.
    fn discard_other_releases(&self, entry: &str, kept: &[Option<String>]) {
        let Ok(releases) = fs::read_dir(self.dir.join(RELEASES_DIR)) else {
            return;
        };
        for old in releases.filter_map(Result::ok) {
            let name = old.file_name();
            if !kept.iter().flatten().any(|keep| name == keep.as_str()) {
                discard_release(&old.path(), entry);
            }
        }
    }
}

/// Remove a release folder, its program first: Windows refuses to delete a
/// program that runs, and the rest of the folder must then stay with it.
fn discard_release(folder: &Path, entry: &str) {
    match fs::remove_file(folder.join(entry)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {}
        _ => {
            let _ = fs::remove_dir_all(folder);
        }
    }
}

/// `fs::rename` for a folder that was just written. On Windows a virus scanner
/// may hold one of its files for a moment, which refuses the rename.
pub(crate) fn rename_settled(from: &Path, to: &Path) -> io::Result<()> {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        match fs::rename(from, to) {
            Err(error)
                if cfg!(windows)
                    && error.kind() == io::ErrorKind::PermissionDenied
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(100));
            }
            result => return result,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FirstRun {
    Good,
    /// The program itself failed, and will again.
    Failed,
    /// It was not allowed to start or to end. That says nothing about the program.
    Held,
}

/// What the state remembers when the first run of the release `digest` was not good.
fn after_first_run(mut state: ManagedState, run: FirstRun, digest: &str) -> ManagedState {
    let times = match state.held.take() {
        Some(held) if held.sha256 == digest => held.times + 1,
        _ => 1,
    };
    if run == FirstRun::Failed || times >= FIRST_RUN_TRIES {
        state.rejected = Some(digest.to_owned());
    } else {
        state.held = Some(HeldRelease {
            sha256: digest.to_owned(),
            times,
        });
        // The older copy stays in use, and the next look is as far away as after any other.
        state.checked_at = state.attempted_at;
    }
    state
}

/// Whether another program, such as a virus scanner, kept a program from starting.
fn is_held(error: &io::Error) -> bool {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    matches!(
        error.kind(),
        io::ErrorKind::PermissionDenied
            | io::ErrorKind::ExecutableFileBusy
            | io::ErrorKind::ResourceBusy
    ) || (cfg!(windows) && error.raw_os_error() == Some(ERROR_SHARING_VIOLATION))
}

/// Run `executable --version`, which must end within `timeout`.
fn first_run(executable: &Path, timeout: Duration) -> FirstRun {
    let mut command = std::process::Command::new(executable);
    command
        .arg("--version")
        .env("DENO_NO_UPDATE_CHECK", "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: the player has no console to show it in.
        command.creation_flags(0x0800_0000);
    }
    match run_within(command, timeout) {
        Ok(Some(status)) if status.success() => FirstRun::Good,
        Ok(None) => FirstRun::Held,
        Err(error) if is_held(&error) => FirstRun::Held,
        Ok(Some(_)) | Err(_) => FirstRun::Failed,
    }
}

/// Unpack every file of `archive` under `into`, keeping each file's
/// executable bit. Entries that would land outside `into`, links and
/// archives larger than [`MAX_UNPACKED_BYTES`] are refused.
fn unzip_dir(archive: &[u8], into: &Path) -> io::Result<()> {
    let mut zip = zip::ZipArchive::new(Cursor::new(archive)).map_err(io::Error::other)?;
    let mut total: u64 = 0;
    for index in 0..zip.len() {
        let mut file = zip.by_index(index).map_err(io::Error::other)?;
        let relative = file
            .enclosed_name()
            .ok_or_else(|| invalid(format!("unsafe path in the archive: {}", file.name())))?;
        let path = into.join(relative);
        if file.is_dir() {
            fs::create_dir_all(&path)?;
            continue;
        }
        if file.is_symlink() {
            return Err(invalid(format!("link in the archive: {}", file.name())));
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out = fs::File::create(&path)?;
        let budget = MAX_UNPACKED_BYTES.saturating_sub(total);
        let written = io::copy(&mut file.by_ref().take(budget + 1), &mut out)?;
        total += written;
        if total > MAX_UNPACKED_BYTES {
            return Err(invalid(format!(
                "the archive unpacks to more than {MAX_UNPACKED_BYTES} bytes"
            )));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let executable = file.unix_mode().is_some_and(|mode| mode & 0o111 != 0);
            fs::set_permissions(
                &path,
                fs::Permissions::from_mode(if executable { 0o755 } else { 0o644 }),
            )?;
        }
    }
    Ok(())
}

/// Run `executable --version` once, at most `timeout`, and ignore its output.
/// The first run of a freshly unpacked release is slow on macOS (measured
/// 7.5 s against 1.8 s for the next runs) while the system checks its files;
/// a warm-up after install keeps that wait off the first open.
///
/// Returns the error when the process could not be started at all. A file
/// that is still busy right after its install is waited for within `timeout`
/// (see [`crate::process_spawn::spawn_waiting`]).
pub fn warm_up(executable: &Path, timeout: Duration) -> io::Result<()> {
    let mut command = std::process::Command::new(executable);
    command
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    run_warm_up(command, timeout)
}

/// Warm Deno offline (`--cached-only --no-npm` when an allowed public `deno_dir`
/// is supplied, or `--version` when persistent caching is off) so binary
/// launch, V8 snapshot loading, and analysis cache creation move off the first
/// YouTube open without network calls. Errors as [`warm_up`].
pub fn warm_up_deno(
    executable: &Path,
    deno_dir: Option<&Path>,
    timeout: Duration,
) -> io::Result<()> {
    let mut command = std::process::Command::new(executable);
    command
        .env("DENO_NO_UPDATE_CHECK", "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    match deno_dir.filter(|dir| !dir.as_os_str().is_empty()) {
        Some(dir) => {
            let _ = fs::create_dir_all(dir);
            command
                .args([
                    "run",
                    "--ext=js",
                    "--no-code-cache",
                    "--no-prompt",
                    "--no-remote",
                    "--no-lock",
                    "--node-modules-dir=none",
                    "--no-config",
                    "--no-npm",
                    "--cached-only",
                    "-",
                ])
                .env("DENO_DIR", dir);
        }
        None => {
            command.arg("--version");
        }
    }
    run_warm_up(command, timeout)
}

/// Start `command` and wait for it, both within `timeout`. Only a start that
/// fails is an error: a run that fails or is killed at the deadline has
/// still done the warming.
fn run_warm_up(command: std::process::Command, timeout: Duration) -> io::Result<()> {
    run_within(command, timeout).map(|_| ())
}

/// Run `command` and return how it ended, or `None` when it was killed at the
/// deadline.
fn run_within(
    mut command: std::process::Command,
    timeout: Duration,
) -> io::Result<Option<std::process::ExitStatus>> {
    let deadline = std::time::Instant::now() + timeout;
    // Right after an install another thread's fork can still hold the new
    // file open for writing; waiting through that keeps the warm-up from
    // being skipped on a loaded machine (#1152).
    let mut child = crate::process_spawn::spawn_waiting(&mut command, timeout)?;
    loop {
        match child.try_wait() {
            Ok(status @ Some(_)) => return Ok(status),
            Err(_) => return Ok(None),
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Ok(None);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// The bytes of the top-level `entry` of a zip archive, bounded.
fn unzip_entry(archive: &[u8], entry: &str) -> io::Result<Vec<u8>> {
    let mut zip = zip::ZipArchive::new(Cursor::new(archive)).map_err(io::Error::other)?;
    let mut file = zip
        .by_name(entry)
        .map_err(|_| invalid(format!("the archive holds no {entry}")))?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take(MAX_DOWNLOAD_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_DOWNLOAD_BYTES {
        return Err(invalid(format!(
            "{entry} is larger than {MAX_DOWNLOAD_BYTES} bytes"
        )));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    struct FakeRelease {
        files: HashMap<String, Vec<u8>>,
        fetched: RefCell<Vec<String>>,
    }

    impl FakeRelease {
        fn new(files: &[(&str, Vec<u8>)]) -> Self {
            Self {
                files: files
                    .iter()
                    .map(|(name, bytes)| ((*name).to_owned(), bytes.clone()))
                    .collect(),
                fetched: RefCell::new(Vec::new()),
            }
        }

        fn yt_dlp(binary: &[u8], listed_digest: &str) -> Self {
            Self::new(&[
                (
                    "SHA2-256SUMS",
                    format!(
                        "{listed_digest}  yt-dlp_macos\n{}  yt-dlp.exe\n",
                        sha256sums::sha256_hex(b"windows")
                    )
                    .into_bytes(),
                ),
                ("yt-dlp_macos", binary.to_vec()),
            ])
        }
    }

    impl ReleaseSource for FakeRelease {
        fn fetch(&self, _base_url: &str, name: &str, _limit: u64) -> io::Result<Vec<u8>> {
            self.fetched.borrow_mut().push(name.to_owned());
            self.files
                .get(name)
                .cloned()
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, name.to_owned()))
        }
    }

    const YT_DLP: ToolSpec = ToolSpec {
        name: "yt-dlp",
        base_url: "https://releases.invalid/yt-dlp",
        asset: "yt-dlp_macos",
        checksums: Checksums::Manifest("SHA2-256SUMS"),
        packaging: Packaging::Binary,
    };

    const DENO: ToolSpec = ToolSpec {
        name: "deno",
        base_url: "https://releases.invalid/deno",
        asset: "deno-aarch64-apple-darwin.zip",
        checksums: Checksums::PerAsset,
        packaging: Packaging::Zip { entry: "deno" },
    };

    fn managed(root: &Path) -> ManagedTool {
        ManagedTool::new(root, YT_DLP)
    }

    fn zip_with(entry: &str, bytes: &[u8]) -> Vec<u8> {
        let mut buffer = Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut buffer);
            writer
                .start_file(entry, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(bytes).unwrap();
            writer.finish().unwrap();
        }
        buffer.into_inner()
    }

    #[test]
    fn a_verified_release_is_installed_executable_and_then_up_to_date() {
        let root = tempfile::tempdir().expect("tempdir");
        let copy = managed(root.path());
        let binary = b"#!/bin/sh\necho 2026.12.01\n";
        let release = FakeRelease::yt_dlp(binary, &sha256sums::sha256_hex(binary));
        assert!(copy.check_due(1_000, CHECK_INTERVAL));

        let outcome = copy.update(&release, 1_000).expect("install");
        assert_eq!(
            outcome,
            UpdateOutcome::Installed {
                sha256: sha256sums::sha256_hex(binary)
            }
        );
        assert_eq!(copy.installed(), Some(copy.executable_path()));
        assert_eq!(
            copy.executable_path(),
            root.path().join("tools/yt-dlp/yt-dlp")
        );
        assert_eq!(fs::read(copy.executable_path()).unwrap(), binary);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(copy.executable_path())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o755);
        }

        // The same release again downloads only the checksums.
        release.fetched.borrow_mut().clear();
        assert_eq!(
            copy.update(&release, 2_000).unwrap(),
            UpdateOutcome::UpToDate
        );
        assert_eq!(*release.fetched.borrow(), ["SHA2-256SUMS"]);
        assert_eq!(copy.state().checked_at, Some(2_000));
    }

    #[test]
    fn a_binary_that_does_not_match_its_checksum_is_never_installed() {
        let root = tempfile::tempdir().expect("tempdir");
        let copy = managed(root.path());
        let good = b"good build";
        copy.update(&FakeRelease::yt_dlp(good, &sha256sums::sha256_hex(good)), 1)
            .expect("first install");

        let tampered = FakeRelease::yt_dlp(b"tampered", &sha256sums::sha256_hex(b"other"));
        let error = copy.update(&tampered, 2).expect_err("mismatch fails");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            fs::read(copy.executable_path()).unwrap(),
            good,
            "old copy kept"
        );
        let leftovers: Vec<_> = fs::read_dir(root.path().join("tools/yt-dlp"))
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(".yt-dlp-"))
            .collect();
        assert!(leftovers.is_empty(), "no staged file is left behind");
    }

    #[test]
    fn a_release_without_this_platforms_binary_installs_nothing() {
        let root = tempfile::tempdir().expect("tempdir");
        let copy = ManagedTool::new(
            root.path(),
            ToolSpec {
                asset: "yt-dlp_linux",
                ..YT_DLP
            },
        );
        let release = FakeRelease::yt_dlp(b"x", &sha256sums::sha256_hex(b"x"));
        assert!(copy.update(&release, 1).is_err());
        assert!(copy.installed().is_none());
    }

    #[test]
    fn deno_is_unpacked_from_its_verified_zip() {
        let root = tempfile::tempdir().expect("tempdir");
        let copy = ManagedTool::new(root.path(), DENO);
        let archive = zip_with("deno", b"deno binary");
        let digest = sha256sums::sha256_hex(&archive);
        let release = FakeRelease::new(&[
            (
                "deno-aarch64-apple-darwin.zip.sha256sum",
                format!("{digest}  deno-aarch64-apple-darwin.zip\n").into_bytes(),
            ),
            ("deno-aarch64-apple-darwin.zip", archive.clone()),
        ]);
        assert!(matches!(
            copy.update(&release, 5).expect("install"),
            UpdateOutcome::Installed { .. }
        ));
        assert_eq!(copy.installed(), Some(root.path().join("tools/deno/deno")));
        assert_eq!(fs::read(copy.executable_path()).unwrap(), b"deno binary");

        // A zip whose digest does not match is refused; one without the entry too.
        let other = tempfile::tempdir().expect("tempdir");
        let refused = ManagedTool::new(other.path(), DENO);
        let tampered = FakeRelease::new(&[
            (
                "deno-aarch64-apple-darwin.zip.sha256sum",
                format!("{}  x\n", sha256sums::sha256_hex(b"else")).into_bytes(),
            ),
            ("deno-aarch64-apple-darwin.zip", archive),
        ]);
        assert!(refused.update(&tampered, 5).is_err());
        let empty = zip_with("README", b"no runtime here");
        let missing = FakeRelease::new(&[
            (
                "deno-aarch64-apple-darwin.zip.sha256sum",
                sha256sums::sha256_hex(&empty).into_bytes(),
            ),
            ("deno-aarch64-apple-darwin.zip", empty),
        ]);
        assert!(refused.update(&missing, 5).is_err());
        assert!(refused.installed().is_none());
    }

    // Its executable is a shell script, so only Unix can run the tests of it.
    #[cfg(unix)]
    const ONEDIR: ToolSpec = ToolSpec {
        name: "yt-dlp",
        base_url: "https://releases.invalid/yt-dlp",
        asset: "yt-dlp_macos.zip",
        checksums: Checksums::Manifest("SHA2-256SUMS"),
        packaging: Packaging::ZipDir {
            entry: "yt-dlp_macos",
        },
    };

    /// A onedir release: an executable that only works beside its
    /// `_internal/` folder, as PyInstaller lays it out.
    #[cfg(unix)]
    fn onedir_zip(version: &str) -> Vec<u8> {
        let mut buffer = Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut buffer);
            let executable = zip::write::SimpleFileOptions::default().unix_permissions(0o755);
            let plain = zip::write::SimpleFileOptions::default().unix_permissions(0o644);
            writer.add_directory("_internal/", plain).unwrap();
            writer.start_file("_internal/version.txt", plain).unwrap();
            writer.write_all(version.as_bytes()).unwrap();
            writer.start_file("yt-dlp_macos", executable).unwrap();
            writer
                .write_all(b"#!/bin/sh\ncat \"$(dirname \"$0\")/_internal/version.txt\"\n")
                .unwrap();
            writer.finish().unwrap();
        }
        buffer.into_inner()
    }

    #[cfg(unix)]
    fn onedir_release(archive: &[u8]) -> FakeRelease {
        FakeRelease::new(&[
            (
                "SHA2-256SUMS",
                format!("{}  yt-dlp_macos.zip\n", sha256sums::sha256_hex(archive)).into_bytes(),
            ),
            ("yt-dlp_macos.zip", archive.to_vec()),
        ])
    }

    #[test]
    fn every_platform_gets_the_unpacked_yt_dlp_build() {
        let mac = ToolSpec::yt_dlp_for("macos", "aarch64").expect("macOS release");
        assert_eq!(mac.asset, "yt-dlp_macos.zip");
        assert_eq!(
            mac.packaging,
            Packaging::ZipDir {
                entry: "yt-dlp_macos"
            }
        );
        assert_eq!(ToolSpec::yt_dlp_for("macos", "x86_64"), Some(mac));
        let linux = ToolSpec::yt_dlp_for("linux", "x86_64").expect("Linux release");
        assert_eq!(
            (linux.asset, linux.packaging),
            (
                "yt-dlp_linux.zip",
                Packaging::ZipDir {
                    entry: "yt-dlp_linux"
                }
            )
        );
        let arm = ToolSpec::yt_dlp_for("linux", "aarch64").expect("Linux arm release");
        assert_eq!(
            (arm.asset, arm.packaging),
            (
                "yt-dlp_linux_aarch64.zip",
                Packaging::ZipDir {
                    entry: "yt-dlp_linux_aarch64"
                }
            )
        );
        let windows = ToolSpec::yt_dlp_for("windows", "x86_64").expect("Windows release");
        assert_eq!(
            (windows.asset, windows.packaging),
            (
                "yt-dlp_win.zip",
                Packaging::ZipDir {
                    entry: "yt-dlp.exe"
                }
            )
        );
        assert_eq!(windows.checksum_file(), "SHA2-256SUMS");
        let arm = ToolSpec::yt_dlp_for("windows", "aarch64").expect("Windows arm release");
        assert_eq!(
            (arm.asset, arm.packaging),
            (
                "yt-dlp_win_arm64.zip",
                Packaging::ZipDir {
                    entry: "yt-dlp_arm64.exe"
                }
            )
        );
        assert_eq!(ToolSpec::yt_dlp_for("freebsd", "x86_64"), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_release_is_unpacked_whole_and_replaces_the_single_file_copy() {
        let root = tempfile::tempdir().expect("tempdir");
        // An earlier version left the single-file copy.
        let single = ManagedTool::new(root.path(), YT_DLP);
        let binary = b"#!/bin/sh\necho single\n";
        single
            .update(
                &FakeRelease::yt_dlp(binary, &sha256sums::sha256_hex(binary)),
                1,
            )
            .expect("single-file install");

        let copy = ManagedTool::new(root.path(), ONEDIR);
        let legacy = root.path().join("tools/yt-dlp/yt-dlp");
        assert_eq!(
            copy.installed(),
            Some(legacy.clone()),
            "the old copy runs meanwhile"
        );
        assert!(copy.check_due(2, CHECK_INTERVAL), "and is replaced at once");

        let first = onedir_zip("2026.12.06");
        assert!(matches!(
            copy.update(&onedir_release(&first), 2).expect("install"),
            UpdateOutcome::Installed { .. }
        ));
        let executable = root.path().join("tools/yt-dlp/current/yt-dlp_macos");
        assert_eq!(copy.installed(), Some(executable.clone()));
        let output = std::process::Command::new(&executable).output().unwrap();
        assert_eq!(
            output.stdout, b"2026.12.06",
            "runs beside its _internal folder"
        );
        assert!(!legacy.exists(), "the single-file copy is gone");
        assert!(!copy.check_due(3, CHECK_INTERVAL));
        assert_eq!(
            copy.update(&onedir_release(&first), 3).unwrap(),
            UpdateOutcome::UpToDate
        );

        // Two more releases: current follows, the one before stays, older go.
        let second = onedir_zip("2026.12.20");
        copy.update(&onedir_release(&second), 4).expect("second");
        let third = onedir_zip("2027.01.03");
        copy.update(&onedir_release(&third), 5).expect("third");
        let output = std::process::Command::new(&executable).output().unwrap();
        assert_eq!(output.stdout, b"2027.01.03");
        let mut kept: Vec<String> = fs::read_dir(root.path().join("tools/yt-dlp/releases"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        kept.sort();
        let mut expected: Vec<String> = [&second, &third]
            .iter()
            .map(|archive| sha256sums::sha256_hex(archive).chars().take(16).collect())
            .collect();
        expected.sort();
        assert_eq!(kept, expected);
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_release_that_escapes_its_folder_is_refused() {
        let root = tempfile::tempdir().expect("tempdir");
        let copy = ManagedTool::new(root.path(), ONEDIR);
        let mut buffer = Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut buffer);
            let options = zip::write::SimpleFileOptions::default().unix_permissions(0o755);
            writer.start_file("yt-dlp_macos", options).unwrap();
            writer.write_all(b"#!/bin/sh\n").unwrap();
            writer.start_file("../escaped", options).unwrap();
            writer.write_all(b"x").unwrap();
            writer.finish().unwrap();
        }
        let archive = buffer.into_inner();
        assert!(copy.update(&onedir_release(&archive), 1).is_err());
        assert!(copy.installed().is_none());
        assert!(!root.path().join("tools/yt-dlp/escaped").exists());
        assert!(!root.path().join("tools/yt-dlp/releases/escaped").exists());

        let without_entry = zip_with("README", b"no program here");
        assert!(copy.update(&onedir_release(&without_entry), 2).is_err());
        assert!(copy.installed().is_none());
        let leftovers: Vec<_> = fs::read_dir(root.path().join("tools/yt-dlp/releases"))
            .unwrap()
            .collect();
        assert!(leftovers.is_empty(), "no staged folder is left behind");
    }

    #[test]
    fn deno_for_windows_keeps_a_folder_for_each_release() {
        let windows = ToolSpec::deno_for("windows", "x86_64").expect("Windows release");
        assert_eq!(
            (windows.asset, windows.packaging),
            (
                "deno-x86_64-pc-windows-msvc.zip",
                Packaging::ZipDir { entry: "deno.exe" }
            )
        );
        let linux = ToolSpec::deno_for("linux", "x86_64").expect("Linux release");
        assert_eq!(linux.packaging, Packaging::Zip { entry: "deno" });
        assert_eq!(ToolSpec::deno_for("freebsd", "x86_64"), None);
    }

    const WINDOWS: ToolSpec = ToolSpec {
        name: "yt-dlp",
        base_url: "https://releases.invalid/yt-dlp",
        asset: "yt-dlp_win.zip",
        checksums: Checksums::Manifest("SHA2-256SUMS"),
        packaging: Packaging::ZipDir {
            entry: "yt-dlp.exe",
        },
    };

    /// A program for the host. `--version` ends with success when it is `good`;
    /// the good one goes on running with [`hold`]'s arguments.
    fn program(good: bool) -> Vec<u8> {
        if cfg!(windows) {
            let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
            // cmd.exe ignores the argument and ends with its input; find.exe refuses it.
            return fs::read(system.join(if good { "cmd.exe" } else { "find.exe" })).unwrap();
        }
        let exit = if good { 0 } else { 3 };
        format!("#!/bin/sh\n[ \"$1\" = /k ] && read -r line\nexit {exit}\n").into_bytes()
    }

    /// `executable`, running until it is killed: it waits for input.
    fn hold(executable: &Path) -> std::process::Child {
        std::process::Command::new(executable)
            .arg("/k")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap()
    }

    fn windows_zip(program: &[u8], version: &str) -> Vec<u8> {
        let mut buffer = Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut buffer);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored)
                .unix_permissions(0o755);
            writer.start_file("_internal/version.txt", options).unwrap();
            writer.write_all(version.as_bytes()).unwrap();
            writer.start_file("yt-dlp.exe", options).unwrap();
            writer.write_all(program).unwrap();
            writer.finish().unwrap();
        }
        buffer.into_inner()
    }

    fn windows_release(archive: &[u8]) -> FakeRelease {
        FakeRelease::new(&[
            (
                "SHA2-256SUMS",
                format!("{}  yt-dlp_win.zip\n", sha256sums::sha256_hex(archive)).into_bytes(),
            ),
            ("yt-dlp_win.zip", archive.to_vec()),
        ])
    }

    fn version_beside(executable: &Path) -> String {
        let folder = executable.parent().unwrap();
        fs::read_to_string(folder.join("_internal/version.txt")).unwrap()
    }

    fn releases_in(root: &Path) -> usize {
        fs::read_dir(root.join("tools/yt-dlp/releases")).map_or(0, Iterator::count)
    }

    #[test]
    fn a_windows_release_is_unpacked_whole_and_named_by_a_file() {
        let root = tempfile::tempdir().expect("tempdir");
        let copy = ManagedTool::new(root.path(), WINDOWS);
        assert_eq!(copy.installed(), None);
        let first = windows_zip(&program(true), "first");
        copy.update(&windows_release(&first), 1).expect("install");

        let executable = copy.installed().expect("a copy");
        assert_eq!(version_beside(&executable), "first");
        let current = root.path().join("tools/yt-dlp/current");
        assert!(fs::symlink_metadata(&current).unwrap().is_file());
        let release = windows_release(&first);
        assert_eq!(copy.update(&release, 2).unwrap(), UpdateOutcome::UpToDate);
        assert_eq!(*release.fetched.borrow(), ["SHA2-256SUMS"]);

        // Only a name the player gives a release is followed.
        let elsewhere = root.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        fs::copy(&executable, elsewhere.join("yt-dlp.exe")).unwrap();
        for other in ["../../../elsewhere", "", "0123456789abcdeg"] {
            fs::write(&current, other).unwrap();
            assert_eq!(copy.installed(), None, "{other}");
        }
    }

    /// The case that matters on Windows, which neither replaces nor deletes a
    /// program that runs. It holds everywhere, so it is tested everywhere.
    #[test]
    fn updates_leave_a_copy_that_still_runs_alone() {
        let root = tempfile::tempdir().expect("tempdir");
        let copy = ManagedTool::new(root.path(), WINDOWS);
        let first = windows_zip(&program(true), "first");
        copy.update(&windows_release(&first), 1).expect("install");
        let old = copy.installed().expect("a copy");
        let mut running = hold(&old);

        let second = windows_zip(&program(true), "second");
        assert!(matches!(
            copy.update(&windows_release(&second), 2).expect("second"),
            UpdateOutcome::Installed { .. }
        ));
        assert_eq!(version_beside(&copy.installed().unwrap()), "second");
        assert_eq!(version_beside(&old), "first", "it runs beside its files");
        let third = windows_zip(&program(true), "third");
        copy.update(&windows_release(&third), 3).expect("third");
        assert_eq!(version_beside(&copy.installed().unwrap()), "third");
        assert_eq!(running.try_wait().unwrap(), None, "still running");
        if cfg!(windows) {
            assert_eq!(version_beside(&old), "first", "nothing of it is deleted");
        }

        running.kill().unwrap();
        running.wait().unwrap();
        // The next check clears what is not in use any more.
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while releases_in(root.path()) > 1 {
            assert!(std::time::Instant::now() < deadline, "old releases stay");
            copy.update(&windows_release(&third), 4).unwrap();
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(version_beside(&copy.installed().unwrap()), "third");
    }

    #[test]
    fn a_windows_release_that_is_wrong_or_does_not_run_changes_nothing() {
        let root = tempfile::tempdir().expect("tempdir");
        let copy = ManagedTool::new(root.path(), WINDOWS);
        let good = windows_zip(&program(true), "good");
        copy.update(&windows_release(&good), 1).expect("install");

        let mut tampered = windows_release(&good);
        tampered.files.insert(
            "SHA2-256SUMS".into(),
            format!("{}  yt-dlp_win.zip\n", sha256sums::sha256_hex(b"other")).into_bytes(),
        );
        let error = copy.update(&tampered, 2).expect_err("mismatch fails");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(version_beside(&copy.installed().unwrap()), "good");

        for program in [program(false), b"not a program".to_vec()] {
            let broken = windows_release(&windows_zip(&program, "broken"));
            assert!(copy.update(&broken, 3).is_err());
            assert_eq!(version_beside(&copy.installed().unwrap()), "good");
            assert_eq!(releases_in(root.path()), 1, "nothing is left behind");
            // The same release is not downloaded again only to fail again.
            broken.fetched.borrow_mut().clear();
            assert!(copy.update(&broken, 4).is_err());
            assert_eq!(*broken.fetched.borrow(), ["SHA2-256SUMS"]);
        }
        let next = windows_zip(&program(true), "next");
        copy.update(&windows_release(&next), 5)
            .expect("the next one");
        assert_eq!(version_beside(&copy.installed().unwrap()), "next");
    }

    #[test]
    fn a_release_that_was_only_held_up_is_tried_again_a_few_times() {
        let seen = ManagedState {
            attempted_at: Some(50),
            ..ManagedState::default()
        };
        let mut state = seen.clone();
        for times in 1..FIRST_RUN_TRIES {
            state = after_first_run(state, FirstRun::Held, "one");
            let held = state.held.as_ref().expect("counted");
            assert_eq!((held.sha256.as_str(), held.times), ("one", times));
            assert_eq!((&state.rejected, state.checked_at), (&None, Some(50)));
        }
        // Another release starts from the beginning.
        let other = after_first_run(state.clone(), FirstRun::Held, "two");
        assert_eq!(other.held.map(|held| held.times), Some(1));
        assert_eq!(other.rejected, None);

        state = after_first_run(state, FirstRun::Held, "one");
        assert_eq!((state.rejected.as_deref(), state.held), (Some("one"), None));
        let failed = after_first_run(seen, FirstRun::Failed, "one");
        assert_eq!(failed.rejected.as_deref(), Some("one"));
    }

    #[cfg(unix)]
    #[test]
    fn a_first_run_tells_a_broken_program_from_one_that_was_held_up() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().expect("tempdir");
        let program = root.path().join("program");
        let run = |text: &str, mode: u32, limit: Duration| {
            fs::write(&program, text).unwrap();
            fs::set_permissions(&program, fs::Permissions::from_mode(mode)).unwrap();
            first_run(&program, limit)
        };
        let long = Duration::from_secs(40);
        assert_eq!(run("#!/bin/sh\nexit 0\n", 0o755, long), FirstRun::Good);
        assert_eq!(run("#!/bin/sh\nexit 3\n", 0o755, long), FirstRun::Failed);
        assert_eq!(run("#!/bin/sh\nexit 0\n", 0o644, long), FirstRun::Held);
        let short = Duration::from_millis(100);
        assert_eq!(
            run("#!/bin/sh\nexec sleep 600\n", 0o755, short),
            FirstRun::Held
        );
    }

    #[test]
    fn beside_a_bundled_copy_a_failed_download_waits_before_the_next() {
        let root = tempfile::tempdir().expect("tempdir");
        let copy = ManagedTool::new(root.path(), WINDOWS);
        assert!(copy.check_due_beside_bundled(10_000, CHECK_INTERVAL));

        // Without a network nothing was downloaded, so the next start asks again.
        assert!(copy.update(&FakeRelease::new(&[]), 10_000).is_err());
        assert!(copy.check_due_beside_bundled(10_001, CHECK_INTERVAL));

        let mut release = windows_release(&windows_zip(&program(true), "first"));
        let archive = release
            .files
            .insert("yt-dlp_win.zip".into(), b"cut".to_vec());
        assert!(copy.update(&release, 10_000).is_err());
        assert!(!copy.check_due_beside_bundled(13_599, CHECK_INTERVAL));
        assert!(copy.check_due_beside_bundled(13_600, CHECK_INTERVAL));
        assert!(
            copy.check_due(10_001, CHECK_INTERVAL),
            "nothing to fall back to"
        );

        release
            .files
            .insert("yt-dlp_win.zip".into(), archive.unwrap());
        copy.update(&release, 20_000).expect("install");
        assert!(!copy.check_due_beside_bundled(20_000 + 86_399, CHECK_INTERVAL));
        assert!(copy.check_due_beside_bundled(20_000 + 86_400, CHECK_INTERVAL));
    }

    #[test]
    fn checks_are_due_on_schedule_and_when_the_copy_is_missing() {
        let root = tempfile::tempdir().expect("tempdir");
        let copy = managed(root.path());
        let binary = b"bin";
        copy.update(
            &FakeRelease::yt_dlp(binary, &sha256sums::sha256_hex(binary)),
            10_000,
        )
        .unwrap();
        assert!(!copy.check_due(10_000 + 3_599, BOT_WALL_RECHECK));
        assert!(copy.check_due(10_000 + 3_600, BOT_WALL_RECHECK));
        assert!(!copy.check_due(10_000 + 3_600, CHECK_INTERVAL));
        assert!(copy.check_due(10_000 + 86_400, CHECK_INTERVAL));
        fs::remove_file(copy.executable_path()).unwrap();
        assert!(copy.check_due(10_001, CHECK_INTERVAL));
    }

    #[test]
    fn a_local_release_folder_installs_through_the_same_verification() {
        let release = tempfile::tempdir().expect("tempdir");
        let binary = b"#!/bin/sh\necho local\n";
        fs::write(
            release.path().join("SHA2-256SUMS"),
            format!("{}  yt-dlp_macos\n", sha256sums::sha256_hex(binary)),
        )
        .unwrap();
        fs::write(release.path().join("yt-dlp_macos"), binary).unwrap();
        let source = DirectoryRelease::new(release.path().to_path_buf());
        let root = tempfile::tempdir().expect("tempdir");
        let copy = managed(root.path());
        assert!(matches!(
            copy.update(&source, 1).expect("install"),
            UpdateOutcome::Installed { .. }
        ));
        assert_eq!(fs::read(copy.executable_path()).unwrap(), binary);

        // A file that does not match the folder's checksums is refused.
        fs::write(release.path().join("yt-dlp_macos"), b"tampered").unwrap();
        let other = tempfile::tempdir().expect("tempdir");
        assert!(managed(other.path()).update(&source, 1).is_err());
        assert!(managed(other.path()).installed().is_none());
        // And one over the size limit is never read whole.
        assert!(source.fetch("", "yt-dlp_macos", 4).is_err());
        assert!(source.fetch("", "missing", 1024).is_err());
    }

    #[test]
    fn the_managed_tools_setting_follows_its_two_variables() {
        use std::ffi::OsStr;
        let setting = |switch: Option<&str>, source: Option<&str>| {
            ManagedToolsSetting::from_values(switch.map(OsStr::new), source.map(OsStr::new))
        };
        let folder = if cfg!(windows) {
            r"C:\release"
        } else {
            "/srv/release"
        };
        assert_eq!(setting(None, None), ManagedToolsSetting::Github);
        assert_eq!(setting(Some("on"), None), ManagedToolsSetting::Github);
        for off in ["off", "0", "OFF", " false ", "no"] {
            assert_eq!(setting(Some(off), Some(folder)), ManagedToolsSetting::Off);
        }
        assert_eq!(
            setting(None, Some(folder)),
            ManagedToolsSetting::Directory(PathBuf::from(folder))
        );
        assert_eq!(setting(None, Some("relative")), ManagedToolsSetting::Github);
        assert_eq!(setting(None, Some("")), ManagedToolsSetting::Github);
        assert!(ManagedToolsSetting::Off.release_source().is_none());
        assert!(ManagedToolsSetting::Github.release_source().is_some());
    }

    #[test]
    fn this_platform_has_both_tools_where_releases_exist() {
        if cfg!(any(
            target_os = "macos",
            all(
                target_os = "linux",
                any(target_arch = "x86_64", target_arch = "aarch64")
            )
        )) {
            let yt_dlp = ToolSpec::yt_dlp().expect("yt-dlp release");
            let deno = ToolSpec::deno().expect("deno release");
            assert_eq!(yt_dlp.checksum_file(), "SHA2-256SUMS");
            assert_eq!(deno.checksum_file(), format!("{}.sha256sum", deno.asset));
        }
    }

    #[cfg(unix)]
    #[test]
    fn warm_up_deno_populates_allowed_cache_dir_offline_or_runs_version_when_disabled() {
        let root = tempfile::tempdir().expect("tempdir");
        let exe = root.path().join("deno");
        let log = root.path().join("deno.log");
        let script = format!(
            "#!/bin/sh\nprintf 'args=%s|dir=%s|noupdate=%s\\n' \"$*\" \"${{DENO_DIR:-}}\" \"${{DENO_NO_UPDATE_CHECK:-}}\" >> '{}'\n",
            log.display()
        );
        okp_test_fixtures::write_executable(&exe, script);

        let deno_dir = root.path().join("cache/deno");
        warm_up_deno(&exe, Some(&deno_dir), Duration::from_secs(5)).unwrap();
        assert!(deno_dir.is_dir());

        warm_up_deno(&exe, None, Duration::from_secs(5)).unwrap();
        let recorded = fs::read_to_string(&log).unwrap();
        let lines: Vec<_> = recorded.lines().collect();
        assert_eq!(lines.len(), 2, "{recorded}");
        assert!(lines[0].contains("--cached-only"), "{lines:?}");
        assert!(lines[0].contains("--no-npm"), "{lines:?}");
        assert!(
            lines[0].contains(&format!("|dir={}|", deno_dir.display())),
            "{lines:?}"
        );
        assert!(lines[0].contains("|noupdate=1"), "{lines:?}");
        assert!(
            lines[1].starts_with("args=--version|dir=|noupdate=1"),
            "{lines:?}"
        );
    }

    /// #1152: the warm-up right after an install must not be skipped while
    /// another thread's fork still holds the new file open for writing longer
    /// than an open's short retry allows.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_warm_up_waits_for_an_executable_that_is_still_busy() {
        let root = tempfile::tempdir().expect("tempdir");
        let exe = root.path().join("yt-dlp");
        let log = root.path().join("args.log");
        okp_test_fixtures::write_executable(
            &exe,
            format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n", log.display()),
        );
        let writer = fs::OpenOptions::new().append(true).open(&exe).unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1_500));
            drop(writer);
        });

        warm_up(&exe, Duration::from_secs(20)).expect("the warm-up runs");
        release.join().unwrap();
        assert_eq!(fs::read_to_string(&log).unwrap(), "--version\n");
    }

    #[test]
    fn a_warm_up_that_cannot_start_reports_why() {
        let root = tempfile::tempdir().expect("tempdir");
        let error = warm_up(&root.path().join("missing"), Duration::from_secs(5)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }
}
