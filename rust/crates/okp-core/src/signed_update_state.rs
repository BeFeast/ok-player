//! Lifecycle and presentation for the signed ZIP and AppImage delivery lanes.
//!
//! The macOS update mode decides what happens after a check finds a newer build:
//! `Background` downloads and verifies it; `Ask` offers the download; `Off` never
//! checks on its own. In every mode a staged update is installed when the viewer
//! closes the app, or at once with Restart Now. A build that did not get through its
//! first start after a quit was taken back, and only Restart Now tries it again. So it
//! is for every build when the app is in quarantine: Restart Now can go back by itself.
//! After a crash, or when the Mac ends the app at log out, the installed bundle stays
//! untouched.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

#[cfg(feature = "signed-updates")]
mod appimage;
#[cfg(feature = "signed-updates")]
pub use appimage::{AppImageUpdateLifecycle, AppImageUpdateView};
#[cfg(feature = "signed-updates")]
pub mod first_window;
#[cfg(feature = "signed-updates")]
pub mod launchers;

pub const ORIGIN: &str = "https://updates.befeast.com";
pub const MAC_FEED_PATH: &str = "ok-player/macos";
pub(crate) const MAC_ZIP_NAME: &str = "ok-player-macos-arm64.zip";
pub const CHECK_INTERVAL: Duration = Duration::from_secs(28 * 60);
/// The upper bound of the randomized macOS timer; the lower bound is `CHECK_INTERVAL`.
pub const CHECK_INTERVAL_MAX: Duration = Duration::from_secs(30 * 60);
/// Shared by every automatic trigger: startup, activation and the timer.
pub const FOCUS_THROTTLE: Duration = Duration::from_secs(5 * 60);

pub(crate) fn canonical_decimal(value: &str) -> Option<u64> {
    let number: u64 = value.parse().ok()?;
    (number.to_string() == value).then_some(number)
}

pub(crate) fn mac_build(value: &str) -> Option<(u64, u64)> {
    let (first, second) = value.split_once('.')?;
    let first = canonical_decimal(first)?;
    (first != 0).then_some((first, canonical_decimal(second)?))
}

pub(crate) fn is_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    #[default]
    Beta,
    Stable,
}

impl Channel {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Beta => "beta",
            Self::Stable => "stable",
        }
    }
}

impl std::str::FromStr for Channel {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "beta" => Ok(Self::Beta),
            "stable" => Ok(Self::Stable),
            _ => Err("Unknown release channel.".into()),
        }
    }
}

impl std::str::FromStr for Mode {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        [Self::Background, Self::Ask, Self::Off]
            .into_iter()
            .find(|mode| mode.name() == value)
            .ok_or_else(|| "Unknown update mode.".into())
    }
}

/// One app-wide update mode.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Check automatically, download and verify a newer build in the
    /// background. It is installed when the app is closed.
    #[default]
    Background,
    /// Check automatically and offer the download.
    Ask,
    /// No automatic checks. A manual check still offers the download.
    Off,
}

impl Mode {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Background => "background",
            Self::Ask => "ask",
            Self::Off => "off",
        }
    }

    /// `at_quit`: whether closing the app installs what was downloaded.
    pub const fn description(self, at_quit: bool) -> &'static str {
        match self {
            Self::Background if at_quit => {
                "Checks automatically and downloads new builds. Installs them when you close OK Player."
            }
            Self::Background => {
                "Checks automatically and downloads new builds. Installs only when you restart."
            }
            Self::Ask => "Checks automatically and asks before downloading.",
            Self::Off => "No automatic checks. Check for Updates still works.",
        }
    }
}

#[derive(Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct Preferences {
    pub channel: Channel,
    pub mode: Option<Mode>,
    /// The earlier automatic-check switch. Read once to choose a mode for a
    /// profile that has none, never written back.
    #[serde(skip_serializing)]
    pub automatic: Option<bool>,
    pub skipped_beta: Option<String>,
    pub skipped_stable: Option<String>,
}

impl Preferences {
    /// The stored mode, or the one the legacy switch implies: on (or never
    /// set) → Background, off → Off.
    pub fn mode(&self) -> Mode {
        self.mode.unwrap_or(match self.automatic {
            Some(false) => Mode::Off,
            _ => Mode::Background,
        })
    }

    fn skipped(&mut self) -> &mut Option<String> {
        match self.channel {
            Channel::Beta => &mut self.skipped_beta,
            Channel::Stable => &mut self.skipped_stable,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct ZipEvidence {
    pub bundle: PathBuf,
    pub home: PathBuf,
    pub packaged: bool,
    pub persistent_identity: bool,
    pub read_only: bool,
    pub updater_present: bool,
    /// The bundle has the quarantine attribute.
    #[serde(default)]
    pub quarantined: bool,
    /// The build that was installed at a quit and did not get through its first start.
    #[serde(default)]
    pub taken_back: Option<String>,
    pub fixture_port: Option<u16>,
    pub fixture_install: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InstallKind {
    Development,
    Translocated,
    ReadOnly,
    Relocated,
    Manual,
    Managed,
}

impl ZipEvidence {
    fn install_kind(&self) -> InstallKind {
        if !self.packaged {
            InstallKind::Development
        } else if self
            .bundle
            .ancestors()
            .nth(3)
            .is_some_and(|root| root.ends_with("AppTranslocation"))
            && self
                .bundle
                .parent()
                .is_some_and(|parent| parent.ends_with("d"))
        {
            InstallKind::Translocated
        } else if self.read_only {
            InstallKind::ReadOnly
        } else if self.bundle != self.home.join("Applications/OK Player.app") {
            InstallKind::Relocated
        } else if !self.persistent_identity || !self.updater_present {
            InstallKind::Manual
        } else {
            InstallKind::Managed
        }
    }
}

impl InstallKind {
    fn label(self) -> &'static str {
        match self {
            Self::Development => "Development build",
            Self::Translocated => "Translocated ZIP preview",
            Self::ReadOnly => "Read-only ZIP preview",
            Self::Relocated => "Relocated ZIP preview",
            Self::Manual => "ZIP preview · manual updates",
            Self::Managed => "ZIP · in-app updates",
        }
    }

    fn guidance(self) -> Option<&'static str> {
        match self {
            Self::Development => None,
            Self::Translocated => Some("Move OK Player.app to ~/Applications and reopen it."),
            Self::ReadOnly => {
                Some("Move OK Player.app to a writable ~/Applications folder and reopen it.")
            }
            Self::Relocated => Some(
                "Move OK Player.app to ~/Applications to use in-app updates with a signed ZIP.",
            ),
            Self::Manual => Some("Download and replace this copy using the signed OK Player ZIP."),
            Self::Managed => None,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct Config {
    pub version: String,
    pub build: String,
    pub install: ZipEvidence,
    pub preferences: Preferences,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Offer {
    pub build: String,
    pub version: String,
    pub sha256: String,
    pub key: String,
}

impl Offer {
    fn valid(&self) -> bool {
        mac_build(&self.build).is_some()
            && self.key == format!("{MAC_FEED_PATH}/builds/{}/{MAC_ZIP_NAME}", self.build)
            && is_hex(&self.sha256, 64)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Idle,
    Checking,
    Current,
    Available,
    Skipped,
    CheckFailed,
    /// The updater is downloading and verifying the offer.
    Downloading,
    /// A verified bundle is staged until the app is closed or restarted.
    Ready,
    /// Restart Now was clicked; the updater re-checks the signed channel
    /// before the app quits.
    Confirming,
    RestartPending,
    InstallFailed,
}

impl Phase {
    fn busy(self) -> bool {
        matches!(
            self,
            Self::Checking | Self::Downloading | Self::Confirming | Self::RestartPending
        )
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    Check {
        now: f64,
        automatic: bool,
    },
    Choose {
        channel: Channel,
    },
    Mode {
        mode: Mode,
    },
    Skip,
    Checked {
        now: f64,
        offer: Option<Offer>,
    },
    CheckFailed {
        now: f64,
        detail: String,
    },
    /// The user asked to download the offer.
    Download,
    /// The updater verified the download and holds it until restart.
    Staged,
    /// The updater stopped before it staged the download.
    InstallFailed {
        detail: String,
    },
    /// The user asked to restart into the staged update.
    Restart,
    /// The channel still offers exactly the staged release: quit and install.
    Confirmed,
    /// The channel replaced or withdrew the staged release; the updater dropped it.
    RestartRefused {
        withdrawn: bool,
    },
    /// The re-check could not reach a verdict; the stage is kept.
    ConfirmFailed {
        detail: String,
    },
    /// The updater holding the stage exited, whatever else is in progress.
    StageLost {
        detail: String,
    },
    RelaunchFailed {
        now: f64,
        detail: String,
    },
}

#[derive(Serialize)]
pub struct View<'a> {
    pub version: &'a str,
    pub build: &'a str,
    pub preferences: &'a Preferences,
    pub install_kind: &'static str,
    pub install_guidance: Option<&'static str>,
    pub feed_url: String,
    pub releases_url: &'static str,
    pub download_url: Option<String>,
    pub last_check: Option<f64>,
    phase: Phase,
    pub message: String,
    pub problem: Option<&'a str>,
    pub offer: Option<&'a Offer>,
    pub mode_description: &'static str,
    pub can_check: bool,
    pub can_download: bool,
    pub can_restart: bool,
    /// Closing the app installs what is staged.
    pub installs_at_quit: bool,
    pub can_skip: bool,
    pub can_configure: bool,
    pub skipped: bool,
    /// Bounds in seconds for the next timer check, or none when the mode
    /// makes no automatic checks.
    pub check_interval: Option<[f64; 2]>,
    /// One-shot effects of the last action, for the shell to carry out:
    /// stop the updater holding a superseded stage, then start downloading.
    pub discard_stage: bool,
    pub start_download: bool,
    /// A one-shot message to show outside Settings.
    pub notice: Option<String>,
    /// Check again now, after a refused restart.
    pub recheck: bool,
}

pub struct ZipUpdateLifecycle {
    config: Config,
    install_kind: InstallKind,
    origin: String,
    phase: Phase,
    offer: Option<Offer>,
    staged: Option<Offer>,
    problem: Option<String>,
    last_check: Option<f64>,
    last_automatic: Option<f64>,
    automatic_check: bool,
    automatic_download: bool,
    last_notified: Option<String>,
    discard_stage: bool,
    start_download: bool,
    notice: Option<String>,
    recheck: bool,
}

impl ZipUpdateLifecycle {
    pub fn new(mut config: Config) -> Self {
        let preferences = &mut config.preferences;
        preferences.mode = Some(preferences.mode());
        preferences.automatic = None;
        let install_kind = config.install.install_kind();
        let origin = config.install.fixture_port.map_or_else(
            || ORIGIN.to_owned(),
            |port| format!("http://127.0.0.1:{port}"),
        );
        Self {
            config,
            install_kind,
            origin,
            phase: Phase::Idle,
            offer: None,
            staged: None,
            problem: None,
            last_check: None,
            last_automatic: None,
            automatic_check: false,
            automatic_download: false,
            last_notified: None,
            discard_stage: false,
            start_download: false,
            notice: None,
            recheck: false,
        }
    }

    fn mode(&self) -> Mode {
        self.config.preferences.mode()
    }

    fn can_check(&self) -> bool {
        self.config.install.updater_present && !self.phase.busy()
    }

    /// Whether this install may download and stage an offer at all.
    fn installable(&self) -> bool {
        let install = &self.config.install;
        let enabled = if install.fixture_port.is_some() {
            install.fixture_install
        } else {
            self.install_kind == InstallKind::Managed
        };
        install.updater_present && enabled
    }

    /// Whether this copy installs updates when it is closed. In quarantine macOS could
    /// stop the new build, and nobody would be left to go back.
    fn closes_into_updates(&self) -> bool {
        self.installable() && !self.config.install.quarantined
    }

    /// Whether the staged build failed at its first start before.
    fn was_taken_back(&self) -> bool {
        self.staged
            .as_ref()
            .is_some_and(|staged| self.config.install.taken_back.as_ref() == Some(&staged.build))
    }

    fn can_download(&self) -> bool {
        self.installable() && self.offer.is_some() && self.staged.is_none() && !self.phase.busy()
    }

    fn begin_download(&mut self, automatic: bool) {
        self.phase = Phase::Downloading;
        self.problem = None;
        self.automatic_download = automatic;
        self.start_download = true;
    }

    fn drop_stage(&mut self) {
        if self.staged.take().is_some() {
            self.discard_stage = true;
        }
    }

    pub fn dispatch(&mut self, action: Action) -> bool {
        self.discard_stage = false;
        self.start_download = false;
        self.notice = None;
        self.recheck = false;
        match action {
            Action::Check { now, automatic } if self.can_check() => {
                if automatic {
                    if self.mode() == Mode::Off
                        || self.last_automatic.is_some_and(|last| {
                            now >= last && now - last < FOCUS_THROTTLE.as_secs_f64()
                        })
                    {
                        return false;
                    }
                    self.last_automatic = Some(now);
                }
                self.automatic_check = automatic;
                self.phase = Phase::Checking;
                self.offer = None;
                self.problem = None;
            }
            Action::Choose { channel }
                if self.can_check() && channel != self.config.preferences.channel =>
            {
                self.config.preferences.channel = channel;
                self.drop_stage();
                self.phase = Phase::Idle;
                self.offer = None;
                self.problem = None;
                self.last_check = None;
                self.last_automatic = None;
                self.last_notified = None;
            }
            // Allowed while busy: the new mode decides the next step and never
            // cancels the one in flight (a download finishes, Restart Now's
            // confirmation goes on, a running check completes).
            Action::Mode { mode } if self.config.install.updater_present => {
                self.config.preferences.mode = Some(mode);
                if mode == Mode::Background && self.phase == Phase::Available && self.can_download()
                {
                    self.begin_download(false);
                }
            }
            Action::Checked { now, offer } if self.phase == Phase::Checking => {
                if offer.as_ref().is_some_and(|offer| !offer.valid()) {
                    self.fail_check(now, "The updater returned an invalid ZIP offer.");
                    return true;
                }
                self.last_check = Some(now);
                if self.staged.is_some() && self.staged == offer {
                    self.phase = Phase::Ready;
                    self.offer = offer;
                    return true;
                }
                // A different offer, or none at all, supersedes the stage.
                self.drop_stage();
                self.offer = offer;
                let Some(build) = self.offer.as_ref().map(|offer| offer.build.clone()) else {
                    self.last_notified = None;
                    self.phase = Phase::Current;
                    return true;
                };
                if self.config.preferences.skipped().as_ref() == Some(&build) {
                    self.phase = Phase::Skipped;
                    return true;
                }
                self.phase = Phase::Available;
                if self.mode() == Mode::Background && self.can_download() {
                    self.begin_download(self.automatic_check);
                } else if self.automatic_check && self.last_notified.as_ref() != Some(&build) {
                    self.notice = Some(format!(
                        "OK Player build {build} is available in Settings → Updates."
                    ));
                }
                self.last_notified = Some(build);
            }
            Action::CheckFailed { now, detail } if self.phase == Phase::Checking => {
                self.fail_check(now, &detail);
            }
            Action::Skip if self.skippable() => {
                *self.config.preferences.skipped() =
                    self.offer.as_ref().map(|offer| offer.build.clone());
                self.phase = Phase::Skipped;
                self.problem = None;
            }
            Action::Download if self.can_download() => self.begin_download(false),
            Action::Staged if self.phase == Phase::Downloading => {
                self.phase = Phase::Ready;
                self.staged = self.offer.clone();
                // One that failed before is not announced again at every start.
                if self.automatic_download && !self.was_taken_back() {
                    let how = if self.closes_into_updates() {
                        "Closing the player installs it."
                    } else {
                        "Restart it from Settings → Updates."
                    };
                    self.notice = self
                        .offer
                        .as_ref()
                        .map(|offer| format!("OK Player build {} is ready. {how}", offer.build));
                }
            }
            // From Ready: the updater holding the stage stopped before the restart.
            Action::InstallFailed { detail } if self.phase == Phase::Downloading => {
                self.phase = Phase::InstallFailed;
                self.problem = Some(failure("Could not download the update", &detail));
            }
            Action::Restart if self.phase == Phase::Ready => {
                self.phase = Phase::Confirming;
                self.problem = None;
            }
            Action::Confirmed if self.phase == Phase::Confirming => {
                self.phase = Phase::RestartPending;
            }
            Action::RestartRefused { withdrawn } if self.phase == Phase::Confirming => {
                let build = self
                    .staged
                    .take()
                    .map(|offer| offer.build)
                    .unwrap_or_default();
                self.phase = Phase::Idle;
                self.offer = None;
                self.recheck = true;
                self.notice = Some(if withdrawn {
                    format!("Build {build} was withdrawn. OK Player stays on this version.")
                } else {
                    format!("Build {build} was replaced by a newer build. Checking again.")
                });
            }
            Action::ConfirmFailed { detail } if self.phase == Phase::Confirming => {
                self.phase = Phase::Ready;
                self.problem = Some(failure("Could not confirm the update", &detail));
            }
            // Independent of any check in progress: a matching offer later must
            // download again, and a failed check must not bring back Restart Now.
            Action::StageLost { detail } if self.staged.is_some() => {
                self.staged = None;
                if matches!(self.phase, Phase::Ready | Phase::Confirming) {
                    self.phase = Phase::InstallFailed;
                    self.problem = Some(failure("The downloaded update was lost", &detail));
                }
            }
            Action::RelaunchFailed { now, detail } if self.phase == Phase::Idle => {
                self.last_automatic = Some(now);
                self.phase = Phase::InstallFailed;
                self.problem = Some(failure("Could not relaunch into the update", &detail));
            }
            _ => return false,
        }
        true
    }

    fn fail_check(&mut self, now: f64, detail: &str) {
        self.last_check = Some(now);
        // A failed check says nothing against a bundle that is already verified.
        if let Some(staged) = &self.staged {
            self.phase = Phase::Ready;
            self.offer = Some(staged.clone());
            return;
        }
        self.phase = Phase::CheckFailed;
        self.problem = Some(failure("Could not check for updates", detail));
    }

    fn skipped(&self) -> bool {
        let preferences = &self.config.preferences;
        let skipped = match preferences.channel {
            Channel::Beta => &preferences.skipped_beta,
            Channel::Stable => &preferences.skipped_stable,
        };
        self.offer
            .as_ref()
            .is_some_and(|offer| skipped.as_ref() == Some(&offer.build))
    }

    fn skippable(&self) -> bool {
        self.offer.is_some()
            && !self.skipped()
            && matches!(self.phase, Phase::Available | Phase::InstallFailed)
    }

    pub fn view(&self) -> View<'_> {
        let config = &self.config;
        let message = match self.phase {
            Phase::Idle if !config.install.updater_present => {
                "Update checks are unavailable for this build.".into()
            }
            Phase::Idle => "Ready to check for updates.".into(),
            Phase::Checking => "Checking for updates…".into(),
            Phase::Current => "You’re up to date on this channel.".into(),
            Phase::Available => "An update is available.".into(),
            Phase::Skipped => "You skipped this build. You can still download it.".into(),
            Phase::CheckFailed | Phase::InstallFailed => self.problem.clone().unwrap_or_default(),
            Phase::Downloading => "Downloading and verifying the update…".into(),
            Phase::Ready => match &self.problem {
                Some(problem) => format!("{problem} Restart Now tries again."),
                None if self.was_taken_back() => {
                    "This build did not start last time, so closing OK Player does not install it. \
                     Restart Now tries it again."
                        .into()
                }
                None if !self.closes_into_updates() => {
                    "Update ready. Restart OK Player to install it.".into()
                }
                None => "Update ready. Closing OK Player installs it, Restart Now does it at once."
                    .into(),
            },
            Phase::Confirming => "Confirming the update…".into(),
            Phase::RestartPending => "Relaunching to finish the update…".into(),
        };
        let interval = (config.install.updater_present && self.mode() != Mode::Off).then(|| {
            [
                CHECK_INTERVAL.as_secs_f64(),
                CHECK_INTERVAL_MAX.as_secs_f64(),
            ]
        });
        View {
            version: &config.version,
            build: &config.build,
            preferences: &config.preferences,
            install_kind: self.install_kind.label(),
            install_guidance: self.install_kind.guidance(),
            feed_url: format!(
                "{}/{MAC_FEED_PATH}/{}/latest.json",
                self.origin,
                config.preferences.channel.name()
            ),
            releases_url: crate::update_lifecycle::OK_PLAYER_DOWNLOADS_URL,
            download_url: self
                .offer
                .as_ref()
                .filter(|_| !self.phase.busy() && self.phase != Phase::Ready)
                .map(|offer| format!("{}/{}", self.origin, offer.key)),
            last_check: self.last_check,
            phase: self.phase,
            message,
            problem: self.problem.as_deref(),
            offer: self.offer.as_ref(),
            mode_description: self.mode().description(self.closes_into_updates()),
            can_check: self.can_check(),
            can_download: self.can_download(),
            can_restart: self.phase == Phase::Ready,
            installs_at_quit: self.staged.is_some()
                && self.closes_into_updates()
                && !self.was_taken_back(),
            can_skip: self.skippable(),
            can_configure: config.install.updater_present,
            skipped: self.skipped(),
            check_interval: interval,
            discard_stage: self.discard_stage,
            start_download: self.start_download,
            notice: self.notice.clone(),
            recheck: self.recheck,
        }
    }
}

/// What a fresh signed check says about a staged download. Only a channel
/// that still points at exactly the staged release may be installed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Revalidation {
    Current,
    Superseded,
    Withdrawn,
}

impl Revalidation {
    pub fn of<T: PartialEq>(fresh: Option<&T>, staged: &T) -> Self {
        match fresh {
            None => Self::Withdrawn,
            Some(fresh) if fresh == staged => Self::Current,
            Some(_) => Self::Superseded,
        }
    }

    /// The updater's reply line for the player.
    pub const fn line(self) -> &'static str {
        match self {
            Self::Current => "confirmed",
            Self::Superseded => "superseded",
            Self::Withdrawn => "withdrawn",
        }
    }
}

fn failure(summary: &str, detail: &str) -> String {
    let detail = detail.trim();
    if detail.is_empty() {
        format!("{summary}. The updater stopped unexpectedly.")
    } else {
        format!("{summary}. {detail}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(path: &str) -> Config {
        Config {
            version: "0.11.0".into(),
            build: "42.7".into(),
            install: ZipEvidence {
                bundle: path.into(),
                home: "/Users/test".into(),
                packaged: true,
                persistent_identity: true,
                read_only: false,
                updater_present: true,
                quarantined: false,
                taken_back: None,
                fixture_port: None,
                fixture_install: false,
            },
            preferences: Preferences::default(),
        }
    }

    fn offer(build: &str) -> Offer {
        Offer {
            build: build.into(),
            version: "0.11.0".into(),
            sha256: "a".repeat(64),
            key: format!("{MAC_FEED_PATH}/builds/{build}/ok-player-macos-arm64.zip"),
        }
    }

    fn check(model: &mut ZipUpdateLifecycle, now: f64, automatic: bool) -> bool {
        model.dispatch(Action::Check { now, automatic })
    }

    fn checked(model: &mut ZipUpdateLifecycle, now: f64, offer: Option<Offer>) {
        assert!(model.dispatch(Action::Checked { now, offer }));
    }

    fn asking(path: &str) -> ZipUpdateLifecycle {
        let mut settings = config(path);
        settings.preferences.mode = Some(Mode::Ask);
        ZipUpdateLifecycle::new(settings)
    }

    #[test]
    fn only_an_app_outside_quarantine_promises_the_install_at_quit() {
        let path = "/Users/test/Applications/OK Player.app";
        for quarantined in [false, true] {
            let mut settings = config(path);
            settings.install.quarantined = quarantined;
            let mut model = ZipUpdateLifecycle::new(settings);
            assert!(check(&mut model, 1.0, true));
            checked(&mut model, 2.0, Some(offer("42.8")));
            assert!(model.dispatch(Action::Staged));
            let view = model.view();
            let words = [
                view.message.as_str(),
                view.notice.as_deref().unwrap(),
                view.mode_description,
            ];
            let promised = [
                "Update ready. Closing OK Player installs it, Restart Now does it at once.",
                "OK Player build 42.8 is ready. Closing the player installs it.",
                "Checks automatically and downloads new builds. Installs them when you close OK Player.",
            ];
            let earlier = [
                "Update ready. Restart OK Player to install it.",
                "OK Player build 42.8 is ready. Restart it from Settings → Updates.",
                "Checks automatically and downloads new builds. Installs only when you restart.",
            ];
            assert_eq!(words, if quarantined { earlier } else { promised });
            assert!(view.can_restart);
            assert_eq!(view.installs_at_quit, !quarantined);
        }
    }

    #[test]
    fn a_copy_that_cannot_install_promises_nothing_at_quit() {
        let model = ZipUpdateLifecycle::new(config("/Users/test/Downloads/OK Player.app"));
        assert_eq!(
            model.view().mode_description,
            "Checks automatically and downloads new builds. Installs only when you restart."
        );
        assert!(!model.view().installs_at_quit);
    }

    #[test]
    fn a_build_that_was_taken_back_is_left_to_restart_now_until_a_newer_one_comes() {
        let mut settings = config("/Users/test/Applications/OK Player.app");
        settings.install.taken_back = Some("42.8".into());
        let mut model = ZipUpdateLifecycle::new(settings);
        assert!(check(&mut model, 1.0, true));
        checked(&mut model, 2.0, Some(offer("42.8")));
        assert!(model.dispatch(Action::Staged));
        let view = model.view();
        assert!(view.can_restart && !view.installs_at_quit);
        assert_eq!(view.notice, None);
        assert_eq!(
            view.message,
            "This build did not start last time, so closing OK Player does not install it. \
             Restart Now tries it again."
        );
        assert!(check(&mut model, 400.0, true));
        checked(&mut model, 401.0, Some(offer("42.9")));
        assert!(model.dispatch(Action::Staged));
        let view = model.view();
        assert!(view.installs_at_quit);
        assert_eq!(
            view.notice.as_deref(),
            Some("OK Player build 42.9 is ready. Closing the player installs it.")
        );
    }

    #[test]
    fn failed_refresh_revokes_download_and_preserves_running_identity() {
        let mut model = asking("/Users/test/Applications/OK Player.app");
        assert!(check(&mut model, 1.0, false));
        assert_eq!(model.view().phase, Phase::Checking);
        assert!(!model.view().can_check);
        assert!(!model.dispatch(Action::Choose {
            channel: Channel::Stable
        }));
        checked(&mut model, 2.0, Some(offer("42.8")));
        assert!(model.view().can_download);
        assert!(model.view().download_url.is_some());

        assert!(check(&mut model, 3.0, false));
        assert!(model.dispatch(Action::CheckFailed {
            now: 4.0,
            detail: "Update signature could not be verified".into(),
        }));
        let view = model.view();
        assert_eq!(view.phase, Phase::CheckFailed);
        assert_eq!(view.last_check, Some(4.0));
        assert_eq!((view.version, view.build), ("0.11.0", "42.7"));
        assert_eq!(
            view.problem,
            Some("Could not check for updates. Update signature could not be verified")
        );
        assert!(view.offer.is_none() && view.download_url.is_none());
        assert!(view.can_check && !view.can_download && !view.can_skip);

        assert!(check(&mut model, 5.0, false));
        checked(&mut model, 6.0, None);
        assert_eq!(model.view().phase, Phase::Current);
        assert!(model.view().problem.is_none());
    }

    #[test]
    fn skipped_build_is_scoped_to_channel_and_preserves_manual_download() {
        let mut config = config("/Users/test/Downloads/OK Player.app");
        config.install.fixture_port = Some(54321);
        let mut model = ZipUpdateLifecycle::new(config);
        assert!(check(&mut model, 1.0, false));
        checked(&mut model, 2.0, Some(offer("42.8")));
        assert!(model.dispatch(Action::Skip));
        assert!(model.view().skipped && !model.view().can_skip);
        assert!(!model.dispatch(Action::Download));
        assert_eq!(
            model.view().download_url.as_deref(),
            Some("http://127.0.0.1:54321/ok-player/macos/builds/42.8/ok-player-macos-arm64.zip")
        );
        assert!(model.dispatch(Action::Choose {
            channel: Channel::Stable
        }));
        assert!(model.view().last_check.is_none());
        assert!(model.view().feed_url.ends_with("/stable/latest.json"));
        assert!(check(&mut model, 3.0, true));
        checked(&mut model, 4.0, Some(offer("42.8")));
        assert!(model.view().notice.is_some() && model.view().can_skip);

        assert!(model.dispatch(Action::Choose {
            channel: Channel::Beta
        }));
        assert!(check(&mut model, 5.0, true));
        checked(&mut model, 6.0, Some(offer("42.8")));
        assert_eq!(model.view().phase, Phase::Skipped);
        assert!(model.view().notice.is_none());
        assert!(!check(&mut model, 7.0, true));
        assert!(check(&mut model, 7.0, false));
        checked(&mut model, 8.0, Some(offer("42.9")));
        assert_eq!(model.view().phase, Phase::Available);
    }

    #[test]
    fn managed_bundle_relaunches_without_claiming_the_offered_build_is_running() {
        let mut model = asking("/Users/test/Applications/OK Player.app");
        assert!(check(&mut model, 1.0, false));
        checked(&mut model, 2.0, Some(offer("42.8")));
        assert!(model.dispatch(Action::Download));
        assert!(!model.view().can_check && model.view().download_url.is_none());
        assert!(model.dispatch(Action::InstallFailed {
            detail: "Wrong signer".into()
        }));
        assert!(model.view().can_download);
        assert!(model.dispatch(Action::Download));
        assert!(model.dispatch(Action::Staged));
        assert!(model.dispatch(Action::Restart));
        assert!(model.dispatch(Action::Confirmed));
        let view = model.view();
        assert_eq!((view.phase, view.build), (Phase::RestartPending, "42.7"));
        assert!(!view.can_download && !view.can_restart && !view.can_check && !view.can_skip);
    }

    #[test]
    fn rejects_malformed_zip_offer_before_exposing_a_download() {
        // Ask mode: a valid offer stays Available instead of downloading on its own.
        let mut model = asking("/Users/test/Applications/OK Player.app");
        let hostile_keys = [
            Offer {
                key: "https://untrusted.invalid/other.zip".into(),
                ..offer("42.8")
            },
            Offer {
                key: offer("42.9").key,
                ..offer("42.8")
            },
            offer("42.8/%2e%2e"),
        ];
        let bad_digests = [
            Offer {
                sha256: "f".repeat(63),
                ..offer("42.8")
            },
            Offer {
                sha256: "g".repeat(64),
                ..offer("42.8")
            },
        ];
        for malformed in hostile_keys.into_iter().chain(bad_digests) {
            assert!(check(&mut model, 1.0, false));
            checked(&mut model, 2.0, Some(malformed));
            let view = model.view();
            assert_eq!(view.phase, Phase::CheckFailed);
            assert_eq!(view.last_check, Some(2.0));
            assert!(view.offer.is_none() && view.download_url.is_none());
            assert!(view.can_check && !view.can_download && !view.can_skip);
        }
        assert!(check(&mut model, 3.0, false));
        checked(&mut model, 4.0, Some(offer("42.8")));
        assert_eq!(model.view().phase, Phase::Available);
    }

    #[test]
    fn relaunch_failure_reports_rollback_and_pauses_automatic_checks_for_five_minutes() {
        let mut model = ZipUpdateLifecycle::new(config("/Users/test/Applications/OK Player.app"));
        assert!(model.dispatch(Action::RelaunchFailed {
            now: 100.0,
            detail: "The updated app exited before confirming startup.".into(),
        }));
        let view = model.view();
        assert_eq!((view.phase, view.build), (Phase::InstallFailed, "42.7"));
        assert_eq!(
            view.problem,
            Some(
                "Could not relaunch into the update. The updated app exited before confirming startup."
            )
        );
        assert!(view.can_check && !view.can_download);
        assert!(!check(&mut model, 399.0, true));
        assert_eq!(model.view().phase, Phase::InstallFailed);
        assert!(check(&mut model, 400.0, true));
        assert_eq!(model.view().phase, Phase::Checking);
    }

    #[test]
    fn manual_delivery_is_available_for_every_non_managed_zip() {
        let installed = "/Users/test/Applications/OK Player.app";
        let mut manual = config(installed);
        manual.install.persistent_identity = false;
        let mut read_only = config(installed);
        read_only.install.read_only = true;
        let translocated =
            config("/private/var/folders/sandbox/AppTranslocation/instance/d/OK Player.app");
        for (settings, kind) in [
            (manual, InstallKind::Manual),
            (read_only, InstallKind::ReadOnly),
            (translocated, InstallKind::Translocated),
        ] {
            let mut model = ZipUpdateLifecycle::new(settings);
            assert_eq!(model.install_kind, kind);
            assert!(check(&mut model, 1.0, false));
            checked(&mut model, 2.0, Some(offer("42.8")));
            assert!(model.view().download_url.is_some());
            assert!(!model.view().can_download);
            assert!(!model.dispatch(Action::Download));
        }
    }

    #[test]
    fn loopback_fixture_can_disable_install_even_for_a_managed_bundle() {
        let mut settings = config("/Users/test/Applications/OK Player.app");
        settings.install.fixture_port = Some(54321);
        let mut model = ZipUpdateLifecycle::new(settings);
        assert_eq!(model.install_kind, InstallKind::Managed);
        assert!(check(&mut model, 1.0, false));
        checked(&mut model, 2.0, Some(offer("42.8")));
        assert!(model.view().download_url.is_some());
        assert!(!model.view().can_download);
        assert!(!model.dispatch(Action::Download));
    }

    #[test]
    fn install_kind_reports_relocated_translocated_read_only_and_manual_bundles() {
        let installed = "/Users/test/Applications/OK Player.app";
        let mut evidence = config(installed).install;
        assert_eq!(evidence.install_kind(), InstallKind::Managed);
        evidence.persistent_identity = false;
        assert_eq!(evidence.install_kind(), InstallKind::Manual);
        evidence.read_only = true;
        assert_eq!(evidence.install_kind(), InstallKind::ReadOnly);
        evidence.bundle =
            "/private/var/folders/sandbox/AppTranslocation/instance/d/OK Player.app".into();
        assert_eq!(evidence.install_kind(), InstallKind::Translocated);
        evidence.bundle = "/Users/test/Downloads/OK Player.app".into();
        evidence.read_only = false;
        assert_eq!(evidence.install_kind(), InstallKind::Relocated);
        evidence.packaged = false;
        assert_eq!(evidence.install_kind(), InstallKind::Development);
    }

    const INSTALLED: &str = "/Users/test/Applications/OK Player.app";

    fn with_mode(mode: Option<Mode>, automatic: Option<bool>) -> ZipUpdateLifecycle {
        let mut settings = config(INSTALLED);
        settings.preferences.mode = mode;
        settings.preferences.automatic = automatic;
        ZipUpdateLifecycle::new(settings)
    }

    #[test]
    fn mode_migrates_from_the_legacy_automatic_switch_and_is_stored_explicitly() {
        for (mode, automatic, expected) in [
            (None, None, Mode::Background),
            (None, Some(true), Mode::Background),
            (None, Some(false), Mode::Off),
            (Some(Mode::Ask), Some(false), Mode::Ask),
            (Some(Mode::Background), Some(false), Mode::Background),
        ] {
            let model = with_mode(mode, automatic);
            assert_eq!(model.view().preferences.mode, Some(expected));
            let json = serde_json::to_value(model.view()).unwrap();
            assert_eq!(
                json["preferences"]["mode"],
                serde_json::to_value(expected).unwrap()
            );
            assert!(json["preferences"].get("automatic").is_none());
        }
        let decoded: Preferences =
            serde_json::from_str(r#"{"channel":"stable","automatic":false}"#).unwrap();
        assert_eq!(
            (decoded.channel, decoded.mode()),
            (Channel::Stable, Mode::Off)
        );
    }

    #[test]
    fn automatic_checks_share_one_throttle_and_stop_entirely_when_off() {
        let mut model = with_mode(Some(Mode::Ask), None);
        assert_eq!(
            model.view().check_interval,
            Some([28.0 * 60.0, 30.0 * 60.0])
        );
        assert!(check(&mut model, 100.0, true));
        checked(&mut model, 101.0, None);
        // Startup, activation and the timer all land here: one throttle.
        assert!(!check(&mut model, 399.0, true));
        assert!(check(&mut model, 399.0, false));
        checked(&mut model, 399.5, None);
        assert!(check(&mut model, 400.0, true));
        checked(&mut model, 401.0, None);

        assert!(model.dispatch(Action::Mode { mode: Mode::Off }));
        assert_eq!(model.view().check_interval, None);
        assert!(!check(&mut model, 10_000.0, true));
        assert!(check(&mut model, 10_000.0, false));
        checked(&mut model, 10_001.0, Some(offer("42.8")));
        let view = model.view();
        assert_eq!(view.phase, Phase::Available);
        assert!(view.can_download && view.notice.is_none() && !view.start_download);
    }

    #[test]
    fn background_downloads_a_new_build_and_installs_only_after_restart() {
        let mut model = with_mode(None, None);
        assert!(check(&mut model, 100.0, true));
        checked(&mut model, 101.0, Some(offer("42.8")));
        let view = model.view();
        assert_eq!(view.phase, Phase::Downloading);
        assert!(view.start_download && view.notice.is_none());
        assert!(!view.can_restart && !view.can_check && view.download_url.is_none());

        assert!(model.dispatch(Action::Staged));
        let view = model.view();
        assert_eq!((view.phase, view.build), (Phase::Ready, "42.7"));
        assert!(view.can_restart && view.can_check && !view.can_download);
        assert_eq!(
            view.notice.as_deref(),
            Some("OK Player build 42.8 is ready. Closing the player installs it.")
        );

        // Later checks that find the same build keep the stage and never restart.
        assert!(check(&mut model, 2_000.0, true));
        checked(&mut model, 2_001.0, Some(offer("42.8")));
        let view = model.view();
        assert_eq!(view.phase, Phase::Ready);
        assert!(!view.start_download && !view.discard_stage && view.notice.is_none());
        assert!(check(&mut model, 3_000.0, true));
        assert!(model.dispatch(Action::CheckFailed {
            now: 3_001.0,
            detail: "Offline".into()
        }));
        assert_eq!(model.view().phase, Phase::Ready);
        assert!(!model.view().discard_stage);

        // Restart Now first asks the updater to re-check the channel.
        assert!(!model.dispatch(Action::Confirmed));
        assert!(model.dispatch(Action::Restart));
        let view = model.view();
        assert_eq!(view.phase, Phase::Confirming);
        assert!(!view.can_restart && !view.can_check);
        assert!(model.dispatch(Action::Confirmed));
        assert_eq!(model.view().phase, Phase::RestartPending);
        assert!(!model.dispatch(Action::Restart));
    }

    #[test]
    fn background_download_failure_is_reported_and_can_be_retried_or_skipped() {
        let mut model = with_mode(None, None);
        assert!(check(&mut model, 100.0, true));
        checked(&mut model, 101.0, Some(offer("42.8")));
        assert!(model.dispatch(Action::InstallFailed {
            detail: "Wrong signer".into()
        }));
        let view = model.view();
        assert_eq!(view.phase, Phase::InstallFailed);
        assert_eq!(
            view.problem,
            Some("Could not download the update. Wrong signer")
        );
        assert!(view.can_download && view.can_skip && !view.can_restart);
        assert!(!model.dispatch(Action::Staged));
    }

    #[test]
    fn a_stage_lost_before_restart_falls_back_to_a_fresh_download() {
        let mut model = with_mode(None, None);
        assert!(check(&mut model, 100.0, true));
        checked(&mut model, 101.0, Some(offer("42.8")));
        assert!(model.dispatch(Action::Staged));
        assert!(!model.dispatch(Action::InstallFailed {
            detail: "Not a download failure".into()
        }));
        assert!(model.dispatch(Action::StageLost {
            detail: "The updater stopped before the restart.".into()
        }));
        let view = model.view();
        assert_eq!(view.phase, Phase::InstallFailed);
        assert_eq!(
            view.problem,
            Some("The downloaded update was lost. The updater stopped before the restart.")
        );
        assert!(!view.can_restart && view.can_download);
        // A second report of the same loss is not a new event.
        assert!(!model.dispatch(Action::StageLost {
            detail: String::new()
        }));
        assert!(!model.dispatch(Action::Restart));
        // The next check finds the same build and downloads it again.
        assert!(check(&mut model, 1_000.0, true));
        checked(&mut model, 1_001.0, Some(offer("42.8")));
        assert!(model.view().start_download && !model.view().discard_stage);
    }

    #[test]
    fn ask_offers_the_download_and_stages_it_without_a_notice() {
        let mut model = with_mode(Some(Mode::Ask), None);
        assert!(check(&mut model, 100.0, true));
        checked(&mut model, 101.0, Some(offer("42.8")));
        let view = model.view();
        assert_eq!(view.phase, Phase::Available);
        assert!(view.can_download && !view.start_download && !view.can_restart);
        assert_eq!(
            view.notice.as_deref(),
            Some("OK Player build 42.8 is available in Settings → Updates.")
        );
        assert!(!model.dispatch(Action::Staged));
        assert!(model.dispatch(Action::Download));
        assert!(model.view().start_download);
        assert_eq!(model.view().phase, Phase::Downloading);
        assert!(model.dispatch(Action::Staged));
        let view = model.view();
        assert!(view.can_restart && view.notice.is_none());
    }

    #[test]
    fn switching_to_background_downloads_the_pending_offer() {
        let mut model = with_mode(Some(Mode::Ask), None);
        assert!(check(&mut model, 100.0, false));
        checked(&mut model, 101.0, Some(offer("42.8")));
        assert!(model.dispatch(Action::Mode {
            mode: Mode::Background
        }));
        assert!(model.view().start_download);
        assert_eq!(model.view().phase, Phase::Downloading);
    }

    #[test]
    fn a_newer_offer_or_a_channel_change_discards_the_superseded_stage() {
        let mut model = with_mode(None, None);
        assert!(check(&mut model, 100.0, true));
        checked(&mut model, 101.0, Some(offer("42.8")));
        assert!(model.dispatch(Action::Staged));

        assert!(check(&mut model, 2_000.0, true));
        checked(&mut model, 2_001.0, Some(offer("42.9")));
        let view = model.view();
        assert!(view.discard_stage && view.start_download);
        assert_eq!(view.phase, Phase::Downloading);
        assert_eq!(view.offer.map(|offer| offer.build.as_str()), Some("42.9"));
        assert!(model.dispatch(Action::Staged));
        assert_eq!(model.view().offer.map(|o| o.build.as_str()), Some("42.9"));

        // The feed withdrew the staged build.
        assert!(check(&mut model, 3_000.0, false));
        checked(&mut model, 3_001.0, None);
        assert!(model.view().discard_stage);
        assert_eq!(model.view().phase, Phase::Current);
        assert!(!model.dispatch(Action::Restart));

        assert!(check(&mut model, 4_000.0, false));
        checked(&mut model, 4_001.0, Some(offer("43.1")));
        assert!(model.dispatch(Action::Staged));
        assert!(model.dispatch(Action::Choose {
            channel: Channel::Stable
        }));
        let view = model.view();
        assert!(view.discard_stage && !view.can_restart);
        assert_eq!(view.phase, Phase::Idle);
    }

    #[test]
    fn background_never_downloads_into_a_copy_it_cannot_replace() {
        let mut settings = config(INSTALLED);
        settings.install.persistent_identity = false;
        let mut model = ZipUpdateLifecycle::new(settings);
        assert!(check(&mut model, 100.0, true));
        checked(&mut model, 101.0, Some(offer("42.8")));
        let view = model.view();
        assert_eq!(view.phase, Phase::Available);
        assert!(!view.start_download && !view.can_download && view.notice.is_some());
        assert!(view.download_url.is_some());
    }

    fn staged(mode: Option<Mode>) -> ZipUpdateLifecycle {
        let mut model = with_mode(mode, None);
        assert!(check(&mut model, 100.0, false));
        checked(&mut model, 101.0, Some(offer("42.8")));
        if model.view().phase == Phase::Available {
            assert!(model.dispatch(Action::Download));
        }
        assert!(model.dispatch(Action::Staged));
        model
    }

    #[test]
    fn a_stage_lost_during_a_check_does_not_come_back_as_ready() {
        // The same build comes back: it must download again, not show Restart Now.
        let mut model = staged(None);
        assert!(check(&mut model, 1_000.0, true));
        assert!(model.dispatch(Action::StageLost {
            detail: "The updater stopped before the restart.".into()
        }));
        assert_eq!(model.view().phase, Phase::Checking);
        checked(&mut model, 1_001.0, Some(offer("42.8")));
        let view = model.view();
        assert_eq!(view.phase, Phase::Downloading);
        assert!(view.start_download && !view.can_restart);

        // A failed check after the loss reports the failure, not a dead Ready.
        let mut model = staged(Some(Mode::Ask));
        assert!(check(&mut model, 1_000.0, false));
        assert!(model.dispatch(Action::StageLost {
            detail: "gone".into()
        }));
        assert!(model.dispatch(Action::CheckFailed {
            now: 1_001.0,
            detail: "Offline".into()
        }));
        let view = model.view();
        assert_eq!(view.phase, Phase::CheckFailed);
        assert!(!view.can_restart);
        assert!(!model.dispatch(Action::Restart));
    }

    #[test]
    fn restart_installs_only_a_release_the_channel_still_offers() {
        // Replaced after the download: no install, the stage is gone, check again.
        let mut model = staged(None);
        assert!(model.dispatch(Action::Restart));
        assert!(model.dispatch(Action::RestartRefused { withdrawn: false }));
        let view = model.view();
        assert_eq!(view.phase, Phase::Idle);
        assert!(view.recheck && !view.can_restart && view.offer.is_none());
        assert_eq!(
            view.notice.as_deref(),
            Some("Build 42.8 was replaced by a newer build. Checking again.")
        );
        assert!(!model.dispatch(Action::Confirmed));
        assert!(check(&mut model, 200.0, false));
        assert!(!model.view().recheck);
        checked(&mut model, 201.0, Some(offer("42.9")));
        assert_eq!(model.view().phase, Phase::Downloading);

        // Withdrawn from the channel.
        let mut model = staged(Some(Mode::Off));
        assert!(model.dispatch(Action::Restart));
        assert!(model.dispatch(Action::RestartRefused { withdrawn: true }));
        assert_eq!(
            model.view().notice.as_deref(),
            Some("Build 42.8 was withdrawn. OK Player stays on this version.")
        );
        assert!(!model.dispatch(Action::Restart));

        // No verdict (offline): the player stays open and the stage is kept.
        let mut model = staged(Some(Mode::Ask));
        assert!(model.dispatch(Action::Restart));
        assert!(model.dispatch(Action::ConfirmFailed {
            detail: "Offline".into()
        }));
        let view = model.view();
        assert_eq!(view.phase, Phase::Ready);
        assert!(view.can_restart);
        assert_eq!(
            view.message,
            "Could not confirm the update. Offline Restart Now tries again."
        );
        assert!(model.dispatch(Action::Restart));
        assert!(model.dispatch(Action::Confirmed));
        assert_eq!(model.view().phase, Phase::RestartPending);
    }

    #[test]
    fn a_stage_lost_while_confirming_or_after_a_retry_ends_restart() {
        // The updater exited while Restart Now waited for its re-check.
        let mut model = staged(None);
        assert!(model.dispatch(Action::Restart));
        assert!(model.dispatch(Action::StageLost {
            detail: "gone".into()
        }));
        let view = model.view();
        assert_eq!(view.phase, Phase::InstallFailed);
        assert!(!view.can_restart);
        assert!(!model.dispatch(Action::ConfirmFailed {
            detail: "Offline".into()
        }));
        assert!(!model.dispatch(Action::Confirmed));

        // A retry restored Ready, then the updater exited.
        let mut model = staged(None);
        assert!(model.dispatch(Action::Restart));
        assert!(model.dispatch(Action::ConfirmFailed {
            detail: "Offline".into()
        }));
        assert!(model.view().can_restart);
        assert!(model.dispatch(Action::StageLost {
            detail: "gone".into()
        }));
        assert!(!model.view().can_restart);
        assert!(!model.dispatch(Action::Restart));
    }

    #[test]
    fn a_mode_change_while_busy_applies_to_the_next_step_only() {
        // During a check: switching to Off means the result is offered, not downloaded.
        let mut model = with_mode(None, None);
        assert!(check(&mut model, 100.0, false));
        assert!(model.dispatch(Action::Mode { mode: Mode::Off }));
        assert_eq!(model.view().phase, Phase::Checking);
        checked(&mut model, 101.0, Some(offer("42.8")));
        assert_eq!(model.view().phase, Phase::Available);
        assert!(!model.view().start_download);

        // During a download: it still completes to Ready.
        let mut model = with_mode(None, None);
        assert!(check(&mut model, 100.0, false));
        checked(&mut model, 101.0, Some(offer("42.8")));
        assert!(model.dispatch(Action::Mode { mode: Mode::Off }));
        assert_eq!(model.view().phase, Phase::Downloading);
        assert!(!model.view().start_download);
        assert!(model.dispatch(Action::Staged));
        assert!(model.view().can_restart);

        // During Restart Now's confirmation: the install the user asked for goes on.
        assert!(model.dispatch(Action::Restart));
        assert!(model.dispatch(Action::Mode { mode: Mode::Ask }));
        assert_eq!(model.view().phase, Phase::Confirming);
        assert!(model.dispatch(Action::Confirmed));
        assert_eq!(model.view().phase, Phase::RestartPending);
        assert_eq!(model.view().preferences.mode, Some(Mode::Ask));
    }

    #[test]
    fn revalidation_accepts_only_the_exact_staged_release() {
        let staged = offer("42.8");
        assert_eq!(
            Revalidation::of(Some(&staged), &staged),
            Revalidation::Current
        );
        assert_eq!(Revalidation::of(None, &staged), Revalidation::Withdrawn);
        assert_eq!(
            Revalidation::of(Some(&offer("42.9")), &staged),
            Revalidation::Superseded
        );
        let republished = Offer {
            sha256: "b".repeat(64),
            ..offer("42.8")
        };
        assert_eq!(
            Revalidation::of(Some(&republished), &staged),
            Revalidation::Superseded
        );
        assert_eq!(
            [
                Revalidation::Current,
                Revalidation::Superseded,
                Revalidation::Withdrawn
            ]
            .map(Revalidation::line),
            ["confirmed", "superseded", "withdrawn"]
        );
    }
}
