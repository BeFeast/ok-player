use std::time::{Instant, SystemTime};

use crate::signed_updates::{Release, SAME_NUMBER, ends_offer};

use super::{Channel, FOCUS_THROTTLE};

/// The managed AppImage lifecycle. The shell runs the updater helper and
/// persists preferences, then reports those outcomes here.
pub struct AppImageUpdateLifecycle {
    channel: Channel,
    offer: Option<Release>,
    problem: Option<String>,
    /// This build has the number that the channel is at, and did not come from it.
    apart: bool,
    last_check: Option<SystemTime>,
    last_automatic: Option<Instant>,
    work: Option<AppImageWork>,
    skipped: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AppImageWork {
    Check,
    Install,
}

pub struct AppImageUpdateView {
    pub channel: Channel,
    pub last_check: Option<SystemTime>,
    pub status: String,
    pub can_configure: bool,
    pub can_check: bool,
    pub has_offer: bool,
    pub can_install: bool,
    pub can_skip: bool,
    pub install_label: &'static str,
}

impl AppImageUpdateLifecycle {
    pub fn new(channel: Channel) -> Self {
        Self {
            channel,
            offer: None,
            problem: None,
            apart: false,
            last_check: None,
            last_automatic: None,
            work: None,
            skipped: false,
        }
    }

    /// Persist the channel before changing the current view. A successful change calls for
    /// a fresh manual check.
    pub fn choose_channel(
        &mut self,
        channel: Channel,
        persist: impl FnOnce(Channel) -> Result<(), String>,
    ) -> bool {
        if self.work.is_some() || channel == self.channel {
            return false;
        }
        if let Err(problem) = persist(channel) {
            self.problem = Some(problem);
            return false;
        }
        self.channel = channel;
        self.offer = None;
        self.apart = false;
        self.last_check = None;
        self.skipped = false;
        true
    }

    pub fn start_check(&mut self, automatic: bool, now: Instant) -> Option<Channel> {
        if self.work.is_some() {
            return None;
        }
        if automatic {
            if self
                .last_automatic
                .is_some_and(|at| now.saturating_duration_since(at) < FOCUS_THROTTLE)
            {
                return None;
            }
            self.last_automatic = Some(now);
        }
        self.work = Some(AppImageWork::Check);
        self.problem = None;
        Some(self.channel)
    }

    /// Return the build to announce when a new, unskipped offer arrives.
    pub fn finish_check(
        &mut self,
        result: Result<Option<Release>, String>,
        skipped_build: Option<&str>,
        now: SystemTime,
    ) -> Option<String> {
        if self.work != Some(AppImageWork::Check) {
            return None;
        }
        self.work = None;
        self.last_check = Some(now);
        self.apart = matches!(&result, Err(problem) if problem == SAME_NUMBER);
        match result {
            Err(_) if self.apart => {
                self.offer = None;
                self.skipped = false;
                None
            }
            Ok(offer) => {
                self.skipped = offer.as_ref().is_some_and(|release| {
                    skipped_build.is_some_and(|build| build.trim() == release.build.to_string())
                });
                let notify = offer
                    .as_ref()
                    .filter(|release| !self.skipped && self.offer.as_ref() != Some(*release))
                    .map(|release| release.build.to_string());
                self.offer = offer;
                notify
            }
            Err(problem) => {
                self.problem = Some(problem);
                None
            }
        }
    }

    pub fn skip(&mut self, persist: impl FnOnce(Channel, &str) -> Result<(), String>) {
        if self.work.is_some() || self.skipped {
            return;
        }
        if let Some(offer) = &self.offer {
            match persist(self.channel, &offer.build.to_string()) {
                Ok(()) => self.skipped = true,
                Err(problem) => self.problem = Some(problem),
            }
        }
    }

    pub fn start_install(&mut self) -> Option<(Channel, String)> {
        if self.work.is_some() {
            return None;
        }
        let offer = self.offer.as_ref()?;
        self.work = Some(AppImageWork::Install);
        self.problem = None;
        Some((self.channel, offer.sha256.clone()))
    }

    pub fn finish_install(&mut self, result: Result<(), String>) {
        if self.work == Some(AppImageWork::Install) {
            self.work = None;
            let problem = result.err();
            if problem.as_deref().is_some_and(ends_offer) {
                self.offer = None;
                self.skipped = false;
            }
            self.apart = problem.as_deref() == Some(SAME_NUMBER);
            self.problem = problem.filter(|_| !self.apart);
        }
    }

    pub fn view(&self) -> AppImageUpdateView {
        let status = match (self.work, &self.problem, &self.offer) {
            (Some(AppImageWork::Check), _, _) => "Checking for updates…".to_owned(),
            (Some(AppImageWork::Install), _, _) => "Downloading and verifying update…".to_owned(),
            (_, Some(problem), _) => problem.clone(),
            (_, _, Some(offer)) => format!(
                "Available version {} · Build {}{}",
                offer.version,
                offer.build,
                if self.skipped { " (skipped)" } else { "" },
            ),
            _ if self.apart => format!(
                "This build did not come from the {} channel. The next update will appear here.",
                match self.channel {
                    Channel::Beta => "Beta",
                    Channel::Stable => "Stable",
                }
            ),
            _ if self.last_check.is_some() => "You’re up to date.".to_owned(),
            _ => "No update check yet.".to_owned(),
        };
        let idle = self.work.is_none();
        AppImageUpdateView {
            channel: self.channel,
            last_check: self.last_check,
            status,
            can_configure: idle,
            can_check: idle,
            has_offer: self.offer.is_some(),
            can_install: idle && self.offer.is_some(),
            can_skip: idle && self.offer.is_some() && !self.skipped,
            install_label: if self.skipped {
                "Install Anyway"
            } else {
                "Install & Relaunch"
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signed_updates::{ALREADY_CURRENT, CHANNEL_CHANGED, SUPERSEDED, WITHDRAWN};

    fn release(build: u32) -> Release {
        serde_json::from_value(serde_json::json!({
            "source": "fixture", "build": build, "version": format!("0.11.0-beta.0.{build}"),
            "filename": "fixture", "sha256": "digest", "size": 1, "schema": 1, "channel": "beta",
            "platform": "linux-appimage", "fingerprint": "fixture", "key": "fixture",
            "provenance_sha256": "fixture"
        }))
        .unwrap()
    }

    fn checked(
        updates: &mut AppImageUpdateLifecycle,
        result: Result<Option<Release>, String>,
    ) -> AppImageUpdateView {
        assert!(updates.start_check(false, Instant::now()).is_some());
        updates.finish_check(result, None, SystemTime::now());
        updates.view()
    }

    #[test]
    fn a_channel_at_the_number_of_another_build_is_no_failed_check_and_no_offer() {
        let calm =
            "This build did not come from the Beta channel. The next update will appear here.";
        let mut updates = AppImageUpdateLifecycle::new(Channel::Beta);
        assert!(checked(&mut updates, Ok(Some(release(101)))).can_install);

        let view = checked(&mut updates, Err(SAME_NUMBER.to_owned()));
        assert_eq!(view.status, calm);
        assert!(!view.has_offer && !view.can_install && view.can_check);
        assert!(updates.start_install().is_none());

        // A real failure is still one, and does not keep the calm words.
        let view = checked(&mut updates, Err("Offline".to_owned()));
        assert_eq!(view.status, "Offline");

        checked(&mut updates, Err(SAME_NUMBER.to_owned()));
        let view = checked(&mut updates, Ok(Some(release(102))));
        assert!(view.status.contains("Build 102") && view.can_install);

        let view = checked(&mut updates, Ok(None));
        assert_ne!(view.status, calm);
    }

    #[test]
    fn a_refused_install_takes_back_an_offer_that_the_channel_no_longer_has() {
        let refused = |problem: &str| {
            let mut updates = AppImageUpdateLifecycle::new(Channel::Beta);
            updates.start_check(false, Instant::now());
            updates.finish_check(Ok(Some(release(101))), Some("101"), SystemTime::now());
            assert_eq!(updates.view().install_label, "Install Anyway");
            assert!(updates.start_install().is_some());
            updates.finish_install(Err(problem.to_owned()));
            updates.view()
        };
        for problem in [ALREADY_CURRENT, CHANNEL_CHANGED, SUPERSEDED, WITHDRAWN] {
            let view = refused(problem);
            assert_eq!(view.status, problem);
            assert!(!view.has_offer && !view.can_install && !view.can_skip && view.can_check);
        }
        let view = refused(SAME_NUMBER);
        assert!(view.status.contains("did not come from the Beta channel"));
        assert!(!view.has_offer && !view.can_install);

        // The download can be tried again.
        let view = refused("Offline");
        assert_eq!(view.status, "Offline");
        assert!(view.can_install);
    }
}
