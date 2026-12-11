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
//! download never replaces a working copy. The player checks for a new release
//! on a schedule ([`CHECK_INTERVAL`]) and after a bot-wall failure
//! ([`BOT_WALL_RECHECK`]). Discovery prefers the managed `yt-dlp` over `PATH`
//! (`url_resolver`); an explicit executable path still wins over both.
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
    /// `yt-dlp`'s standalone release binary for this platform.
    #[must_use]
    pub fn yt_dlp() -> Option<Self> {
        let asset = if cfg!(target_os = "macos") {
            "yt-dlp_macos"
        } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            "yt-dlp_linux"
        } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
            "yt-dlp_linux_aarch64"
        } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
            "yt-dlp.exe"
        } else if cfg!(all(target_os = "windows", target_arch = "aarch64")) {
            "yt-dlp_arm64.exe"
        } else {
            return None;
        };
        Some(Self {
            name: "yt-dlp",
            base_url: "https://github.com/yt-dlp/yt-dlp/releases/latest/download",
            asset,
            checksums: Checksums::Manifest("SHA2-256SUMS"),
            packaging: Packaging::Binary,
        })
    }

    /// Deno's release zip for this platform: the JavaScript runtime yt-dlp
    /// enables by default.
    #[must_use]
    pub fn deno() -> Option<Self> {
        let asset = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            "deno-aarch64-apple-darwin.zip"
        } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
            "deno-x86_64-apple-darwin.zip"
        } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            "deno-x86_64-unknown-linux-gnu.zip"
        } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
            "deno-aarch64-unknown-linux-gnu.zip"
        } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
            "deno-x86_64-pc-windows-msvc.zip"
        } else if cfg!(all(target_os = "windows", target_arch = "aarch64")) {
            "deno-aarch64-pc-windows-msvc.zip"
        } else {
            return None;
        };
        Some(Self {
            name: "deno",
            base_url: "https://github.com/denoland/deno/releases/latest/download",
            asset,
            checksums: Checksums::PerAsset,
            packaging: Packaging::Zip {
                entry: if cfg!(windows) { "deno.exe" } else { "deno" },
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

/// What the player remembers about its copy.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedState {
    /// SHA-256 of the installed release asset.
    #[serde(default)]
    pub sha256: Option<String>,
    /// When the player last looked for a release (Unix seconds).
    #[serde(default)]
    pub checked_at: Option<u64>,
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
        let windows = self.spec.asset.ends_with(".exe")
            || matches!(self.spec.packaging, Packaging::Zip { entry } if entry.ends_with(".exe"));
        let name = if windows {
            format!("{}.exe", self.spec.name)
        } else {
            self.spec.name.to_owned()
        };
        self.dir.join(name)
    }

    /// The installed executable, if there is one the player can run.
    #[must_use]
    pub fn installed(&self) -> Option<PathBuf> {
        let path = self.executable_path();
        crate::url_resolver::is_executable_file(&path).then_some(path)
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
        if self.installed().is_none() {
            return true;
        }
        self.state()
            .checked_at
            .is_none_or(|checked| now.saturating_sub(checked) >= interval.as_secs())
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
        if self.installed().is_some() && state.sha256.as_deref() == Some(expected.as_str()) {
            state.checked_at = Some(now);
            self.save_state(&state)?;
            return Ok(UpdateOutcome::UpToDate);
        }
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
}
