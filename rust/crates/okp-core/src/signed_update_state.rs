//! Lifecycle and presentation for the signed ZIP and AppImage delivery lanes.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

#[cfg(feature = "signed-updates")]
mod appimage;
#[cfg(feature = "signed-updates")]
pub use appimage::{AppImageUpdateLifecycle, AppImageUpdateView};

pub const ORIGIN: &str = "https://updates.befeast.com";
pub const MAC_FEED_PATH: &str = "ok-player/macos";
pub(crate) const MAC_ZIP_NAME: &str = "ok-player-macos-arm64.zip";
pub const CHECK_INTERVAL: Duration = Duration::from_secs(28 * 60);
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

#[derive(Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct Preferences {
    pub channel: Channel,
    pub automatic: Option<bool>,
    pub skipped_beta: Option<String>,
    pub skipped_stable: Option<String>,
}

impl Preferences {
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
    Installing,
    RestartPending,
    InstallFailed,
}

impl Phase {
    fn busy(self) -> bool {
        matches!(
            self,
            Self::Checking | Self::Installing | Self::RestartPending
        )
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    Check { now: f64, automatic: bool },
    Choose { channel: Channel },
    Automatic { enabled: bool },
    Skip,
    Checked { now: f64, offer: Option<Offer> },
    CheckFailed { now: f64, detail: String },
    Install,
    InstallFailed { detail: String },
    ReadyToRelaunch,
    RelaunchFailed { now: f64, detail: String },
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
    pub can_check: bool,
    pub can_install: bool,
    pub can_skip: bool,
    pub can_configure: bool,
    pub skipped: bool,
    pub notify: bool,
}

pub struct ZipUpdateLifecycle {
    config: Config,
    install_kind: InstallKind,
    origin: String,
    phase: Phase,
    offer: Option<Offer>,
    problem: Option<String>,
    last_check: Option<f64>,
    last_automatic: Option<f64>,
    automatic_check: bool,
    last_notified: Option<String>,
    notify: bool,
}

impl ZipUpdateLifecycle {
    pub fn new(config: Config) -> Self {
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
            problem: None,
            last_check: None,
            last_automatic: None,
            automatic_check: false,
            last_notified: None,
            notify: false,
        }
    }

    fn can_check(&self) -> bool {
        self.config.install.updater_present && !self.phase.busy()
    }

    fn can_install(&self) -> bool {
        let install = &self.config.install;
        let install_enabled = if install.fixture_port.is_some() {
            install.fixture_install
        } else {
            self.install_kind == InstallKind::Managed
        };
        install.updater_present && install_enabled && self.offer.is_some() && !self.phase.busy()
    }

    pub fn dispatch(&mut self, action: Action) -> bool {
        let preferences = &self.config.preferences;
        self.notify = false;
        match action {
            Action::Check { now, automatic } if self.can_check() => {
                if automatic {
                    if !preferences.automatic.unwrap_or(true)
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
            Action::Choose { channel } if self.can_check() && channel != preferences.channel => {
                self.config.preferences.channel = channel;
                self.phase = Phase::Idle;
                self.offer = None;
                self.problem = None;
                self.last_check = None;
                self.last_automatic = None;
                self.last_notified = None;
            }
            Action::Automatic { enabled } if self.config.install.updater_present => {
                self.config.preferences.automatic = Some(enabled);
            }
            Action::Checked { now, offer } if self.phase == Phase::Checking => {
                if offer.as_ref().is_some_and(|offer| !offer.valid()) {
                    self.fail_check(now, "The updater returned an invalid ZIP offer.");
                    return true;
                }
                self.last_check = Some(now);
                self.phase = if let Some(offer) = &offer {
                    if self.config.preferences.skipped().as_ref() == Some(&offer.build) {
                        Phase::Skipped
                    } else {
                        self.notify = self.automatic_check
                            && self.last_notified.as_ref() != Some(&offer.build);
                        self.last_notified = Some(offer.build.clone());
                        Phase::Available
                    }
                } else {
                    self.last_notified = None;
                    Phase::Current
                };
                self.offer = offer;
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
            Action::Install if self.can_install() => {
                self.phase = Phase::Installing;
                self.problem = None;
            }
            Action::InstallFailed { detail } if self.phase == Phase::Installing => {
                self.phase = Phase::InstallFailed;
                self.problem = Some(failure("Could not install the update", &detail));
            }
            Action::ReadyToRelaunch if self.phase == Phase::Installing => {
                self.phase = Phase::RestartPending;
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
            Phase::Installing => "Downloading and verifying the update…".into(),
            Phase::RestartPending => "Relaunching to finish the update…".into(),
        };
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
                .filter(|_| !self.phase.busy())
                .map(|offer| format!("{}/{}", self.origin, offer.key)),
            last_check: self.last_check,
            phase: self.phase,
            message,
            problem: self.problem.as_deref(),
            offer: self.offer.as_ref(),
            can_check: self.can_check(),
            can_install: self.can_install(),
            can_skip: self.skippable(),
            can_configure: config.install.updater_present,
            skipped: self.skipped(),
            notify: self.notify,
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

    #[test]
    fn failed_refresh_revokes_download_and_preserves_running_identity() {
        let mut model = ZipUpdateLifecycle::new(config("/Users/test/Applications/OK Player.app"));
        assert!(check(&mut model, 1.0, false));
        assert_eq!(model.view().phase, Phase::Checking);
        assert!(!model.view().can_check);
        assert!(!model.dispatch(Action::Choose {
            channel: Channel::Stable
        }));
        checked(&mut model, 2.0, Some(offer("42.8")));
        assert!(model.view().can_install);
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
        assert!(view.can_check && !view.can_install && !view.can_skip);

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
        assert!(!model.dispatch(Action::Install));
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
        assert!(model.view().notify && model.view().can_skip);

        assert!(model.dispatch(Action::Choose {
            channel: Channel::Beta
        }));
        assert!(check(&mut model, 5.0, true));
        checked(&mut model, 6.0, Some(offer("42.8")));
        assert_eq!(model.view().phase, Phase::Skipped);
        assert!(!model.view().notify);
        assert!(!check(&mut model, 7.0, true));
        assert!(check(&mut model, 7.0, false));
        checked(&mut model, 8.0, Some(offer("42.9")));
        assert_eq!(model.view().phase, Phase::Available);
    }

    #[test]
    fn managed_bundle_relaunches_without_claiming_the_offered_build_is_running() {
        let mut model = ZipUpdateLifecycle::new(config("/Users/test/Applications/OK Player.app"));
        assert!(check(&mut model, 1.0, false));
        checked(&mut model, 2.0, Some(offer("42.8")));
        assert!(model.dispatch(Action::Install));
        assert!(!model.view().can_check && model.view().download_url.is_none());
        assert!(model.dispatch(Action::InstallFailed {
            detail: "Wrong signer".into()
        }));
        assert!(model.view().can_install);
        assert!(model.dispatch(Action::Install));
        assert!(model.dispatch(Action::ReadyToRelaunch));
        let view = model.view();
        assert_eq!((view.phase, view.build), (Phase::RestartPending, "42.7"));
        assert!(!view.can_install && !view.can_check && !view.can_skip);
    }

    #[test]
    fn rejects_malformed_zip_offer_before_exposing_a_download() {
        let mut model = ZipUpdateLifecycle::new(config("/Users/test/Applications/OK Player.app"));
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
            assert!(view.can_check && !view.can_install && !view.can_skip);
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
        assert!(view.can_check && !view.can_install);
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
            assert!(!model.view().can_install);
            assert!(!model.dispatch(Action::Install));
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
        assert!(!model.view().can_install);
        assert!(!model.dispatch(Action::Install));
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
}
