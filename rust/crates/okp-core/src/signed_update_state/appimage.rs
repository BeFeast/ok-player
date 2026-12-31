use std::time::{Instant, SystemTime};

use crate::signed_updates::Release;

use super::{Channel, FOCUS_THROTTLE, Mode};

/// The managed AppImage lifecycle. The shell runs the updater helper and
/// persists preferences, then reports those outcomes here.
///
/// With [`Mode::Background`] a newer build is downloaded at once and waits beside the
/// installed one. The last player that closes puts it in place.
pub struct AppImageUpdateLifecycle {
    channel: Channel,
    mode: Mode,
    offer: Option<Release>,
    problem: Option<String>,
    last_check: Option<SystemTime>,
    last_automatic: Option<Instant>,
    work: Option<AppImageWork>,
    skipped: bool,
    /// The digest of the build that is downloaded and waits.
    waiting: Option<String>,
    /// The digest of a build that did not get through its first start, and why. It is not asked for
    /// again before the player is opened anew.
    failed_start: Option<(String, String)>,
    /// The digest of a build whose download failed, and how often.
    failed_downloads: Option<(String, u8)>,
    /// The digest of a build that has gone in, and that the next start through the launcher tries.
    candidate: Option<String>,
    /// The launcher tries a build that went in at a close.
    watched: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AppImageWork {
    Check,
    Download,
    Install,
}

pub struct AppImageUpdateView {
    pub channel: Channel,
    pub mode: Mode,
    /// The build that is installed when the last player closes.
    pub at_close: Option<u64>,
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
    pub fn new(channel: Channel, mode: Mode) -> Self {
        Self {
            channel,
            mode,
            offer: None,
            problem: None,
            last_check: None,
            last_automatic: None,
            work: None,
            skipped: false,
            waiting: None,
            failed_start: None,
            failed_downloads: None,
            candidate: None,
            watched: true,
        }
    }

    /// Without a launcher that tries a new build, none goes in by itself.
    pub fn set_watched(&mut self, watched: bool) {
        self.watched = watched;
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Persist the mode before it counts. A download that is running goes on, and waits for a
    /// click when the mode is not `Background` any more.
    pub fn choose_mode(&mut self, mode: Mode, persist: impl FnOnce(Mode) -> Result<(), String>) {
        match persist(mode) {
            Ok(()) => self.mode = mode,
            Err(problem) => self.problem = Some(problem),
        }
    }

    /// Another player has chosen this mode, and it counts here too.
    pub fn follow_mode(&mut self, mode: Mode) {
        self.mode = mode;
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
        self.waiting = None;
        true
    }

    pub fn start_check(&mut self, automatic: bool, now: Instant) -> Option<Channel> {
        if self.work.is_some() || (automatic && self.mode == Mode::Off) {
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

    /// Return the build to announce when a new, unskipped offer arrives that nothing downloads.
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
                    .filter(|_| self.mode != Mode::Background)
                    .map(|release| release.build.to_string());
                self.offer = offer;
                if self.waiting != self.offer.as_ref().map(|release| release.sha256.clone()) {
                    self.waiting = None;
                }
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

    /// The channel and the digest of a build to download now, for the last player that closes.
    pub fn start_download(&mut self) -> Option<(Channel, String)> {
        if self.work.is_some()
            || self.skipped
            || self.waiting.is_some()
            || self.start_problem().is_some()
            || self.gave_up()
            || self.is_candidate()
            || self.mode != Mode::Background
        {
            return None;
        }
        let offer = self.offer.as_ref()?;
        self.work = Some(AppImageWork::Download);
        self.problem = None;
        Some((self.channel, offer.sha256.clone()))
    }

    /// The build was downloaded, and its first start did not go well.
    pub fn finish_start(&mut self, problem: String) {
        if self.work == Some(AppImageWork::Download) {
            self.work = None;
            let offer = self.offer.as_ref();
            self.failed_start = offer.map(|release| (release.sha256.clone(), problem));
        }
    }

    /// The build went in before, and this player was opened past the launcher.
    pub fn finish_candidate(&mut self) {
        if self.work == Some(AppImageWork::Download) {
            self.work = None;
            self.candidate = self.offer.as_ref().map(|release| release.sha256.clone());
        }
    }

    fn is_candidate(&self) -> bool {
        let offer = self.offer.as_ref();
        self.candidate.is_some() && self.candidate.as_ref() == offer.map(|it| &it.sha256)
    }

    /// What there is to say of the start of the build that is offered.
    fn start_problem(&self) -> Option<&String> {
        let offer = self.offer.as_ref()?;
        let (sha256, problem) = self.failed_start.as_ref()?;
        (*sha256 == offer.sha256).then_some(problem)
    }

    pub fn finish_download(&mut self, result: Result<(), String>) {
        if self.work != Some(AppImageWork::Download) {
            return;
        }
        self.work = None;
        match result {
            Ok(()) => self.waiting = self.offer.as_ref().map(|release| release.sha256.clone()),
            Err(problem) => {
                self.problem = Some(problem);
                if let Some(offer) = &self.offer {
                    let before = self.failed_downloads.take();
                    let before = before.filter(|(sha256, _)| *sha256 == offer.sha256);
                    let times = before.map_or(0, |(_, times)| times) + 1;
                    self.failed_downloads = Some((offer.sha256.clone(), times));
                }
            }
        }
    }

    /// The download has failed so often that it waits for the next start of the player.
    fn gave_up(&self) -> bool {
        const MOST: u8 = 3;
        let offer = self.offer.as_ref();
        let failed = self.failed_downloads.as_ref();
        offer
            .zip(failed)
            .is_some_and(|(offer, (sha256, times))| *sha256 == offer.sha256 && *times >= MOST)
    }

    /// The channel and the digest of what is to be put in place, when this player closes.
    pub fn at_close(&self) -> Option<(Channel, String)> {
        self.waits_for_close()
            .map(|release| (self.channel, release.sha256.clone()))
    }

    /// Skipping it, asking first and an install that is already on its way all end the wait.
    fn waits_for_close(&self) -> Option<&Release> {
        let release = self.offer.as_ref()?;
        (self.mode == Mode::Background
            && self.watched
            && !self.skipped
            && self.work != Some(AppImageWork::Install)
            && self.waiting.as_ref() == Some(&release.sha256))
        .then_some(release)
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
            (Some(AppImageWork::Download | AppImageWork::Install), _, _) => {
                "Downloading and verifying update…".to_owned()
            }
            (_, Some(problem), _) => problem.clone(),
            (_, _, Some(_)) if self.start_problem().is_some() => {
                self.start_problem().cloned().unwrap_or_default()
            }
            (_, _, Some(offer))
                if self.is_candidate() && self.mode == Mode::Background && !self.skipped =>
            {
                format!(
                    "Build {} is ready. It opens when you next start OK Player from its launcher.",
                    offer.build
                )
            }
            (_, _, Some(offer)) if self.waits_for_close().is_some() => format!(
                "Build {} is ready. It is installed when you close OK Player.",
                offer.build
            ),
            (_, _, Some(offer))
                if self.waiting.as_ref() == Some(&offer.sha256) && !self.watched =>
            {
                format!(
                    "Build {} is ready. Choose Install & Relaunch: the launcher you use does not update OK Player by itself.",
                    offer.build
                )
            }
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
            mode: self.mode,
            at_close: self
                .waits_for_close()
                .and_then(|release| release.build.number()),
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

    fn release(build: u64) -> Release {
        serde_json::from_value(serde_json::json!({
            "source": "fixture", "build": build, "version": format!("0.11.0-beta.0.{build}"),
            "filename": "fixture", "sha256": format!("digest-{build}"), "size": 1, "schema": 1,
            "channel": "beta", "platform": "linux-appimage", "key": "fixture",
            "fingerprint": "fixture", "provenance_sha256": "fixture"
        }))
        .unwrap()
    }

    fn found(mode: Mode, build: u64) -> (AppImageUpdateLifecycle, Option<String>) {
        let mut updates = AppImageUpdateLifecycle::new(Channel::Beta, mode);
        let said = check(&mut updates, Some(build));
        (updates, said)
    }

    fn check(updates: &mut AppImageUpdateLifecycle, build: Option<u64>) -> Option<String> {
        updates.start_check(false, Instant::now()).unwrap();
        updates.finish_check(Ok(build.map(release)), None, SystemTime::now())
    }

    #[test]
    fn a_build_that_did_not_start_is_not_asked_for_again_until_the_next_one() {
        let (mut updates, _) = found(Mode::Background, 185);
        assert!(updates.start_download().is_some());
        updates.finish_start("Build 185 does not start.".to_owned());
        for _ in 0..2 {
            assert_eq!(updates.view().status, "Build 185 does not start.");
            assert_eq!(updates.start_download(), None);
            assert_eq!(updates.at_close(), None);
            check(&mut updates, Some(185));
        }
        assert!(updates.view().can_install, "the viewer may still insist");
        check(&mut updates, Some(186));
        assert_eq!(updates.start_download().unwrap().1, "digest-186");
    }

    #[test]
    fn a_download_that_fails_again_and_again_waits_for_the_next_start() {
        let (mut updates, _) = found(Mode::Background, 185);
        for _ in 0..3 {
            assert!(updates.start_download().is_some());
            updates.finish_download(Err("Offline".to_owned()));
            check(&mut updates, Some(185));
        }
        assert_eq!(updates.start_download(), None);
        check(&mut updates, Some(186));
        assert!(updates.start_download().is_some(), "another build");
    }

    #[test]
    fn a_build_that_waits_for_the_launcher_is_not_asked_for_again() {
        let (mut updates, _) = found(Mode::Background, 185);
        assert!(updates.start_download().is_some());
        updates.finish_candidate();
        check(&mut updates, Some(185));
        assert_eq!(updates.start_download(), None);
        assert_eq!(updates.at_close(), None);
        let status = updates.view().status;
        assert!(status.contains("from its launcher"), "{status}");
        // The next start does not open it when the viewer does not want that any more.
        for mode in [Mode::Ask, Mode::Off] {
            updates.choose_mode(mode, |_| Ok(()));
            let status = updates.view().status;
            assert!(status.starts_with("Available version"), "{status}");
        }
        updates.choose_mode(Mode::Background, |_| Ok(()));
        assert!(updates.view().status.contains("from its launcher"));
        updates.skip(|_, _| Ok(()));
        let status = updates.view().status;
        assert!(status.ends_with("(skipped)"), "{status}");
        check(&mut updates, Some(186));
        assert!(updates.start_download().is_some());
    }

    #[test]
    fn nothing_goes_in_by_itself_when_nobody_would_see_it_fail() {
        let (mut updates, _) = found(Mode::Background, 185);
        updates.set_watched(false);
        assert!(updates.start_download().is_some());
        updates.finish_download(Ok(()));
        assert_eq!(updates.at_close(), None);
        let status = updates.view().status;
        assert!(status.contains("Choose Install & Relaunch"), "{status}");
        updates.set_watched(true);
        assert!(updates.at_close().is_some());
    }

    #[test]
    fn a_newer_build_is_downloaded_and_waits_for_the_close() {
        let (mut updates, said) = found(Mode::Background, 185);
        assert_eq!(said, None);
        assert_eq!(updates.at_close(), None);
        assert_eq!(
            updates.start_download(),
            Some((Channel::Beta, "digest-185".to_owned()))
        );
        assert_eq!(updates.at_close(), None);
        updates.finish_download(Ok(()));
        assert_eq!(updates.view().at_close, Some(185));
        assert_eq!(
            updates.view().status,
            "Build 185 is ready. It is installed when you close OK Player."
        );
        assert_eq!(
            updates.at_close(),
            Some((Channel::Beta, "digest-185".to_owned()))
        );

        // The same one again is not downloaded again, a newer one is, and it replaces this one.
        check(&mut updates, Some(185));
        assert_eq!(updates.start_download(), None);
        assert_eq!(updates.view().at_close, Some(185));
        check(&mut updates, Some(186));
        assert_eq!(updates.at_close(), None);
        assert_eq!(updates.start_download().unwrap().1, "digest-186");
        updates.finish_download(Err("Offline".to_owned()));
        assert_eq!(updates.view().status, "Offline");
        assert_eq!(updates.at_close(), None);
        // The next check tries again.
        check(&mut updates, Some(186));
        assert!(updates.start_download().is_some());
        updates.finish_download(Ok(()));
        // It was taken back.
        check(&mut updates, None);
        assert_eq!(updates.at_close(), None);
    }

    #[test]
    fn nothing_is_downloaded_or_installed_that_was_not_wanted() {
        let (mut updates, said) = found(Mode::Ask, 185);
        assert_eq!(said.as_deref(), Some("185"));
        assert_eq!(updates.start_download(), None);
        assert!(updates.start_check(true, Instant::now()).is_some());

        let mut off = AppImageUpdateLifecycle::new(Channel::Beta, Mode::Off);
        assert!(off.start_check(true, Instant::now()).is_none());
        assert_eq!(check(&mut off, Some(185)).as_deref(), Some("185"));
        assert_eq!(off.start_download(), None);

        for unwanted in [
            |it: &mut AppImageUpdateLifecycle| it.skip(|_, _| Ok(())),
            |it: &mut AppImageUpdateLifecycle| it.choose_mode(Mode::Ask, |_| Ok(())),
            |it: &mut AppImageUpdateLifecycle| drop(it.start_install()),
            |it: &mut AppImageUpdateLifecycle| {
                assert!(it.choose_channel(Channel::Stable, |_| Ok(())));
            },
        ] {
            let (mut updates, _) = found(Mode::Background, 185);
            updates.start_download().unwrap();
            updates.finish_download(Ok(()));
            assert!(updates.at_close().is_some());
            unwanted(&mut updates);
            assert_eq!(updates.at_close(), None);
        }
    }
}
