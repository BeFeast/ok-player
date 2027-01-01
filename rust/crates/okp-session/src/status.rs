//! The status surface over the video, and the short notices a shell shows as
//! toasts.
//!
//! The surface says what covers the video now: nothing, a loading indicator
//! while a source opens, a buffering indicator while libmpv waits for its
//! cache, or a failure card for a source that did not play. The card's
//! classification, wording and actions are the core's (`playback_failure`,
//! `network_media`), so every shell shows the same card. A shell asks for the
//! surface with the `status_surface` query after each drained batch.
//!
//! A notice is one line confirming what a command changed (volume, speed,
//! subtitle delay, a track, a relative seek), a resume, or an Up Next edit,
//! worded with the core's readouts. The session queues it as a `notice` event
//! and the shell shows the text.

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use okp_core::network_media::{
    self, LOAD_FAILURE_ACTIONS, LoadFailureAction, LoadFailureSource, SIGN_IN_FAILURE_ACTIONS,
};
use okp_core::playback_failure::{
    self, CodecEnvironment, PlaybackFailureDiagnostic, PlaybackFailureKind,
};
use okp_core::player::{PlaybackSnapshot, TrackInfo, TrackKind as CoreTrackKind};
use okp_core::playlist::PlaylistItem;
use okp_core::volume::{self, VolumeState};
use okp_core::youtube_access::AccessStep;
use okp_core::{seek_readout, subtitle_delay, time_code, track_label};
use okp_mpv::EndFileReason;
use serde::{Deserialize, Serialize};

use crate::protocol::{
    Command, DispatchResult, MediaSource, PlaylistAction, QueueMode, SeekMode, SessionSnapshot,
    Status, TrackKind,
};
use crate::transport::format_speed;

/// What covers the video.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum StatusSurface {
    /// Nothing: the video, or the shell's idle screen, shows.
    Clear {},
    /// A source is opening; `label` names it (`Opening film.mkv`).
    Loading { label: String },
    /// The current phase of opening an online source.
    UrlOpening { view: UrlOpenView },
    /// Playback waits for libmpv's cache to refill. `percent` is how far it has
    /// refilled towards resuming, when libmpv reports it; `label` is the line
    /// to show (`Buffering 45%`).
    Buffering { percent: Option<u8>, label: String },
    /// The current source did not play.
    Failed { card: FailureCard },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UrlOpenStep {
    /// The first open on a fresh profile waits for the player's own `yt-dlp`
    /// and Deno to download (#1230, #1250).
    InstallingTools {},
    Resolve {
        access: AccessStep,
    },
    GettingDirect {},
    WaitingForVerification {},
    VerificationTimedOut {},
    CheckingSignIn {},
    OpeningStream {},
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UrlOpenProgress {
    pub request_id: u64,
    pub step: UrlOpenStep,
    pub attempt: Option<usize>,
    /// Upper bound for this open. Recovery steps may be skipped when their
    /// verification or sign-in material is unavailable.
    pub max_attempts: Option<usize>,
    pub started_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UrlOpenView {
    pub progress: UrlOpenProgress,
    pub label: String,
    pub elapsed_seconds: u64,
    pub highlight: bool,
    pub title: Option<String>,
    pub thumbnail_url: Option<String>,
    pub cancel_label: String,
}

#[derive(Debug)]
pub(crate) struct TimedUrlStep {
    pub progress: UrlOpenProgress,
    started: Instant,
}

impl TimedUrlStep {
    pub fn new(request_id: u64, step: UrlOpenStep, attempts: Option<(usize, usize)>) -> Self {
        Self {
            progress: UrlOpenProgress {
                request_id,
                step,
                attempt: attempts.map(|(attempt, _)| attempt),
                max_attempts: attempts.map(|(_, max)| max),
                started_at_unix_ms: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis()
                    .try_into()
                    .unwrap_or(u64::MAX),
            },
            started: Instant::now(),
        }
    }
}

#[derive(Debug)]
struct UrlOpenStatus {
    step: TimedUrlStep,
    title: Option<String>,
    thumbnail_url: Option<String>,
}

impl UrlOpenStep {
    /// Human-readable label for this open stage, shared across shells (#1250).
    #[must_use]
    pub fn progress_label(self, attempt: Option<usize>, max_attempts: Option<usize>) -> String {
        let (label, recovery) = self.label_and_recovery(attempt, max_attempts);
        match (recovery, attempt, max_attempts) {
            (true, Some(attempt), Some(max)) => format!("{label} (attempt {attempt} of {max})…"),
            _ => format!("{label}…"),
        }
    }

    fn label_and_recovery(
        self,
        attempt: Option<usize>,
        max_attempts: Option<usize>,
    ) -> (&'static str, bool) {
        match self {
            UrlOpenStep::Resolve {
                access: AccessStep::Default,
            } => ("Getting stream addresses", false),
            UrlOpenStep::InstallingTools {} => {
                ("Downloading yt-dlp and Deno for the first web link", false)
            }
            UrlOpenStep::GettingDirect {} => ("Getting stream addresses (direct)", false),
            UrlOpenStep::Resolve {
                access: AccessStep::JsRuntime | AccessStep::AlternativeClients,
            } => ("YouTube asked for verification — trying another way", true),
            UrlOpenStep::WaitingForVerification {} => ("Waiting for YouTube verification", true),
            UrlOpenStep::VerificationTimedOut {} => (
                "YouTube verification took too long — trying another way",
                true,
            ),
            UrlOpenStep::Resolve {
                access: AccessStep::PoToken,
            } => ("Trying with YouTube verification", true),
            // A connected account uses its saved session on the first and only
            // attempt. Only a later fallback is a recovery step.
            UrlOpenStep::CheckingSignIn {}
            | UrlOpenStep::Resolve {
                access: AccessStep::SignedIn,
            } if (attempt, max_attempts) == (Some(1), Some(1)) => ("Opening video", false),
            UrlOpenStep::CheckingSignIn {} => ("Checking your YouTube sign-in", true),
            UrlOpenStep::Resolve {
                access: AccessStep::SignedIn,
            } => ("Trying with your YouTube sign-in", true),
            UrlOpenStep::OpeningStream {} => ("Opening the stream", false),
        }
    }
}

impl UrlOpenStatus {
    fn view(&self) -> UrlOpenView {
        let progress = &self.step.progress;
        let (_, recovery) = progress
            .step
            .label_and_recovery(progress.attempt, progress.max_attempts);
        let label = progress
            .step
            .progress_label(progress.attempt, progress.max_attempts);
        let elapsed_seconds = self.step.started.elapsed().as_secs();
        UrlOpenView {
            progress: progress.clone(),
            label,
            elapsed_seconds,
            highlight: recovery && elapsed_seconds >= 3,
            title: self.title.clone(),
            thumbnail_url: self.thumbnail_url.clone(),
            cancel_label: "Cancel".to_owned(),
        }
    }
}

/// A failed load, as the core classifies and words it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FailureCard {
    pub kind: FailureKind,
    pub title: String,
    pub message: String,
    /// A local path or stream category and a short reason for Copy details.
    pub detail: String,
    /// What Retry opens again.
    pub source: MediaSource,
    /// The card's buttons, left to right.
    pub actions: Vec<FailureActionView>,
}

/// `playback_failure::PlaybackFailureKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    /// The file needs a codec the engine does not have.
    MissingCodec,
    /// Video output could not start.
    Renderer,
    /// Anything else: a missing file, a refused stream.
    Application,
    /// YouTube needs the player's own YouTube sign-in (#1117).
    SignInRequired,
}

/// `network_media::LoadFailureAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureAction {
    /// Open the card's `source` again.
    Retry,
    /// Choose another source.
    OpenAnother,
    /// Copy the card's `detail`.
    CopyDetails,
    /// Open the player's own YouTube sign-in, then retry the card's `source`.
    SignInToYoutube,
}

/// One button of the failure card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FailureActionView {
    pub action: FailureAction,
    pub label: String,
}

impl From<PlaybackFailureKind> for FailureKind {
    fn from(kind: PlaybackFailureKind) -> Self {
        match kind {
            PlaybackFailureKind::MissingCodec => Self::MissingCodec,
            PlaybackFailureKind::Renderer => Self::Renderer,
            PlaybackFailureKind::Application => Self::Application,
            PlaybackFailureKind::SignInRequired => Self::SignInRequired,
        }
    }
}

impl From<LoadFailureAction> for FailureAction {
    fn from(action: LoadFailureAction) -> Self {
        match action {
            LoadFailureAction::Retry => Self::Retry,
            LoadFailureAction::OpenAnother => Self::OpenAnother,
            LoadFailureAction::CopyDetails => Self::CopyDetails,
            LoadFailureAction::SignInToYoutube => Self::SignInToYoutube,
        }
    }
}

impl FailureCard {
    /// The card for `source` failing with `diagnostic`.
    #[must_use]
    pub fn new(source: &PlaylistItem, diagnostic: &PlaybackFailureDiagnostic) -> Self {
        let detail = match source {
            PlaylistItem::Local(path) => network_media::failure_detail(
                &LoadFailureSource::local(path.clone()),
                &diagnostic.detail,
            ),
            PlaylistItem::Url(url) => network_media::stream_failure_summary(url, diagnostic),
        };
        Self {
            kind: diagnostic.kind.into(),
            title: diagnostic.title.clone(),
            message: diagnostic.message.clone(),
            detail,
            source: MediaSource::from_item(source),
            actions: match diagnostic.kind {
                PlaybackFailureKind::SignInRequired => SIGN_IN_FAILURE_ACTIONS,
                _ => LOAD_FAILURE_ACTIONS,
            }
            .iter()
            .map(|&action| FailureActionView {
                action: action.into(),
                label: action.label().to_owned(),
            })
            .collect(),
        }
    }
}

/// The core's diagnosis of an end of file that carried an error: the same
/// ends `reconcile::endfile_error` reports.
pub(crate) fn diagnose_end(
    reason: EndFileReason,
    messages: &[String],
) -> Option<PlaybackFailureDiagnostic> {
    match reason {
        EndFileReason::Error(code) | EndFileReason::Unknown(code) => Some(
            playback_failure::diagnose_mpv_failure(code, messages, CodecEnvironment::System),
        ),
        EndFileReason::Eof => {
            playback_failure::diagnose_mpv_eof(messages, CodecEnvironment::System)
        }
        _ => None,
    }
}

/// What the surface needs besides the snapshot: the current source's failure
/// and libmpv's buffering progress.
#[derive(Debug, Default)]
pub(crate) struct StatusState {
    failure: Option<FailureCard>,
    buffering_percent: Option<u8>,
    wait_deadline: Option<Instant>,
    url_open: Option<UrlOpenStatus>,
}

impl StatusState {
    /// An accepted open or close: an earlier failure no longer applies.
    pub(crate) fn begin_source(&mut self) {
        self.failure = None;
        self.wait_deadline = None;
        self.buffering_percent = None;
        self.url_open = None;
    }

    pub(crate) fn begin_url_open(&mut self, step: TimedUrlStep, thumbnail_url: Option<String>) {
        self.url_open = Some(UrlOpenStatus {
            step,
            title: None,
            thumbnail_url,
        });
    }

    pub(crate) fn is_url_open(&self, request_id: u64) -> bool {
        self.url_open_request_id() == Some(request_id)
    }

    pub(crate) fn url_open_request_id(&self) -> Option<u64> {
        self.url_open
            .as_ref()
            .map(|open| open.step.progress.request_id)
    }

    pub(crate) fn url_open_step(&self) -> Option<UrlOpenStep> {
        self.url_open.as_ref().map(|open| open.step.progress.step)
    }

    pub(crate) fn url_step(&mut self, step: TimedUrlStep) {
        if let Some(open) = &mut self.url_open {
            open.step = step;
        }
    }

    pub(crate) fn url_title(&mut self, title: String) {
        if let Some(open) = &mut self.url_open {
            open.title = Some(title);
        }
    }

    /// The current source, `source`, did not play.
    pub(crate) fn failed(&mut self, source: &PlaylistItem, diagnostic: &PlaybackFailureDiagnostic) {
        self.url_open = None;
        self.failure = Some(FailureCard::new(source, diagnostic));
    }

    /// The engine's latest buffering progress.
    pub(crate) fn observe(&mut self, buffering_percent: Option<i64>) {
        self.buffering_percent =
            buffering_percent.map(|percent| u8::try_from(percent.clamp(0, 100)).unwrap_or(100));
    }

    /// mpv may block on a remote seek or the first decoded packet without
    /// setting paused-for-cache. Schedule one wake even if the demuxer goes
    /// completely quiet. Quick seeks should not flash a progress panel.
    pub(crate) fn network_wait(
        &mut self,
        current: &mut SessionSnapshot,
        waiting: bool,
        now: Instant,
    ) -> Option<Instant> {
        let playing = current.status == Status::Playing && self.failure.is_none();
        current.buffering &= playing;
        if !playing
            || !waiting
            || current.buffering
            || !matches!(current.source.as_ref(), Some(source) if source.kind == crate::protocol::SourceKind::Url)
        {
            self.wait_deadline = None;
            return None;
        }
        let deadline = *self
            .wait_deadline
            .get_or_insert_with(|| now + std::time::Duration::from_millis(300));
        if now < deadline {
            return Some(deadline);
        }
        // A completed cache fill does not measure progress to a new keyframe.
        self.buffering_percent = None;
        current.buffering = true;
        None
    }

    /// The surface for `snapshot`.
    #[must_use]
    pub(crate) fn surface(&self, snapshot: &SessionSnapshot) -> StatusSurface {
        if let Some(card) = self.failure.as_ref() {
            return StatusSurface::Failed { card: card.clone() };
        }
        if snapshot.status == Status::Opening
            && let Some(open) = self.url_open.as_ref()
        {
            return StatusSurface::UrlOpening { view: open.view() };
        }
        StatusSurface::project(snapshot, self.failure.as_ref(), self.buffering_percent)
    }
}

impl StatusSurface {
    /// The surface for `snapshot`, given the current source's `failure` and
    /// libmpv's `buffering_percent`: a failure wins, then an opening source,
    /// then a cache stall of loaded media.
    #[must_use]
    pub fn project(
        snapshot: &SessionSnapshot,
        failure: Option<&FailureCard>,
        buffering_percent: Option<u8>,
    ) -> Self {
        if let Some(card) = failure {
            return Self::Failed { card: card.clone() };
        }
        match (snapshot.status, &snapshot.source) {
            (Status::Opening, Some(source)) => Self::Loading {
                label: match source.to_item() {
                    PlaylistItem::Url(url) if okp_core::jellyfin::is_direct_play(&url) => {
                        "Opening Jellyfin stream".to_owned()
                    }
                    PlaylistItem::Url(_) => "Opening the stream".to_owned(),
                    item @ PlaylistItem::Local(_) => {
                        format!("Opening {}", crate::session::source_title(&item))
                    }
                },
            },
            (Status::Playing, Some(_)) if snapshot.buffering => Self::Buffering {
                percent: buffering_percent,
                label: okp_core::network_wait::buffering_label(buffering_percent.map(i64::from)),
            },
            _ => Self::Clear {},
        }
    }
}

const MUTED: &str = "Muted";

/// The notice for `command`, which the engine just accepted; `state` is the
/// core state it was accepted in.
pub(crate) fn command_notice(command: &Command, state: &PlaybackSnapshot) -> Option<String> {
    match command {
        Command::SetVolume { volume } => Some(volume_notice(*volume, state.mute)),
        Command::SetMute { muted: true } => Some(MUTED.to_owned()),
        Command::SetMute { muted: false } => Some(volume_notice(
            state.volume.unwrap_or(volume::DEFAULT_RESTORE_VOLUME),
            false,
        )),
        Command::SetSpeed { speed } => Some(format!("Speed {}", format_speed(*speed))),
        Command::SetSubtitleDelay { seconds } => Some(format!(
            "Subtitle delay: {}",
            subtitle_delay::format_label(*seconds)
        )),
        Command::SelectTrack { kind, id } => Some(track_notice(*kind, *id, &state.tracks)),
        Command::Seek {
            seconds,
            mode: SeekMode::Relative,
            ..
        } => state.time_pos.map(|position| {
            let target =
                seek_readout::seek_target(position, *seconds, state.duration.unwrap_or(0.0));
            seek_readout::format_readout(target, None)
        }),
        _ => None,
    }
}

/// `Volume 85%`, or `Muted` at 0 % or under libmpv's own mute flag, as the
/// volume control reads.
fn volume_notice(level: f64, mute_flag: bool) -> String {
    let mut state = VolumeState::new(volume::DEFAULT_RESTORE_VOLUME);
    state.set_level(level);
    if mute_flag || state.is_muted() {
        MUTED.to_owned()
    } else {
        format!("Volume {}", state.readout())
    }
}

/// `Audio: English`, `Subtitles: Commentary`, `Subtitles off`.
fn track_notice(kind: TrackKind, id: Option<i64>, tracks: &[TrackInfo]) -> String {
    let (prefix, core_kind) = match kind {
        TrackKind::Audio => ("Audio", CoreTrackKind::Audio),
        TrackKind::Subtitle => ("Subtitles", CoreTrackKind::Subtitle),
    };
    let Some(id) = id else {
        return format!("{prefix} off");
    };
    let track = tracks
        .iter()
        .find(|track| track.kind == core_kind && track.id == id);
    let name = track_label::primary_track_name(
        id,
        track.and_then(|track| track.title.as_deref()),
        track.and_then(|track| track.lang.as_deref()),
    );
    format!("{prefix}: {name}")
}

/// The notice for media that started from its remembered position.
pub(crate) fn resumed_notice(position: f64) -> String {
    format!("Resumed at {}", time_code::format_clock(position))
}

/// The notice for a playlist command and how the session answered it: what an
/// Up Next edit did.
pub(crate) fn playlist_notice(action: &PlaylistAction, result: &DispatchResult) -> Option<String> {
    if !matches!(result, DispatchResult::Applied {}) {
        return None;
    }
    match action {
        PlaylistAction::Queue {
            mode: QueueMode::Append,
            ..
        } => Some("Added to Up Next".to_owned()),
        PlaylistAction::Queue {
            mode: QueueMode::PlayNext,
            ..
        }
        | PlaylistAction::PlayNext { .. } => Some("Plays next".to_owned()),
        PlaylistAction::SetRepeat { mode } => Some(
            match mode {
                crate::protocol::RepeatMode::Off => "Repeat Off",
                crate::protocol::RepeatMode::One => "Repeat One",
                crate::protocol::RepeatMode::All => "Repeat All",
            }
            .to_owned(),
        ),
        PlaylistAction::SetShuffle { enabled, .. } => Some(
            if *enabled {
                "Shuffle on"
            } else {
                "Shuffle off"
            }
            .to_owned(),
        ),
        PlaylistAction::SetAutoAdvance { enabled } => Some(
            if *enabled {
                "Auto-advance on"
            } else {
                "Auto-advance off"
            }
            .to_owned(),
        ),
        _ => None,
    }
}

pub(crate) fn saved_playlist_notice(count: usize) -> String {
    format!(
        "Playlist saved: {count} item{}",
        if count == 1 { "" } else { "s" }
    )
}

/// The notice for an open whose folders and playlist files held nothing to
/// play. The failure is reported as a notice, not a card: the playlist it
/// would have replaced may still be playing.
pub(crate) const NOTHING_PLAYABLE: &str = "Nothing playable was found";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::SourceKind;

    fn local(path: &str) -> PlaylistItem {
        PlaylistItem::Local(path.into())
    }

    fn snapshot(status: Status, location: &str) -> SessionSnapshot {
        SessionSnapshot {
            status,
            source: Some(MediaSource {
                kind: SourceKind::Local,
                location: location.to_owned(),
                path_bytes: None,
            }),
            ..SessionSnapshot::default()
        }
    }

    #[test]
    fn connected_account_open_is_normal_progress_but_fallback_remains_visible() {
        for step in [
            UrlOpenStep::CheckingSignIn {},
            UrlOpenStep::Resolve {
                access: AccessStep::SignedIn,
            },
        ] {
            let view_after_delay = |attempts| {
                let mut timed = TimedUrlStep::new(42, step, Some(attempts));
                timed.started -= std::time::Duration::from_secs(4);
                UrlOpenStatus {
                    step: timed,
                    title: None,
                    thumbnail_url: None,
                }
                .view()
            };
            let normal = view_after_delay((1, 1));
            assert_eq!(normal.label, "Opening video…");
            assert!(!normal.highlight);
            assert_eq!(normal.progress.step, step);

            let recovery = view_after_delay((4, 4));
            assert!(recovery.label.contains("YouTube sign-in (attempt 4 of 4)"));
            assert!(recovery.highlight);
        }
    }

    #[test]
    fn an_opening_source_shows_its_file_name() {
        let state = StatusState::default();
        assert_eq!(
            state.surface(&snapshot(Status::Opening, "/Movies/Show/film.mkv")),
            StatusSurface::Loading {
                label: "Opening film.mkv".to_owned()
            }
        );
        let url = SessionSnapshot {
            status: Status::Opening,
            source: Some(MediaSource {
                kind: SourceKind::Url,
                location: "https://example.com/live.m3u8?signature=private".to_owned(),
                path_bytes: None,
            }),
            ..SessionSnapshot::default()
        };
        assert_eq!(
            state.surface(&url),
            StatusSurface::Loading {
                label: "Opening the stream".to_owned()
            }
        );
        let grant = SessionSnapshot {
            source: Some(MediaSource::url(
                "okpjellyfin://temporary-grant/Jellyfin.mkv",
            )),
            ..url
        };
        assert_eq!(
            state.surface(&grant),
            StatusSurface::Loading {
                label: "Opening Jellyfin stream".to_owned()
            }
        );
    }

    #[test]
    fn a_cache_stall_of_loaded_media_shows_buffering_with_the_engines_progress() {
        let mut state = StatusState::default();
        let mut playing = snapshot(Status::Playing, "/Movies/film.mkv");
        assert_eq!(state.surface(&playing), StatusSurface::Clear {});
        playing.buffering = true;
        assert_eq!(
            state.surface(&playing),
            StatusSurface::Buffering {
                percent: None,
                label: "Buffering…".to_owned()
            }
        );
        state.observe(Some(45));
        assert_eq!(
            state.surface(&playing),
            StatusSurface::Buffering {
                percent: Some(45),
                label: "Buffering 45%".to_owned()
            }
        );
        state.observe(Some(250));
        assert!(matches!(
            state.surface(&playing),
            StatusSurface::Buffering {
                percent: Some(100),
                ..
            }
        ));
        // Opening wins over a stall; ended or idle media shows nothing.
        let mut opening = snapshot(Status::Opening, "/Movies/film.mkv");
        opening.buffering = true;
        assert!(matches!(
            state.surface(&opening),
            StatusSurface::Loading { .. }
        ));
        let mut ended = snapshot(Status::Ended, "/Movies/film.mkv");
        ended.buffering = true;
        assert_eq!(state.surface(&ended), StatusSurface::Clear {});
        assert_eq!(
            state.surface(&SessionSnapshot::default()),
            StatusSurface::Clear {}
        );
    }

    #[test]
    fn network_failure_details_are_shareable_but_retry_keeps_the_exact_source() {
        for (url, label) in [
            (
                "https://sample:password@example.org/video?signature=challenge",
                "Network stream",
            ),
            ("okpjellyfin://temporary-grant/Jellyfin.mkv", "Jellyfin"),
        ] {
            let source = PlaylistItem::Url(url.into());
            let diagnostic = PlaybackFailureDiagnostic::application(format!(
                "Cannot resolve {url}\nAuthorization: private-value"
            ));
            let card = FailureCard::new(&source, &diagnostic);
            assert_eq!(card.source.location, url);
            assert!(
                card.actions
                    .iter()
                    .any(|a| a.action == FailureAction::Retry)
            );
            assert_eq!(
                card.detail,
                format!(
                    "OK Player could not open the stream.\nSource: {label}\nReason: {}",
                    diagnostic.message
                )
            );
            for (detail, safe_reason) in [
                ("libmpv error -13", "libmpv error -13"),
                (
                    "libmpv error -13?signature=challenge",
                    diagnostic.message.as_str(),
                ),
                (
                    "You need to log in to access this content: private-value",
                    "You need to log in to access this content.",
                ),
            ] {
                let card =
                    FailureCard::new(&source, &PlaybackFailureDiagnostic::application(detail));
                assert_eq!(
                    card.detail.lines().last().unwrap(),
                    format!("Reason: {safe_reason}")
                );
                assert_eq!(card.detail.lines().count(), 3);
            }
        }

        // Resolver diagnostics keep sign-in explanations without leaking video IDs,
        // URLs, or `yt-dlp:` lines, while Retry still targets the original URL.
        let sign_in_url = "https://www.youtube.com/watch?v=agegate001&si=tracker";
        let sign_in_diag = okp_core::url_resolver::diagnose_resolve_error(
            &okp_core::url_resolver::UrlResolveError::SignInRequired {
                detail: "ERROR: [youtube] agegate001: Sign in to confirm your age. Cookie: SAPISID=secret".to_owned(),
            },
        );
        let sign_in_card = FailureCard::new(&PlaylistItem::Url(sign_in_url.into()), &sign_in_diag);
        assert_eq!(sign_in_card.source.location, sign_in_url);
        assert_eq!(
            sign_in_card.detail,
            "OK Player could not open the stream.\nSource: Network stream\nReason: This site only plays this link for a signed-in account."
        );
        for leaked in ["agegate001", "tracker", "https://", "yt-dlp:", "Cookie:"] {
            assert!(!sign_in_card.detail.contains(leaked), "{sign_in_card:?}");
        }

        // Decoder failures on network streams preserve the codec explanation without the URL.
        let stream_url = "https://stream.example.org/live/feed.mkv?token=opaque";
        let decoder_diag = playback_failure::diagnose_mpv_failure(
            -13,
            &["[ffmpeg/video] Decoder not found for codec hevc".to_owned()],
            CodecEnvironment::System,
        );
        let decoder_card = FailureCard::new(&PlaylistItem::Url(stream_url.into()), &decoder_diag);
        assert_eq!(decoder_card.source.location, stream_url);
        assert_eq!(decoder_card.kind, FailureKind::MissingCodec);
        assert!(decoder_card.detail.contains("Source: Network stream"));
        assert!(decoder_card.detail.contains("codec"));
        for leaked in ["stream.example.org", "feed.mkv", "token=opaque", "https://"] {
            assert!(!decoder_card.detail.contains(leaked), "{decoder_card:?}");
        }
    }

    #[test]
    fn a_failure_shows_the_cores_card_until_the_next_source_begins() {
        let mut state = StatusState::default();
        let diagnostic = playback_failure::diagnose_mpv_failure(
            -13,
            &["[ffmpeg/video] Decoder not found for codec hevc".to_owned()],
            CodecEnvironment::System,
        );
        state.failed(&local("/Movies/film.mkv"), &diagnostic);
        let StatusSurface::Failed { card } =
            state.surface(&snapshot(Status::Ended, "/Movies/film.mkv"))
        else {
            panic!("no failure card");
        };
        assert_eq!(card.kind, FailureKind::MissingCodec);
        assert_eq!(card.title, "Codec unavailable");
        assert_eq!(card.message, diagnostic.message);
        assert_eq!(
            card.detail,
            "OK Player could not open the media.\nPath: /Movies/film.mkv\n\
             Reason: Required system codec is unavailable (libmpv error -13)."
        );
        assert_eq!(
            card.source,
            MediaSource {
                kind: SourceKind::Local,
                location: "/Movies/film.mkv".to_owned(),
                path_bytes: None
            }
        );
        let actions: Vec<_> = card
            .actions
            .iter()
            .map(|view| (view.action, view.label.as_str()))
            .collect();
        assert_eq!(
            actions,
            vec![
                (FailureAction::Retry, "Retry"),
                (FailureAction::OpenAnother, "Open another"),
                (FailureAction::CopyDetails, "Copy details"),
            ]
        );
        state.begin_source();
        assert!(matches!(
            state.surface(&snapshot(Status::Opening, "/Movies/film.mkv")),
            StatusSurface::Loading { .. }
        ));
    }

    #[test]
    fn only_failing_ends_are_diagnosed() {
        let codec = vec!["Failed to open codec".to_owned()];
        assert_eq!(
            diagnose_end(EndFileReason::Error(-13), &[]).map(|d| d.kind),
            Some(PlaybackFailureKind::Application)
        );
        assert_eq!(
            diagnose_end(EndFileReason::Eof, &codec).map(|d| d.kind),
            Some(PlaybackFailureKind::MissingCodec)
        );
        assert_eq!(diagnose_end(EndFileReason::Eof, &[]), None);
        assert_eq!(diagnose_end(EndFileReason::Stop, &codec), None);
    }

    fn playing_state() -> PlaybackSnapshot {
        PlaybackSnapshot {
            time_pos: Some(95.5),
            duration: Some(100.0),
            volume: Some(85.0),
            tracks: vec![
                TrackInfo {
                    id: 1,
                    kind: CoreTrackKind::Audio,
                    selected: true,
                    external: false,
                    default: true,
                    forced: false,
                    hearing_impaired: false,
                    visual_impaired: false,
                    title: None,
                    lang: Some("eng".to_owned()),
                },
                TrackInfo {
                    id: 2,
                    kind: CoreTrackKind::Subtitle,
                    selected: false,
                    external: true,
                    default: false,
                    forced: false,
                    hearing_impaired: false,
                    visual_impaired: false,
                    title: Some("Commentary".to_owned()),
                    lang: Some("en".to_owned()),
                },
            ],
            ..PlaybackSnapshot::default()
        }
    }

    fn notice(command: Command) -> Option<String> {
        command_notice(&command, &playing_state())
    }

    #[test]
    fn accepted_commands_are_confirmed_with_the_cores_readouts() {
        assert_eq!(
            notice(Command::SetVolume { volume: 72.0 }).as_deref(),
            Some("Volume 72%")
        );
        assert_eq!(
            notice(Command::SetVolume { volume: 54.7 }).as_deref(),
            Some("Volume 54.7%")
        );
        assert_eq!(
            notice(Command::SetVolume { volume: 0.0 }).as_deref(),
            Some("Muted")
        );
        assert_eq!(
            notice(Command::SetMute { muted: true }).as_deref(),
            Some("Muted")
        );
        assert_eq!(
            notice(Command::SetMute { muted: false }).as_deref(),
            Some("Volume 85%")
        );
        assert_eq!(
            notice(Command::SetSpeed { speed: 1.25 }).as_deref(),
            Some("Speed 1.25×")
        );
        assert_eq!(
            notice(Command::SetSubtitleDelay { seconds: 0.25 }).as_deref(),
            Some("Subtitle delay: +250 ms")
        );
        assert_eq!(
            notice(Command::SelectTrack {
                kind: TrackKind::Audio,
                id: Some(1)
            })
            .as_deref(),
            Some("Audio: eng")
        );
        assert_eq!(
            notice(Command::SelectTrack {
                kind: TrackKind::Subtitle,
                id: Some(2)
            })
            .as_deref(),
            Some("Subtitles: Commentary")
        );
        assert_eq!(
            notice(Command::SelectTrack {
                kind: TrackKind::Subtitle,
                id: Some(9)
            })
            .as_deref(),
            Some("Subtitles: Track 9")
        );
        assert_eq!(
            notice(Command::SelectTrack {
                kind: TrackKind::Subtitle,
                id: None
            })
            .as_deref(),
            Some("Subtitles off")
        );
        // A relative seek lands within the media.
        assert_eq!(
            notice(Command::Seek {
                seconds: 10.0,
                mode: SeekMode::Relative,
                precision: crate::protocol::SeekPrecision::Keyframe
            })
            .as_deref(),
            Some("01:40")
        );
        assert_eq!(
            notice(Command::Seek {
                seconds: -5.0,
                mode: SeekMode::Relative,
                precision: crate::protocol::SeekPrecision::Keyframe
            })
            .as_deref(),
            Some("01:30")
        );
    }

    #[test]
    fn commands_with_their_own_feedback_are_not_confirmed() {
        // A scrubber drag shows its own readout, and pause shows on the controls.
        assert_eq!(
            notice(Command::Seek {
                seconds: 30.0,
                mode: SeekMode::Absolute,
                precision: crate::protocol::SeekPrecision::Keyframe
            }),
            None
        );
        assert_eq!(notice(Command::TogglePause {}), None);
        assert_eq!(notice(Command::Close {}), None);
        // Without a position there is nothing to read out.
        let idle = PlaybackSnapshot::default();
        assert_eq!(
            command_notice(
                &Command::Seek {
                    seconds: 5.0,
                    mode: SeekMode::Relative,
                    precision: crate::protocol::SeekPrecision::Keyframe
                },
                &idle
            ),
            None
        );
    }

    #[test]
    fn resumes_and_up_next_edits_are_confirmed() {
        assert_eq!(resumed_notice(754.5), "Resumed at 12:34");
        let source = MediaSource {
            kind: SourceKind::Local,
            location: "/Movies/next.mkv".to_owned(),
            path_bytes: None,
        };
        let applied = DispatchResult::Applied {};
        let queue = |mode| PlaylistAction::Queue {
            sources: vec![source.clone()],
            mode,
        };
        assert_eq!(
            playlist_notice(&queue(QueueMode::Append), &applied).as_deref(),
            Some("Added to Up Next")
        );
        assert_eq!(
            playlist_notice(&queue(QueueMode::PlayNext), &applied).as_deref(),
            Some("Plays next")
        );
        assert_eq!(
            playlist_notice(&PlaylistAction::PlayNext { index: 2 }, &applied).as_deref(),
            Some("Plays next")
        );
        // Nothing queued, nothing to confirm.
        assert_eq!(
            playlist_notice(&queue(QueueMode::Append), &DispatchResult::NoOp {}),
            None
        );
        assert_eq!(playlist_notice(&PlaylistAction::Next {}, &applied), None);
    }
}
