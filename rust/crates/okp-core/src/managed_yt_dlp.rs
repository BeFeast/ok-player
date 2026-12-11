//! The player's own copy of `yt-dlp` (#1117).
//!
//! YouTube changes faster than a system package of `yt-dlp` follows, and an old
//! extractor is one way into "Sign in to confirm you're not a bot". The player
//! therefore keeps the official release binary for this platform in its data
//! directory, verified against the release's `SHA2-256SUMS`, and checks for a
//! new release on a schedule ([`CHECK_INTERVAL`]) and after a bot-wall failure
//! ([`BOT_WALL_RECHECK`]). Discovery prefers this copy over `PATH`
//! (`url_resolver`); an explicit executable path still wins over both.
//!
//! The network is behind [`ReleaseSource`], so the install, verification and
//! schedule are tested without one.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::sha256sums::{self, Sha256Sums};

/// Where the latest official release's files are published.
pub const RELEASE_BASE_URL: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download";

/// The checksum manifest every release carries.
pub const CHECKSUMS_NAME: &str = "SHA2-256SUMS";

/// How often the player looks for a new release.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

/// After a bot-wall failure the player looks again, but not more often than this.
pub const BOT_WALL_RECHECK: Duration = Duration::from_secs(60 * 60);

/// The largest release binary the player accepts (the macOS one is ~35 MB).
pub const MAX_BINARY_BYTES: u64 = 256 * 1024 * 1024;

const STATE_FILE: &str = "state.json";

/// The release asset that runs on this platform without Python, or `None`
/// where there is none.
#[must_use]
pub fn release_asset_name() -> Option<&'static str> {
    if cfg!(target_os = "macos") {
        Some("yt-dlp_macos")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("yt-dlp_linux")
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some("yt-dlp_linux_aarch64")
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Some("yt-dlp.exe")
    } else if cfg!(all(target_os = "windows", target_arch = "aarch64")) {
        Some("yt-dlp_arm64.exe")
    } else {
        None
    }
}

/// Fetches release files. The real one speaks HTTPS; tests pass a fake.
pub trait ReleaseSource {
    /// The bytes of the release file `name`, at most `limit` of them.
    fn fetch(&self, name: &str, limit: u64) -> io::Result<Vec<u8>>;
}

/// The official GitHub release, over HTTPS.
pub struct GithubRelease {
    base_url: String,
}

impl Default for GithubRelease {
    fn default() -> Self {
        Self {
            base_url: RELEASE_BASE_URL.to_owned(),
        }
    }
}

impl ReleaseSource for GithubRelease {
    fn fetch(&self, name: &str, limit: u64) -> io::Result<Vec<u8>> {
        let agent = ureq::Agent::new_with_config(
            ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(300)))
                .timeout_connect(Some(Duration::from_secs(10)))
                .max_redirects(5)
                .http_status_as_error(true)
                .build(),
        );
        let response = agent
            .get(&format!("{}/{name}", self.base_url))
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
    /// SHA-256 of the installed binary.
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

/// The managed copy in `dir` (the player's data directory's `tools/yt-dlp`).
#[derive(Debug, Clone)]
pub struct ManagedYtDlp {
    dir: PathBuf,
    asset: &'static str,
}

impl ManagedYtDlp {
    /// The managed copy for this platform under `data_dir`, or `None` where
    /// yt-dlp publishes no standalone binary.
    #[must_use]
    pub fn for_data_dir(data_dir: &Path) -> Option<Self> {
        Some(Self::with_asset(
            data_dir.join("tools").join("yt-dlp"),
            release_asset_name()?,
        ))
    }

    #[must_use]
    pub fn with_asset(dir: PathBuf, asset: &'static str) -> Self {
        Self { dir, asset }
    }

    /// Where the binary lives once installed.
    #[must_use]
    pub fn executable_path(&self) -> PathBuf {
        let name = if self.asset.ends_with(".exe") {
            "yt-dlp.exe"
        } else {
            "yt-dlp"
        };
        self.dir.join(name)
    }

    /// The installed binary, if there is one the player can run.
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

    /// Look for the latest release and install it when it differs from the
    /// installed copy. The binary must match the release's `SHA2-256SUMS`
    /// entry for this platform, or nothing changes.
    pub fn update(&self, source: &dyn ReleaseSource, now: u64) -> io::Result<UpdateOutcome> {
        let manifest = source.fetch(CHECKSUMS_NAME, 1024 * 1024)?;
        let manifest = String::from_utf8(manifest)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "checksums are not text"))?;
        let sums = Sha256Sums::parse(&manifest)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
        let expected = sums
            .expected_hex(self.asset)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{CHECKSUMS_NAME} lists no {}", self.asset),
                )
            })?
            .to_owned();
        let mut state = self.state();
        if self.installed().is_some() && state.sha256.as_deref() == Some(expected.as_str()) {
            state.checked_at = Some(now);
            self.save_state(&state)?;
            return Ok(UpdateOutcome::UpToDate);
        }
        let binary = source.fetch(self.asset, MAX_BINARY_BYTES)?;
        sha256sums::verify_payload(&manifest, self.asset, &binary)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
        fs::create_dir_all(&self.dir)?;
        let mut staged = tempfile::Builder::new()
            .prefix(".yt-dlp-")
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    struct FakeRelease {
        files: HashMap<&'static str, Vec<u8>>,
        fetched: RefCell<Vec<String>>,
    }

    impl FakeRelease {
        fn new(binary: &[u8], listed_digest: &str) -> Self {
            let manifest = format!(
                "{listed_digest}  yt-dlp_macos\n{}  yt-dlp.exe\n",
                sha256sums::sha256_hex(b"windows")
            );
            Self {
                files: HashMap::from([
                    (CHECKSUMS_NAME, manifest.into_bytes()),
                    ("yt-dlp_macos", binary.to_vec()),
                ]),
                fetched: RefCell::new(Vec::new()),
            }
        }
    }

    impl ReleaseSource for FakeRelease {
        fn fetch(&self, name: &str, _limit: u64) -> io::Result<Vec<u8>> {
            self.fetched.borrow_mut().push(name.to_owned());
            self.files
                .get(name)
                .cloned()
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, name.to_owned()))
        }
    }

    fn managed(root: &Path) -> ManagedYtDlp {
        ManagedYtDlp::with_asset(root.join("tools/yt-dlp"), "yt-dlp_macos")
    }

    #[test]
    fn a_verified_release_is_installed_executable_and_then_up_to_date() {
        let root = tempfile::tempdir().expect("tempdir");
        let copy = managed(root.path());
        let binary = b"#!/bin/sh\necho 2026.12.01\n";
        let release = FakeRelease::new(binary, &sha256sums::sha256_hex(binary));
        assert!(copy.check_due(1_000, CHECK_INTERVAL));

        let outcome = copy.update(&release, 1_000).expect("install");
        assert_eq!(
            outcome,
            UpdateOutcome::Installed {
                sha256: sha256sums::sha256_hex(binary)
            }
        );
        assert_eq!(copy.installed(), Some(copy.executable_path()));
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
        assert_eq!(*release.fetched.borrow(), [CHECKSUMS_NAME]);
        assert_eq!(copy.state().checked_at, Some(2_000));
    }

    #[test]
    fn a_binary_that_does_not_match_its_checksum_is_never_installed() {
        let root = tempfile::tempdir().expect("tempdir");
        let copy = managed(root.path());
        let good = b"good build";
        copy.update(&FakeRelease::new(good, &sha256sums::sha256_hex(good)), 1)
            .expect("first install");

        let tampered = FakeRelease::new(b"tampered", &sha256sums::sha256_hex(b"other"));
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
        let copy = ManagedYtDlp::with_asset(root.path().join("t"), "yt-dlp_linux");
        let release = FakeRelease::new(b"x", &sha256sums::sha256_hex(b"x"));
        assert!(copy.update(&release, 1).is_err());
        assert!(copy.installed().is_none());
    }

    #[test]
    fn checks_are_due_on_schedule_and_when_the_copy_is_missing() {
        let root = tempfile::tempdir().expect("tempdir");
        let copy = managed(root.path());
        let binary = b"bin";
        copy.update(
            &FakeRelease::new(binary, &sha256sums::sha256_hex(binary)),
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
}
