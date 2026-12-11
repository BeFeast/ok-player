use std::time::{Instant, SystemTime};

use crate::signed_updates::Release;

use super::{Channel, FOCUS_THROTTLE};

/// The managed AppImage lifecycle. The shell runs the updater helper and
/// persists preferences, then reports those outcomes here.
pub struct AppImageUpdateLifecycle {
    channel: Channel,
    offer: Option<Release>,
    problem: Option<String>,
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
        match result {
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
            self.problem = result.err();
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
