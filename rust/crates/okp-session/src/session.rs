//! The session: engine, core state machine, event thread and coalescing queue.

mod dialogue;
mod relaunch;
pub use relaunch::JellyfinAuthorizer;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use okp_core::ab_loop::{self, AbLoopPoints};
use okp_core::file_subtitle_delays::{FileSubtitleDelays, Shown};
use okp_core::hand_picked_tracks::{
    HandPickedTracks, Opens, PickedTracks, SubtitleWish, TrackSlot,
};
use okp_core::history::{HistoryOpenIntent, trash_unloads_current_source};
use okp_core::integration::evaluate_integration_status;
use okp_core::launch_args::{self, TrackSelection};
use okp_core::ok_player_uri::{
    self, LaunchShape, Plan, PlaybackSummary, QueueMode as LinkQueueMode, Reason,
};
use okp_core::osc_overflow;
use okp_core::player::{
    ChapterInfo, CommandOutcome, CommandReply, CommandResult, EndReason as CoreEndReason,
    PlaybackStatus, PlayerCommand, PlayerError, PlayerErrorKind, PlayerEvent, PropertyChange,
    TrackKind as CoreTrackKind,
};
use okp_core::playlist::{PlaylistItem, RepeatMode as CoreRepeatMode};
use okp_core::raw_mpv_config::startup_options;
use okp_core::replay_cache::{
    DEFAULT_REPLAY_CACHE_CAPACITY_BYTES, MAX_REPLAY_CACHE_CAPACITY_BYTES,
    MIN_REPLAY_CACHE_CAPACITY_BYTES, PinnedReplayCandidate, QuarantineVersion, ReplayCachePin,
    ReplayIntegrityVerdict, verify_pinned_candidate,
};
use okp_core::replay_handoff::{SelectedTrackIntent, durations_compatible, verify_file_revision};
use okp_core::screenshot::{
    SavedCaptureContext, ScreenshotMode, default_screenshot_dir, resolve_screenshot_dir,
};
use okp_core::seek_readout::{self, PendingNav};
use okp_core::settings::ScreenshotFormat;
use okp_core::settings_store::{
    PictureAdjustment, PlaybackSettingsPatch, ScreenshotSettingsPatch, SettingsStore,
    SubtitleSettingsPatch, VideoSettingsEdit,
};
use okp_core::subtitle_search::SubtitleSearchSource;
use okp_core::subtitle_style;
use okp_core::subtitle_tracks;
use okp_core::url_resolver::youtube_playlist::{self, FlatPlaylist, PlaylistPage};
use okp_core::url_resolver::{self, ResolvedChapter, UrlResolveError};
use okp_core::video_click::{ClickAction, ClickArbiter};
use okp_core::video_geometry::{VideoGeometry as VideoTransform, VideoGeometryAction};
use okp_core::web_page::WebPage;
use okp_core::youtube_access::YoutubeVideo;
use okp_mpv::{EndFileReason, EntryEvent, MpvEvent, error_description};

use crate::advanced_settings::{self, AdvancedConfig};
use crate::audio_settings::{self, AudioSettingsAction, AudioState};
use crate::chapters::{
    self, ChapterDetector, ChaptersAction, ChaptersActionResult, ChaptersView, DetectOutcome,
};
use crate::clip_export::{
    ClipExportAction, ClipExportActionResult, ClipExportSource, SessionClipExport,
};
use crate::clip_stream::ClipStream;
use crate::coalesce::Coalescer;
use crate::commands::{CommandContext, CommandMenu, CommandRegistry, Invocation, WindowState};
use crate::engine::{Engine, MpvEngine, Observation, StagedSelectionPoll};
use crate::history::{HistoryAction, HistoryActionResult, KaraokeBadges, Report, SessionHistory};
use crate::integration::{self, LinkOrigin, SessionLinkDispatcher};
use crate::karaoke::{EngineStep, SessionKaraoke};
use crate::local_handoff::{
    self, LocalHandoffLoad, PendingHandoffSubtitles, PendingLocalHandoff, PendingLocalHandoffPhase,
    PendingSwitchAction, PendingSwitchSeek, PreservedPlaybackState,
};
use crate::lyrics::{LyricsAction, SessionLyrics};
use crate::machine::SessionMachine;
use crate::open_paths::{self, OpenFormats};
use crate::page_details::PageDetailsStore;
use crate::playlist::{Background, PlannedOpen, SessionPlaylist, Step};
use crate::protocol::{
    AudioMetadata, Command, CommandEnvelope, DispatchReply, DispatchResult, ErrorKind, Event,
    EventBatch, KaraokeAction, MediaSource, PlaylistAction, Query, QueryEnvelope, QueryReply,
    QueryResult, QueueMode, RejectReason, ReplayCacheAction, ReplayCacheView, Route,
    SCHEMA_VERSION, SeekMode, SeekPrecision, SessionConfig, SessionSnapshot, SourceKind, Status,
    SubtitleNow, Track, TrackKind, VideoGeometry, parse_envelope, to_json,
};
use crate::queue_prefetch;
use crate::reconcile::{core_end_reason, endfile_error, event_matches_source};
use crate::repeat_round::{self, Look, RepeatRound, Step as RoundStep};
use crate::replay_cache::{PartialReplay, PartialReplayStep, SessionReplayCache};
use crate::save_video::{
    PrepareInput, SaveVideoAction, SaveVideoActionResult, SaveVideoView, SessionSaveVideo,
};
use crate::screenshots::{
    ScreenshotAction, ScreenshotActionResult, ScreenshotEvent, ScreenshotSettingsView,
    SessionScreenshots,
};
use crate::seek_details::{
    AbLoopView, SeekDetailsAction, SeekDetailsActionResult, SeekDetailsView, SeekPreviewView,
    SessionPreviewWorker,
};
use crate::settings::{self, PlaybackSettingsView, SettingsView};
use crate::status::{self, StatusState, TimedUrlStep, UrlOpenStep};
use crate::subtitles::{self, SubtitleAction, SubtitleActionResult, SubtitleCueStep};
use crate::text_direction::{Choice, TextDirection};
use crate::tracks::{self, TrackState};
use crate::transport::{TransportView, VolumeTarget};
use crate::url_resolve::{SessionUrlResolver, StreamRecovery, UrlOpenUpdate};
use crate::video::{self, DecoderPolicy, VideoSignal};
use crate::window;
use okp_core::youtube_stream::{GuestStart, premature_vod_end};
use okp_mpv::SubtitlePlace;

/// Called from the session's event thread when a new batch of events is ready.
/// It should only schedule a drain on the shell's own thread.
pub type Wakeup = Box<dyn Fn() + Send + Sync>;

/// Called from an engine thread when the render context has work for the
/// shell's render thread; see [`Session::render_create`].
pub type RenderUpdate = Box<dyn Fn() + Send + Sync>;

/// One playback session. Create it with [`Session::new`] or
/// [`Session::from_config_json`]; dropping it stops the event thread, discards
/// undrained events and shuts the engine down.
///
/// Threading: [`Session::dispatch`], [`Session::query`] and
/// [`Session::drain_events`] may be called from any thread. The wakeup runs on
/// the session's event thread, never on the caller's, and never after
/// [`Session::set_wakeup`] has replaced it or the session has been dropped. A
/// wakeup may call `drain_events`, `dispatch` and `query`, but must not call
/// `set_wakeup`.
pub struct Session {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    commands: Mutex<CommandRegistry>,
    settings: Arc<Mutex<Option<SettingsStore>>>,
    decoder_policy: DecoderPolicy,
    advanced_config: Mutex<AdvancedConfig>,
}

struct Shared {
    engine: Box<dyn Engine>,
    state: Mutex<State>,
    signal: Arc<Signal>,
    wakeup: Mutex<Option<Wakeup>>,
    running: AtomicBool,
}

struct State {
    machine: SessionMachine,
    queue: Coalescer,
    /// The shell has drained the previous batch, so the next one gets a wakeup.
    armed: bool,
    /// The engine's pause flag as last observed. Pause is applied optimistically
    /// on dispatch, so only a change in the engine's report may override it.
    observed_paused: Option<bool>,
    /// Whether the engine holds the audio device through seeks (#1187).
    audio_device_hold: okp_core::audio_device_hold::AudioDeviceHold,
    /// libmpv's mute flag as last observed. Mute is engine-global and applied
    /// optimistically on dispatch, so, like pause, only a change in the
    /// engine's report may override it. The first report carries a mute the
    /// engine started with (`--start-muted`).
    observed_mute: Option<bool>,
    audio_metadata: Option<AudioMetadata>,
    audio: AudioState,
    /// The engine's id for the current load, when it reports one. Events of an
    /// older load are about media the shell has already replaced.
    load: Option<i64>,
    /// The highest id of a load that was given or reported, and what it was when this source was
    /// opened. An open that first has to find its stream or check its copy has no load for a while, and
    /// what comes with one of those ids then is still about the source before.
    seen_load: Option<i64>,
    replaced_load: Option<i64>,
    /// Tracks the current open asked for, selected once its file has loaded.
    /// `None` means explicitly turning that track kind off (companion `--sub no` / `--audio off`).
    pending_tracks: Vec<(TrackKind, Option<i64>)>,
    /// External subtitles owed to this engine load, never to a later open.
    pending_subtitles: Option<PendingSubtitles>,
    playlist: SessionPlaylist,
    relaunch: relaunch::Relaunch,
    /// The initial window fit the current source is owed.
    fit: window::SourceFit,
    video_transform: VideoTransform,
    video_signal: VideoSignal,
    /// The end of file that ended the current media carried an error.
    end_failed: bool,
    /// Resume, progress, per-file memory and the private session.
    history: SessionHistory,
    /// The volume asked for and not yet reported, which volume nudges build on.
    volume: VolumeTarget,
    /// Consecutive speed shortcuts build on the last successful speed request
    /// until the engine's asynchronous observation catches up.
    pending_speed: Option<f64>,
    /// The current source's failure and the engine's buffering progress.
    status: StatusState,
    /// The track details the menus' labels need, and the subtitle delay and
    /// size asked for.
    tracks: TrackState,
    /// What the viewer picked by hand goes on along the queue.
    hand_picked: HandPickedTracks,
    /// The generation of the source that was given a subtitle, or Off, of those.
    subtitle_carried: Option<u64>,
    subtitle_second_carried: Option<(u64, Option<i64>)>,
    defer_server_secondary_subtitle: bool,
    subtitle_again: bool,
    file_delays: FileDelays,
    /// The delay that each subtitle of an opening had when it was last on.
    shown_delays: (u64, BTreeMap<i64, f64>),
    /// See `QueryResult::SceneSelection`.
    subtitle_run: u64,
    /// Selected external track, latest search hits and one-step sync undo.
    cue_sync: Option<subtitles::CueSync>,
    text_direction: TextDirection,
    dialogue: dialogue::Dialogue,
    /// Local sidecar lyrics for the current audio track.
    lyrics: SessionLyrics,
    /// On-demand karaoke (stem separation) for the current audio file.
    karaoke: SessionKaraoke,
    /// The karaoke badge of history rows, checked against the cache off this thread.
    karaoke_badges: KaraokeBadges,
    /// Off-thread `yt-dlp` resolver for YouTube / extractor page URLs.
    url_resolver: SessionUrlResolver,
    url_posters: crate::url_poster::SessionUrlPosters,
    /// The source generation whose own picture the engine shows. `FileLoaded` can
    /// come before that and still leave the previous video's frame to capture.
    presented_generation: Option<u64>,
    /// The source whose picture is the last one the engine has shown. Another source, Close and a
    /// switch of Private Session end it, so what is left is of the source that is open.
    last_picture: Option<PlaylistItem>,
    chapter_frames: crate::chapter_frames::ChapterFrames,
    /// The subtitles that YouTube has for the open video, and what a shell was last told of them.
    captions: crate::youtube_captions::YoutubeCaptions,
    told_captions: Vec<crate::youtube_captions::CaptionOffer>,
    /// A replay that was already public before the user entered Private.
    /// Never retained across a source change or used to open a guest item.
    public_chapter_replay: Option<PathBuf>,
    /// Resolved URL or EDL handed to libmpv while `machine.source` keeps
    /// the canonical original page URL.
    resolved_engine_url: Option<String>,
    /// Title reported by this open's resolver or public page preview.
    resolved_title: Option<String>,
    resolved_youtube: Option<YoutubeVideo>,
    resolved_web_page: Option<WebPage>,
    resolved_resume_from: Option<f64>,
    /// The place that what failed was at, or was to open at. The engine reports it no longer.
    failed_at: Option<f64>,
    /// An already loaded guest stream failed. Only its racing extractor may
    /// replace the active stream, at the last position before libmpv unloaded it.
    pending_guest_resume: Option<f64>,
    /// True when `yt-dlp` marked the current resolved URL as a live stream.
    resolved_is_live: bool,
    /// Ordered off-thread `ok-player://` link validator and sanitized handoff tracker.
    link_dispatcher: SessionLinkDispatcher,
    /// Whether incoming `ok-player://` links are enabled in Settings → Integration.
    uri_scheme_handling_enabled: bool,
    /// Monotonic counter incremented when the user directly opens/changes/closes
    /// media so an in-flight `ok-player://` open/seek never overwrites a newer user action.
    user_open_serial: u64,
    /// Shared replay-cache policy, storage, background downloads, and coverage.
    replay_cache: SessionReplayCache,
    /// Wakeup signal shared with async replay verification and pre-probe workers.
    notify_signal: Arc<Signal>,
    /// Local replay-cache file path currently loaded by libmpv on behalf of `machine.source`.
    replay_engine_path: Option<PathBuf>,
    /// Active pin protecting `replay_engine_path` from eviction or Clear while playing.
    replay_cache_pin: Option<ReplayCachePin>,
    /// Active candidate identity and quarantine version for post-commit fallback/quarantine.
    replay_active_candidate: Option<ActiveCachedReplay>,
    /// Continuously refreshed playback state while playing cached, for clean fallback recovery.
    cached_playback_state: Option<PreservedPlaybackState>,
    /// The copy still downloading that plays from disk now (#1130). It counts only
    /// while `replay_engine_path` is its video: see [`State::playing_partial`].
    partial_replay: Option<PartialReplay>,
    /// The place the last seek on that copy asked for, with the position reported
    /// then. It holds until another position is reported.
    partial_seek_target: Option<PartialSeekTarget>,
    /// The open that continues a partial copy, while it has not loaded: a seek that
    /// settles a place meanwhile moves that open instead of being refused.
    partial_continuation: Option<PartialContinuation>,
    /// The open that continues a partial copy, owed to the next refresh.
    pending_partial_exit: Option<PartialExit>,
    /// What the pages read in this run say about their videos.
    page_details: PageDetailsStore,
    /// The chapters of a page read earlier, while its partial copy plays and while the
    /// opens that continue it do. They stand in where the engine reports none. The
    /// page's frames stay with them, also when it has no chapters.
    kept_chapters: Option<Vec<ResolvedChapter>>,
    /// The page is not opened by the viewer but goes on by itself from a partial copy
    /// that was playing: while it is `Opening`, it counts as playing at its place.
    continues_playback: bool,
    /// Suppresses one history video geometry overwrite right after rollback restoration.
    suppress_history_geometry_once: bool,
    /// Queued switch actions/seeks carried into rollback when handoff recovery opens streaming.
    pending_rollback_seeks: Vec<PendingSwitchSeek>,
    pending_rollback_actions: Vec<PendingSwitchAction>,
    /// Deferred final handoff commit waiting only for external subtitle attach readiness.
    pending_commit_handoff: Option<PendingCommitHandoff>,
    /// Per-video PO tokens supplied in this session (isolates matching video opens).
    isolated_po_token_video_ids: HashMap<String, Instant>,
    /// Whether exported web-view cookies were provided in this session.
    webview_cookies_isolated: bool,
    /// Source generation isolated due to non-empty cookies or account cookie grants.
    cookies_isolated_generation: Option<u64>,
    /// Source generation permanently excluded from caching/handoff after any policy flip.
    policy_tainted_generation: Option<u64>,
    /// Asynchronous startup verification of a pinned cached replay prior to engine load.
    pending_open_replay_verify: Option<PendingOpenReplayVerify>,
    /// Off-thread verification and headless libmpv pre-probe for a mid-session handoff candidate.
    pending_handoff_prep: Option<PendingHandoffPrep>,
    /// Asynchronous in-place stream re-verification if new HTTP blocks landed during prep.
    pending_handoff_reverify: Option<PendingHandoffReverify>,
    /// Verified and pre-probed handoff candidate waiting on playback stability.
    prepared_handoff: Option<PreparedHandoff>,
    /// Tracks whether the user explicitly disabled audio (`aid=no`) on the current source.
    explicit_audio_off: bool,
    /// Deferred streaming fallback when libmpv rejects a cached local replay file.
    pending_replay_fallback: Option<(String, Option<f64>)>,
    /// In-flight mid-session transition from streaming URL to verified local file.
    pending_local_handoff: Option<PendingLocalHandoff>,
    /// Deferred external subtitle selection waiting on `sub-add` after handoff.
    pending_handoff_subtitles: Option<PendingHandoffSubtitles>,
    handoff_files: local_handoff::AddedFiles,
    /// Preserved playback state queued across an online fallback after handoff failure.
    pending_rollback_restore: Option<PreservedPlaybackState>,
    /// Resolver metadata for the active online stream used to gate local handoff.
    active_resolved_meta: Option<ActiveResolvedMeta>,
    /// Guard ensuring at most one in-session handoff attempt per open.
    local_handoff_attempted: bool,
    /// Deferred fresh resolve for a failed kept stream or an interrupted VOD.
    pending_stream_retry: Option<String>,
    legacy_replay_on_failure: bool,
    legacy_replay_loading: Option<(u64, LegacyOpenFailure)>,
    /// An automatic replacement gets no further attempts on this open.
    stream_recovery_used: bool,
    /// The pump can clear time-pos and duration before delivering EndFile.
    last_vod_position: Option<f64>,
    /// Only the speculative public guest path may hold a new load silently.
    guest_start: Option<GuestStart>,
    /// In-memory only. A re-resolve must not replay a refused signed URL.
    youtube_handoff: Option<YoutubeHandoff>,
    /// Timestamp of the last accepted seek, used to avoid background cache contention during rapid seeks.
    last_seek_at: Option<Instant>,
    /// A film that repeats in its open stream.
    round: RepeatRound,
    /// Why the file that is about to end failed, when the engine does not know it.
    end_failure: Option<(&'static str, Option<f64>)>,
    /// Timestamp when the most recent demuxer seek completed (`seeking` true->false or PlaybackRestart).
    last_seek_completed_at: Option<Instant>,
    /// Previous `observation.seeking` sample used to detect seek-completion transitions.
    observed_seeking: bool,
    /// Monotonic counter incremented on every accepted Open or Close.
    source_generation: u64,
    video_click: ClickArbiter,
    /// Request and prior pause state of the first release of a possible pair.
    click_undo: Option<(u64, bool)>,
    /// Monotonic counter incremented on every accepted seek or frame step.
    seek_generation: u64,
    /// Latest container frame rate reported by the engine, for real-FPS frame readouts.
    container_fps: Option<f64>,
    /// Current A–B loop endpoints observed or set on the engine.
    ab_loop: AbLoopPoints,
    /// Detect chapters state of the current media.
    chapter_detector: ChapterDetector,
    /// Last A–B loop endpoints observed from the engine's async event pump.
    /// Updated optimistically on dispatch; only a change in the pump's report overrides it.
    observed_ab_loop: AbLoopPoints,
    /// The engine's A–B write count after this session's own latest write.
    /// Pump reports that include fewer writes are ignored, so a stale report
    /// cannot resurrect a loop the session cleared (or erase one it set).
    /// Endpoints alone cannot tell: after a quick set and clear, the report
    /// from before the set looks like the clear. Cleared on source change /
    /// unload.
    pending_ab_loop: Option<u64>,
    /// Grace window preserving a restored A–B loop while the engine's async
    /// `reset-on-next-file` clear settles ahead of the restore command.
    pending_ab_loop_restore: Option<(AbLoopPoints, Instant)>,
    /// Accumulated projection across rapid relative seeks / frame steps before the pump updates.
    pending_nav: Option<PendingNav>,
    /// Single-worker seek hover preview scheduler and bounded frame cache.
    preview_worker: SessionPreviewWorker,
    /// Last active source observed by `refresh`, to bump preview source generation on transitions.
    last_observed_source: Option<MediaSource>,
    /// The source the hover preview was last chosen for (#1357).
    preview_media: Option<MediaSource>,
    /// The hover storyboard of a public page, by original URL. Kept like the
    /// chapter plan: a Private Session hides it, a source change drops it.
    preview_storyboard: Option<(
        String,
        Arc<okp_core::youtube_storyboard_timeline::StoryboardTimeline>,
    )>,
    /// The engine's latest track list, for karaoke's audio track switch.
    karaoke_tracks: Vec<okp_mpv::Track>,
    /// Track list of the last report that showed the current file loaded.
    /// libmpv drops the tracks when a stream ends, so a same-page reopen
    /// takes the user's subtitle and audio choices from here.
    last_loaded_tracks: Vec<okp_mpv::Track>,
    /// Monotonic preview-worker counter incremented whenever media source changes or unloads.
    preview_source_generation: u64,
    /// Asynchronous clean/subtitled/clipboard screenshot coordinator.
    screenshots: SessionScreenshots,
    /// Portable interval clip/GIF export worker and job state.
    clip_export: SessionClipExport,
    /// The addresses the current resolved page plays from, for clip export, or why
    /// they cannot be cut.
    clip_stream: Option<Result<ClipStream, &'static str>>,
    /// Global default subtitle scale from settings.json, restored when opening a fresh file.
    default_subtitle_scale: Option<f64>,
    /// Asynchronous Save Video coordinator (download, staging, copy, privacy-aware store).
    save_video: SessionSaveVideo,
}

#[derive(Clone, Debug, Default)]
struct ActiveResolvedMeta {
    url: String,
    video_height: Option<u64>,
    duration: Option<f64>,
    chapters: Vec<ResolvedChapter>,
    authenticated_or_isolated: bool,
}

struct PendingSubtitles {
    request_id: u64,
    paths: Vec<String>,
}

struct YoutubeHandoff {
    request_id: u64,
    video: String,
    audio: Option<String>,
    refused: bool,
    preparing: bool,
}

#[derive(Clone, Debug)]
struct ActiveCachedReplay {
    format_selector: Option<String>,
    version: QuarantineVersion,
}

#[derive(Clone, Copy, Debug, Default)]
struct ForwardLoadOptions {
    paused: bool,
    bypass_replay_cache: bool,
    disarm_replay_cache: bool,
    /// The open continues the page that is playing: the window keeps the size and
    /// place it has.
    same_page: bool,
    /// The open continues a partial copy at its boundary.
    continues_partial: bool,
    /// The open goes on with the page that is playing, with a stream in place of a copy
    /// that failed.
    replaces_copy: bool,
}

/// Why a clip cannot be cut while a copy that is still downloading plays.
const PARTIAL_COPY_CLIP_REFUSAL: &str =
    "This video is still being saved. Try again when the copy is ready.";

/// How long the place of a seek that was kept from the engine stands. A drag can end
/// without a release; its place must not be where playback goes minutes later.
const PARTIAL_SEEK_TARGET_HOLD: Duration = Duration::from_secs(30);

/// The place the last seek on a partial copy asked for.
#[derive(Clone, Copy, Debug, PartialEq)]
struct PartialSeekTarget {
    at: f64,
    /// The position the engine reported when the seek was made.
    reported_then: Option<f64>,
    /// The seek was kept from the engine: no position it reports answers it, and
    /// the place stands until the next seek or for [`PARTIAL_SEEK_TARGET_HOLD`].
    held: bool,
    asked: Instant,
}

/// The page a partial copy is being continued on, until that open has loaded.
#[derive(Clone, Debug, PartialEq)]
struct PartialContinuation {
    url: String,
    duration: f64,
    bypass_replay_cache: bool,
}

/// The open that continues a partial copy somewhere else.
#[derive(Clone, Debug, PartialEq)]
struct PartialExit {
    url: String,
    at: f64,
    /// Not this copy again: it failed in the engine.
    bypass_replay_cache: bool,
    /// A seek asked for it, and a seek back onto the disk takes it back.
    from_seek: bool,
}

enum OpenReplayVerifyOutcome {
    Verified,
    CorruptOrInvalid(String),
    TrackMismatch(String),
    TransientIo,
    Cancelled,
}

struct PendingCommitHandoff {
    url: String,
    format_selector: Option<String>,
    source_generation: u64,
    candidate: PinnedReplayCandidate,
    local_path: PathBuf,
    expected_revision: okp_core::replay_handoff::FileRevision,
    candidate_version: QuarantineVersion,
    preserved: PreservedPlaybackState,
    pending_seeks: Vec<PendingSwitchSeek>,
    pending_actions: Vec<PendingSwitchAction>,
}

struct PinnedOpenReplayCandidate {
    candidate: PinnedReplayCandidate,
    location: String,
    resume_from: Option<f64>,
    req_id: u64,
    selector: Option<String>,
    audio_track: Option<i64>,
    subtitle_track: Option<i64>,
    is_playlist_preload: bool,
    disarm_replay_cache: bool,
}

struct LegacyOpenFailure {
    diagnostic: okp_core::playback_failure::PlaybackFailureDiagnostic,
    message: String,
}

impl From<okp_core::playback_failure::PlaybackFailureDiagnostic> for LegacyOpenFailure {
    fn from(diagnostic: okp_core::playback_failure::PlaybackFailureDiagnostic) -> Self {
        Self {
            message: diagnostic.message.clone(),
            diagnostic,
        }
    }
}

struct PendingOpenReplayVerify {
    failure: Option<LegacyOpenFailure>,
    url: String,
    format_selector: Option<String>,
    resume_from: Option<f64>,
    request_id: u64,
    paused: bool,
    is_private: bool,
    is_playlist_preload: bool,
    disarm_replay_cache: bool,
    source_generation: u64,
    cancelled: Arc<AtomicBool>,
    result_rx: std::sync::mpsc::Receiver<(PinnedReplayCandidate, OpenReplayVerifyOutcome)>,
    handle: Option<JoinHandle<()>>,
}

struct PendingHandoffPrep {
    url: String,
    format_selector: Option<String>,
    source_generation: u64,
    cancelled: Arc<AtomicBool>,
    result_rx: std::sync::mpsc::Receiver<HandoffPrepResult>,
    handle: Option<JoinHandle<()>>,
}

struct PreparedHandoff {
    url: String,
    format_selector: Option<String>,
    source_generation: u64,
    candidate: PinnedReplayCandidate,
    preprobe: Option<local_handoff::LocalProbedMedia>,
    prepared_backings: Option<Vec<okp_core::youtube_stream::VerifiedLocalStreamBacking>>,
}

struct PendingHandoffReverify {
    prepared: PreparedHandoff,
    attempts: u8,
    cancelled: Arc<AtomicBool>,
    result_rx: std::sync::mpsc::Receiver<
        Option<Vec<okp_core::youtube_stream::VerifiedLocalStreamBacking>>,
    >,
    handle: Option<JoinHandle<()>>,
}

enum HandoffPrepResult {
    Verified {
        candidate: PinnedReplayCandidate,
        preprobe: Option<local_handoff::LocalProbedMedia>,
        prepared_backings: Option<Vec<okp_core::youtube_stream::VerifiedLocalStreamBacking>>,
    },
    Corrupt {
        candidate: PinnedReplayCandidate,
        reason: String,
    },
    PreprobeFailed {
        candidate: PinnedReplayCandidate,
        reason: String,
        permanently_unusable: bool,
    },
    Transient {
        candidate: PinnedReplayCandidate,
        reason: String,
    },
    Cancelled {
        candidate: PinnedReplayCandidate,
    },
}

fn candidate_revisions_valid(candidate: &PinnedReplayCandidate) -> bool {
    if !verify_file_revision(&candidate.path, &candidate.file_revision).unwrap_or(false) {
        return false;
    }
    if let Some(ref companions) = candidate.companion_tracks {
        return verify_file_revision(&companions.video.path, &companions.video.file_revision)
            .unwrap_or(false)
            && verify_file_revision(&companions.audio.path, &companions.audio.file_revision)
                .unwrap_or(false);
    }
    true
}

fn verify_local_backings_for_candidate(
    okpyt_targets: &[(String, Option<String>)],
    candidate: &PinnedReplayCandidate,
    cancelled: &AtomicBool,
) -> Option<Vec<okp_core::youtube_stream::VerifiedLocalStreamBacking>> {
    if okpyt_targets.len() == 1 {
        let (uri, stream_url) = &okpyt_targets[0];
        let backing = okp_core::youtube_stream::verify_local_backing_for_uri(
            uri,
            &candidate.path,
            &candidate.file_revision,
            stream_url.as_deref(),
            cancelled,
        )?;
        return Some(vec![backing]);
    }
    if okpyt_targets.len() == 2
        && let Some(ref companions) = candidate.companion_tracks
    {
        let (video_uri, video_stream_url) = &okpyt_targets[0];
        let (audio_uri, audio_stream_url) = &okpyt_targets[1];
        let video_backing = okp_core::youtube_stream::verify_local_backing_for_uri(
            video_uri,
            &companions.video.path,
            &companions.video.file_revision,
            video_stream_url.as_deref(),
            cancelled,
        )?;
        let audio_backing = okp_core::youtube_stream::verify_local_backing_for_uri(
            audio_uri,
            &companions.audio.path,
            &companions.audio.file_revision,
            audio_stream_url.as_deref(),
            cancelled,
        )?;
        return Some(vec![video_backing, audio_backing]);
    }
    None
}

fn handoff_format_selector(url: &str, selector: Option<&str>) -> Option<String> {
    selector
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| (!url_resolver::needs_yt_dlp(url)).then(|| "__generic_default__".to_owned()))
}

/// Wakes the event thread: set by the engine listener, by commands and by
/// shutdown.
#[derive(Default)]
struct Signal {
    pending: Mutex<bool>,
    condvar: Condvar,
}

impl Signal {
    fn notify(&self) {
        *lock(&self.pending) = true;
        self.condvar.notify_one();
    }

    fn wait(&self, deadline: Option<Instant>) {
        let mut pending = lock(&self.pending);
        while !*pending {
            match deadline {
                None => {
                    pending = self
                        .condvar
                        .wait(pending)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
                Some(deadline) => {
                    let now = Instant::now();
                    if now >= deadline {
                        break;
                    }
                    pending = self
                        .condvar
                        .wait_timeout(pending, deadline - now)
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .0;
                }
            }
        }
        *pending = false;
    }
}

impl Session {
    /// Start libmpv with `config` and the session's event thread.
    pub fn new(config: &SessionConfig) -> Result<Self, String> {
        Self::new_inner(config, false)
    }

    #[cfg(feature = "loopback-fixtures")]
    #[doc(hidden)]
    pub fn new_with_loopback_okpyt(config: &SessionConfig) -> Result<Self, String> {
        Self::new_inner(config, true)
    }

    fn new_inner(config: &SessionConfig, allow_loopback_okpyt: bool) -> Result<Self, String> {
        validate_config(config)?;
        let mut commands = CommandRegistry::new(config.app.platform, &config.shell_commands)?;
        let settings = SettingsStore::open_at(config.config_dir.join("settings.json"));
        commands.load_shortcuts(settings.raw_keybindings_config());
        let retention = settings.history_retention();
        let mpv_options: Vec<_> = config
            .mpv_options
            .iter()
            .map(|option| (option.name.clone(), option.value.clone()))
            .collect();
        let (mut options, mut startup_problem) =
            match advanced_settings::validate(settings.raw_mpv_config()) {
                Ok(options) => (options, None),
                Err(error) => (Vec::new(), Some(error)),
            };
        let mut startup = startup_options(&options);
        let engine_with_options = |startup: &[(String, String)]| {
            let mut decoder_options = mpv_options.clone();
            decoder_options.extend_from_slice(startup);
            let policy = DecoderPolicy::for_session(
                config.app.platform,
                config.hwdec.as_deref(),
                &decoder_options,
            );
            let plan = policy.plan(settings.hardware_decode_enabled());
            #[cfg(feature = "loopback-fixtures")]
            if allow_loopback_okpyt {
                return MpvEngine::new_with_loopback_okpyt(config, &plan.value, startup)
                    .map(|engine| (engine, policy));
            }
            let _ = allow_loopback_okpyt;
            MpvEngine::new(config, &plan.value, startup).map(|engine| (engine, policy))
        };
        let (engine, decoder_policy) = match engine_with_options(&startup) {
            Ok(result) => result,
            Err(error) if !startup.is_empty() => {
                let fallback = engine_with_options(&[])?;
                startup.clear();
                options.clear();
                startup_problem = Some(error);
                fallback
            }
            Err(error) => return Err(error),
        };
        let advanced = AdvancedConfig::start(&engine, &options, startup, startup_problem);
        let mut session = Self::start_with_options(
            Box::new(engine),
            SessionHistory::open_with_retention(&config.data_dir, retention),
            Some(settings),
            Some(config.data_dir.clone()),
            Some(config.cache_dir.clone()),
            mpv_options,
        );
        let prewarm = !okp_core::queue_resume::may_have_pending_queue(&config.config_dir);
        {
            let mut state = lock(&session.shared.state);
            state.history.load_snapshot_titles(&config.config_dir);
            state.url_resolver.set_prewarm_managed_tools(prewarm);
            if config.app.platform == okp_core::app::Platform::MacOs {
                // A passive relaunch should not contact YouTube just to resume
                // a local file. Guest playback remains available on demand.
                state.url_resolver.configure_guest_start(prewarm);
                state.defer_server_secondary_subtitle = true;
                state.relaunch.closes_on_private_switch = true;
            }
        }
        session.commands = Mutex::new(commands);
        session.decoder_policy = decoder_policy;
        session.advanced_config = Mutex::new(advanced);
        Ok(session)
    }

    /// [`Session::new`] from a config document.
    pub fn from_config_json(text: &str) -> Result<Self, String> {
        let config: SessionConfig = parse_envelope(text)
            .map_err(|(_, message)| format!("invalid session config: {message}"))?;
        Self::new(&config)
    }

    /// A session whose history is kept in memory only.
    #[cfg(test)]
    pub(crate) fn with_engine(engine: Box<dyn Engine>) -> Self {
        Self::start(
            engine,
            SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
            None,
        )
    }

    #[cfg(test)]
    pub(crate) fn set_preview_decoder(
        &self,
        decoder: impl Fn(&str, f64) -> Option<Vec<u8>> + Send + Sync + 'static,
        capacity: usize,
    ) {
        let signal = Arc::clone(&self.shared.signal);
        let mut state = lock(&self.shared.state);
        state.preview_worker = crate::seek_details::SessionPreviewWorker::with_decoder(
            Arc::new(move || signal.notify()),
            move |path, time| decoder(path.to_str()?, time),
            capacity,
        );
    }

    /// Decode hover frames of every source kind with `decoder` (tests keep
    /// storyboard sheets off the network).
    #[cfg(test)]
    pub(crate) fn set_preview_source_decoder(
        &self,
        decoder: impl Fn(&okp_core::seek_preview::PreviewSource, f64) -> Option<Vec<u8>>
        + Send
        + 'static,
    ) {
        let signal = Arc::clone(&self.shared.signal);
        let mut state = lock(&self.shared.state);
        state.preview_worker = crate::seek_details::SessionPreviewWorker::with_source_decoder(
            Arc::new(move || signal.notify()),
            decoder,
            okp_core::seek_preview::DEFAULT_CACHE_CAPACITY,
        );
    }

    #[cfg(test)]
    pub(crate) fn start(
        engine: Box<dyn Engine>,
        history: SessionHistory,
        settings: Option<SettingsStore>,
    ) -> Self {
        Self::start_with_cache(engine, history, settings, None)
    }

    #[cfg(test)]
    fn start_with_cache(
        engine: Box<dyn Engine>,
        history: SessionHistory,
        settings: Option<SettingsStore>,
        cache_dir: Option<std::path::PathBuf>,
    ) -> Self {
        Self::start_with_options(engine, history, settings, None, cache_dir, Vec::new())
    }

    #[cfg(test)]
    pub(crate) fn start_with_dirs(
        engine: Box<dyn Engine>,
        history: SessionHistory,
        settings: Option<SettingsStore>,
        data_dir: Option<std::path::PathBuf>,
        cache_dir: Option<std::path::PathBuf>,
    ) -> Self {
        Self::start_with_options(engine, history, settings, data_dir, cache_dir, Vec::new())
    }

    fn start_with_options(
        engine: Box<dyn Engine>,
        mut history: SessionHistory,
        settings: Option<SettingsStore>,
        data_dir: Option<std::path::PathBuf>,
        cache_dir: Option<std::path::PathBuf>,
        mpv_options: Vec<(String, String)>,
    ) -> Self {
        let signal = Arc::new(Signal::default());
        let listener_signal = Arc::clone(&signal);
        engine.set_listener(Some(Arc::new(move || listener_signal.notify())));
        let playlist_signal = Arc::clone(&signal);
        let history_signal = Arc::clone(&signal);
        let lyrics_signal = Arc::clone(&signal);
        let direction_signal = Arc::clone(&signal);
        let karaoke_signal = Arc::clone(&signal);
        let badges_signal = Arc::clone(&signal);
        let url_signal = Arc::clone(&signal);
        let link_signal = Arc::clone(&signal);
        let replay_signal = Arc::clone(&signal);
        let notify_signal = Arc::clone(&signal);
        let frames_signal = Arc::clone(&signal);
        let captions_signal = Arc::clone(&signal);
        let preview_signal = Arc::clone(&signal);
        let screenshot_signal = Arc::clone(&signal);
        let clip_export_signal = Arc::clone(&signal);
        let save_video_signal = Arc::clone(&signal);
        let configured_lrclib = settings.as_ref().and_then(SettingsStore::lrclib_base_url);
        let karaoke_url = settings
            .as_ref()
            .and_then(SettingsStore::karaoke_service_url);
        let karaoke_token = settings
            .as_ref()
            .and_then(SettingsStore::karaoke_service_token);
        let karaoke_vocal_level = settings
            .as_ref()
            .map_or(0, SettingsStore::karaoke_vocal_level);
        let uri_scheme_handling_enabled = settings
            .as_ref()
            .is_none_or(SettingsStore::uri_scheme_handling_enabled);
        let replay_cache_enabled = settings
            .as_ref()
            .is_none_or(SettingsStore::replay_cache_enabled);
        let replay_cache_capacity = settings.as_ref().map_or(
            DEFAULT_REPLAY_CACHE_CAPACITY_BYTES,
            SettingsStore::replay_cache_max_bytes,
        );
        let mut playlist = SessionPlaylist::new(Arc::new(move || playlist_signal.notify()));
        let mut initial_tracks = TrackState::default();
        let mut hand_picked = HandPickedTracks::default();
        let mut default_subtitle_scale = None;
        if let Some(store) = settings.as_ref() {
            history.set_resume_enabled(store.resume_enabled());
            playlist.apply_defaults(
                CoreRepeatMode::from_settings_value(store.repeat_mode()),
                store.shuffle_enabled(),
                store.auto_advance_enabled(),
            );
            if store.has_configured_volume() {
                let _ = engine.forward(
                    &Command::SetVolume {
                        volume: store.volume(),
                    },
                    0,
                );
            }
            let adjustments = store.video_adjustments();
            for adjustment in PictureAdjustment::ALL {
                let value = adjustment.value(adjustments);
                if value != 0.0 {
                    let _ = engine.set_picture_adjustment(adjustment, value);
                }
            }
            let sub_scale = store.subtitle_scale();
            default_subtitle_scale = Some(sub_scale);
            if (sub_scale - subtitle_style::DEFAULT_SCALE).abs() >= 0.005 {
                let _ = engine.forward(&Command::SetSubtitleScale { scale: sub_scale }, 0);
                initial_tracks.set_asked_scale(sub_scale);
            }
            let sub_position = store.subtitle_position();
            if sub_position != subtitle_style::DEFAULT_POSITION {
                let _ = engine.set_subtitle_position(sub_position as f64);
            }
            let _ = engine.set_subtitle_style(store.subtitle_style().options);
            let explicit_slang = mpv_options
                .iter()
                .rfind(|(name, _)| name.eq_ignore_ascii_case("slang"));
            if let Some((_, languages)) = explicit_slang {
                hand_picked.set_wish(SubtitleWish::new(None, Some(languages)));
            } else {
                if let Some(languages) = store.subtitle_default_language() {
                    let _ = engine.set_subtitle_language_preference(&languages);
                }
                hand_picked.set_wish(store.subtitle_wish());
            }
            let _ = engine.set_external_subtitle_autoload(store.subtitle_auto_load_external());
        }
        let audio = AudioState::new(settings.as_ref(), &*engine);
        let mut url_resolver =
            SessionUrlResolver::new(Arc::new(move || url_signal.notify()), mpv_options);
        if let Some(store) = settings.as_ref() {
            url_resolver.set_youtube_audio_language(&store.preferred_audio_language());
        }
        url_resolver.set_data_dir(data_dir.clone());
        url_resolver.set_cache_dir(cache_dir.clone());
        let private_at_init = history.is_private();
        url_resolver.set_private(private_at_init);
        // Unit tests never reach a yt-dlp installed on the test host: every web
        // page URL would resolve through it. A test that wants one configures it.
        #[cfg(test)]
        url_resolver
            .configure(okp_core::url_resolver::UrlResolverMode::Missing, None, None)
            .expect("the missing resolver mode needs no executable");
        let replay_yt_dlp = url_resolver.discover();
        history.set_waker(Arc::new(move || history_signal.notify()));
        let shared = Arc::new(Shared {
            engine,
            state: Mutex::new(State {
                machine: SessionMachine::new(),
                queue: Coalescer::new(),
                armed: true,
                observed_paused: None,
                audio_device_hold: okp_core::audio_device_hold::AudioDeviceHold::new(),
                observed_mute: None,
                audio_metadata: None,
                audio,
                load: None,
                seen_load: None,
                replaced_load: None,
                pending_tracks: Vec::new(),
                pending_subtitles: None,
                playlist,
                relaunch: relaunch::Relaunch::new(settings.as_ref(), Arc::clone(&signal)),
                fit: window::SourceFit::default(),
                video_transform: VideoTransform::default(),
                video_signal: VideoSignal::default(),
                end_failed: false,
                history,
                volume: VolumeTarget::default(),
                pending_speed: None,
                status: StatusState::default(),
                tracks: initial_tracks,
                hand_picked,
                subtitle_carried: None,
                subtitle_second_carried: None,
                defer_server_secondary_subtitle: false,
                subtitle_again: false,
                file_delays: FileDelays::default(),
                shown_delays: Default::default(),
                subtitle_run: 0,
                cue_sync: None,
                text_direction: TextDirection::new(Arc::new(move || direction_signal.notify())),
                dialogue: dialogue::Dialogue::default(),
                lyrics: SessionLyrics::new(
                    Arc::new(move || lyrics_signal.notify()),
                    cache_dir.clone(),
                    configured_lrclib,
                ),
                karaoke: SessionKaraoke::new(
                    Arc::new(move || karaoke_signal.notify()),
                    cache_dir.clone(),
                    karaoke_url,
                    karaoke_token,
                    karaoke_vocal_level,
                ),
                karaoke_badges: KaraokeBadges::new(
                    cache_dir.clone(),
                    Arc::new(move || badges_signal.notify()),
                ),
                url_resolver,
                url_posters: crate::url_poster::SessionUrlPosters::new(cache_dir.clone()),
                presented_generation: None,
                last_picture: None,
                public_chapter_replay: None,
                chapter_frames: crate::chapter_frames::ChapterFrames::new(Arc::new(move || {
                    frames_signal.notify()
                })),
                captions: crate::youtube_captions::YoutubeCaptions::with_waker(Arc::new(
                    move || captions_signal.notify(),
                )),
                told_captions: Vec::new(),
                resolved_engine_url: None,
                resolved_title: None,
                resolved_youtube: None,
                resolved_web_page: None,
                resolved_resume_from: None,
                failed_at: None,
                pending_guest_resume: None,
                resolved_is_live: false,
                link_dispatcher: SessionLinkDispatcher::new(Arc::new(move || link_signal.notify())),
                uri_scheme_handling_enabled,
                user_open_serial: 0,
                replay_cache: SessionReplayCache::new(
                    cache_dir.clone(),
                    replay_cache_enabled,
                    replay_cache_capacity,
                    replay_yt_dlp,
                    Arc::new(move || replay_signal.notify()),
                ),
                notify_signal,
                replay_engine_path: None,
                replay_cache_pin: None,
                replay_active_candidate: None,
                cached_playback_state: None,
                partial_replay: None,
                partial_seek_target: None,
                partial_continuation: None,
                pending_partial_exit: None,
                page_details: PageDetailsStore::default(),
                kept_chapters: None,
                continues_playback: false,
                suppress_history_geometry_once: false,
                pending_rollback_seeks: Vec::new(),
                pending_rollback_actions: Vec::new(),
                pending_commit_handoff: None,
                isolated_po_token_video_ids: HashMap::new(),
                webview_cookies_isolated: false,
                cookies_isolated_generation: None,
                policy_tainted_generation: None,
                pending_open_replay_verify: None,
                pending_handoff_prep: None,
                pending_handoff_reverify: None,
                prepared_handoff: None,
                explicit_audio_off: false,
                pending_replay_fallback: None,
                pending_local_handoff: None,
                pending_handoff_subtitles: None,
                handoff_files: Default::default(),
                pending_rollback_restore: None,
                active_resolved_meta: None,
                local_handoff_attempted: false,
                pending_stream_retry: None,
                legacy_replay_on_failure: false,
                legacy_replay_loading: None,
                stream_recovery_used: false,
                last_vod_position: None,
                guest_start: None,
                youtube_handoff: None,
                last_seek_at: None,
                round: RepeatRound::default(),
                end_failure: None,
                last_seek_completed_at: None,
                observed_seeking: false,
                source_generation: 0,
                video_click: ClickArbiter::new(),
                click_undo: None,
                seek_generation: 0,
                container_fps: None,
                ab_loop: AbLoopPoints::default(),
                chapter_detector: ChapterDetector::default(),
                observed_ab_loop: AbLoopPoints::default(),
                pending_ab_loop: None,
                pending_ab_loop_restore: None,
                pending_nav: None,
                preview_worker: SessionPreviewWorker::new(Arc::new(move || {
                    preview_signal.notify()
                })),
                last_observed_source: None,
                preview_media: None,
                preview_storyboard: None,
                karaoke_tracks: Vec::new(),
                last_loaded_tracks: Vec::new(),
                preview_source_generation: 0,
                screenshots: SessionScreenshots::new(
                    Arc::new(move || screenshot_signal.notify()),
                    cache_dir,
                ),
                clip_stream: None,
                clip_export: SessionClipExport::new(Arc::new(move || clip_export_signal.notify())),
                default_subtitle_scale,
                save_video: SessionSaveVideo::new_with_privacy(
                    data_dir,
                    private_at_init,
                    Arc::new(move || save_video_signal.notify()),
                ),
            }),
            signal,
            wakeup: Mutex::new(None),
            running: AtomicBool::new(true),
        });
        // Publish the engine's initial state (volume, speed) without waiting for
        // the first engine change.
        shared.signal.notify();
        let settings = Arc::new(Mutex::new(settings));
        let thread_shared = Arc::clone(&shared);
        let thread_settings = Arc::clone(&settings);
        let thread = thread::Builder::new()
            .name("okp-session-events".to_owned())
            .spawn(move || event_loop(&thread_shared, &thread_settings))
            .expect("spawning the session event thread must succeed");
        Self {
            shared,
            thread: Some(thread),
            commands: Mutex::new(CommandRegistry::default()),
            settings,
            decoder_policy: DecoderPolicy::default(),
            advanced_config: Mutex::new(AdvancedConfig::default()),
        }
    }

    /// Install, replace or (with `None`) remove the wakeup. When this returns,
    /// the previous wakeup is not running and will not be called again. If
    /// events are already waiting, the new wakeup fires promptly.
    pub fn set_wakeup(&self, wakeup: Option<Wakeup>) {
        let mut slot = lock(&self.shared.wakeup);
        let installed = wakeup.is_some();
        *slot = wakeup;
        if installed {
            // The new wakeup has not been told about a batch that is still
            // waiting, so it gets its own announcement.
            lock(&self.shared.state).armed = true;
        }
        drop(slot);
        self.shared.signal.notify();
    }

    /// Validate `command` with the core state machine and, only if it accepts,
    /// hand it to the engine. A playlist command is decided by the session's
    /// playlist, and an item it plays is opened the same way. A history action
    /// is carried out by the session itself.
    pub fn dispatch(&self, command: &Command) -> DispatchResult {
        if let Command::CloseForQuit { queue_incomplete } = command {
            return self.close_for_quit(*queue_incomplete);
        }
        if let Command::InvokeCommand { id } = command {
            return self.invoke_command(id);
        }
        if let Command::SetMpvConfig { text } = command {
            let mut settings = lock(&self.settings);
            return lock(&self.advanced_config).edit(&*self.shared.engine, settings.as_mut(), text);
        }
        if let Command::EditShortcuts { edit } = command {
            let mut settings = lock(&self.settings);
            let mut commands = lock(&self.commands);
            return settings::edit_shortcuts(settings.as_mut(), &mut commands, edit);
        }
        if let Command::VideoSettings { edit } = command {
            return self.edit_video_settings(*edit);
        }
        if let Command::SetAppearanceTheme { theme } = command {
            return settings::save_theme(lock(&self.settings).as_mut(), *theme);
        }
        if let Command::AudioSettings { action } = command {
            return self.dispatch_audio_settings(action);
        }
        if let Command::SetUriSchemeHandling { enabled } = command {
            let saved_changed =
                match settings::save_uri_scheme_handling(lock(&self.settings).as_mut(), *enabled) {
                    Ok(changed) => changed,
                    Err(message) => {
                        return DispatchResult::Rejected {
                            reason: RejectReason::Unavailable,
                            message,
                        };
                    }
                };
            let live_changed = {
                let mut state = lock(&self.shared.state);
                let prev = state.uri_scheme_handling_enabled;
                state.uri_scheme_handling_enabled = *enabled;
                prev != *enabled
            };
            self.shared.signal.notify();
            return if saved_changed || live_changed {
                DispatchResult::Applied {}
            } else {
                DispatchResult::NoOp {}
            };
        }
        if let Command::ReplayCache { action } = command {
            return match action {
                ReplayCacheAction::SetEnabled { enabled } => {
                    let saved_changed = match settings::save_replay_cache(
                        lock(&self.settings).as_mut(),
                        Some(*enabled),
                        None,
                    ) {
                        Ok(changed) => changed,
                        Err(message) => {
                            return DispatchResult::Rejected {
                                reason: RejectReason::Unavailable,
                                message,
                            };
                        }
                    };
                    let live_changed = {
                        let engine = &*self.shared.engine;
                        let mut state = lock(&self.shared.state);
                        let yt_dlp = state.url_resolver.discover();
                        let js_runtime = state.url_resolver.js_runtime_args();
                        state.replay_cache.set_tools(yt_dlp, js_runtime);
                        let changed = state.replay_cache.set_enabled(*enabled);
                        if !*enabled {
                            state.handle_policy_flip(engine, "replay cache disabled");
                        }
                        if changed || saved_changed {
                            state.queue.push(Event::Notice {
                                text: if *enabled {
                                    "Replay cache on".to_owned()
                                } else {
                                    "Replay cache off".to_owned()
                                },
                            });
                            state.queue.push_once(Event::ReplayCacheChanged {});
                            state.queue.push_once(Event::ChapterFramesChanged {});
                            state.resync_preview_source();
                        }
                        changed
                    };
                    self.shared.signal.notify();
                    if saved_changed || live_changed {
                        DispatchResult::Applied {}
                    } else {
                        DispatchResult::NoOp {}
                    }
                }
                ReplayCacheAction::SetLimit { max_bytes } => {
                    if !(MIN_REPLAY_CACHE_CAPACITY_BYTES..=MAX_REPLAY_CACHE_CAPACITY_BYTES)
                        .contains(max_bytes)
                    {
                        return DispatchResult::Rejected {
                            reason: RejectReason::InvalidArgument,
                            message: "Replay cache limit must be between 1 byte and 50 GiB."
                                .to_owned(),
                        };
                    }
                    let saved_changed = match settings::save_replay_cache(
                        lock(&self.settings).as_mut(),
                        None,
                        Some(*max_bytes),
                    ) {
                        Ok(changed) => changed,
                        Err(message) => {
                            return DispatchResult::Rejected {
                                reason: RejectReason::Unavailable,
                                message,
                            };
                        }
                    };
                    let (live_changed, evicted) = {
                        let mut state = lock(&self.shared.state);
                        let prev = state.replay_cache.capacity_bytes();
                        match state.replay_cache.set_capacity(*max_bytes) {
                            Ok(evicted) => {
                                state.queue.push_once(Event::ReplayCacheChanged {});
                                if evicted > 0 {
                                    state.queue.push_once(Event::ChapterFramesChanged {});
                                    state.resync_preview_source();
                                }
                                (prev != *max_bytes, evicted)
                            }
                            Err(message) => {
                                return DispatchResult::Rejected {
                                    reason: RejectReason::Unavailable,
                                    message,
                                };
                            }
                        }
                    };
                    self.shared.signal.notify();
                    if saved_changed || live_changed || evicted > 0 {
                        DispatchResult::Applied {}
                    } else {
                        DispatchResult::NoOp {}
                    }
                }
                ReplayCacheAction::CancelDownload {} => {
                    let cancelled = {
                        let mut state = lock(&self.shared.state);
                        state.cancel_handoff_prep();
                        let cancelled = state.replay_cache.cancel_by_viewer();
                        if cancelled {
                            state.queue.push(Event::Notice {
                                text: "Canceling replay download…".to_owned(),
                            });
                            state.queue.push_once(Event::ReplayCacheChanged {});
                        }
                        cancelled
                    };
                    self.shared.signal.notify();
                    if cancelled {
                        DispatchResult::Applied {}
                    } else {
                        DispatchResult::NoOp {}
                    }
                }
                ReplayCacheAction::Clear {} => {
                    let outcome = {
                        let mut state = lock(&self.shared.state);
                        if state.replay_engine_path.is_none() {
                            state.cancel_handoff_prep();
                        }
                        let cached_file_in_use = state.replay_engine_path.is_some()
                            || state.pending_open_replay_verify.is_some()
                            || state.pending_local_handoff.is_some()
                            || state.pending_commit_handoff.is_some();
                        let cleared = if cached_file_in_use {
                            state.replay_cache.clear()
                        } else {
                            state.replay_cache.clear_all()
                        };
                        match cleared {
                            Ok(notice) => {
                                state.public_chapter_replay = None;
                                state.queue.push(Event::Notice { text: notice });
                                state.queue.push_once(Event::ReplayCacheChanged {});
                                state.queue.push_once(Event::ChapterFramesChanged {});
                                state.resync_preview_source();
                                Ok(())
                            }
                            Err(message) => Err(message),
                        }
                    };
                    self.shared.signal.notify();
                    match outcome {
                        Ok(()) => DispatchResult::Applied {},
                        Err(message) => DispatchResult::Rejected {
                            reason: RejectReason::Unavailable,
                            message,
                        },
                    }
                }
            };
        }
        if let Command::History {
            action: HistoryAction::SetRetention { retention },
        } = command
        {
            let setting_changed =
                match settings::save_history_retention(lock(&self.settings).as_mut(), *retention) {
                    Ok(changed) => changed,
                    Err(message) => {
                        return DispatchResult::History {
                            result: HistoryActionResult::Failed { message },
                        };
                    }
                };
            let result = {
                let mut guard = lock(&self.shared.state);
                let state = &mut *guard;
                state
                    .history
                    .apply_retention(*retention, setting_changed, &mut state.queue)
            };
            self.shared.signal.notify();
            return DispatchResult::History { result };
        }

        if let Command::SetPlaybackSettings {
            resume,
            auto_advance,
            repeat,
            shuffle,
            gapless,
            default_volume,
        } = command
        {
            let patch = PlaybackSettingsPatch {
                resume: *resume,
                auto_advance: *auto_advance,
                repeat: repeat.map(CoreRepeatMode::from),
                shuffle: *shuffle,
                gapless: *gapless,
                volume: *default_volume,
            };
            let (updated, changed) =
                match settings::save_playback(lock(&self.settings).as_mut(), patch) {
                    Ok(outcome) => outcome,
                    Err(rejected) => return rejected,
                };
            let engine = &*self.shared.engine;
            let mut state = lock(&self.shared.state);
            let mut live_changed = false;
            if resume.is_some() && state.history.set_resume_enabled(updated.resume) {
                if !updated.resume {
                    state.relaunch.discard();
                }
                state.queue.push(Event::History {
                    event: crate::protocol::HistoryEvent::Changed {},
                });
                live_changed = true;
            }
            if state.playlist.apply_playback_settings(
                repeat.map(|_| CoreRepeatMode::from(updated.repeat)),
                shuffle.map(|_| updated.shuffle),
                auto_advance.map(|_| updated.auto_advance),
            ) {
                live_changed = true;
            }
            if default_volume.is_some() {
                state.volume.forget();
                let _ = engine.forward(
                    &Command::SetVolume {
                        volume: updated.default_volume,
                    },
                    0,
                );
                live_changed = true;
            }
            drop(state);
            self.shared.signal.notify();
            return if changed || live_changed {
                DispatchResult::Applied {}
            } else {
                DispatchResult::NoOp {}
            };
        }
        let mut saved_karaoke = false;
        if let Command::Karaoke {
            action: KaraokeAction::SaveService { service_url, token },
        } = command
        {
            saved_karaoke = match settings::save_karaoke_service(
                lock(&self.settings).as_mut(),
                service_url,
                token,
            ) {
                Ok(changed) => changed,
                Err(rejected) => return rejected,
            };
        }
        if let Command::Karaoke {
            action: KaraokeAction::SetVocalLevel { level },
        } = command
            && let Err(rejected) =
                settings::save_karaoke_vocal_level(lock(&self.settings).as_mut(), *level)
        {
            return rejected;
        }
        let engine = &*self.shared.engine;
        let mut state = lock(&self.shared.state);
        let mut checkpoint = None;
        let page = state.page_to_play(command);
        let result = match command.route() {
            _ if page.is_some() => {
                let place = page.unwrap_or_default();
                let whole = matches!(command, Command::SetPaused { .. } | Command::TogglePause {});
                if whole {
                    state.play_waiting(engine, place)
                } else {
                    state.play_page(engine, place)
                }
            }
            Route::Playlist(action) => {
                let opens = matches!(
                    action,
                    PlaylistAction::Open { .. }
                        | PlaylistAction::OpenSaved { .. }
                        | PlaylistAction::OpenTitle { .. }
                );
                let steps = matches!(
                    action,
                    PlaylistAction::Next {}
                        | PlaylistAction::Previous {}
                        | PlaylistAction::Jump { .. }
                );
                // A folder is read first, and may hold nothing that plays.
                let may_read = matches!(action, PlaylistAction::Open { .. });
                let public = !state.history.is_private();
                if may_read {
                    state.relaunch.gives_way();
                } else if opens {
                    state.replaced(public);
                }
                if opens || steps {
                    state.user_open_serial = state.user_open_serial.wrapping_add(1);
                }
                let from = state.playlist.list().current_index();
                let result = state.dispatch_playlist(engine, action);
                if may_read
                    && matches!(
                        result,
                        DispatchResult::Accepted { .. } | DispatchResult::Failed { .. }
                    )
                {
                    state.has_replaced(public);
                }
                if steps {
                    state.step_replaces_queue(from, &result);
                }
                result
            }
            Route::History(HistoryAction::Open {
                source,
                resume_from,
            }) => {
                let open = Command::Open {
                    source: source.clone(),
                    resume_from: *resume_from,
                    audio_track: None,
                    subtitle_track: None,
                };
                state.dispatch_player(engine, &open)
            }
            Route::History(action) => {
                let was_private = state.history.is_private();
                if matches!(action, HistoryAction::SetPrivate { enabled: true })
                    && !was_private
                    && !state.playlist.is_guest()
                {
                    state.public_chapter_replay = state.current_public_replay();
                }
                if matches!(action, HistoryAction::SetPrivate { enabled } if *enabled != was_private)
                    && state.relaunch.closes_on_private_switch
                {
                    // Account for an EOF or playhead sample already waiting in the engine.
                    state.refresh(engine, Instant::now());
                }
                let place = state.page_place();
                state.history_relaunch_boundary(action);
                let result = match action {
                    HistoryAction::CommitTrashed { source } => {
                        state.commit_trashed_history(engine, source)
                    }
                    _ => state.history_action(action),
                };
                state.page_starts_over(engine, place);
                let private = state.history.is_private();
                if was_private && !private {
                    state.restore_after_private(engine);
                    if let Some(playlist) = state.changed_playlist() {
                        state.queue.set_playlist(playlist);
                    }
                } else if !was_private && private {
                    checkpoint = state.private_checkpoint();
                }
                if state.lyrics.set_private(private) {
                    state.queue.push_once(Event::LyricsChanged {});
                }
                if state.karaoke.set_private(private) {
                    state.queue.push_once(Event::KaraokeChanged {});
                }
                if private {
                    state.chapter_frames.discard_images();
                }
                if was_private != private {
                    state.last_picture = None;
                    state.queue.push_once(Event::ChapterFramesChanged {});
                }
                state.sync_url_privacy_with_engine(engine);
                DispatchResult::History { result }
            }
            Route::Lyrics(LyricsAction::LoopPhrase {
                generation,
                first_line,
                line_count,
                guide,
            }) => state.loop_phrase(engine, *generation, *first_line, *line_count, *guide),
            Route::Lyrics(LyricsAction::EndPhrase { generation }) => {
                state.end_phrase(engine, *generation)
            }
            Route::Lyrics(action) => {
                let (result, changed) = state.lyrics.dispatch(action);
                if changed {
                    state.queue.push_once(Event::LyricsChanged {});
                }
                result
            }
            Route::Karaoke(KaraokeAction::Open {
                source,
                resume_from,
            }) => {
                let open = Command::Open {
                    source: source.clone(),
                    resume_from: *resume_from,
                    audio_track: None,
                    subtitle_track: None,
                };
                let result = state.dispatch_player(engine, &open);
                if matches!(result, DispatchResult::Accepted { .. }) {
                    state.karaoke.start_when_loaded(source.clone());
                }
                result
            }
            Route::Karaoke(action) => {
                let (result, changed) = state.karaoke.dispatch(action);
                let manual =
                    matches!(
                        action,
                        KaraokeAction::SetVocalLevel { .. } | KaraokeAction::SetMode { .. }
                    ) && matches!(result, DispatchResult::Applied {} | DispatchResult::NoOp {})
                        && state.cancel_vocal_guide();
                if changed || manual {
                    state.queue.push_once(Event::KaraokeChanged {});
                    state.sync_karaoke(engine);
                }
                if saved_karaoke && matches!(result, DispatchResult::NoOp {}) {
                    DispatchResult::Applied {}
                } else {
                    result
                }
            }
            Route::UrlResolver => match command {
                Command::PrefetchUrl { url } => {
                    let url = url.as_deref().map(str::trim).filter(|url| {
                        okp_core::youtube_access::youtube_video_id(url).is_some()
                            && !state.history.is_private()
                    });
                    let url = url.map(okp_core::url_start::url_identity);
                    let candidate = url.as_deref().filter(|url| {
                        let format = state.url_resolver.replay_format_for(url);
                        !state.replay_cache.can_replay(url, format.as_deref())
                    });
                    state.url_resolver.prefetch(candidate);
                    DispatchResult::Applied {}
                }
                Command::CancelUrlOpen { request_id } => {
                    state.refresh(engine, Instant::now());
                    if state.machine.machine().status() == PlaybackStatus::Opening
                        && state.status.is_url_open(*request_id)
                    {
                        let page = state.cancel_page(engine);
                        page.unwrap_or_else(|| state.dispatch_player(engine, &Command::Close {}))
                    } else {
                        DispatchResult::NoOp {}
                    }
                }
                Command::ConfigureUrlResolver {
                    mode,
                    executable,
                    timeout_ms,
                } => match state
                    .url_resolver
                    .configure(*mode, executable.clone(), *timeout_ms)
                {
                    Ok(()) => {
                        // The replay cache saves through the same `yt-dlp`.
                        let yt_dlp = state.url_resolver.discover();
                        let js_runtime = state.url_resolver.js_runtime_args();
                        if state.replay_cache.set_tools(yt_dlp, js_runtime) {
                            state.queue.push_once(Event::ReplayCacheChanged {});
                        }
                        DispatchResult::Applied {}
                    }
                    Err(message) => DispatchResult::Rejected {
                        reason: RejectReason::InvalidArgument,
                        message,
                    },
                },
                _ => rejected(RejectReason::Malformed),
            },
            Route::Integration => match command {
                Command::RestoreQueue {} => state.begin_relaunch(Arc::clone(&self.shared.signal)),
                Command::DiscardQueueResume {} => {
                    if state.history.is_private() {
                        state.relaunch.cancel();
                    } else {
                        state.relaunch.discard();
                    }
                    DispatchResult::Applied {}
                }
                Command::HandleLink { uri, origin } => {
                    state.relaunch.gives_way();
                    state.handle_link(engine, uri, *origin)
                }
                Command::HandleLaunchArgs { args, origin } => {
                    state.relaunch.gives_way();
                    state.handle_launch_args(engine, args, *origin)
                }
                _ => rejected(RejectReason::Malformed),
            },
            Route::Chapters(action) => state.dispatch_chapters(engine, action),
            Route::Caption {
                language,
                automatic,
            } => {
                state.refresh(engine, Instant::now());
                let private = state.history.is_private() || state.playlist.is_guest();
                if !state.captions.choose(language, automatic, private) {
                    return rejected(RejectReason::InvalidArgument);
                }
                state.poll_captions(engine);
                DispatchResult::Applied {}
            }
            Route::SeekDetails(action) => state.dispatch_seek_details(engine, action),
            Route::Screenshot(action) => {
                drop(state);
                let result = self.dispatch_screenshot(action);
                self.shared.signal.notify();
                return result;
            }
            Route::ClipExport(action) => state.dispatch_clip_export(engine, action),
            Route::Subtitles(action) => {
                drop(state);
                let result = self.dispatch_subtitles(action);
                self.shared.signal.notify();
                return result;
            }
            Route::SaveVideo(action) => {
                let result = state.dispatch_save_video(action);
                drop(state);
                self.shared.signal.notify();
                return result;
            }
            Route::YoutubeAccess(action) => match state.url_resolver.access_action(action) {
                Ok(()) => {
                    // The replay cache saves through the same `yt-dlp`.
                    let yt_dlp = state.url_resolver.discover();
                    let js_runtime = state.url_resolver.js_runtime_args();
                    if state.replay_cache.set_tools(yt_dlp, js_runtime) {
                        state.queue.push_once(Event::ReplayCacheChanged {});
                    }
                    match action {
                        crate::youtube_access::YoutubeAccessAction::Account { connected } => {
                            state.cancel_async_replay_work();
                            if *connected {
                                state.handle_policy_flip(engine, "youtube account connected");
                                state.queue.push_once(Event::ReplayCacheChanged {});
                            }
                        }
                        crate::youtube_access::YoutubeAccessAction::PoToken {
                            video_id,
                            lifetime_seconds,
                            session_token,
                            ..
                        } => {
                            let vid = video_id.trim().to_owned();
                            if !vid.is_empty() {
                                let expiry = Instant::now()
                                    + Duration::from_secs((*lifetime_seconds).max(1));
                                state
                                    .isolated_po_token_video_ids
                                    .insert(vid.clone(), expiry);
                            }
                            let matches_current = matches!(
                                state.machine.machine().snapshot().source.as_ref(),
                                Some(PlaylistItem::Url(url))
                                    if okp_core::youtube_access::youtube_video_id(url).as_deref()
                                        == Some(vid.as_str())
                            );
                            if matches_current || session_token.is_some() {
                                state.handle_policy_flip(engine, "youtube po token active");
                                state.queue.push_once(Event::ReplayCacheChanged {});
                            }
                        }
                        crate::youtube_access::YoutubeAccessAction::Cookies { cookies } => {
                            if !cookies.is_empty() {
                                state.webview_cookies_isolated = true;
                                state.cookies_isolated_generation = Some(state.source_generation);
                                state.handle_policy_flip(engine, "youtube cookies active");
                                state.queue.push_once(Event::ReplayCacheChanged {});
                            } else {
                                state.webview_cookies_isolated = false;
                            }
                        }
                        crate::youtube_access::YoutubeAccessAction::AccountCookies {
                            cookies,
                            ..
                        } if !cookies.is_empty() => {
                            state.cookies_isolated_generation = Some(state.source_generation);
                            state.handle_policy_flip(engine, "youtube account cookies active");
                            state.queue.push_once(Event::ReplayCacheChanged {});
                        }
                        _ => {}
                    }
                    DispatchResult::Applied {}
                }
                Err(message) => DispatchResult::Rejected {
                    reason: RejectReason::InvalidArgument,
                    message,
                },
            },
            // Handled above, before the state is locked.
            Route::Registry | Route::Settings | Route::ReplayCache => {
                rejected(RejectReason::Malformed)
            }
            Route::Player(_) => state.dispatch_player(engine, command),
        };
        let last = state.hand_picked.take_unsaved();
        drop(state);
        if let Some(checkpoint) = checkpoint {
            self.save_private_checkpoint(checkpoint);
        }
        save_last_choice(&self.settings, last);
        self.shared.signal.notify();
        result
    }

    /// The extractor this session would use now, for a transcription audio fetch.
    /// Like the replay cache, it carries no cookies or sign-in.
    #[must_use]
    pub fn transcription_audio_tools(&self) -> crate::transcription_audio::TranscriptionAudioTools {
        let state = lock(&self.shared.state);
        crate::transcription_audio::TranscriptionAudioTools {
            direct: crate::transcription_audio::TranscriptionAudioTools::guest(),
            yt_dlp: state.url_resolver.discover(),
            js_runtime: state.url_resolver.js_runtime_args(),
            youtube_cookies: None,
        }
    }

    /// Dispatch the first release immediately. Return whether the shell should
    /// toggle fullscreen. Zero cancels the gesture after a drag or view change.
    pub fn video_click(&self, count: i32) -> bool {
        let mut state = lock(&self.shared.state);
        let status = state.machine.machine().status();
        let source = status.is_active().then_some(state.source_generation);
        let previous = state.click_undo.take();
        let action = state.video_click.release(count, source);
        let paused = match action {
            ClickAction::Ignore => return false,
            ClickAction::ToggleFullscreen => return true,
            ClickAction::TogglePlayPause => status == PlaybackStatus::Playing,
            ClickAction::UndoPlayPauseAndToggleFullscreen => {
                let Some((_, was_paused)) = previous else {
                    return true;
                };
                was_paused
            }
        };
        // Check the source and submit under the same lock, even for a reopen
        // of the same path. An absolute restore also works before mpv has
        // reported the first release back to us.
        let result = state.dispatch_player(&*self.shared.engine, &Command::SetPaused { paused });
        match result {
            DispatchResult::Accepted { request_id } if action == ClickAction::TogglePlayPause => {
                state.click_undo = Some((request_id, !paused));
            }
            DispatchResult::Accepted { .. } => {}
            _ => {
                state.video_click.cancel();
                state.observed_paused = None;
            }
        }
        drop(state);
        self.shared.signal.notify();
        action == ClickAction::UndoPlayPauseAndToggleFullscreen
    }

    pub fn query(&self, query: &Query) -> QueryResult {
        match query {
            Query::Settings {} => QueryResult::Settings {
                settings: SettingsView::new(lock(&self.settings).as_ref()),
            },
            Query::PlaybackSettings {} => QueryResult::PlaybackSettings {
                playback: PlaybackSettingsView::new(lock(&self.settings).as_ref()),
            },
            Query::AudioSettings {} => {
                let settings = lock(&self.settings);
                self.with_refreshed_state(|state, snapshot| QueryResult::AudioSettings {
                    audio: state.audio.view(
                        settings.as_ref(),
                        snapshot,
                        state.tracks.view(snapshot).audio,
                    ),
                })
            }
            Query::MediaInformation {
                app_build,
                platform,
            }
            | Query::MediaInformationWithPage {
                app_build,
                platform,
            } => self.with_refreshed_state(|state, snapshot| {
                let mut information = snapshot.source.as_ref().and_then(|source| {
                    if !matches!(
                        snapshot.status,
                        Status::Playing | Status::Paused | Status::Ended
                    ) || state.end_failed
                    {
                        return None;
                    }
                    let (entry, info) = self.shared.engine.inspect_media_info()?;
                    state.is_current_load(Some(entry)).then(|| {
                        media_info_sheet(state, snapshot, source, info, app_build, platform)
                    })
                });
                if matches!(query, Query::MediaInformationWithPage { .. }) {
                    return QueryResult::MediaInformationWithPage {
                        source_generation: state.source_generation,
                        status: snapshot.status,
                        information,
                    };
                }
                if let Some(sheet) = &mut information {
                    sheet.youtube = None;
                    sheet.web_page = None;
                    sheet.description_parts.clear();
                }
                QueryResult::MediaInformation {
                    source_generation: state.source_generation,
                    status: snapshot.status,
                    information,
                }
            }),
            Query::SettingsSearch { text } => QueryResult::SettingsSearch {
                hits: settings::search(text),
            },
            Query::EngineDiagnostics {} => QueryResult::EngineDiagnostics {
                diagnostics: self.shared.engine.diagnostics(),
            },
            Query::Snapshot {} => QueryResult::Snapshot {
                snapshot: self.snapshot(),
            },
            Query::Transport { at } => QueryResult::Transport {
                transport: TransportView::project(&self.snapshot(), *at),
            },
            Query::OscLayout {
                width,
                spacing,
                padding,
                slots,
            } => {
                let mut ids = HashSet::new();
                if slots.len() > osc_overflow::OscControlId::CANONICAL_ORDER.len()
                    || slots
                        .iter()
                        .any(|slot| u16::try_from(slot.min_width).is_err() || !ids.insert(slot.id))
                {
                    return QueryResult::Rejected {
                        reason: RejectReason::Malformed,
                        message: "Invalid OSC slots".to_owned(),
                    };
                }
                QueryResult::OscLayout {
                    layout: osc_overflow::plan(
                        slots,
                        i32::from(*width),
                        i32::from(*spacing),
                        i32::from(*padding),
                        i32::from(*padding),
                    ),
                }
            }
            Query::StatusSurface {} => {
                self.with_refreshed_state(|state, snapshot| QueryResult::StatusSurface {
                    surface: state.status.surface(snapshot),
                })
            }
            Query::Tracks {} => self.with_refreshed_state(|state, snapshot| QueryResult::Tracks {
                tracks: state.tracks.view(snapshot),
            }),
            Query::SubtitleSettings {} => self.with_refreshed_state(|state, snapshot| {
                let settings_guard = lock(&self.settings);
                QueryResult::SubtitleSettings {
                    settings: subtitles::project_settings_view(
                        settings_guard.as_ref(),
                        &state.tracks,
                        snapshot,
                        state.history.is_private(),
                        state.dialogue.secondary_on_pause,
                    ),
                }
            }),
            Query::SceneSelection {} => self.with_refreshed_state(|state, snapshot| {
                let path = subtitles::searchable_path(&state.tracks, snapshot)
                    .filter(|p| p.is_absolute())
                    .and_then(|p| p.into_os_string().into_string().ok());
                QueryResult::SceneSelection {
                    track_id: path
                        .as_ref()
                        .and_then(|_| subtitles::primary_track_id(&state.tracks, snapshot)),
                    path,
                    source_generation: state.source_generation,
                    subtitle_carried: state.subtitle_carried == Some(state.source_generation),
                    subtitle_run: state.subtitle_run,
                }
            }),
            Query::SubtitleNow {} => QueryResult::SubtitleNow {
                answer: self.subtitle_now(),
            },
            Query::JellyfinSubtitlePlayback { at_engine } => {
                let actual = if *at_engine {
                    let opening = lock(&self.shared.state).source_generation;
                    self.shared
                        .engine
                        .subtitles_and_delay_now()
                        .map(|(slots, delay)| (opening, slots, delay))
                } else {
                    None
                };
                self.with_refreshed_state(|state, snapshot| QueryResult::JellyfinSubtitlePlayback {
                    playback: state.jellyfin_subtitle_playback(snapshot, actual.as_ref()),
                })
            }
            Query::SubtitleSearch { query, limit } => {
                self.with_refreshed_state_mut(|state| QueryResult::SubtitleSearch {
                    search: subtitles::search_cues(
                        &state.tracks,
                        state.queue.published(),
                        state.source_generation,
                        query,
                        *limit,
                        &mut state.cue_sync,
                    ),
                })
            }
            Query::Playlist {} => QueryResult::Playlist {
                playlist: lock(&self.shared.state).playlist_state(),
            },
            Query::QueueView {} => {
                self.with_refreshed_state(|state, snapshot| QueryResult::QueueView {
                    view: state.playlist.queue_view(snapshot.title.as_deref()),
                })
            }
            Query::ChapterFrames {} => self.with_refreshed_state(|state, snapshot| {
                let mut replay_path = None;
                let mut frames = Vec::new();
                if !state.history.is_private()
                    && !state.resolved_is_live
                    && matches!(snapshot.status, Status::Playing | Status::Paused)
                    && snapshot
                        .source
                        .as_ref()
                        .is_some_and(|s| s.kind == SourceKind::Url)
                {
                    if state.replay_cache.is_enabled() {
                        replay_path = if state.playlist.is_guest() {
                            // The queue stays isolated. Only a pre-existing public
                            // preview of this same load can be shown again.
                            state.public_chapter_replay.clone().filter(|p| p.is_file())
                        } else {
                            state.current_public_replay()
                        }
                        .and_then(|path| path.into_os_string().into_string().ok());
                    }
                    if !state.playlist.is_guest() && !snapshot.chapters.is_empty() {
                        frames = state.chapter_frames.images(replay_path.is_some());
                    }
                }
                QueryResult::ChapterFrames {
                    replay_path,
                    frames,
                }
            }),
            Query::Chapters {} => self.with_refreshed_state(|state, snapshot| {
                let bookmarks = snapshot
                    .source
                    .as_ref()
                    .filter(|source| source.kind == crate::protocol::SourceKind::Local)
                    .map(|source| state.history.bookmarks_for(&source.to_item()))
                    .unwrap_or_default();
                let detection = state.chapter_detector.state_for(
                    snapshot
                        .source
                        .as_ref()
                        .map(|source| source.location.as_str()),
                );
                QueryResult::Chapters {
                    view: ChaptersView::project(
                        snapshot,
                        &bookmarks,
                        state.history.is_private(),
                        detection,
                    ),
                }
            }),
            Query::Captions {} => self.with_refreshed_state(|state, _| QueryResult::Captions {
                captions: state.caption_offers(),
            }),
            Query::SeekDetails {} => {
                self.with_refreshed_state(|state, snapshot| QueryResult::SeekDetails {
                    view: SeekDetailsView::project(
                        snapshot,
                        state.container_fps,
                        state.ab_loop,
                        state.preview_source_generation,
                        &state.preview_worker,
                    ),
                })
            }
            Query::SeekPreview { fraction } => {
                self.with_refreshed_state(|state, snapshot| QueryResult::SeekPreview {
                    preview: SeekPreviewView::project(snapshot, *fraction, &state.preview_worker),
                })
            }
            Query::ClipExport {
                start_text,
                end_text,
                format,
            } => self.with_refreshed_state(|state, snapshot| QueryResult::ClipExport {
                view: state
                    .clip_export
                    .view(
                        &state.clip_export_source(snapshot),
                        state.ab_loop,
                        start_text.as_deref(),
                        end_text.as_deref(),
                        *format,
                    )
                    .with_editor(state.source_generation, state.container_fps),
            }),
            Query::AudioMetadata {} => {
                let state = lock(&self.shared.state);
                QueryResult::AudioMetadata {
                    source: state.queue.published().source.clone(),
                    value: state.audio_metadata.clone(),
                }
            }
            Query::Lyrics { at } => {
                let state = lock(&self.shared.state);
                let position = at.or(state.queue.published().time_pos);
                QueryResult::Lyrics {
                    lyrics: state.lyrics.view(position),
                }
            }
            Query::LyricsLookup { at } => {
                let state = lock(&self.shared.state);
                let position = at.or(state.queue.published().time_pos);
                QueryResult::LyricsLookup {
                    lyrics: state.lyrics.line_view(position),
                }
            }
            Query::LyricsStage { at } => {
                let state = lock(&self.shared.state);
                let position = at.or(state.queue.published().time_pos);
                QueryResult::LyricsStage {
                    lyrics: state.lyrics.stage_view(position),
                }
            }
            Query::Karaoke {} => {
                let state = lock(&self.shared.state);
                QueryResult::Karaoke {
                    karaoke: state.karaoke.view(),
                }
            }
            Query::KaraokeService {} => {
                let state = lock(&self.shared.state);
                QueryResult::KaraokeService {
                    karaoke_service: state.karaoke.service_view(),
                }
            }
            Query::WindowFit {
                video,
                backing_scale,
                visible_frame,
                min_size,
                chrome,
            } => QueryResult::WindowFit {
                frame: window::fit_window(
                    *video,
                    *backing_scale,
                    *visible_frame,
                    *min_size,
                    *chrome,
                ),
            },
            Query::InitialWindowFit {
                backing_scale,
                visible_frame,
                min_size,
                chrome,
            } => QueryResult::WindowFit {
                // The event thread records the size before it queues the change
                // that reports it, so a shell that saw the size can take its fit.
                frame: lock(&self.shared.state).fit.take_with(|video| {
                    window::fit_window(video, *backing_scale, *visible_frame, *min_size, *chrome)
                }),
            },
            Query::VideoClick { press_count } => QueryResult::VideoClick {
                intent: window::video_click_intent(*press_count),
            },
            Query::CompactWindowSize {
                video,
                maximum,
                proposed,
                current,
            } => QueryResult::CompactWindowSize {
                size: window::compact_size(*video, *maximum, proposed.zip(*current)),
            },
            Query::CompactWindowPlacement {
                frame,
                visible_frame,
                snap,
            } => QueryResult::WindowFit {
                frame: window::compact_placement(*frame, *visible_frame, *snap),
            },
            Query::History { query } => {
                let state = lock(&self.shared.state);
                let mut result = state.history.query(query);
                state.karaoke_badges.annotate(&mut result);
                QueryResult::History { result }
            }
            Query::CommandRegistry {
                fullscreen,
                mini_player,
            } => self.with_refreshed_state(|state, snapshot| QueryResult::CommandRegistry {
                commands: lock(&self.commands).resolve_with_context(
                    snapshot,
                    WindowState {
                        fullscreen: *fullscreen,
                        mini_player: *mini_player,
                    },
                    state.command_context(),
                ),
            }),
            Query::ShortcutTable {} => QueryResult::ShortcutTable {
                shortcuts: lock(&self.commands).shortcut_table(),
            },
            Query::CommandSurface {
                fullscreen,
                page,
                query,
            } => self.command_surface(
                WindowState {
                    fullscreen: *fullscreen,
                    mini_player: false,
                },
                *page,
                query,
            ),
            Query::CompactCommandSurface { page, query } => self.command_surface(
                WindowState {
                    fullscreen: false,
                    mini_player: true,
                },
                *page,
                query,
            ),
            Query::OpenFormats {} => QueryResult::OpenFormats {
                formats: OpenFormats::current(),
            },
            Query::OpenPaths { paths, folders } => QueryResult::OpenPaths {
                plan: open_paths::plan(paths, folders, self.snapshot().status),
            },
            Query::OpenUrlState {} => QueryResult::OpenUrlState {
                state: lock(&self.shared.state).url_resolver.open_url_state(),
            },
            Query::PlanOpenUrl { text } => QueryResult::OpenUrlPlan {
                plan: lock(&self.shared.state).url_resolver.plan_open_url(text),
            },
            Query::RepeatingShortcuts {} => QueryResult::RepeatingShortcuts {
                actions: lock(&self.commands).repeating_shortcuts(),
            },
            Query::InspectLink { uri } => {
                self.with_refreshed_state(|state, _| QueryResult::LinkInspection {
                    inspection: integration::inspect_link(uri, &state.link_playback_summary()),
                })
            }
            Query::IntegrationStatus { probe } => self.with_refreshed_state(|state, snapshot| {
                let mut effective = probe.clone();
                effective.uri_scheme.handling_enabled = state.uri_scheme_handling_enabled;
                effective.file_reveal.active_source_revealable = matches!(
                    snapshot.source.as_ref().map(|source| source.kind),
                    Some(SourceKind::Local)
                ) && matches!(
                    snapshot.status,
                    Status::Opening | Status::Playing | Status::Paused
                );
                effective.companion_handoff.private_session = state.history.is_private();
                effective.companion_handoff.history_index_available =
                    state.history.has_persistent_store();
                if effective.companion_handoff.last_handoff_summary.is_none() {
                    effective.companion_handoff.last_handoff_summary =
                        state.link_dispatcher.last_summary().map(str::to_owned);
                }
                QueryResult::IntegrationStatus {
                    status: evaluate_integration_status(&effective),
                }
            }),
            Query::ReplayCache {} => {
                self.with_refreshed_state(|state, _| QueryResult::ReplayCache {
                    replay_cache: state.replay_cache_view(),
                })
            }
            Query::AdvancedSettings {} => {
                let settings = lock(&self.settings);
                QueryResult::AdvancedSettings {
                    settings: lock(&self.advanced_config).view(settings.as_ref()),
                }
            }
            Query::VideoSettings {} => {
                self.with_refreshed_state(|state, _| QueryResult::VideoSettings {
                    settings: self
                        .decoder_policy
                        .view(lock(&self.settings).as_ref(), &state.video_signal),
                })
            }
            Query::ScreenshotSettings {} => QueryResult::ScreenshotSettings {
                settings: ScreenshotSettingsView::from_store(lock(&self.settings).as_ref()),
            },
            Query::SaveVideo {} => self.with_refreshed_state(|state, _| QueryResult::SaveVideo {
                state: state.save_video_view(),
            }),
        }
    }

    fn command_surface(&self, window: WindowState, page: CommandMenu, query: &str) -> QueryResult {
        self.with_refreshed_state(|state, snapshot| QueryResult::CommandSurface {
            surface: lock(&self.commands).surface_with_context(
                snapshot,
                window,
                state.command_context(),
                page,
                query,
            ),
        })
    }

    fn dispatch_audio_settings(&self, action: &AudioSettingsAction) -> DispatchResult {
        let mut settings = lock(&self.settings);
        let engine = &*self.shared.engine;
        let mut guard = lock(&self.shared.state);
        let state = &mut *guard;
        state.refresh(engine, Instant::now());
        let result = match action {
            AudioSettingsAction::SetDelay { seconds } => {
                let snapshot = state.queue.published();
                if !matches!(snapshot.status, Status::Playing | Status::Paused)
                    || !state
                        .tracks
                        .view(snapshot)
                        .audio
                        .iter()
                        .any(|track| track.selected)
                {
                    return audio_settings::rejected(
                        RejectReason::NoActiveMedia,
                        "Play an audio track before changing its delay.",
                    );
                }
                let Some(seconds) = audio_settings::normalized_delay(*seconds) else {
                    return audio_settings::rejected(
                        RejectReason::InvalidArgument,
                        "Audio delay must be finite.",
                    );
                };
                let command = Command::AudioSettings {
                    action: AudioSettingsAction::SetDelay { seconds },
                };
                match engine.forward(&command, 0) {
                    Ok(_) => {
                        state.history.dispatched(
                            &command,
                            true,
                            HistoryOpenIntent::Explicit,
                            state.machine.machine(),
                            engine,
                            &mut state.queue,
                        );
                        DispatchResult::Applied {}
                    }
                    Err(message) => audio_settings::rejected(RejectReason::Unavailable, message),
                }
            }
            _ => match settings.as_mut() {
                Some(store) => state
                    .audio
                    .edit(action, store, |edit| engine.apply_audio_setting(edit)),
                None => audio_settings::rejected(
                    RejectReason::Unavailable,
                    "Audio settings storage is unavailable.",
                ),
            },
        };
        if matches!(result, DispatchResult::Applied {}) {
            if matches!(action, AudioSettingsAction::SetLanguage { .. })
                && let Some(store) = settings.as_ref()
            {
                state
                    .url_resolver
                    .set_youtube_audio_language(&store.preferred_audio_language());
                state.sync_queue_prefetch();
            }
            state.queue.push_once(Event::AudioSettingsChanged {});
        }
        drop(guard);
        drop(settings);
        self.shared.signal.notify();
        result
    }

    fn dispatch_screenshot(&self, action: &ScreenshotAction) -> DispatchResult {
        match action {
            ScreenshotAction::SetSettings {
                format,
                directory,
                reset_directory,
            } => {
                if *reset_directory && directory.is_some() {
                    return DispatchResult::Screenshot {
                        result: ScreenshotActionResult::Unavailable {
                            message:
                                "Choose either a custom screenshot folder or reset to default."
                                    .to_owned(),
                        },
                    };
                }
                let dir_patch = if *reset_directory {
                    Some(None)
                } else if let Some(raw) = directory {
                    let trimmed = raw.trim();
                    let path = PathBuf::from(trimmed);
                    if trimmed.is_empty() || !path.is_absolute() {
                        return DispatchResult::Screenshot {
                            result: ScreenshotActionResult::Unavailable {
                                message: "Screenshot folder must be an absolute path.".to_owned(),
                            },
                        };
                    }
                    Some(Some(path))
                } else {
                    None
                };
                let patch = ScreenshotSettingsPatch {
                    format: *format,
                    directory: dir_patch,
                };
                let mut guard = lock(&self.settings);
                match settings::save_screenshots(guard.as_mut(), patch) {
                    Ok(changed) => {
                        let view = ScreenshotSettingsView::from_store(guard.as_ref());
                        drop(guard);
                        if changed {
                            lock(&self.shared.state).queue.push_once(Event::Screenshot {
                                event: ScreenshotEvent::SettingsChanged {},
                            });
                        }
                        DispatchResult::Screenshot {
                            result: ScreenshotActionResult::Done { settings: view },
                        }
                    }
                    Err(message) => DispatchResult::Screenshot {
                        result: ScreenshotActionResult::Unavailable { message },
                    },
                }
            }
            ScreenshotAction::ConsumeClipboard { request_id } => {
                lock(&self.shared.state)
                    .screenshots
                    .consume_clipboard(*request_id);
                let view = ScreenshotSettingsView::from_store(lock(&self.settings).as_ref());
                DispatchResult::Screenshot {
                    result: ScreenshotActionResult::Done { settings: view },
                }
            }
            ScreenshotAction::SaveClean {} | ScreenshotAction::SaveWithSubtitles {} => {
                let mode = if matches!(action, ScreenshotAction::SaveWithSubtitles {}) {
                    ScreenshotMode::WithSubtitles
                } else {
                    ScreenshotMode::Clean
                };
                let (directory, format) = {
                    let guard = lock(&self.settings);
                    let default_dir = default_screenshot_dir();
                    let configured = guard.as_ref().and_then(SettingsStore::screenshot_directory);
                    let format = guard
                        .as_ref()
                        .map_or(ScreenshotFormat::Png, SettingsStore::screenshot_format);
                    (
                        resolve_screenshot_dir(configured.as_deref(), &default_dir),
                        format,
                    )
                };
                let mut state = lock(&self.shared.state);
                state.refresh(&*self.shared.engine, Instant::now());
                let (media_path, context) = match state.capture_eligibility() {
                    Ok(eligible) => eligible,
                    Err(message) => {
                        return DispatchResult::Screenshot {
                            result: ScreenshotActionResult::Unavailable { message },
                        };
                    }
                };
                let request_id = state
                    .screenshots
                    .start_saved(directory, media_path, context, format, mode);
                DispatchResult::Screenshot {
                    result: ScreenshotActionResult::Started { request_id },
                }
            }
            ScreenshotAction::CopyFrame {} => {
                let mut state = lock(&self.shared.state);
                state.refresh(&*self.shared.engine, Instant::now());
                let (_, context) = match state.capture_eligibility() {
                    Ok(eligible) => eligible,
                    Err(message) => {
                        return DispatchResult::Screenshot {
                            result: ScreenshotActionResult::Unavailable { message },
                        };
                    }
                };
                let request_id = state.screenshots.start_clipboard(context);
                DispatchResult::Screenshot {
                    result: ScreenshotActionResult::Started { request_id },
                }
            }
        }
    }

    fn sync_subtitle_cue(
        &self,
        context: subtitles::SubtitleCueContext,
        cue_index: Option<u64>,
    ) -> SubtitleActionResult {
        // Match TrackState's tolerance for an acknowledged delay.
        const DELAY_EPSILON: f64 = 0.000_5;
        let engine = &*self.shared.engine;
        let mut state = lock(&self.shared.state);
        state.refresh(engine, Instant::now());
        let snapshot = state.queue.published();
        let Some(sync) = state.cue_sync.as_ref().filter(|sync| {
            sync.is_current(context, &state.tracks, snapshot, state.source_generation)
        }) else {
            return SubtitleActionResult::Unavailable {
                message: "The subtitle track changed. Search the current track again.".to_owned(),
            };
        };
        let previous = state.tracks.delay(snapshot.subtitle_delay);
        if !previous.is_finite() || previous.abs() > okp_core::subtitle_delay::MAX_ENTRY_SECONDS {
            return SubtitleActionResult::Unavailable {
                message: "The current subtitle delay cannot be restored.".to_owned(),
            };
        }
        let seconds = if let Some(index) = cue_index {
            // The UI snapshot can be up to one timeline interval behind the engine.
            let position = state.machine.machine().snapshot().time_pos;
            match sync.delay_for_hit(index, position) {
                Ok(delay) => delay,
                Err(message) => {
                    return SubtitleActionResult::Unavailable {
                        message: message.to_owned(),
                    };
                }
            }
        } else {
            let Some((before, _)) = sync
                .undo
                .filter(|(_, applied)| (previous - applied).abs() < DELAY_EPSILON)
            else {
                return SubtitleActionResult::Unavailable {
                    message: "There is no subtitle sync to undo for this track.".to_owned(),
                };
            };
            before
        };
        let changed = (seconds - previous).abs() >= DELAY_EPSILON;
        if changed {
            // Keep the ordinary delay command's history, privacy and event handling.
            match state.forward(engine, &Command::SetSubtitleDelay { seconds }) {
                DispatchResult::Accepted { .. } => {
                    if let Some(sync) = &mut state.cue_sync {
                        sync.undo = cue_index.map(|_| (previous, seconds));
                    }
                }
                DispatchResult::Failed { message, .. }
                | DispatchResult::Rejected { message, .. } => {
                    return SubtitleActionResult::Failed { message };
                }
                _ => {
                    return SubtitleActionResult::Failed {
                        message: "Could not change subtitle delay.".to_owned(),
                    };
                }
            }
        }
        let settings = Box::new(subtitles::project_settings_view(
            lock(&self.settings).as_ref(),
            &state.tracks,
            state.queue.published(),
            state.history.is_private(),
            state.dialogue.secondary_on_pause,
        ));
        let message = format!("Subtitle delay: {}", settings.delay.label);
        if changed {
            SubtitleActionResult::Done { message, settings }
        } else {
            SubtitleActionResult::Unchanged { message, settings }
        }
    }

    fn dispatch_subtitles(&self, action: &SubtitleAction) -> DispatchResult {
        let engine = &*self.shared.engine;
        match action {
            SubtitleAction::PreloadJellyfin {
                path,
                language,
                name,
                source_generation,
                kept,
                location,
            } => {
                let mut state = lock(&self.shared.state);
                state.refresh(engine, Instant::now());
                let snapshot = state.queue.published();
                if state.history.is_private()
                    || state.source_generation != *source_generation
                    || !matches!(snapshot.status, Status::Playing | Status::Paused)
                    || !snapshot.source.as_ref().is_some_and(|source| {
                        source.kind == SourceKind::Url
                            && okp_core::jellyfin::is_direct_play(&source.location)
                            && location.as_ref().is_none_or(|it| *it == source.location)
                    })
                    || !kept
                        && lock(&self.settings)
                            .as_ref()
                            .is_some_and(|store| !store.subtitle_auto_load_external())
                {
                    return DispatchResult::NoOp {};
                }
                if state.tracks.subtitle_from(path).is_some() {
                    return DispatchResult::Applied {}; // the player has it already
                }
                let file = Path::new(path);
                if !(2..=3).contains(&language.len())
                    || !language.bytes().all(|b| b.is_ascii_lowercase())
                    || !file.is_absolute()
                    || file
                        .extension()
                        .is_none_or(|ext| ext != "srt" && ext != "ass")
                    || !file.is_file()
                {
                    return rejected(RejectReason::InvalidArgument);
                }
                let name = name
                    .as_deref()
                    .filter(|name| name.len() <= 400 && !name.chars().any(char::is_control));
                let title = okp_core::jellyfin::server_subtitle_title(name);
                match engine.preload_jellyfin_subtitle(path, &title, language) {
                    Ok(()) => DispatchResult::Applied {},
                    Err(message) => DispatchResult::Subtitles {
                        result: SubtitleActionResult::Failed { message },
                    },
                }
            }
            SubtitleAction::Restore {
                id,
                path,
                remembered,
            } => {
                let mut state = lock(&self.shared.state);
                state.refresh(engine, Instant::now());
                let id = match path {
                    // Added again while it still loads, it would be there twice.
                    Some(path) => match state.tracks.subtitle_from(path) {
                        Some(id) => Some(id),
                        None => return DispatchResult::NoOp {},
                    },
                    None => *id,
                };
                let command = Command::SelectTrack {
                    kind: TrackKind::Subtitle,
                    id,
                };
                let mut picked = state.hand_picked.clone();
                let result = state.dispatch_player(engine, &command);
                if *remembered
                    && path.is_none()
                    && matches!(result, DispatchResult::Accepted { .. })
                {
                    let private = state.history.is_private() || state.playlist.is_guest();
                    picked.remembered(id, private);
                }
                state.hand_picked = picked;
                result
            }
            SubtitleAction::ReplayDialogue {}
            | SubtitleAction::SecondaryOnPause { .. }
            | SubtitleAction::DriftAnchor { .. } => DispatchResult::Subtitles {
                result: self.dispatch_dialogue(action),
            },
            SubtitleAction::SyncCue { cue_index, context } => DispatchResult::Subtitles {
                result: self.sync_subtitle_cue(*context, Some(*cue_index)),
            },
            SubtitleAction::UndoCueSync { context } => DispatchResult::Subtitles {
                result: self.sync_subtitle_cue(*context, None),
            },
            SubtitleAction::SelectSecondary { id } | SubtitleAction::RestoreSecondary { id } => {
                let remembered = matches!(action, SubtitleAction::RestoreSecondary { .. });
                let mut state = lock(&self.shared.state);
                state.refresh(engine, Instant::now());
                let snapshot = state.queue.published().clone();
                if !matches!(snapshot.status, Status::Playing | Status::Paused) {
                    return DispatchResult::Subtitles {
                        result: SubtitleActionResult::Unavailable {
                            message: "Open media before choosing a secondary subtitle.".to_owned(),
                        },
                    };
                }
                let current_secondary = state.tracks.effective_secondary_subtitle_id(&snapshot);
                if let Some(track_id) = *id {
                    let Some(track) = snapshot
                        .tracks
                        .iter()
                        .find(|track| track.kind == TrackKind::Subtitle && track.id == track_id)
                    else {
                        return DispatchResult::Subtitles {
                            result: SubtitleActionResult::Unavailable {
                                message: "That subtitle track is no longer available.".to_owned(),
                            },
                        };
                    };
                    if subtitle_tracks::is_primary_subtitle(
                        track.id,
                        track.selected,
                        current_secondary,
                    ) {
                        return DispatchResult::Subtitles {
                            result: SubtitleActionResult::Unavailable {
                                message: "That track is already selected as the primary subtitle."
                                    .to_owned(),
                            },
                        };
                    }
                }
                if current_secondary == *id {
                    // The engine has it so for this moment, and a handoff would still give its own back.
                    state.handoff_remembers_subtitle(SubtitlePlace::Second, *id);
                    if remembered {
                        let private = state.history.is_private() || state.playlist.is_guest();
                        state.hand_picked.remembered_second(*id, private);
                    }
                    let view = subtitles::project_settings_view(
                        lock(&self.settings).as_ref(),
                        &state.tracks,
                        &snapshot,
                        state.history.is_private(),
                        state.dialogue.secondary_on_pause,
                    );
                    return DispatchResult::Subtitles {
                        result: SubtitleActionResult::Unchanged {
                            message: "Secondary subtitle unchanged.".to_owned(),
                            settings: Box::new(view),
                        },
                    };
                }
                if state.is_handoff_staging() {
                    state.abort_staging_cleanly(engine);
                }
                if state.is_handoff_switching() {
                    state.queue_switch_action(PendingSwitchAction::SelectSecondarySubtitle {
                        id: *id,
                        request_id: 0,
                    });
                } else {
                    state.before_second_subtitle(engine, *id);
                    if let Err(message) = engine.select_secondary_subtitle(*id) {
                        return DispatchResult::Subtitles {
                            result: SubtitleActionResult::Failed { message },
                        };
                    }
                }
                state.handoff_remembers_subtitle(SubtitlePlace::Second, *id);
                state.interrupt_dialogue(engine);
                state.tracks.set_asked_secondary(*id);
                let private = state.history.is_private() || state.playlist.is_guest();
                if remembered {
                    state.hand_picked.remembered_second(*id, private);
                } else {
                    state
                        .hand_picked
                        .picked(TrackSlot::SecondarySubtitle, *id, private);
                    state.history.record_secondary_subtitle(*id, Instant::now());
                    state.file_delays.chosen = true;
                    state.follow_file_delays(engine, Instant::now());
                }
                if let Some(cached) = &mut state.cached_playback_state {
                    let sub_track = (*id).and_then(|sec_id| {
                        snapshot
                            .tracks
                            .iter()
                            .find(|t| t.kind == TrackKind::Subtitle && t.id == sec_id)
                    });
                    cached.secondary_subtitle_intent = sub_track
                        .map(|t| {
                            SelectedTrackIntent::Match(okp_core::replay_handoff::TrackDescriptor {
                                id: t.id,
                                lang: t.lang.clone(),
                                title: t.title.clone(),
                                codec: None,
                                default: false,
                                external: false,
                                external_filename: None,
                            })
                        })
                        .unwrap_or(SelectedTrackIntent::Off);
                }
                state.queue.push_once(Event::SubtitlesChanged {});
                let view = subtitles::project_settings_view(
                    lock(&self.settings).as_ref(),
                    &state.tracks,
                    &snapshot,
                    state.history.is_private(),
                    state.dialogue.secondary_on_pause,
                );
                let message = if id.is_some() {
                    format!("Secondary subtitle: {}", view.secondary_label)
                } else {
                    "Secondary subtitle off".to_owned()
                };
                DispatchResult::Subtitles {
                    result: SubtitleActionResult::Done {
                        message,
                        settings: Box::new(view),
                    },
                }
            }
            SubtitleAction::UpdateSettings {
                scale,
                position,
                style,
                default_language,
                clear_default_language,
                auto_load_external,
            } => {
                if scale.is_some_and(|value| !value.is_finite()) {
                    return DispatchResult::Rejected {
                        reason: RejectReason::NotFinite,
                        message: RejectReason::NotFinite.describe().to_owned(),
                    };
                }
                let language_patch = if *clear_default_language {
                    Some(None)
                } else {
                    default_language.clone().map(Some)
                };
                let patch = SubtitleSettingsPatch {
                    scale: *scale,
                    position: *position,
                    style: style.clone(),
                    default_language: language_patch,
                    last_choice: None,
                    auto_load_external: *auto_load_external,
                };
                // Keep the persisted defaults and their live application ordered with opens
                // and other subtitle edits.
                let mut state = lock(&self.shared.state);
                let (changed, saved_scale, saved_pos, saved_style, saved_lang, saved_autoload) = {
                    let mut guard = lock(&self.settings);
                    match subtitles::save_subtitle_settings(guard.as_mut(), patch) {
                        Ok(changed) => {
                            let store = guard.as_ref().expect("settings store present on Ok");
                            (
                                changed,
                                store.subtitle_scale(),
                                store.subtitle_position(),
                                store.subtitle_style(),
                                store.subtitle_default_language(),
                                store.subtitle_auto_load_external(),
                            )
                        }
                        Err(message) => {
                            return DispatchResult::Subtitles {
                                result: SubtitleActionResult::Failed { message },
                            };
                        }
                    }
                };

                let mut apply_error: Option<String> = None;
                if style.is_some()
                    && let Err(error) = engine.set_subtitle_style(saved_style.options)
                {
                    apply_error = Some(error);
                }
                if position.is_some()
                    && let Err(error) = engine.set_subtitle_position(saved_pos as f64)
                {
                    apply_error = apply_error.or(Some(error));
                }
                if scale.is_some() {
                    state.default_subtitle_scale = Some(saved_scale);
                    match engine.forward(&Command::SetSubtitleScale { scale: saved_scale }, 0) {
                        Ok(_) => state.tracks.set_asked_scale(saved_scale),
                        Err(error) => apply_error = apply_error.or(Some(error)),
                    }
                }
                if (default_language.is_some() || *clear_default_language)
                    && let Err(error) =
                        engine.set_subtitle_language_preference(saved_lang.as_deref().unwrap_or(""))
                {
                    apply_error = apply_error.or(Some(error));
                }
                if default_language.is_some() || *clear_default_language {
                    let settings = lock(&self.settings);
                    let wish = settings.as_ref().map(SettingsStore::subtitle_wish);
                    drop(settings);
                    state.hand_picked.set_wish(wish.unwrap_or_default());
                }
                if auto_load_external.is_some()
                    && let Err(error) = engine.set_external_subtitle_autoload(saved_autoload)
                {
                    apply_error = apply_error.or(Some(error));
                }

                state.refresh(engine, Instant::now());
                let snapshot = state.queue.published().clone();
                if changed || scale.is_some() || position.is_some() || style.is_some() {
                    state.queue.push_once(Event::SubtitlesChanged {});
                }
                let view = subtitles::project_settings_view(
                    lock(&self.settings).as_ref(),
                    &state.tracks,
                    &snapshot,
                    state.history.is_private(),
                    state.dialogue.secondary_on_pause,
                );
                if let Some(message) = apply_error {
                    let message = if changed {
                        format!(
                            "Subtitle defaults were saved. Some changes could not be applied live. {message}"
                        )
                    } else {
                        message
                    };
                    return DispatchResult::Subtitles {
                        result: SubtitleActionResult::Failed { message },
                    };
                }
                let result = if changed {
                    SubtitleActionResult::Done {
                        message: "Subtitle settings updated".to_owned(),
                        settings: Box::new(view),
                    }
                } else {
                    SubtitleActionResult::Unchanged {
                        message: "Subtitle settings unchanged".to_owned(),
                        settings: Box::new(view),
                    }
                };
                DispatchResult::Subtitles { result }
            }
            SubtitleAction::CycleStyle {} => {
                let next_key = {
                    let guard = lock(&self.settings);
                    let current = guard
                        .as_ref()
                        .map_or(&subtitle_style::DEFAULT, SettingsStore::subtitle_style);
                    subtitle_style::next(current).key.to_owned()
                };
                self.dispatch_subtitles(&SubtitleAction::UpdateSettings {
                    scale: None,
                    position: None,
                    style: Some(next_key),
                    default_language: None,
                    clear_default_language: false,
                    auto_load_external: None,
                })
            }
            SubtitleAction::StepCue { direction } => {
                let mut state = lock(&self.shared.state);
                state.refresh(engine, Instant::now());
                let snapshot = state.queue.published().clone();
                if !matches!(snapshot.status, Status::Playing | Status::Paused) {
                    return DispatchResult::Subtitles {
                        result: SubtitleActionResult::Unavailable {
                            message: "Open media before stepping between subtitle cues.".to_owned(),
                        },
                    };
                }
                let secondary_id = state.tracks.effective_secondary_subtitle_id(&snapshot);
                let has_primary = subtitle_tracks::has_primary_subtitle(
                    snapshot
                        .tracks
                        .iter()
                        .filter(|track| track.kind == TrackKind::Subtitle)
                        .map(|track| (track.id, track.selected)),
                    secondary_id,
                );
                if !has_primary {
                    return DispatchResult::Subtitles {
                        result: SubtitleActionResult::Unavailable {
                            message: "Select a subtitle track to jump between cues.".to_owned(),
                        },
                    };
                }
                let delay = state.tracks.delay(snapshot.subtitle_delay);
                let position = snapshot.time_pos.unwrap_or(0.0);
                let search_source =
                    subtitles::resolve_search_source(&state.tracks, &snapshot, secondary_id);
                if let SubtitleSearchSource::Available(path) = search_source
                    && let Ok(maybe_target) =
                        subtitles::resolve_external_cue_step(&path, position, delay, *direction)
                {
                    let Some(target) = maybe_target else {
                        return DispatchResult::Subtitles {
                            result: SubtitleActionResult::Unavailable {
                                message: match direction {
                                    SubtitleCueStep::Previous => "No previous subtitle cue",
                                    SubtitleCueStep::Next => "No next subtitle cue",
                                }
                                .to_owned(),
                            },
                        };
                    };
                    let seek = Command::Seek {
                        seconds: target,
                        mode: SeekMode::Absolute,
                        precision: SeekPrecision::Exact,
                    };
                    let seek_result = state.forward(engine, &seek);
                    let view = subtitles::project_settings_view(
                        lock(&self.settings).as_ref(),
                        &state.tracks,
                        state.queue.published(),
                        state.history.is_private(),
                        state.dialogue.secondary_on_pause,
                    );
                    return match seek_result {
                        DispatchResult::Accepted { .. }
                        | DispatchResult::Applied {}
                        | DispatchResult::NoOp {} => DispatchResult::Subtitles {
                            result: SubtitleActionResult::Done {
                                message: format!(
                                    "Jumped to {}",
                                    okp_core::time_code::format(target)
                                ),
                                settings: Box::new(view),
                            },
                        },
                        DispatchResult::Rejected { message, .. }
                        | DispatchResult::Failed { message, .. } => DispatchResult::Subtitles {
                            result: SubtitleActionResult::Failed { message },
                        },
                        _ => DispatchResult::Subtitles {
                            result: SubtitleActionResult::Done {
                                message: format!(
                                    "Jumped to {}",
                                    okp_core::time_code::format(target)
                                ),
                                settings: Box::new(view),
                            },
                        },
                    };
                }
                let step = match direction {
                    SubtitleCueStep::Previous => -1,
                    SubtitleCueStep::Next => 1,
                };
                state.round.sought(Instant::now());
                engine.started_again();
                if let Err(message) = engine.seek_subtitle_cue(step, 0) {
                    return DispatchResult::Subtitles {
                        result: SubtitleActionResult::Failed { message },
                    };
                }
                let view = subtitles::project_settings_view(
                    lock(&self.settings).as_ref(),
                    &state.tracks,
                    &snapshot,
                    state.history.is_private(),
                    state.dialogue.secondary_on_pause,
                );
                let message = match direction {
                    SubtitleCueStep::Previous => "Previous subtitle cue",
                    SubtitleCueStep::Next => "Next subtitle cue",
                };
                DispatchResult::Subtitles {
                    result: SubtitleActionResult::Done {
                        message: message.to_owned(),
                        settings: Box::new(view),
                    },
                }
            }
            SubtitleAction::SeekToCue {
                start_seconds,
                context,
            } => {
                if !start_seconds.is_finite() {
                    return DispatchResult::Rejected {
                        reason: RejectReason::NotFinite,
                        message: RejectReason::NotFinite.describe().to_owned(),
                    };
                }
                let mut state = lock(&self.shared.state);
                state.refresh(engine, Instant::now());
                let snapshot = state.queue.published().clone();
                if !matches!(snapshot.status, Status::Playing | Status::Paused) {
                    return DispatchResult::Subtitles {
                        result: SubtitleActionResult::Unavailable {
                            message: "Open media before jumping to a subtitle cue.".to_owned(),
                        },
                    };
                }
                if state.source_generation != context.source_generation
                    || subtitles::primary_track_id(&state.tracks, &snapshot)
                        != Some(context.track_id)
                {
                    return DispatchResult::Subtitles {
                        result: SubtitleActionResult::Unavailable {
                            message: "The subtitle track changed. Search the current track again."
                                .to_owned(),
                        },
                    };
                }
                let delay = state.tracks.delay(snapshot.subtitle_delay);
                let Some(target) =
                    okp_core::subtitle_search::delayed_cue_seek_target(*start_seconds, delay)
                else {
                    return DispatchResult::Subtitles {
                        result: SubtitleActionResult::Failed {
                            message: "Could not seek to subtitle cue.".to_owned(),
                        },
                    };
                };
                let seek = Command::Seek {
                    seconds: target,
                    mode: SeekMode::Absolute,
                    precision: SeekPrecision::Exact,
                };
                let seek_result = state.forward(engine, &seek);
                let view = subtitles::project_settings_view(
                    lock(&self.settings).as_ref(),
                    &state.tracks,
                    state.queue.published(),
                    state.history.is_private(),
                    state.dialogue.secondary_on_pause,
                );
                match seek_result {
                    DispatchResult::Accepted { .. }
                    | DispatchResult::Applied {}
                    | DispatchResult::NoOp {} => DispatchResult::Subtitles {
                        result: SubtitleActionResult::Done {
                            message: format!("Jumped to {}", okp_core::time_code::format(target)),
                            settings: Box::new(view),
                        },
                    },
                    DispatchResult::Rejected { message, .. }
                    | DispatchResult::Failed { message, .. } => DispatchResult::Subtitles {
                        result: SubtitleActionResult::Failed { message },
                    },
                    _ => DispatchResult::Subtitles {
                        result: SubtitleActionResult::Done {
                            message: format!("Jumped to {}", okp_core::time_code::format(target)),
                            settings: Box::new(view),
                        },
                    },
                }
            }
            SubtitleAction::AttemptScribe {} => {
                let state = lock(&self.shared.state);
                let snapshot = state.queue.published();
                let view = subtitles::project_settings_view(
                    lock(&self.settings).as_ref(),
                    &state.tracks,
                    snapshot,
                    state.history.is_private(),
                    state.dialogue.secondary_on_pause,
                );
                DispatchResult::Subtitles {
                    result: SubtitleActionResult::Unavailable {
                        message: view.scribe.message,
                    },
                }
            }
            SubtitleAction::AttemptOnlineSearch {} => {
                let state = lock(&self.shared.state);
                let snapshot = state.queue.published();
                let view = subtitles::project_settings_view(
                    lock(&self.settings).as_ref(),
                    &state.tracks,
                    snapshot,
                    state.history.is_private(),
                    state.dialogue.secondary_on_pause,
                );
                DispatchResult::Subtitles {
                    result: SubtitleActionResult::Unavailable {
                        message: view.online_search.message,
                    },
                }
            }
        }
    }

    fn edit_video_settings(&self, edit: VideoSettingsEdit) -> DispatchResult {
        let engine = &*self.shared.engine;
        let mut state = lock(&self.shared.state);
        let mut settings = lock(&self.settings);
        let Some(store) = settings.as_mut() else {
            return rejected(RejectReason::Unavailable);
        };
        let outcome = self
            .decoder_policy
            .edit(store, edit, |resolved| match resolved {
                crate::video::VideoEngineEdit::HardwareDecoder(plan) => {
                    engine.set_hardware_decoder(&plan.value)
                }
                crate::video::VideoEngineEdit::PictureAdjustment(adjustment, value) => {
                    engine.set_picture_adjustment(adjustment, value)
                }
            });
        if outcome.refresh {
            state.queue.push_once(Event::VideoSettingsChanged {});
            drop(state);
            self.shared.signal.notify();
        }
        outcome.result
    }

    /// Run a registry command: forward the session command it stands for, or
    /// tell the shell to carry it out. An unknown or unavailable command is
    /// refused.
    fn invoke_command(&self, id: &str) -> DispatchResult {
        let snapshot = self.with_refreshed_state(|state, snapshot| {
            let mut snapshot = snapshot.clone();
            // The delay keys build on the delay asked for last, which libmpv may
            // not have reported yet. Reading `tracks` under the same lock as the
            // refreshed snapshot prevents the event loop from clearing
            // `asked_delay` between reading the two.
            snapshot.subtitle_delay = state.tracks.delay(snapshot.subtitle_delay);
            snapshot.speed = state.pending_speed.or(snapshot.speed);
            snapshot
        });
        let invocation = lock(&self.commands).invocation(id, &snapshot);
        match invocation {
            Invocation::Run(command) => self.dispatch(&command),
            Invocation::NoOp => DispatchResult::NoOp {},
            Invocation::Geometry(action) => {
                let engine = &*self.shared.engine;
                let mut state = lock(&self.shared.state);
                state.refresh(engine, Instant::now());
                let result = state.apply_geometry(engine, action);
                drop(state);
                self.shared.signal.notify();
                result
            }
            Invocation::Perform => DispatchResult::Perform {},
            Invocation::Refuse(reason, message) => DispatchResult::Rejected { reason, message },
        }
    }

    /// The engine is asked without the lock of the session: it can be busy, and the event thread
    /// goes on meanwhile. What it says is of the source that was open before and after that.
    fn subtitle_now(&self) -> Option<SubtitleNow> {
        let opening = lock(&self.shared.state).source_generation;
        let (track_id, delay) = self.shared.engine.subtitle_and_delay_now()?;
        self.with_refreshed_state(|state, _| {
            let path = track_id.and_then(|id| state.tracks.external_filename(id));
            (state.source_generation == opening).then(|| SubtitleNow {
                source_generation: opening,
                track_id,
                path: path.map(str::to_owned),
                delay,
            })
        })
    }

    /// Refresh the session under one lock and project a value from the
    /// consistent `(state, snapshot)` pair.
    fn with_refreshed_state<T>(&self, read: impl FnOnce(&State, &SessionSnapshot) -> T) -> T {
        self.with_refreshed_state_mut(|state| read(state, state.queue.published()))
    }

    fn with_refreshed_state_mut<T>(&self, read: impl FnOnce(&mut State) -> T) -> T {
        let mut state = lock(&self.shared.state);
        state.refresh(&*self.shared.engine, Instant::now());
        let value = read(&mut state);
        let pending = state.queue.has_pending();
        drop(state);
        if pending {
            self.shared.signal.notify();
        }
        value
    }

    /// The full state, including every change not yet drained. Answering folds
    /// in the engine's latest report first, so it reflects a command dispatched
    /// just before.
    pub fn snapshot(&self) -> SessionSnapshot {
        self.with_refreshed_state(|_, snapshot| snapshot.clone())
    }

    /// When the event thread next wakes on its own, as of a refresh now.
    #[cfg(test)]
    pub(crate) fn next_wake(&self) -> Option<Instant> {
        lock(&self.shared.state).refresh(&*self.shared.engine, Instant::now())
    }

    /// Take every queued event as one batch and re-arm the wakeup.
    pub fn drain_events(&self) -> Vec<Event> {
        let mut state = lock(&self.shared.state);
        state.armed = true;
        state.queue.drain()
    }

    /// Create the engine's OpenGL render context, with libmpv's advanced control
    /// and `on_update` installed before this returns. Call it on the shell's
    /// render thread with the shell's OpenGL context current; a second call while
    /// the context exists does nothing and drops its `on_update`. Free it with
    /// [`Session::render_destroy`] under the same OpenGL context before dropping
    /// the session.
    ///
    /// `on_update` runs on an engine thread and must only wake the render thread,
    /// which then calls [`Session::render_update`]. The render thread must never
    /// wait for a thread that is dispatching, querying or dropping the session.
    pub fn render_create(&self, on_update: RenderUpdate) -> Result<(), String> {
        self.shared.engine.render_create(on_update)
    }

    /// Serve the engine's pending render-thread work after `on_update` fired, and
    /// say whether a new frame is due. Call it every time `on_update` fires, even
    /// when nothing will be drawn. False without a render context.
    pub fn render_update(&self) -> bool {
        self.shared.engine.render_update()
    }

    /// Draw the due video frame, or redraw the current one, into the bound
    /// framebuffer of `width` by `height` pixels, on the thread and OpenGL context
    /// of [`Session::render_create`]. Fails if there is no render context.
    pub fn render(&self, width: i32, height: i32) -> Result<(), String> {
        self.shared.engine.render(width, height)
    }

    /// Tell the engine that the frame drawn last has been presented (after the
    /// shell's flush), so it can time the next one. Returns the swaps reported
    /// to the current render context so far, this one included; 0 without a
    /// render context.
    pub fn render_report_swap(&self) -> u64 {
        self.shared.engine.render_report_swap()
    }

    /// Free the render context, if there is one, with its OpenGL context
    /// current.
    pub fn render_destroy(&self) {
        self.shared.engine.render_destroy();
    }

    /// Reserve the given bottom portion of the render surface for shell controls.
    /// Use the same units for both measurements and zero clearance for hidden controls.
    pub fn set_subtitle_clearance(&self, surface_height: f64, obscured_bottom: f64) -> bool {
        self.shared
            .engine
            .set_subtitle_clearance(surface_height, obscured_bottom)
    }

    /// Reserve the top band of the render surface for shell controls.
    pub fn set_secondary_subtitle_clearance(
        &self,
        reference_height: f64,
        obscured_top: f64,
    ) -> bool {
        self.shared
            .engine
            .set_secondary_subtitle_clearance(reference_height, obscured_top)
    }

    /// Copy one cached 160×90 native-order BGRx seek-preview frame into `output`.
    pub fn copy_preview_frame(&self, key: &str, output: &mut [u8]) -> bool {
        lock(&self.shared.state)
            .preview_worker
            .copy_frame(key, output)
    }

    /// [`Session::dispatch`] for a command document; returns a reply document.
    pub fn dispatch_json(&self, text: &str) -> String {
        let result = match parse_envelope::<CommandEnvelope>(text) {
            Ok(envelope) => self.dispatch(&envelope.command),
            Err((reason, message)) => DispatchResult::Rejected { reason, message },
        };
        to_json(&DispatchReply {
            schema_version: SCHEMA_VERSION,
            result,
        })
    }

    /// [`Session::query`] for a query document; returns a reply document.
    pub fn query_json(&self, text: &str) -> String {
        let result = match parse_envelope::<QueryEnvelope>(text) {
            Ok(envelope) => self.query(&envelope.query),
            Err((reason, message)) => QueryResult::Rejected { reason, message },
        };
        to_json(&QueryReply {
            schema_version: SCHEMA_VERSION,
            result,
        })
    }

    /// [`Session::drain_events`] as an event batch document.
    pub fn drain_events_json(&self) -> String {
        to_json(&EventBatch {
            schema_version: SCHEMA_VERSION,
            events: self.drain_events(),
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.finish_album_write();
        let karaoke = lock(&self.shared.state).quit(&*self.shared.engine);
        self.shared.running.store(false, Ordering::Release);
        self.shared.engine.set_listener(None);
        self.shared.signal.notify();
        if let Some(thread) = self.thread.take() {
            // A wakeup that drops its own session runs on the event thread, which
            // cannot join itself; it exits after the wakeup returns instead.
            if thread.thread().id() != thread::current().id() {
                let _ = thread.join();
            }
        }
        // Last, and without the lock: whatever the service does, everything is saved by now.
        if let Some(karaoke) = karaoke {
            karaoke.wait(KARAOKE_SHUTDOWN_GRACE);
        }
    }
}

/// How long the process waits for a cancelled karaoke job to tell its service.
const KARAOKE_SHUTDOWN_GRACE: Duration = Duration::from_millis(1500);

/// After a choice of subtitles. Not while the state is locked: this writes to the disk.
fn save_last_choice(settings: &Mutex<Option<SettingsStore>>, last: Option<String>) {
    if last.is_some() {
        let patch = SubtitleSettingsPatch {
            last_choice: last,
            ..SubtitleSettingsPatch::default()
        };
        // It holds until the player quits, also when it cannot be written.
        let _ = subtitles::save_subtitle_settings(lock(settings).as_mut(), patch);
    }
}

fn event_loop(shared: &Arc<Shared>, settings: &Mutex<Option<SettingsStore>>) {
    let mut deadline = None;
    loop {
        shared.signal.wait(deadline);
        if !shared.running.load(Ordering::Acquire) {
            break;
        }
        // The wakeup slot is held across the call so that `set_wakeup` returning
        // guarantees the replaced wakeup is no longer running.
        let wakeup = lock(&shared.wakeup);
        let (fire, last) = {
            let mut state = lock(&shared.state);
            deadline = state.refresh(&*shared.engine, Instant::now());
            let fire = wakeup.is_some() && state.armed && state.queue.has_pending();
            if fire {
                state.armed = false;
            }
            (fire, state.hand_picked.take_unsaved())
        };
        // The text of a caption came, and nobody sent a command for that.
        save_last_choice(settings, last);
        if fire && let Some(wakeup) = wakeup.as_ref() {
            wakeup();
        }
    }
}

impl State {
    fn dispatch_player(&mut self, engine: &dyn Engine, command: &Command) -> DispatchResult {
        self.dispatch_player_with_resume(engine, command, false)
    }

    fn dispatch_player_with_resume(
        &mut self,
        engine: &dyn Engine,
        command: &Command,
        quitting: bool,
    ) -> DispatchResult {
        let private = self.history.is_private();
        let subtitle = TrackKind::Subtitle;
        if matches!(command, Command::SelectTrack { kind, .. } if *kind == subtitle)
            || matches!(command, Command::AddSubtitle { .. })
        {
            self.captions.forget(); // the later choice counts
        }
        if matches!(command, Command::Open { .. } | Command::Close {}) {
            self.user_open_serial = self.user_open_serial.wrapping_add(1);
            if matches!(command, Command::Open { .. }) {
                let again = self.retries_restored(command);
                self.replaced(!private);
                self.retry_restored(again);
            } else if quitting {
                self.relaunch.cancel();
            } else if private || self.playlist.is_guest() {
                // The shell closes what a private session opened also just after that session.
                self.relaunch.gives_way();
            } else {
                self.relaunch.discard_queue();
            }
        }
        let alone = self.retry_alone(command);
        let result = self.forward(engine, command);
        match alone {
            Some(file) => self.playlist.reopened_alone(file, &result),
            None => self.playlist.follow(command, &result),
        }
        if matches!(command, Command::Open { .. }) {
            self.new_queue_open(&result);
        } else if matches!(command, Command::Close {}) {
            if !quitting {
                self.page_waits_again();
                self.films_wait();
            }
            self.sync_url_privacy_with_engine(engine);
        }
        result
    }

    /// Fold the engine's latest report into the machine and the queue. Returns
    /// when a held playhead update or a timed history save falls due.
    fn refresh(&mut self, engine: &dyn Engine, now: Instant) -> Option<Instant> {
        // Events first: the engine publishes a pass's observations before its
        // events, so an observation read after the events is never older than
        // them (a loaded file's tracks are already there).
        let events = engine.take_events();
        let mut observation = engine.observe();
        // The engine names an untitled external track after its file. For the audio
        // of a partial copy that is the cache's own file name: the menu shows the
        // language or the track number instead.
        if let Some(partial) = self.playing_partial()
            && let Some(audio) = partial.audio.to_str()
        {
            for track in &mut observation.tracks {
                if track.external_filename.as_deref() == Some(audio) {
                    track.title = None;
                }
            }
        }
        if self.audio.observe(
            std::mem::take(&mut observation.audio_output),
            observation.audio_delay,
            engine,
        ) {
            self.queue.push_once(Event::AudioSettingsChanged {});
        }
        let mut loaded = false;
        for event in events {
            loaded |= self.reconcile_event(engine, event, &observation);
        }
        loaded |= self.check_youtube_transport(engine, &observation, now);
        if let Some((fallback_url, resume_from)) = self.pending_replay_fallback.take() {
            okp_core::open_trace::mark("replay fallback to stream");
            self.fallback_cached_replay_to_stream(engine, fallback_url, resume_from);
        }
        if let Some(exit) = self.pending_partial_exit.take() {
            self.leave_partial_replay(engine, exit);
        }
        if let Some(url) = self.pending_stream_retry.take() {
            self.reopen_with_fresh_stream(engine, url);
        }
        self.follow_round(engine, &observation, now);
        self.reconcile_observation(engine, &observation);
        self.poll_open_replay_verify(engine);
        self.poll_url_resolver(engine);
        self.poll_relaunch(engine);
        self.poll_link_dispatcher(engine);
        self.poll_replay_cache(engine, &observation);
        if self.chapter_frames.changed() {
            self.queue.push_once(Event::ChapterFramesChanged {});
        }
        self.poll_captions(engine);
        self.poll_screenshots(engine);
        self.poll_url_poster(engine, &observation);
        self.poll_clip_export();
        self.poll_save_video();
        self.status.observe(observation.buffering_percent);
        // Use one page title for the player, queue and History. libmpv may
        // lose media-title at EOF or expose the local replay filename.
        let source = self.machine.machine().snapshot().source.as_ref();
        let history_title = if let Some(item @ PlaylistItem::Url(url)) = source
            && okp_core::youtube_open::is_youtube_url(url)
        {
            use okp_core::youtube_access::is_video_title;
            observation.title = self
                .resolved_title
                .clone()
                .or_else(|| {
                    observation.title.take().filter(|title| {
                        self.replay_engine_path.is_none()
                            && is_loaded(self.machine.machine().status())
                            && is_video_title(title)
                    })
                })
                .or_else(|| self.history.saved_youtube_title(url).map(str::to_owned))
                .or_else(|| {
                    self.playlist
                        .entry_title(item)
                        .filter(|title| okp_core::youtube_access::is_saved_video_title(title))
                });
            observation.title.as_deref()
        } else if self.replay_engine_path.is_some() {
            None
        } else {
            observation
                .title
                .as_deref()
                .or(self.resolved_title.as_deref())
        };
        // Remembered per-file choices go first, so the open's own tracks win.
        if loaded && !std::mem::take(&mut self.suppress_history_geometry_once) {
            let restored = self
                .history
                .remembered_video_geometry()
                .unwrap_or_default()
                .normalized();
            if restored != self.video_transform {
                match engine.set_video_geometry(restored) {
                    Ok(()) => self.video_transform = restored,
                    Err(_) => {
                        let fallback = VideoTransform::default();
                        let notice = if engine.set_video_geometry(fallback).is_ok() {
                            self.video_transform = fallback;
                            "Could not restore video geometry. Using defaults."
                        } else {
                            "Could not restore video geometry or reset to defaults."
                        };
                        self.queue.push(Event::Notice {
                            text: notice.to_owned(),
                        });
                    }
                }
            }
        }
        let second = self
            .tracks
            .effective_secondary_subtitle_id(self.queue.published());
        let mut shown = self.tracks.shown_subtitles().into_iter();
        let first = shown.find(|it| Some(it.id) != second).map(|it| it.id);
        let (tracks, generation) = (&self.tracks, self.source_generation);
        let hold_playhead = self.place_before_private().is_some();
        let direction = &mut self.text_direction;
        let second_back = self.history.refresh(
            Report {
                loaded,
                end_failed: self.end_failed,
                hold_playhead,
                arriving: observation.arriving,
                title: history_title,
            },
            self.machine.machine(),
            engine,
            &mut self.queue,
            now,
            &mut |chosen| {
                if (chosen.subtitle, chosen.secondary_subtitle) == (None, None)
                    || !engine.offers_subtitle_text_direction()
                {
                    return;
                }
                let shown = [
                    chosen.subtitle.unwrap_or(first),
                    chosen.secondary_subtitle.unwrap_or(second),
                ];
                let choices = shown.map(|id| {
                    let id = id?;
                    let codec = tracks.subtitle_codec(id).map(str::to_owned);
                    Some(Choice::Track { id, codec })
                });
                direction.engine_has(engine.subtitle_layout());
                direction.before_both(generation, choices, |layout| {
                    engine.set_subtitle_layout(layout)
                });
            },
        );
        if let Some(id) = second_back {
            self.tracks.set_asked_secondary(id);
        }
        if loaded {
            self.give_hand_picked_tracks(engine, now);
            self.select_pending_tracks(engine);
            self.add_pending_subtitles(engine);
        }
        // Not only now: an added file comes on by itself, some time later.
        self.follow_file_delays(engine, now);
        self.note_shown_delay();
        // After what the viewer had chosen: a track that the film turned on by itself may go again
        // at once, and must not change the layout on its way (#1809).
        if engine.offers_subtitle_text_direction() && is_loaded(self.machine.machine().status()) {
            let shown = self.tracks.shown_subtitles();
            self.text_direction.engine_has(engine.subtitle_layout());
            self.text_direction
                .update(self.source_generation, shown, |layout| {
                    engine.set_subtitle_layout(layout)
                });
        }
        self.advance_playlist(engine);
        self.sync_round(engine);
        self.sync_queue_prefetch();
        let mut current = self.project(&observation);
        let wait = self
            .status
            .network_wait(&mut current, observation.waiting_for_playback, now);
        let video_signal = if current.video.is_some()
            && matches!(current.status, Status::Playing | Status::Paused)
        {
            VideoSignal {
                has_video: true,
                decoder: observation.video_decoder.clone(),
                transfer: observation.video_transfer.clone(),
            }
        } else {
            VideoSignal::default()
        };
        if video_signal != self.video_signal || loaded {
            self.video_signal = video_signal;
            self.queue.push_once(Event::VideoSettingsChanged {});
        }
        self.audio_metadata = observation
            .audio_metadata
            .as_ref()
            .filter(|_| is_loaded(self.machine.machine().status()) && !self.end_failed)
            .map(|audio| AudioMetadata {
                title: audio.title.clone(),
                artist: audio.artist.clone(),
                album: audio.album.clone(),
            });
        let lyrics_polled = self.lyrics.poll();
        let lyrics_observed = self.lyrics.observe(
            current.source.as_ref(),
            self.audio_metadata.as_ref(),
            current.duration,
            self.history.is_private(),
        );
        if lyrics_polled || lyrics_observed {
            self.queue.push_once(Event::LyricsChanged {});
        }
        let missing_changed = self.history.take_missing_changed(now);
        if self.karaoke_badges.take_changed(now) || missing_changed {
            self.queue.push_once(Event::History {
                event: crate::protocol::HistoryEvent::Changed {},
            });
        }
        let karaoke_polled = self.karaoke.poll();
        let karaoke_observed = self.karaoke.observe(
            current.source.as_ref(),
            // Set only for audio files (cover art allowed), never for video.
            self.audio_metadata.is_some(),
            self.audio_metadata
                .as_ref()
                .and_then(|audio| audio.title.as_deref()),
            self.history.is_private(),
        );
        if karaoke_polled || karaoke_observed {
            self.queue.push_once(Event::KaraokeChanged {});
        }
        self.karaoke_tracks = observation.tracks.clone();
        if is_loaded(self.machine.machine().status())
            && !self.end_failed
            && !engine_media_unloading(&observation)
            && !observation.tracks.is_empty()
        {
            self.last_loaded_tracks.clone_from(&observation.tracks);
        }
        self.sync_karaoke(engine);
        let mut seek_details_changed = false;
        if current.source != self.last_observed_source {
            self.last_observed_source = current.source.clone();
            self.pending_nav = None;
            // Detect chapters state belongs to one media item: follow every switch, so a
            // result never comes back with an item reopened later.
            self.chapter_detector.observe_source(
                current
                    .source
                    .as_ref()
                    .map(|source| source.location.as_str()),
            );
            let observed = current.source.clone();
            self.sync_preview_source(observed.as_ref());
            if current.source.is_none() && self.ab_loop.is_active() {
                self.ab_loop = AbLoopPoints::default();
            }
            seek_details_changed = true;
        }
        let next_fps = if is_loaded(self.machine.machine().status()) && !self.end_failed {
            observation
                .playback
                .container_fps
                .filter(|fps| fps.is_finite() && *fps > 0.0)
        } else {
            None
        };
        if next_fps != self.container_fps {
            self.container_fps = next_fps;
            seek_details_changed = true;
        }
        let observed_ab = if is_loaded(self.machine.machine().status()) && !self.end_failed {
            AbLoopPoints::new(observation.ab_loop.a, observation.ab_loop.b)
        } else {
            AbLoopPoints::default()
        };
        let stale_ab_report = self
            .pending_ab_loop
            .is_some_and(|writes| observation.ab_loop_writes < writes);
        if self.is_handoff_switching() {
            // Keep active A-B loop state steady during brief cutover reload.
        } else if !is_loaded(self.machine.machine().status()) || self.end_failed {
            self.observed_ab_loop = AbLoopPoints::default();
            self.pending_ab_loop = None;
            self.pending_ab_loop_restore = None;
            if self.ab_loop.is_active() {
                self.ab_loop = AbLoopPoints::default();
                seek_details_changed = true;
            }
        } else if stale_ab_report {
            // The pump read these endpoints before this session's own latest
            // write. They must not overwrite the endpoints it just set.
        } else if engine_media_unloading(&observation) {
            // libmpv is tearing the file down: reset-on-next-file has already
            // cleared `ab-loop-a`/`b` but the session has not seen `EndFile`
            // yet. That clear is not a user action; keep the endpoints so a
            // post-commit fallback (or the next refresh) still carries them.
        } else {
            let ab_approx_eq = |lhs: Option<f64>, rhs: Option<f64>| match (lhs, rhs) {
                (Some(a), Some(b)) => (a - b).abs() <= 1e-4,
                (None, None) => true,
                _ => false,
            };
            // The first report that includes the session's own write is the
            // engine's truth, even when it equals the last one adopted: someone
            // else may have undone the write before the pump saw it.
            let mut force_ab_reconcile = self.pending_ab_loop.take().is_some();
            let ignore_stale_ab_clear =
                if let Some((expected, deadline)) = self.pending_ab_loop_restore {
                    if Instant::now() >= deadline {
                        self.pending_ab_loop_restore = None;
                        force_ab_reconcile = true;
                        false
                    } else if !observed_ab.is_active()
                        || (expected.b.is_some()
                            && observed_ab.b.is_none()
                            && ab_approx_eq(observed_ab.a, expected.a))
                        || (expected.a.is_some()
                            && observed_ab.a.is_none()
                            && ab_approx_eq(observed_ab.b, expected.b))
                        || (ab_approx_eq(observed_ab.a, expected.a)
                            && ab_approx_eq(observed_ab.b, expected.b))
                    {
                        // Keep the restore guard armed until the short grace
                        // window expires (or a user A-B action clears it):
                        // libmpv can deliver a stale pre-reset (A, B) match on
                        // the FileLoaded tick and emit reset-on-next-file's
                        // half-cleared (None, B), (None, None), and half-written
                        // (A', None) moments later.
                        self.observed_ab_loop = observed_ab;
                        true
                    } else {
                        self.pending_ab_loop_restore = None;
                        false
                    }
                } else {
                    false
                };
            if !ignore_stale_ab_clear
                && (force_ab_reconcile || observed_ab != self.observed_ab_loop)
            {
                self.observed_ab_loop = observed_ab;
                if observed_ab != self.ab_loop {
                    self.ab_loop = observed_ab;
                    seek_details_changed = true;
                }
            }
        }
        if !stale_ab_report && let Some(phrase) = &mut self.lyrics.practice.phrase {
            let previous = phrase.pass;
            if !phrase.observe(
                observed_ab,
                current.time_pos,
                current.status == Status::Playing && !current.buffering,
            ) {
                self.release_phrase(engine);
            } else if phrase.pass != previous {
                self.queue.push_once(Event::LyricsChanged {});
                self.sync_karaoke(engine);
            }
        }
        if seek_details_changed {
            self.queue.push_once(Event::SeekDetailsChanged {});
        }
        for (key, source_generation) in self.preview_worker.drain_ready() {
            self.queue.push(Event::SeekPreviewReady {
                key,
                source_generation,
            });
        }
        self.observe_dialogue(engine, &current, now);
        self.fit.observe(current.video.as_ref());
        let held = self.queue.observe(&current, now);
        // A timed history save and an unanswered dialogue seek also need a wake-up.
        [
            held,
            wait,
            self.history.next_save(),
            self.history.next_missing_report(),
            self.karaoke_badges.next_report(),
            self.dialogue.deadline(),
            self.round.next_wake(now),
            match self.guest_start {
                Some(GuestStart::Checking(at) | GuestStart::Releasing(at)) => Some(at),
                _ => None,
            },
            self.next_replay_wake(now),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn command_context(&self) -> CommandContext {
        CommandContext {
            playlist: self.playlist.command_context(),
            private_session: self.history.is_private(),
            ab_loop_active: self.ab_loop.is_active(),
            geometry: self.video_transform,
            page_waits: self.page_to_play(&Command::TogglePause {}).is_some(),
        }
    }

    fn apply_geometry(
        &mut self,
        engine: &dyn Engine,
        action: VideoGeometryAction,
    ) -> DispatchResult {
        let mut target = self.video_transform;
        if !target.action_enabled(self.video_signal.has_video, action) {
            return if self.video_signal.has_video {
                DispatchResult::NoOp {}
            } else {
                rejected(RejectReason::NoActiveMedia)
            };
        }
        if !target.apply(action) {
            return DispatchResult::NoOp {};
        }
        if let Err(message) = engine.set_video_geometry(target) {
            let _ = engine.set_video_geometry(self.video_transform);
            self.queue.push(Event::Notice {
                text: "Could not update video geometry".to_owned(),
            });
            return DispatchResult::Rejected {
                reason: RejectReason::Unavailable,
                message,
            };
        }
        if self.is_handoff_staging() {
            self.abort_staging_cleanly(engine);
        }
        self.video_transform = target;
        if let Some(cached) = &mut self.cached_playback_state {
            cached.video_transform = target;
        }
        self.history.record_video_geometry(target, Instant::now());
        self.queue.push(Event::Notice {
            text: video::geometry_notice(action, target),
        });
        self.queue.push_once(Event::VideoSettingsChanged {});
        DispatchResult::Applied {}
    }

    /// The command to dispatch for `command`, with the history's say in it.
    fn prepare<'c>(&mut self, command: &'c Command) -> std::borrow::Cow<'c, Command> {
        self.history.prepare(command, &mut self.queue)
    }

    fn history_action(&mut self, action: &HistoryAction) -> HistoryActionResult {
        let result = self.history.act(action, &mut self.queue);
        if !matches!(result, HistoryActionResult::Failed { .. }) {
            match action {
                HistoryAction::Remove { source } => self
                    .url_posters
                    .source_removed(&source.to_item(), self.history.store()),
                HistoryAction::Clear {} => self.url_posters.history_cleared(),
                HistoryAction::RemoveMissing { sources } => self.missing_removed(sources),
                _ => {}
            }
        }
        result
    }

    /// Whether History keeps `url`, and so may its poster.
    fn history_records(&self, url: &str) -> bool {
        self.history
            .store()
            .records(&PlaylistItem::Url(url.to_owned()))
    }

    fn poll_url_poster(&mut self, engine: &dyn Engine, observation: &Observation) {
        let playing = match self.machine.machine().snapshot().source.as_ref() {
            Some(PlaylistItem::Url(url))
                if self.presented_generation == Some(self.source_generation)
                    && self.capture_eligibility().is_ok()
                    && !self.history.awaiting_play()
                    && self.history_records(url) =>
            {
                Some(crate::url_poster::PlayingUrl {
                    url,
                    source_generation: self.source_generation,
                    position: observation.playback.time_pos,
                    duration: observation.playback.duration,
                })
            }
            _ => None,
        };
        self.url_posters
            .poll_frame(playing, |id| engine.screenshot_raw(false, id));
    }

    fn dispatch_chapters(
        &mut self,
        engine: &dyn Engine,
        action: &ChaptersAction,
    ) -> DispatchResult {
        self.refresh(engine, Instant::now());
        let snapshot = self.queue.published().clone();
        match action {
            ChaptersAction::Select { index } => {
                if snapshot.source.is_none() {
                    return rejected(RejectReason::NoActiveMedia);
                }
                let Some(chapter) = snapshot.chapters.get(*index) else {
                    return DispatchResult::Rejected {
                        reason: RejectReason::InvalidArgument,
                        message: format!("chapter index {index} is out of range"),
                    };
                };
                if !chapter.time.is_finite() {
                    return rejected(RejectReason::NotFinite);
                }
                let seek = Command::Seek {
                    seconds: chapter.time.max(0.0),
                    mode: crate::protocol::SeekMode::Absolute,
                    precision: crate::protocol::SeekPrecision::Exact,
                };
                self.forward(engine, &seek)
            }
            ChaptersAction::Previous {} | ChaptersAction::Next {} => {
                if snapshot.source.is_none() {
                    return rejected(RejectReason::NoActiveMedia);
                }
                let delta = if matches!(action, ChaptersAction::Previous {}) {
                    -1
                } else {
                    1
                };
                let Some(target) = chapters::jump_time(&snapshot, delta) else {
                    return DispatchResult::NoOp {};
                };
                let seek = Command::Seek {
                    seconds: target,
                    mode: crate::protocol::SeekMode::Absolute,
                    precision: crate::protocol::SeekPrecision::Exact,
                };
                self.forward(engine, &seek)
            }
            ChaptersAction::JumpBookmark { time } => {
                if !time.is_finite() {
                    return rejected(RejectReason::NotFinite);
                }
                if *time < 0.0 {
                    return DispatchResult::Rejected {
                        reason: RejectReason::InvalidArgument,
                        message: "bookmark time must not be negative".to_owned(),
                    };
                }
                let seek = Command::Seek {
                    seconds: *time,
                    mode: crate::protocol::SeekMode::Absolute,
                    precision: crate::protocol::SeekPrecision::Exact,
                };
                self.forward(engine, &seek)
            }
            ChaptersAction::AddBookmark { time, title } => {
                let result = match &snapshot.source {
                    None => ChaptersActionResult::Failed {
                        message: "Open media first".to_owned(),
                    },
                    Some(source) if source.kind != crate::protocol::SourceKind::Local => {
                        ChaptersActionResult::Failed {
                            message: "Bookmarks need a local file".to_owned(),
                        }
                    }
                    Some(source) => {
                        let position = time
                            .or(snapshot.time_pos)
                            .filter(|value| value.is_finite() && *value >= 0.0);
                        match position {
                            Some(position) => self.history.add_bookmark(
                                &source.to_item(),
                                position,
                                title.as_deref(),
                                &mut self.queue,
                            ),
                            None => ChaptersActionResult::Failed {
                                message: "Open media first".to_owned(),
                            },
                        }
                    }
                };
                DispatchResult::Chapters { result }
            }
            ChaptersAction::RenameBookmark { time, title } => {
                let result = match &snapshot.source {
                    None => ChaptersActionResult::Failed {
                        message: "Open media first".to_owned(),
                    },
                    Some(source) if source.kind != crate::protocol::SourceKind::Local => {
                        ChaptersActionResult::Failed {
                            message: "Bookmarks need a local file".to_owned(),
                        }
                    }
                    Some(source) => {
                        if !time.is_finite() || *time < 0.0 {
                            ChaptersActionResult::Failed {
                                message: "Invalid bookmark time".to_owned(),
                            }
                        } else {
                            self.history.rename_bookmark(
                                &source.to_item(),
                                *time,
                                title,
                                &mut self.queue,
                            )
                        }
                    }
                };
                DispatchResult::Chapters { result }
            }
            ChaptersAction::DetectChapters {} => {
                self.chapter_detector.observe_source(
                    snapshot
                        .source
                        .as_ref()
                        .map(|source| source.location.as_str()),
                );
                match self.chapter_detector.begin() {
                    DetectOutcome::NoMedia => rejected(RejectReason::NoActiveMedia),
                    DetectOutcome::AlreadyRunning => DispatchResult::NoOp {},
                    DetectOutcome::Started => DispatchResult::Chapters {
                        result: ChaptersActionResult::Done {
                            message: String::new(),
                        },
                    },
                    DetectOutcome::Unavailable { message } => DispatchResult::Chapters {
                        result: ChaptersActionResult::Failed {
                            message: message.to_owned(),
                        },
                    },
                }
            }
            ChaptersAction::RemoveBookmark { time } => {
                let result = match &snapshot.source {
                    None => ChaptersActionResult::Failed {
                        message: "Open media first".to_owned(),
                    },
                    Some(source) if source.kind != crate::protocol::SourceKind::Local => {
                        ChaptersActionResult::Failed {
                            message: "Bookmarks need a local file".to_owned(),
                        }
                    }
                    Some(source) => {
                        if !time.is_finite() || *time < 0.0 {
                            ChaptersActionResult::Failed {
                                message: "Invalid bookmark time".to_owned(),
                            }
                        } else {
                            self.history
                                .remove_bookmark(&source.to_item(), *time, &mut self.queue)
                        }
                    }
                };
                DispatchResult::Chapters { result }
            }
        }
    }

    fn dispatch_seek_details(
        &mut self,
        engine: &dyn Engine,
        action: &SeekDetailsAction,
    ) -> DispatchResult {
        match action {
            SeekDetailsAction::ClearPreviewHover {} => {
                self.preview_worker.clear_hover();
                return DispatchResult::SeekDetails {
                    result: SeekDetailsActionResult::Cleared {},
                };
            }
            _ => {
                self.refresh(engine, Instant::now());
            }
        }
        let snapshot = self.queue.published().clone();
        let active = matches!(snapshot.status, Status::Playing | Status::Paused);
        let result = match action {
            SeekDetailsAction::FrameStep { forward } => {
                if !active || snapshot.source.is_none() {
                    SeekDetailsActionResult::Unavailable {
                        message: "Open media first".to_owned(),
                    }
                } else {
                    if self.is_handoff_staging() {
                        self.abort_staging_cleanly(engine);
                    }
                    match engine.frame_step(*forward, 0) {
                        Ok(()) => {
                            self.seek_generation = self.seek_generation.wrapping_add(1);
                            let pos = snapshot.time_pos.unwrap_or(0.0).max(0.0);
                            let duration = snapshot.duration.unwrap_or(0.0).max(0.0);
                            let next = seek_readout::advance_frame_step(
                                pos,
                                self.container_fps,
                                *forward,
                                duration,
                                self.pending_nav,
                            );
                            self.pending_nav = Some(next);
                            let readout = seek_readout::format_readout(
                                next.projected_target,
                                self.container_fps,
                            );
                            self.queue.push(Event::Notice {
                                text: readout.clone(),
                            });
                            SeekDetailsActionResult::Stepped {
                                target: next.projected_target,
                                readout,
                            }
                        }
                        Err(message) => SeekDetailsActionResult::Unavailable { message },
                    }
                }
            }
            SeekDetailsAction::GoToTime { text } => {
                let loaded = matches!(
                    snapshot.status,
                    Status::Playing | Status::Paused | Status::Ended
                );
                if !loaded || snapshot.source.is_none() {
                    SeekDetailsActionResult::Unavailable {
                        message: "Open media first".to_owned(),
                    }
                } else {
                    match seek_readout::parse_go_to_time(text, snapshot.duration) {
                        Err(message) => SeekDetailsActionResult::InvalidTimecode {
                            message: message.to_owned(),
                        },
                        Ok(target) => {
                            self.pending_nav = None;
                            match self.forward(
                                engine,
                                &Command::Seek {
                                    seconds: target,
                                    mode: SeekMode::Absolute,
                                    precision: SeekPrecision::Exact,
                                },
                            ) {
                                DispatchResult::Accepted { .. } | DispatchResult::NoOp {} => {
                                    let readout =
                                        seek_readout::format_readout(target, self.container_fps);
                                    self.queue.push(Event::Notice {
                                        text: readout.clone(),
                                    });
                                    SeekDetailsActionResult::Jumped { target, readout }
                                }
                                DispatchResult::Failed { message, .. }
                                | DispatchResult::Rejected { message, .. } => {
                                    SeekDetailsActionResult::Unavailable { message }
                                }
                                _ => SeekDetailsActionResult::Unavailable {
                                    message: "Could not seek".to_owned(),
                                },
                            }
                        }
                    }
                }
            }
            SeekDetailsAction::CopyCurrentTime {} => {
                let pos = snapshot
                    .source
                    .as_ref()
                    .and(snapshot.time_pos)
                    .and_then(seek_readout::format_copy_time);
                match pos {
                    Some(text) => {
                        let readout = format!("Copied {text}");
                        self.queue.push(Event::Notice {
                            text: readout.clone(),
                        });
                        SeekDetailsActionResult::CopiedTime { text, readout }
                    }
                    None => SeekDetailsActionResult::Unavailable {
                        message: "Open media first".to_owned(),
                    },
                }
            }
            SeekDetailsAction::ToggleAbLoop {} => {
                if !active || snapshot.source.is_none() {
                    SeekDetailsActionResult::Unavailable {
                        message: "Open media first".to_owned(),
                    }
                } else {
                    if self.is_handoff_staging() {
                        self.abort_staging_cleanly(engine);
                    }
                    let was_active = self.ab_loop.is_active();
                    if self.is_handoff_switching() {
                        let pos = snapshot.time_pos.unwrap_or(0.0);
                        self.ab_loop =
                            ab_loop::next_cycle_state(self.ab_loop, pos, snapshot.duration);
                        self.pending_ab_loop = None;
                        self.pending_ab_loop_restore = None;
                        self.queue_switch_action(PendingSwitchAction::ToggleAbLoop {
                            request_id: 0,
                        });
                        self.release_phrase(engine);
                        let notice = ab_loop::format_notice(self.ab_loop, was_active);
                        if let Some(ref text) = notice {
                            self.queue.push(Event::Notice { text: text.clone() });
                        }
                        self.queue.push_once(Event::SeekDetailsChanged {});
                        SeekDetailsActionResult::AbLoopUpdated {
                            ab_loop: Box::new(AbLoopView::project(self.ab_loop, snapshot.duration)),
                            notice,
                        }
                    } else {
                        match engine.toggle_ab_loop() {
                            Ok(updated) => {
                                self.ab_loop = AbLoopPoints::new(updated.a, updated.b);
                                self.pending_ab_loop = Some(engine.ab_loop_writes());
                                self.pending_ab_loop_restore = None;
                                if let Some(cached) = &mut self.cached_playback_state {
                                    cached.ab_loop = self.ab_loop;
                                }
                                self.release_phrase(engine);
                                let notice = ab_loop::format_notice(self.ab_loop, was_active);
                                if let Some(ref text) = notice {
                                    self.queue.push(Event::Notice { text: text.clone() });
                                }
                                self.queue.push_once(Event::SeekDetailsChanged {});
                                SeekDetailsActionResult::AbLoopUpdated {
                                    ab_loop: Box::new(AbLoopView::project(
                                        self.ab_loop,
                                        snapshot.duration,
                                    )),
                                    notice,
                                }
                            }
                            Err(message) => {
                                self.queue.push(Event::Notice {
                                    text: "Could not update A-B loop".to_owned(),
                                });
                                SeekDetailsActionResult::Unavailable { message }
                            }
                        }
                    }
                }
            }
            SeekDetailsAction::ClearAbLoop {} => {
                if self.is_handoff_staging() {
                    self.abort_staging_cleanly(engine);
                }
                let was_active = self.ab_loop.is_active();
                if self.is_handoff_switching() {
                    self.ab_loop = AbLoopPoints::default();
                    self.pending_ab_loop = None;
                    self.pending_ab_loop_restore = None;
                    self.queue_switch_action(PendingSwitchAction::ClearAbLoop { request_id: 0 });
                } else {
                    if snapshot.source.is_some() {
                        let _ = engine.clear_ab_loop();
                    }
                    self.ab_loop = AbLoopPoints::default();
                    self.pending_ab_loop = Some(engine.ab_loop_writes());
                    self.pending_ab_loop_restore = None;
                }
                if let Some(cached) = &mut self.cached_playback_state {
                    cached.ab_loop = AbLoopPoints::default();
                }
                self.release_phrase(engine);
                let notice = ab_loop::format_notice(self.ab_loop, was_active);
                if let Some(ref text) = notice {
                    self.queue.push(Event::Notice { text: text.clone() });
                }
                if was_active {
                    self.queue.push_once(Event::SeekDetailsChanged {});
                }
                SeekDetailsActionResult::AbLoopUpdated {
                    ab_loop: Box::new(AbLoopView::project(self.ab_loop, snapshot.duration)),
                    notice,
                }
            }
            SeekDetailsAction::ClearPreviewHover {} => SeekDetailsActionResult::Cleared {},
        };
        DispatchResult::SeekDetails { result }
    }

    /// Rehearsal shares the transport's A–B ownership. Never replace an
    /// existing user loop or target a sheet from a previous open.
    fn loop_phrase(
        &mut self,
        engine: &dyn Engine,
        generation: u64,
        first: usize,
        count: usize,
        guide: bool,
    ) -> DispatchResult {
        self.refresh(engine, Instant::now());
        let reject = |message: &str| DispatchResult::Rejected {
            reason: RejectReason::Unavailable,
            message: message.to_owned(),
        };
        if !matches!(
            self.queue.published().status,
            Status::Playing | Status::Paused
        ) {
            return reject("Open a synced song first");
        }
        if self.ab_loop.is_active() || self.lyrics.practice.phrase.is_some() {
            return reject("Clear the active A–B loop before rehearsing");
        }
        if guide && !self.karaoke.view().can_blend {
            return reject("Vocal guide needs instrumental playback and a vocals stem");
        }
        let Some(phrase) = self.lyrics.phrase(generation, first, count, guide) else {
            return reject("Choose a sung line with at least one second to repeat");
        };
        if let Err(message) = engine.set_ab_loop(phrase.start, phrase.end) {
            return reject(&message);
        }
        let result = self.forward(
            engine,
            &Command::Seek {
                seconds: phrase.start,
                mode: SeekMode::Absolute,
                precision: SeekPrecision::Exact,
            },
        );
        if !matches!(
            result,
            DispatchResult::Accepted { .. } | DispatchResult::NoOp {}
        ) {
            let _ = engine.clear_ab_loop();
            self.pending_ab_loop = Some(engine.ab_loop_writes());
            return result;
        }
        self.ab_loop = AbLoopPoints::new(Some(phrase.start), Some(phrase.end));
        self.pending_ab_loop = Some(engine.ab_loop_writes());
        self.pending_ab_loop_restore = None;
        self.lyrics.practice.phrase = Some(phrase);
        self.queue.push_once(Event::SeekDetailsChanged {});
        self.queue.push_once(Event::LyricsChanged {});
        self.sync_karaoke(engine);
        DispatchResult::Applied {}
    }

    fn cancel_vocal_guide(&mut self) -> bool {
        if let Some(phrase) = &mut self.lyrics.practice.phrase
            && std::mem::take(&mut phrase.guide)
        {
            self.queue.push_once(Event::LyricsChanged {});
            return true;
        }
        false
    }

    fn release_phrase(&mut self, engine: &dyn Engine) {
        if self.lyrics.practice.phrase.take().is_some() {
            self.queue.push_once(Event::LyricsChanged {});
            self.sync_karaoke(engine);
        }
    }

    fn end_phrase(&mut self, engine: &dyn Engine, generation: u64) -> DispatchResult {
        self.refresh(engine, Instant::now());
        if !self.lyrics.is_generation(generation) || self.lyrics.practice.phrase.is_none() {
            return DispatchResult::NoOp {};
        }
        if let Err(message) = engine.clear_ab_loop() {
            return DispatchResult::Rejected {
                reason: RejectReason::Unavailable,
                message,
            };
        }
        self.ab_loop = AbLoopPoints::default();
        self.pending_ab_loop = Some(engine.ab_loop_writes());
        self.pending_ab_loop_restore = None;
        self.release_phrase(engine);
        self.queue.push_once(Event::SeekDetailsChanged {});
        DispatchResult::Applied {}
    }

    /// What the player really reads: a finished replay download is a local file,
    /// a resolved page has its own stream addresses.
    fn clip_export_source(&self, snapshot: &SessionSnapshot) -> ClipExportSource {
        let mut source = ClipExportSource::from_snapshot(snapshot);
        let Some(url) = source.url.as_deref() else {
            return source;
        };
        // A partial copy is a video without its sound and without its end: not a
        // file to cut a clip from. Its page is not a stream to cut from either.
        if self.playing_partial().is_some() {
            // Once the download has finished, the clip is cut from the finished copy
            // of the same page.
            match self.public_replay_for(url) {
                Some(finished) => source.local_path = Some(finished),
                None => source.refusal = Some(PARTIAL_COPY_CLIP_REFUSAL),
            }
            return source;
        }
        if let Some(path) = &self.replay_engine_path {
            source.local_path = Some(path.clone());
            return source;
        }
        // Nothing was resolved: the player opened the address itself.
        let stream = match &self.clip_stream {
            _ if self.resolved_is_live => Some(Err(crate::clip_stream::LIVE)),
            Some(stream) => Some(stream.clone()),
            None if self.resolved_engine_url.is_none() => ClipStream::direct(url),
            None => None,
        };
        match stream {
            Some(Ok(stream)) => source.stream = Some(stream),
            Some(Err(refusal)) => source.refusal = Some(refusal),
            None => {}
        }
        source
    }

    fn dispatch_clip_export(
        &mut self,
        engine: &dyn Engine,
        action: &ClipExportAction,
    ) -> DispatchResult {
        self.refresh(engine, Instant::now());
        let snapshot = self.queue.published().clone();
        let result = match action {
            ClipExportAction::Configure { mode, executable } => {
                let res = self.clip_export.configure(*mode, executable.clone());
                if matches!(res, ClipExportActionResult::Configured {}) {
                    self.queue.push_once(Event::ClipExportChanged {});
                }
                res
            }
            ClipExportAction::StartForSource {
                source_generation, ..
            } if *source_generation != self.source_generation => ClipExportActionResult::Rejected {
                reason: "Media changed. Reopen Export Clip.".into(),
            },
            ClipExportAction::Start {
                start_seconds,
                end_seconds,
                format,
                destination,
            }
            | ClipExportAction::StartForSource {
                start_seconds,
                end_seconds,
                format,
                destination,
                ..
            }
            | ClipExportAction::StartWithAudio {
                start_seconds,
                end_seconds,
                format,
                destination,
                ..
            } => {
                let audio = match action {
                    ClipExportAction::StartWithAudio { audio, .. }
                    | ClipExportAction::StartForSource { audio, .. } => *audio,
                    _ => crate::clip_export::ClipExportAudio::Original,
                };
                let res = self.clip_export.start_with_audio(
                    &self.clip_export_source(&snapshot),
                    *start_seconds,
                    *end_seconds,
                    *format,
                    destination,
                    audio,
                );
                if matches!(res, ClipExportActionResult::Started { .. }) {
                    self.queue.push_once(Event::ClipExportChanged {});
                }
                res
            }
            ClipExportAction::Render(request) => {
                let res = self.clip_export.render(
                    &self.clip_export_source(&snapshot),
                    self.source_generation,
                    request,
                );
                if matches!(
                    res,
                    ClipExportActionResult::Started { .. }
                        | ClipExportActionResult::PreviewStarted { .. }
                ) {
                    self.queue.push_once(Event::ClipExportChanged {});
                }
                res
            }
            ClipExportAction::Cancel {} => {
                let res = self.clip_export.cancel();
                if matches!(res, ClipExportActionResult::Cancelling { .. }) {
                    self.queue.push_once(Event::ClipExportChanged {});
                }
                res
            }
            ClipExportAction::Dismiss {} => {
                let res = self.clip_export.dismiss();
                if matches!(res, ClipExportActionResult::Dismissed {}) {
                    self.queue.push_once(Event::ClipExportChanged {});
                }
                res
            }
        };
        DispatchResult::ClipExport { result }
    }

    fn poll_clip_export(&mut self) {
        let outcome = self.clip_export.poll();
        for notice in outcome.notices {
            self.queue.push(Event::Notice { text: notice });
        }
        if outcome.changed {
            self.queue.push_once(Event::ClipExportChanged {});
        }
    }

    fn commit_trashed_history(
        &mut self,
        engine: &dyn Engine,
        source: &MediaSource,
    ) -> HistoryActionResult {
        let item = source.to_item();
        if !matches!(item, PlaylistItem::Local(_)) {
            return HistoryActionResult::Failed {
                message: "Only local files can be moved to Trash.".to_owned(),
            };
        }
        let current = self.machine.machine().snapshot().source.clone();
        let unload_current = trash_unloads_current_source(&item, current.as_ref());
        let result = self
            .history
            .commit_trashed(&item, unload_current, &mut self.queue);
        let next = self.playlist.next_film();
        if self.playlist.file_left(&item)
            && let Some(playlist) = self.changed_playlist()
        {
            self.queue.set_playlist(playlist);
        }
        if unload_current {
            self.history.forget_current_if(&item);
            // Up Next stays, and what the viewer picked goes on along it.
            let mut hand_picked = std::mem::take(&mut self.hand_picked);
            let _ = self.forward(engine, &Command::Close {});
            hand_picked.file_gone();
            self.hand_picked = hand_picked;
        }
        self.waits_after_trash(next);
        if let Some(playlist) = self.changed_playlist() {
            self.queue.set_playlist(playlist);
        }
        result
    }

    fn history_dispatched(
        &mut self,
        command: &Command,
        forwarded: bool,
        intent: HistoryOpenIntent,
        engine: &dyn Engine,
    ) {
        self.history.own_delays = self.has_file_delays();
        self.history.dispatched(
            command,
            forwarded,
            intent,
            self.machine.machine(),
            engine,
            &mut self.queue,
        );
        if forwarded {
            self.file_delays_dispatched(command, engine);
        }
    }

    /// Turning off Private does not make a playing or still resolving queue
    /// public. Keep its URL work isolated until a new queue replaces it.
    fn sync_url_privacy(&mut self) {
        let private = self.history.is_private() || self.playlist.is_guest();
        if private {
            self.policy_tainted_generation = Some(self.source_generation);
        }
        if self.replay_cache.set_private(private) {
            self.queue.push_once(Event::ReplayCacheChanged {});
            self.queue.push_once(Event::ChapterFramesChanged {});
        }
        self.url_posters.set_private(private);
        self.url_resolver.set_private(private);
        self.resync_preview_source();
    }

    fn sync_url_privacy_with_engine(&mut self, engine: &dyn Engine) {
        let private = self.history.is_private() || self.playlist.is_guest();
        if private {
            self.handle_policy_flip(engine, "private session enabled");
        }
        self.sync_url_privacy();
    }

    fn effective_last_seek_at(&self) -> Option<Instant> {
        match (self.last_seek_at, self.last_seek_completed_at) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }

    fn is_policy_tainted_current(&self) -> bool {
        self.policy_tainted_generation == Some(self.source_generation)
            || self.cookies_isolated_generation == Some(self.source_generation)
    }

    fn is_url_po_token_isolated(&self, url: &str) -> bool {
        let now = Instant::now();
        self.url_resolver.has_session_po_token()
            || okp_core::youtube_access::youtube_video_id(url).is_some_and(|vid| {
                self.isolated_po_token_video_ids
                    .get(&vid)
                    .is_some_and(|exp| *exp > now)
            })
    }

    fn is_open_policy_isolated(&self, is_private_open: bool, url: Option<&str>) -> bool {
        !self.replay_cache.is_enabled()
            || is_private_open
            || self.is_policy_tainted_current()
            || self.webview_cookies_isolated
            || self.url_resolver.has_session_po_token()
            || url.is_some_and(|u| {
                self.url_resolver.account_open(u)
                    || self.url_resolver.signed_retry(u)
                    || self.is_url_po_token_isolated(u)
            })
    }

    fn is_replay_policy_isolated(&self, url: Option<&str>) -> bool {
        !self.replay_cache.is_enabled()
            || self.history.is_private()
            || self.playlist.is_guest()
            || self.resolved_is_live
            || self.is_policy_tainted_current()
            || self.webview_cookies_isolated
            || self.url_resolver.has_session_po_token()
            || url.is_some_and(|u| {
                self.url_resolver.account_open(u)
                    || self.url_resolver.signed_retry(u)
                    || self.is_url_po_token_isolated(u)
                    || self
                        .active_resolved_meta
                        .as_ref()
                        .is_some_and(|m| m.url == u && m.authenticated_or_isolated)
            })
    }

    fn is_handoff_staging(&self) -> bool {
        matches!(
            self.pending_local_handoff.as_ref().map(|h| &h.phase),
            Some(PendingLocalHandoffPhase::Staging)
        )
    }

    fn is_handoff_switching(&self) -> bool {
        matches!(
            self.pending_local_handoff.as_ref().map(|h| &h.phase),
            Some(PendingLocalHandoffPhase::Switching { .. })
        )
    }

    /// What a handoff brings over was noted when it began, and it gives that back once the copy has loaded and
    /// its files are there. The viewer has moved the subtitle since.
    fn handoff_remembers_delay(&mut self, seconds: f64) {
        if let Some(handoff) = &mut self.pending_local_handoff {
            handoff.preserved.subtitle_delay = seconds;
        }
        if let Some(commit) = &mut self.pending_commit_handoff {
            commit.preserved.subtitle_delay = seconds;
        }
        if let Some(files) = &mut self.pending_handoff_subtitles {
            files.subtitle_delay = seconds;
        }
    }

    /// The copy has loaded and waits for the files that were added. What the viewer chooses now goes to the
    /// engine at once, and the choice from before the handoff is not to come back over it, nor with the stream
    /// when the copy fails.
    fn handoff_remembers_subtitle(&mut self, place: SubtitlePlace, id: Option<i64>) {
        let intent = self.tracks.subtitle_intent(id);
        if matches!(place, SubtitlePlace::First) {
            self.handoff_files.chosen();
        }
        if let Some(files) = &mut self.pending_handoff_subtitles {
            match place {
                SubtitlePlace::First => {
                    self.tracks
                        .takes_from_second(id, &mut files.secondary_subtitle_intent);
                    files.subtitle_intent = intent.clone();
                }
                SubtitlePlace::Second => files.secondary_subtitle_intent = intent.clone(),
            }
        }
        if let Some(commit) = &mut self.pending_commit_handoff {
            let kept = &mut commit.preserved;
            match place {
                SubtitlePlace::First => {
                    self.tracks
                        .takes_from_second(id, &mut kept.secondary_subtitle_intent);
                    kept.subtitle_intent = intent;
                }
                SubtitlePlace::Second => kept.secondary_subtitle_intent = intent,
            }
        }
    }

    /// The files that the viewer added during an earlier handoff are nothing to this one.
    fn handoff_waits_for(&mut self, files: Option<PendingHandoffSubtitles>) {
        self.handoff_files = Default::default();
        self.pending_handoff_subtitles = files;
    }

    /// The same for a file that is added now. It comes on by itself, unless the engine refuses it.
    fn handoff_remembers_file(&mut self, path: &str, request_id: u64) {
        let files = self.pending_handoff_subtitles.as_mut();
        let commit = self.pending_commit_handoff.as_mut();
        self.handoff_files.adds(
            path,
            request_id,
            files.map(|it| &mut it.subtitle_intent),
            commit.map(|it| {
                let kept = &mut it.preserved;
                (&mut kept.subtitle_intent, &mut kept.external_subtitles)
            }),
        );
    }

    /// The engine has answered for the file. After a refusal what was on before is on, and is what the handoff
    /// gives back.
    fn handoff_file_answered(&mut self, request_id: u64, refused: bool) {
        let files = self.pending_handoff_subtitles.as_mut();
        let commit = self.pending_commit_handoff.as_mut();
        self.handoff_files.answered(
            request_id,
            refused,
            files.map(|it| &mut it.subtitle_intent),
            commit.map(|it| {
                let kept = &mut it.preserved;
                (&mut kept.subtitle_intent, &mut kept.external_subtitles)
            }),
        );
    }

    fn abort_staging_cleanly(&mut self, engine: &dyn Engine) {
        if self.is_handoff_staging() {
            engine.abort_staged_handoff();
            if let Some(handoff) = self.pending_local_handoff.take() {
                drop(handoff.candidate);
            }
            self.local_handoff_attempted = true;
        }
    }

    fn queue_switch_action(&mut self, action: PendingSwitchAction) {
        if let Some(handoff) = self.pending_local_handoff.as_mut()
            && let PendingLocalHandoffPhase::Switching {
                pending_actions, ..
            } = &mut handoff.phase
        {
            pending_actions.push(action);
        }
    }

    fn handle_policy_flip(&mut self, engine: &dyn Engine, reason: &str) {
        self.policy_tainted_generation = Some(self.source_generation);
        self.replay_cache.disarm_generation(self.source_generation);
        self.cancel_async_replay_work();
        self.abort_staging_cleanly(engine);
        if let Some(handoff) = self.pending_local_handoff.take() {
            let (pending_seeks, pending_actions) = match handoff.phase {
                PendingLocalHandoffPhase::Switching {
                    pending_seeks,
                    pending_actions,
                    ..
                } => (pending_seeks, pending_actions),
                PendingLocalHandoffPhase::Staging => (Vec::new(), Vec::new()),
            };
            self.recover_local_to_online_stream(
                engine,
                handoff.url,
                handoff.format_selector,
                Some(handoff.candidate_version),
                Some(handoff.candidate),
                false,
                false,
                reason,
                Some(handoff.preserved),
                pending_seeks,
                pending_actions,
            );
        } else if let Some(commit) = self.pending_commit_handoff.take() {
            self.recover_local_to_online_stream(
                engine,
                commit.url,
                commit.format_selector,
                Some(commit.candidate_version),
                Some(commit.candidate),
                false,
                false,
                reason,
                Some(commit.preserved),
                commit.pending_seeks,
                commit.pending_actions,
            );
        }
    }

    fn snapshot_current_playback_state(
        &self,
        engine: &dyn Engine,
        observation: &Observation,
        url: &str,
    ) -> PreservedPlaybackState {
        let snapshot = self.machine.machine().snapshot();
        let start_pos = engine
            .live_handoff_position()
            .or(observation.playback.time_pos)
            .or(snapshot.time_pos)
            .unwrap_or(0.0);
        let paused = self.machine.machine().status() == PlaybackStatus::Paused;
        let speed = self
            .pending_speed
            .or(observation.playback.speed)
            .or(snapshot.speed)
            .unwrap_or(1.0)
            .clamp(0.25, 4.0);
        let subtitle_delay = self.tracks.delay(observation.subtitle_delay);
        let subtitle_scale = observation.subtitle_scale.or_else(|| {
            let scale = self.tracks.scale();
            ((scale - okp_core::subtitle_style::DEFAULT_SCALE).abs() > 1e-4).then_some(scale)
        });
        let audio_delay = observation.audio_delay;
        let secondary_sub_id = self
            .tracks
            .effective_secondary_subtitle_id(self.queue.published());
        let active_meta = self.active_resolved_meta.as_ref().filter(|m| m.url == url);
        let resolved_chapters = active_meta.map(|m| m.chapters.as_slice()).unwrap_or(&[]);
        let resolved_height = active_meta.and_then(|m| m.video_height);
        local_handoff::snapshot_playback_state(
            start_pos,
            paused,
            speed,
            observation,
            subtitle_delay,
            subtitle_scale,
            audio_delay,
            self.ab_loop,
            secondary_sub_id,
            self.resolved_title.as_deref(),
            resolved_chapters,
            resolved_height,
            self.video_transform,
            self.explicit_audio_off_active(),
        )
    }

    fn current_public_replay(&self) -> Option<PathBuf> {
        let PlaylistItem::Url(url) = self.machine.machine().snapshot().source.as_ref()? else {
            return None;
        };
        self.public_replay_for(url)
    }

    fn public_replay_for(&self, url: &str) -> Option<PathBuf> {
        if self.url_resolver.account_open(url) || self.resolved_is_live {
            return None;
        }
        let selector = self.url_resolver.replay_format_for(url);
        let selector = self
            .active_replay_for(url)
            .map_or(selector.as_deref(), |copy| copy.format_selector.as_deref());
        self.replay_cache.preview_path(url, selector).or_else(|| {
            if self.url_resolver.permits_legacy_replay(url)
                && !self.url_resolver.prefers_audio_language()
            {
                return url_resolver::LEGACY_REPLAY_SELECTORS
                    .into_iter()
                    .find_map(|selector| self.replay_cache.preview_path(url, selector));
            }
            None
        })
    }

    fn active_replay_for(&self, url: &str) -> Option<&ActiveCachedReplay> {
        self.replay_active_candidate.as_ref().filter(|_| {
            self.replay_engine_path.is_some()
                && matches!(
                    self.machine.machine().snapshot().source.as_ref(),
                    Some(PlaylistItem::Url(current)) if current == url
                )
        })
    }

    /// Choose where hover frames for `source` come from and tell the worker.
    fn sync_preview_source(&mut self, source: Option<&MediaSource>) {
        self.preview_media = source.cloned();
        self.resync_preview_source();
    }

    /// A file or a Jellyfin handoff has its own frames. Another stream offers
    /// the cells of its public YouTube storyboard, else the frames of its
    /// completed public replay. A Private Session or a guest queue offers
    /// neither, the same rule as for chapter frames. A change bumps the
    /// preview generation and empties the worker's sheet cache, so a frame
    /// still being fetched for the previous choice is discarded.
    fn resync_preview_source(&mut self) {
        use okp_core::seek_preview::PreviewSource;
        let (generation, changed) = match self.preview_media.as_ref() {
            Some(source)
                if source.kind == SourceKind::Url
                    && !okp_core::jellyfin::is_direct_play(&source.location) =>
            {
                let private =
                    self.history.is_private() || self.playlist.is_guest() || self.resolved_is_live;
                let storyboard = self
                    .preview_storyboard
                    .as_ref()
                    .filter(|(page, _)| page == &source.location)
                    .map(|(_, timeline)| PreviewSource::Storyboard {
                        timeline: Arc::clone(timeline),
                        private: false,
                    });
                let preview = if private {
                    None
                } else {
                    storyboard.or_else(|| {
                        self.public_replay_for(&source.location)
                            .map(PreviewSource::Replay)
                    })
                };
                match preview {
                    Some(preview) => self
                        .preview_worker
                        .set_stream_preview_source(&source.location, preview),
                    None => self.preview_worker.set_preview_source(None),
                }
            }
            source => self
                .preview_worker
                .set_preview_source(source.and_then(crate::seek_details::media_preview_source)),
        };
        self.preview_source_generation = generation;
        if changed {
            self.queue.push_once(Event::SeekDetailsChanged {});
        }
    }

    /// Whether the chapter frames shown for a continued partial copy stay: a page read
    /// again brings the same ones and must not make them load anew.
    fn keeps_chapter_frames(&self) -> bool {
        self.kept_chapters.is_some() && self.chapter_frames.has_plan()
    }

    /// Show what the page of a partial copy said when it was read earlier in this run:
    /// the copy itself has no chapters and no storyboard.
    fn restore_page_details(&mut self, url: &str) {
        let Some(details) = self.page_details.get(url) else {
            return;
        };
        self.kept_chapters = Some(details.chapters);
        self.chapter_frames.reset(details.storyboard);
        self.preview_storyboard = details.timeline.map(|timeline| (url.to_owned(), timeline));
        // Another source is synced when the session observes it.
        if self
            .preview_media
            .as_ref()
            .is_some_and(|media| media.location == url)
        {
            self.resync_preview_source();
        }
    }

    fn kept_chapter_infos(&self) -> Vec<ChapterInfo> {
        self.kept_chapters
            .iter()
            .flatten()
            .enumerate()
            .map(|(index, chapter)| ChapterInfo {
                index: i64::try_from(index).unwrap_or(i64::MAX),
                time: chapter.start,
                title: chapter.title.clone(),
            })
            .collect()
    }

    /// Keep the hover storyboard of a public page. The first one stays, so a
    /// later extractor reply does not reset frames already shown.
    fn offer_preview_storyboard(
        &mut self,
        url: &str,
        timeline: Option<&Arc<okp_core::youtube_storyboard_timeline::StoryboardTimeline>>,
    ) {
        let Some(timeline) = timeline else {
            return;
        };
        if self
            .preview_storyboard
            .as_ref()
            .is_some_and(|(page, _)| page == url)
        {
            return;
        }
        self.preview_storyboard = Some((url.to_owned(), Arc::clone(timeline)));
        self.resync_preview_source();
    }

    fn cancel_handoff_prep(&mut self) {
        if let Some(mut prep) = self.pending_handoff_prep.take() {
            prep.cancelled.store(true, Ordering::Release);
            let _ = prep.handle.take();
        }
        if let Some(mut reverify) = self.pending_handoff_reverify.take() {
            reverify.cancelled.store(true, Ordering::Release);
            let _ = reverify.handle.take();
        }
        self.prepared_handoff = None;
    }

    fn cancel_async_replay_work(&mut self) {
        if let Some(verify) = &self.pending_open_replay_verify {
            verify.cancelled.store(true, Ordering::Release);
        }
        self.cancel_handoff_prep();
    }

    fn clear_all_async_replay_work(&mut self) {
        if let Some(mut verify) = self.pending_open_replay_verify.take() {
            verify.cancelled.store(true, Ordering::Release);
            let _ = verify.handle.take();
        }
        self.cancel_handoff_prep();
    }

    fn shutdown_async_replay_work(&mut self) {
        if let Some(mut verify) = self.pending_open_replay_verify.take() {
            verify.cancelled.store(true, Ordering::Release);
            if let Some(handle) = verify.handle.take() {
                let _ = handle.join();
            }
        }
        if let Some(mut prep) = self.pending_handoff_prep.take() {
            prep.cancelled.store(true, Ordering::Release);
            if let Some(handle) = prep.handle.take() {
                let _ = handle.join();
            }
        }
        if let Some(mut reverify) = self.pending_handoff_reverify.take() {
            reverify.cancelled.store(true, Ordering::Release);
            if let Some(handle) = reverify.handle.take() {
                let _ = handle.join();
            }
        }
        self.prepared_handoff = None;
    }

    fn next_replay_wake(&self, now: Instant) -> Option<Instant> {
        let playing = self.machine.machine().status() == PlaybackStatus::Playing;
        let staging_wake = (self.is_handoff_staging() || self.pending_handoff_reverify.is_some())
            .then(|| now + Duration::from_millis(25));
        let handoff_deadline = self
            .pending_local_handoff
            .as_ref()
            .map(|handoff| handoff.started_at + Duration::from_secs(5));
        let subs_deadline = self
            .pending_handoff_subtitles
            .as_ref()
            .map(|pending| pending.deadline);
        let prepared_wake = (self.prepared_handoff.is_some()
            && !self.local_handoff_attempted
            && (playing
                || self
                    .effective_last_seek_at()
                    .is_some_and(|at| at.elapsed() < Duration::from_secs(2))))
        .then(|| now + Duration::from_millis(200));
        let scheduler_wake = self.replay_cache.next_scheduler_wake(
            playing,
            self.effective_last_seek_at()
                .filter(|_| self.playing_partial().is_none()),
            now,
        );
        [
            staging_wake,
            handoff_deadline,
            subs_deadline,
            prepared_wake,
            scheduler_wake,
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn clear_resolved_url(&mut self) {
        self.clear_all_async_replay_work();
        self.legacy_replay_loading = None;
        self.explicit_audio_off = false;
        self.replay_active_candidate = None;
        self.cached_playback_state = None;
        self.suppress_history_geometry_once = false;
        self.pending_rollback_seeks.clear();
        self.pending_rollback_actions.clear();
        self.pending_commit_handoff = None;
        self.chapter_frames.reset(None);
        self.preview_storyboard = None;
        self.kept_chapters = None;
        self.continues_playback = false;
        self.public_chapter_replay = None;
        self.resolved_engine_url = None;
        self.clip_stream = None;
        self.resolved_title = None;
        self.resolved_youtube = None;
        self.resolved_web_page = None;
        self.resolved_resume_from = None;
        self.failed_at = None;
        self.pending_guest_resume = None;
        self.resolved_is_live = false;
        self.stream_recovery_used = false;
        self.last_vod_position = None;
        self.guest_start = None;
        self.youtube_handoff = None;
        self.last_seek_at = None;
        self.last_seek_completed_at = None;
        self.observed_seeking = false;
        self.active_resolved_meta = None;
        self.local_handoff_attempted = false;
        self.pending_local_handoff = None;
        self.pending_handoff_subtitles = None;
        self.pending_rollback_restore = None;
        self.pending_ab_loop_restore = None;
    }

    fn publish_url_step(&mut self, step: TimedUrlStep) {
        self.queue.push(Event::UrlOpenProgress {
            progress: step.progress.clone(),
        });
        self.status.url_step(step);
    }

    fn poll_url_resolver(&mut self, engine: &dyn Engine) {
        if let Some(url) = self
            .url_resolver
            .take_refused_for_queue(self.playlist.is_guest())
            && !self.stream_recovery_used
            && self.pending_local_handoff.is_none()
            && self.pending_commit_handoff.is_none()
            && self.replay_engine_path.is_none()
        {
            self.reopen_with_fresh_stream(engine, url);
        }
        let completion = self.url_resolver.poll_for_queue(self.playlist.is_guest());
        for update in self.url_resolver.take_open_updates() {
            // The preview belongs to this open only and may arrive after
            // FileLoaded, particularly when playing a cached copy.
            if let UrlOpenUpdate::Title(title) = &update
                && self.resolved_title.is_none()
                && okp_core::youtube_access::is_video_title(title)
            {
                self.resolved_title = Some(title.clone());
            }
            if self.machine.machine().status() == PlaybackStatus::Opening {
                match update {
                    UrlOpenUpdate::AccountUnavailable => self.queue.push(Event::Notice {
                        text: "YouTube sign-in unavailable. Opening without your account. Sign in again in Settings → Integration → YouTube.".to_owned(),
                    }),
                    UrlOpenUpdate::Step(step)
                        if self.status.url_open_step() != Some(UrlOpenStep::OpeningStream {}) =>
                    {
                        self.publish_url_step(step);
                    }
                    UrlOpenUpdate::DirectUnavailable(step)
                        if self.status.url_open_step() == Some(UrlOpenStep::GettingDirect {}) =>
                    {
                        self.publish_url_step(step);
                    }
                    UrlOpenUpdate::Step(_) | UrlOpenUpdate::DirectUnavailable(_) => {}
                    UrlOpenUpdate::Title(title) => {
                        self.status.url_title(title);
                        self.queue.push_once(Event::UrlOpenPreviewChanged {});
                    }
                    UrlOpenUpdate::Playlist {
                        request_id,
                        resume_from,
                        outcome,
                    } => {
                        self.finish_playlist_lookup(engine, request_id, resume_from, outcome);
                        return;
                    }
                }
            }
        }
        for event in self.url_resolver.take_access_events() {
            self.queue.push(Event::YoutubeAccess { event });
        }
        if self.machine.machine().status().is_active()
            && let Some(metadata) = self.url_resolver.take_guest_metadata()
            && matches!(self.machine.machine().snapshot().source.as_ref(),
                Some(PlaylistItem::Url(url)) if url == &metadata.original_url)
        {
            if let Some(title) = metadata
                .title
                .clone()
                .filter(|s| okp_core::youtube_access::is_video_title(s))
            {
                self.resolved_title = Some(title);
            }
            if let (Some(current), Some(full)) =
                (&mut self.resolved_youtube, metadata.youtube.clone())
            {
                current.update_details(full);
            }
            if !self.is_replay_policy_isolated(Some(&metadata.original_url)) {
                self.page_details.record(&metadata.original_url, &metadata);
            }
            if !self.history.is_private() && !self.playlist.is_guest() {
                self.offer_preview_storyboard(
                    &metadata.original_url,
                    metadata.storyboard_timeline.as_ref(),
                );
                if metadata.storyboard.is_some() && !self.keeps_chapter_frames() {
                    self.chapter_frames.reset(metadata.storyboard.clone());
                    self.queue.push_once(Event::ChapterFramesChanged {});
                }
            }
            if !metadata.chapters.is_empty() {
                engine.apply_resolved_chapters(&metadata.chapters);
            }
            if metadata.is_live {
                self.resolved_is_live = true;
                self.handle_policy_flip(engine, "late metadata reported live stream");
                self.queue.push_once(Event::ReplayCacheChanged {});
            }
            let meta = self
                .active_resolved_meta
                .get_or_insert_with(|| ActiveResolvedMeta {
                    url: metadata.original_url.clone(),
                    ..ActiveResolvedMeta::default()
                });
            if metadata.video_height.is_some() {
                meta.video_height = metadata.video_height;
            }
            if metadata.duration.is_some() {
                meta.duration = metadata.duration;
            }
            if !metadata.chapters.is_empty() {
                meta.chapters = metadata.chapters.clone();
            }
            if metadata.is_live {
                meta.authenticated_or_isolated = true;
            }
            if self.history_records(&metadata.original_url) {
                self.url_posters
                    .fetch(&metadata.original_url, metadata.thumbnail_url.as_deref());
            }
        }
        let Some(mut completion) = completion else {
            return;
        };
        let renewing = self.youtube_handoff.as_mut().is_some_and(|active| {
            active.request_id == completion.request_id && std::mem::take(&mut active.preparing)
        });
        if renewing && self.machine.machine().status().is_active() {
            // The old stream kept playing during resolution. Take the
            // position now, not the one when its first range failed.
            self.pending_guest_resume = Some(
                self.last_vod_position
                    .or(self.resolved_resume_from)
                    .unwrap_or(0.0),
            );
            okp_core::open_trace::mark("youtube replacement ready");
        }
        let retry_at = self.pending_guest_resume;
        let still_opening_same_url = {
            let core = self.machine.machine();
            (core.status() == PlaybackStatus::Opening
                || (retry_at.is_some() && core.status().is_active()))
                && matches!(
                    core.snapshot().source.as_ref(),
                    Some(PlaylistItem::Url(url)) if url == &completion.original_url
                )
        };
        if !still_opening_same_url {
            return;
        }
        // A racing extractor carries the original Open position. A failure
        // during playback (for example after a seek) must keep the newer one.
        completion.resume_from = retry_at.or(completion.resume_from);
        if let Some(active) = &self.youtube_handoff
            && active.refused
        {
            completion.reject_repeated_track(
                &mut self.url_resolver,
                &active.video,
                active.audio.as_deref(),
            );
        }
        if renewing && completion.outcome.is_err() && retry_at.is_some() {
            // A failed renewal must not advance the playlist. Preserve any
            // playable prefix. A premature EOF will surface the failure.
            self.pending_guest_resume = None;
            if engine
                .observe()
                .playback
                .cache_duration
                .is_some_and(|ahead| ahead > 0.0)
            {
                return;
            }
        }
        if let Err(error) = &completion.outcome
            && self.try_legacy_open_after_failure(
                engine,
                &completion.original_url,
                completion.request_id,
                completion.resume_from,
                url_resolver::diagnose_resolve_error(error).into(),
            )
        {
            return;
        }
        if !self.stream_recovery_used
            && matches!(
                completion.outcome,
                Err(UrlResolveError::NotPlayableMedia { .. })
            )
            && let Some(next) = self.playlist.skip_unavailable_start(completion.request_id)
        {
            self.open_first_playlist_track(engine, next, completion.request_id, None);
            return;
        }
        match completion.outcome {
            Ok(resolved) => {
                if let Some(title) = &resolved.title {
                    self.status.url_title(title.clone());
                }
                self.publish_url_step(TimedUrlStep::new(
                    completion.request_id,
                    UrlOpenStep::OpeningStream {},
                    None,
                ));
                if !self.history.is_private() && !self.playlist.is_guest() {
                    if self.history_records(&completion.original_url) {
                        self.url_posters
                            .fetch(&completion.original_url, resolved.thumbnail_url.as_deref());
                    }
                    if !self.keeps_chapter_frames() {
                        self.chapter_frames.reset(resolved.storyboard.clone());
                    }
                }
                if !okp_core::youtube_open::is_youtube_url(&completion.original_url)
                    || resolved
                        .title
                        .as_deref()
                        .is_some_and(okp_core::youtube_access::is_video_title)
                {
                    self.resolved_title = resolved.title.clone();
                }
                self.resolved_youtube = resolved.youtube.clone();
                self.resolved_web_page = resolved.web_page.clone();
                self.resolved_resume_from = completion.resume_from;
                self.resolved_is_live = resolved.is_live;
                if !self.history.is_private() && !self.playlist.is_guest() {
                    self.offer_preview_storyboard(
                        &completion.original_url,
                        resolved.storyboard_timeline.as_ref(),
                    );
                }
                // A live stream never offers hover frames.
                self.resync_preview_source();
                let stream_private =
                    self.history.is_private() || self.playlist.is_guest() || completion.signed_in;
                let isolated_signed_in =
                    completion.signed_in && !self.history.is_private() && !self.playlist.is_guest();
                let policy_isolated = self
                    .is_replay_policy_isolated(Some(&completion.original_url))
                    || resolved.is_live
                    || completion.signed_in;
                if !policy_isolated {
                    self.page_details
                        .record(&completion.original_url, &resolved);
                }
                let engine_private = stream_private
                    || self.webview_cookies_isolated
                    || self.url_resolver.has_session_po_token()
                    || self.is_url_po_token_isolated(&completion.original_url);
                let allow_b3_isolated_signed_probe = isolated_signed_in
                    && !self.webview_cookies_isolated
                    && !self.url_resolver.has_session_po_token()
                    && !self.is_url_po_token_isolated(&completion.original_url);
                let probed_tracks = completion.probed_tracks.take().filter(|tracks| {
                    !policy_isolated || (allow_b3_isolated_signed_probe && tracks.is_isolated())
                });
                let check_guest = !stream_private
                    && !self.stream_recovery_used
                    && self.url_resolver.checking_guest_start();
                match engine.start_resolved_url(
                    &resolved,
                    completion.resume_from,
                    engine_private,
                    probed_tracks,
                    check_guest,
                    self.explicit_audio_off,
                ) {
                    Ok((entry, target, held)) => {
                        self.guest_start = held.then_some(GuestStart::Loading);
                        self.youtube_handoff = resolved.is_youtube_vod().then(|| YoutubeHandoff {
                            request_id: completion.request_id,
                            video: resolved.media_url.clone(),
                            audio: resolved.audio_url.clone(),
                            refused: false,
                            preparing: false,
                        });
                        self.resolved_engine_url = Some(target);
                        self.clip_stream = Some(ClipStream::resolved(&resolved));
                        okp_core::open_trace::mark(&format!("loadfile accepted entry={entry:?}"));
                        self.load = entry;
                        if resolved.is_live {
                            self.handle_policy_flip(engine, "resolved stream is live");
                        }
                        self.active_resolved_meta = Some(ActiveResolvedMeta {
                            url: completion.original_url.clone(),
                            video_height: resolved.video_height,
                            duration: resolved.duration,
                            chapters: resolved.chapters.clone(),
                            authenticated_or_isolated: policy_isolated,
                        });
                        if policy_isolated {
                            self.replay_cache.disarm_generation(self.source_generation);
                        }
                    }
                    Err(ref message)
                        if {
                            okp_core::open_trace::mark(&format!("loadfile rejected: {message}"));
                            self.url_resolver
                                .retry_after_engine_failure(&completion.original_url)
                        } =>
                    {
                        self.reopen_with_fresh_stream(engine, completion.original_url);
                    }
                    Err(message) => {
                        let diagnostic =
                            okp_core::playback_failure::PlaybackFailureDiagnostic::application(
                                message,
                            );
                        if policy_isolated
                            || !self.try_legacy_open_after_failure(
                                engine,
                                &completion.original_url,
                                completion.request_id,
                                completion.resume_from,
                                diagnostic.clone().into(),
                            )
                        {
                            self.fail_resolved_open(
                                &completion.original_url,
                                completion.request_id,
                                &diagnostic,
                            );
                        }
                    }
                }
            }
            Err(error) if url_resolver::falls_back_to_direct(&error, &completion.original_url) => {
                // yt-dlp has no extractor for this page: it may be an
                // extension-less direct stream, so libmpv gets the URL itself.
                self.publish_url_step(TimedUrlStep::new(
                    completion.request_id,
                    UrlOpenStep::OpeningStream {},
                    None,
                ));
                let command = Command::Open {
                    source: MediaSource {
                        kind: SourceKind::Url,
                        location: completion.original_url.clone(),
                        path_bytes: None,
                    },
                    resume_from: completion.resume_from,
                    audio_track: None,
                    subtitle_track: None,
                };
                match engine.forward(&command, completion.request_id) {
                    Ok(entry) => self.load = entry,
                    Err(message) => {
                        let diagnostic =
                            okp_core::playback_failure::PlaybackFailureDiagnostic::application(
                                message,
                            );
                        self.fail_resolved_open(
                            &completion.original_url,
                            completion.request_id,
                            &diagnostic,
                        );
                    }
                }
            }
            Err(error) => {
                let diagnostic = url_resolver::diagnose_resolve_error(&error);
                self.fail_resolved_open(
                    &completion.original_url,
                    completion.request_id,
                    &diagnostic,
                );
            }
        }
    }

    fn finish_playlist_lookup(
        &mut self,
        engine: &dyn Engine,
        request_id: u64,
        resume_from: Option<f64>,
        outcome: Result<FlatPlaylist, UrlResolveError>,
    ) {
        if !self.status.is_url_open(request_id) {
            return;
        }
        self.url_resolver.cancel();
        let Some(PlaylistItem::Url(page)) = self.machine.machine().snapshot().source.clone() else {
            return;
        };
        let expanded = outcome.and_then(|playlist| {
            if playlist.truncated {
                self.queue.push(Event::Notice {
                    text: format!(
                        "Only the first {} playlist entries were read.",
                        youtube_playlist::MAX_ENTRIES
                    ),
                });
            }
            self.playlist
                .expand_playlist(playlist.entries, request_id)
                .ok_or_else(|| UrlResolveError::Failed {
                    detail: "Could not add the YouTube playlist to the queue.".to_owned(),
                })
        });
        let first = match expanded {
            Ok(first) => first,
            Err(error) => {
                let diagnostic = youtube_playlist::diagnose(&error);
                self.fail_resolved_open(&page, request_id, &diagnostic);
                return;
            }
        };
        self.open_first_playlist_track(engine, first, request_id, resume_from);
    }

    /// The page is a container. Run the normal open path for its first
    /// video so the engine, history, retry, and replay cache agree on it.
    fn open_first_playlist_track(
        &mut self,
        engine: &dyn Engine,
        first: PlaylistItem,
        request_id: u64,
        resume_from: Option<f64>,
    ) {
        let command = Command::Open {
            source: MediaSource::from_item(&first),
            resume_from,
            audio_track: None,
            subtitle_track: None,
        };
        let subtitles = self.pending_subtitles.take();
        let tracks = std::mem::take(&mut self.pending_tracks);
        let intent = if self.playlist.is_guest() {
            self.history.suppress_guest_item(&first);
            HistoryOpenIntent::Automatic
        } else {
            self.history.current_intent()
        };
        if matches!(
            self.forward_with_intent(engine, &command, intent, Some(request_id)),
            DispatchResult::Accepted { .. }
        ) {
            self.pending_subtitles = subtitles;
            self.pending_tracks = tracks;
        }
    }

    /// Where what fails now was, or was to open. The engine may have reported the unloaded
    /// file already, and then says nothing more about it.
    fn place_of_failure(&self) -> Option<f64> {
        if self.resolved_is_live {
            return Some(0.0);
        }
        let reported = self.machine.machine().snapshot().time_pos;
        reported
            .filter(|position| *position > 1.0)
            .or(self.pending_guest_resume)
            .or(self.last_vod_position)
            .or(self.resolved_resume_from)
            .or(reported)
    }

    fn try_legacy_open_after_failure(
        &mut self,
        engine: &dyn Engine,
        location: &str,
        request_id: u64,
        resume_from: Option<f64>,
        failure: LegacyOpenFailure,
    ) -> bool {
        if !std::mem::take(&mut self.legacy_replay_on_failure)
            || self.is_replay_policy_isolated(Some(location))
            || !self.history_records(location)
            || !self.url_resolver.permits_legacy_replay(location)
        {
            return false;
        }
        let Some(candidate) = self.replay_cache.pin_legacy_replay(location) else {
            return false;
        };
        // Retire the failed engine entry before waiting for the verifier.
        self.replaced_load = self.replaced_load.max(self.seen_load).max(self.load);
        self.load = None;
        self.resolved_engine_url = None;
        self.youtube_handoff = None;
        self.verify_open_replay(
            engine,
            PinnedOpenReplayCandidate {
                selector: candidate.format_selector.clone(),
                candidate,
                location: location.to_owned(),
                resume_from,
                req_id: request_id,
                audio_track: None,
                subtitle_track: None,
                is_playlist_preload: false,
                disarm_replay_cache: true,
            },
            false,
            false,
            Some(failure),
        );
        true
    }

    fn fail_resolved_open(
        &mut self,
        original_url: &str,
        request_id: u64,
        diagnostic: &okp_core::playback_failure::PlaybackFailureDiagnostic,
    ) {
        self.fail_resolved_open_with_message(
            original_url,
            request_id,
            diagnostic,
            &diagnostic.message,
        );
    }

    fn fail_resolved_open_with_message(
        &mut self,
        original_url: &str,
        request_id: u64,
        diagnostic: &okp_core::playback_failure::PlaybackFailureDiagnostic,
        message: &str,
    ) {
        let place = self.place_of_failure();
        self.clear_resolved_url();
        self.failed_at = place;
        self.pending_subtitles = None;
        self.pending_tracks.clear();
        self.load = None;
        self.end_failed = true;
        let source = PlaylistItem::Url(original_url.to_owned());
        self.status.failed(&source, diagnostic);
        self.machine.apply_event(PlayerEvent::Error(PlayerError {
            kind: PlayerErrorKind::LoadFailed,
            message: message.to_owned(),
        }));
        self.queue.push(Event::Error {
            kind: ErrorKind::LoadFailed,
            message: message.to_owned(),
            request_id: Some(request_id),
        });
        self.machine
            .apply_event(PlayerEvent::Ended(CoreEndReason::Error));
    }

    /// Fold in the engine's last report and save the history: the session is
    /// closing. Returns the karaoke job that still has to tell its service.
    fn quit(&mut self, engine: &dyn Engine) -> Option<crate::karaoke::KaraokeFarewell> {
        self.relaunch.cancel();
        self.url_resolver.cancel();
        self.url_resolver.prefetch_queue(None);
        self.link_dispatcher.cancel();
        self.shutdown_async_replay_work();
        engine.abort_staged_handoff();
        engine.abandon_retiring_handoff();
        self.pending_local_handoff = None;
        self.pending_commit_handoff = None;
        self.pending_handoff_subtitles = None;
        self.pending_rollback_restore = None;
        self.pending_rollback_seeks.clear();
        self.pending_rollback_actions.clear();
        self.replay_active_candidate = None;
        self.cached_playback_state = None;
        self.replay_cache_pin = None;
        self.replay_cache.shutdown();
        self.clip_export.shutdown();
        // A remote Trickplay tile may still be in flight when the window closes.
        self.preview_worker.shutdown_detached();
        self.screenshots.shutdown();
        self.save_video.shutdown();
        self.refresh(engine, Instant::now());
        self.replay_engine_path = None;
        self.history.quit(&mut self.queue);
        self.karaoke.shutdown_detached()
    }

    fn capture_eligibility(&self) -> Result<(Option<PathBuf>, SavedCaptureContext), String> {
        let snapshot = self.queue.published();
        let loaded = matches!(
            snapshot.status,
            Status::Playing | Status::Paused | Status::Ended
        );
        let Some(source) = snapshot.source.as_ref() else {
            return Err("Open media first".to_owned());
        };
        if !loaded || self.end_failed {
            return Err("Open media first".to_owned());
        }
        if snapshot.video.is_none() {
            return Err("No video frame to capture".to_owned());
        }
        let media_path = match source.kind {
            SourceKind::Local => source.local_path(),
            SourceKind::Url => None,
        };
        Ok((
            media_path,
            SavedCaptureContext {
                source_generation: self.source_generation,
                seek_generation: self.seek_generation,
                position: snapshot.time_pos,
            },
        ))
    }

    fn poll_screenshots(&mut self, engine: &dyn Engine) {
        let current_context = self.capture_eligibility().ok().map(|(_, ctx)| ctx);
        for event in self.screenshots.poll(engine, current_context) {
            self.queue.push(Event::Screenshot { event });
        }
    }

    fn dispatch_save_video(&mut self, action: &SaveVideoAction) -> DispatchResult {
        match action {
            SaveVideoAction::Prepare { source_url, title } => {
                let current_url = match self.machine.machine().snapshot().source.as_ref() {
                    Some(PlaylistItem::Url(url)) => Some(url.clone()),
                    _ => None,
                };
                let original_url = match source_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    Some(url) => url.to_owned(),
                    None => match current_url.clone() {
                        Some(url) => url,
                        None => {
                            return DispatchResult::SaveVideo {
                                result: SaveVideoActionResult::Unavailable {
                                    message: "Save video is only available for online videos"
                                        .to_owned(),
                                },
                            };
                        }
                    },
                };
                let is_current = current_url.as_deref() == Some(original_url.as_str());
                let is_live = is_current && self.resolved_is_live;
                let current_title = is_current
                    .then(|| {
                        self.resolved_title
                            .clone()
                            .or_else(|| self.queue.published().title.clone())
                    })
                    .flatten();
                let history_title = self.history.title_for_url(&original_url);
                let format_selector = self.url_resolver.replay_format_for(&original_url);
                let private_at_start = self.history.is_private();
                let replay_cache_blocked =
                    private_at_start || self.is_replay_policy_isolated(Some(&original_url));
                let yt_dlp_available = self.url_resolver.discover().is_some();
                let loaded = is_current && is_loaded(self.machine.machine().status());
                let mut pinned_replay = if replay_cache_blocked {
                    None
                } else {
                    let selector = self
                        .active_replay_for(&original_url)
                        .filter(|_| loaded)
                        .map_or(format_selector.as_deref(), |active| {
                            active.format_selector.as_deref()
                        })
                        .map(str::to_owned);
                    self.replay_cache
                        .pin_replay_for_open(&original_url, selector.as_deref())
                };
                let share = if replay_cache_blocked || pinned_replay.is_some() {
                    None
                } else {
                    self.replay_cache
                        .share_download(&original_url, format_selector.as_deref())
                };
                if !replay_cache_blocked
                    && pinned_replay.is_none()
                    && share.is_none()
                    && self.url_resolver.permits_legacy_replay(&original_url)
                    && (!yt_dlp_available || !loaded && !self.url_resolver.prefers_audio_language())
                {
                    pinned_replay = self.replay_cache.pin_legacy_replay(&original_url);
                }
                self.save_video
                    .set_replay_cache(self.replay_cache.opened().cloned());
                let result = self.save_video.prepare_from(
                    PrepareInput {
                        original_url,
                        requested_title: title.clone(),
                        current_title,
                        history_title,
                        format_selector,
                        private_at_start,
                        is_live,
                        yt_dlp_available,
                        acquired_replay: None,
                    },
                    pinned_replay,
                    share,
                );
                DispatchResult::SaveVideo { result }
            }
            SaveVideoAction::ConfirmDestination { job_id, path } => {
                let yt_dlp = self.url_resolver.discover();
                let (result, events) =
                    self.save_video
                        .confirm_destination(*job_id, path.clone(), yt_dlp);
                for event in events {
                    self.queue.push(Event::SaveVideo { event });
                }
                DispatchResult::SaveVideo { result }
            }
            SaveVideoAction::DismissPicker { job_id, error } => {
                let (result, events) = self.save_video.dismiss_picker(*job_id, error.clone());
                for event in events {
                    self.queue.push(Event::SaveVideo { event });
                }
                DispatchResult::SaveVideo { result }
            }
            SaveVideoAction::Cancel { job_id } => {
                let (result, events) = self.save_video.cancel(*job_id);
                for event in events {
                    self.queue.push(Event::SaveVideo { event });
                }
                DispatchResult::SaveVideo { result }
            }
        }
    }

    fn poll_save_video(&mut self) {
        let is_private = self.history.is_private();
        for event in self.save_video.poll(is_private) {
            self.queue.push(Event::SaveVideo { event });
        }
    }

    fn save_video_view(&self) -> SaveVideoView {
        let current_url = match self.machine.machine().snapshot().source.as_ref() {
            Some(PlaylistItem::Url(url)) => Some(url.as_str()),
            _ => None,
        };
        self.save_video.view(current_url, self.history.is_private())
    }

    fn replay_cache_view(&self) -> ReplayCacheView {
        let current_source = self.machine.machine().snapshot().source.as_ref();
        let format_selector = match current_source {
            Some(PlaylistItem::Url(url)) => self.url_resolver.replay_format_for(url),
            _ => None,
        };
        let playing_cached = self.replay_engine_path.is_some()
            && !self.history.is_private()
            && !self.playlist.is_guest()
            && self.replay_cache.is_enabled();
        self.replay_cache.view(
            current_source,
            self.source_generation,
            playing_cached,
            format_selector.as_deref(),
        )
    }

    fn verify_open_replay(
        &mut self,
        engine: &dyn Engine,
        open: PinnedOpenReplayCandidate,
        paused: bool,
        is_private: bool,
        failure: Option<LegacyOpenFailure>,
    ) {
        let PinnedOpenReplayCandidate {
            candidate,
            location,
            resume_from,
            req_id,
            selector,
            audio_track,
            subtitle_track,
            is_playlist_preload,
            disarm_replay_cache,
        } = open;
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancel_worker = Arc::clone(&cancelled);
        let signal = Arc::clone(&self.notify_signal);
        let requires_preprobe = engine.supports_local_preprobe();
        let expected_vid = okp_core::youtube_access::youtube_video_id(&location);
        let is_youtube = okp_core::youtube_open::is_youtube_url(&location);
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = std::thread::Builder::new()
            .name("okp-open-replay-verify".to_owned())
            .spawn(move || {
                let verdict = match verify_pinned_candidate(&candidate, &cancel_worker) {
                    ReplayIntegrityVerdict::Verified => {
                        if is_youtube
                            && candidate.metadata.as_ref().is_none_or(|meta| {
                                meta.availability.as_deref() != Some("public")
                                    || !meta.container_verified
                                    || meta.video_id.as_deref()
                                        != expected_vid.as_deref()
                            })
                        {
                            OpenReplayVerifyOutcome::CorruptOrInvalid(
                                "YouTube cached replay failed metadata policy check"
                                    .to_owned(),
                            )
                        } else if requires_preprobe {
                            match local_handoff::probe_local_media_with_mpv_detailed(
                                &candidate.path,
                                &cancel_worker,
                            ) {
                                Ok(probed) => {
                                    let duration_ok = candidate
                                        .metadata
                                        .as_ref()
                                        .and_then(|m| {
                                            m.verified_duration_ms.or(m.duration_ms)
                                        })
                                        .filter(|&ms| ms > 0)
                                        .is_none_or(|expected_ms| {
                                            probed.duration_secs.is_some_and(|actual| {
                                                durations_compatible(
                                                    expected_ms as f64 / 1000.0,
                                                    actual,
                                                )
                                            })
                                        });
                                    let declared_ok = candidate
                                        .metadata
                                        .as_ref()
                                        .and_then(|m| m.duration_ms)
                                        .filter(|&ms| ms > 0)
                                        .is_none_or(|declared_ms| {
                                            probed.duration_secs.is_some_and(|actual| {
                                                durations_compatible(
                                                    declared_ms as f64 / 1000.0,
                                                    actual,
                                                )
                                            })
                                        });
                                    if !duration_ok || !declared_ok {
                                        OpenReplayVerifyOutcome::CorruptOrInvalid(
                                            "cached replay probed duration mismatch"
                                                .to_owned(),
                                        )
                                    } else if let Some(req_aid) = audio_track
                                        && !probed
                                            .audio_tracks
                                            .iter()
                                            .any(|t| t.id == req_aid)
                                    {
                                        OpenReplayVerifyOutcome::TrackMismatch(format!(
                                            "requested audio track {req_aid} unavailable in cached copy"
                                        ))
                                    } else if let Some(req_sid) = subtitle_track
                                        && !probed
                                            .subtitle_tracks
                                            .iter()
                                            .any(|t| t.id == req_sid)
                                    {
                                        OpenReplayVerifyOutcome::TrackMismatch(format!(
                                            "requested subtitle track {req_sid} unavailable in cached copy"
                                        ))
                                    } else {
                                        OpenReplayVerifyOutcome::Verified
                                    }
                                }
                                Err(local_handoff::LocalPreProbeError::Cancelled) => {
                                    OpenReplayVerifyOutcome::Cancelled
                                }
                                Err(local_handoff::LocalPreProbeError::Transient(_)) => {
                                    OpenReplayVerifyOutcome::TransientIo
                                }
                                Err(local_handoff::LocalPreProbeError::InvalidMedia(
                                    reason,
                                )) => OpenReplayVerifyOutcome::CorruptOrInvalid(reason),
                            }
                        } else {
                            OpenReplayVerifyOutcome::Verified
                        }
                    }
                    ReplayIntegrityVerdict::Cancelled => {
                        OpenReplayVerifyOutcome::Cancelled
                    }
                    ReplayIntegrityVerdict::CorruptOrInvalid(reason) => {
                        OpenReplayVerifyOutcome::CorruptOrInvalid(reason)
                    }
                    ReplayIntegrityVerdict::TransientIo(_) => {
                        OpenReplayVerifyOutcome::TransientIo
                    }
                };
                let _ = tx.send((candidate, verdict));
                signal.notify();
            })
            .ok();
        self.pending_open_replay_verify = Some(PendingOpenReplayVerify {
            failure,
            url: location,
            format_selector: selector,
            resume_from,
            request_id: req_id,
            paused,
            is_private,
            is_playlist_preload,
            disarm_replay_cache,
            source_generation: self.source_generation,
            cancelled,
            result_rx: rx,
            handle,
        });
    }

    fn poll_open_replay_verify(&mut self, engine: &dyn Engine) {
        let recv = match self.pending_open_replay_verify.as_ref() {
            Some(verify) => verify.result_rx.try_recv(),
            None => return,
        };
        let outcome = match recv {
            Ok(outcome) => Some(outcome),
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => None,
        };
        let Some(mut verify) = self.pending_open_replay_verify.take() else {
            return;
        };
        verify.handle.take();
        if verify.source_generation != self.source_generation {
            return;
        }
        let policy_blocked = verify.is_private
            || self.is_replay_policy_isolated(Some(&verify.url))
            || verify.failure.is_some() && !self.history_records(&verify.url);
        if policy_blocked {
            drop(outcome);
            self.start_streaming_after_open_replay_miss(engine, verify);
            return;
        }
        match outcome {
            Some((candidate, OpenReplayVerifyOutcome::Verified)) => {
                if !verify_file_revision(&candidate.path, &candidate.file_revision).unwrap_or(false)
                {
                    self.replay_cache.quarantine_rejected_candidate(
                        candidate,
                        true,
                        "cached replay file revision changed before open",
                    );
                    self.queue.push_once(Event::ReplayCacheChanged {});
                } else {
                    let candidate_version = candidate.version();
                    let effective_selector = verify
                        .format_selector
                        .clone()
                        .or_else(|| candidate.format_selector.clone());
                    if let Some(verified) = self.replay_cache.confirm_pinned(candidate) {
                        let loaded = if verify.paused {
                            engine.open_paused(
                                &MediaSource::local(&verified.acquired.path),
                                verify.resume_from.unwrap_or(0.0),
                            )
                        } else {
                            engine
                                .forward_cached_replay(&verified.acquired.path, verify.resume_from)
                        };
                        match loaded {
                            Ok(entry) => {
                                self.load = entry;
                                self.legacy_replay_loading =
                                    verify.failure.map(|failure| (verify.request_id, failure));
                                self.replay_engine_path = Some(verified.acquired.path);
                                self.replay_cache_pin = Some(verified.acquired.pin);
                                self.replay_active_candidate = Some(ActiveCachedReplay {
                                    format_selector: effective_selector.clone(),
                                    version: candidate_version,
                                });
                                self.replay_cache
                                    .note_acquired(&verify.url, effective_selector);
                                self.queue.push_once(Event::ReplayCacheChanged {});
                                self.resync_preview_source();
                                return;
                            }
                            Err(_) => {
                                drop(verified);
                                if let Some(pin_now) = self
                                    .replay_cache
                                    .pin_replay_for_open(&verify.url, effective_selector.as_deref())
                                {
                                    if pin_now.version() == candidate_version {
                                        self.replay_cache.quarantine_rejected_candidate(
                                            pin_now,
                                            true,
                                            "engine failed to open verified cached replay",
                                        );
                                    } else {
                                        drop(pin_now);
                                        self.replay_cache.mark_rejected(
                                            &verify.url,
                                            effective_selector.as_deref(),
                                        );
                                    }
                                } else {
                                    self.replay_cache
                                        .mark_rejected(&verify.url, effective_selector.as_deref());
                                }
                                self.queue.push_once(Event::ReplayCacheChanged {});
                            }
                        }
                    }
                }
            }
            Some((candidate, OpenReplayVerifyOutcome::CorruptOrInvalid(reason))) => {
                self.replay_cache
                    .quarantine_rejected_candidate(candidate, true, &reason);
                self.queue.push_once(Event::ReplayCacheChanged {});
            }
            Some((candidate, OpenReplayVerifyOutcome::TrackMismatch(reason))) => {
                self.replay_cache
                    .quarantine_rejected_candidate(candidate, false, &reason);
                verify.disarm_replay_cache = true;
                self.queue.push_once(Event::ReplayCacheChanged {});
            }
            Some((candidate, OpenReplayVerifyOutcome::TransientIo))
            | Some((candidate, OpenReplayVerifyOutcome::Cancelled)) => {
                drop(candidate);
            }
            None => {}
        }
        self.start_streaming_after_open_replay_miss(engine, verify);
    }

    fn start_streaming_after_open_replay_miss(
        &mut self,
        engine: &dyn Engine,
        verify: PendingOpenReplayVerify,
    ) {
        let location = verify.url;
        if let Some(failure) = verify.failure {
            self.fail_resolved_open_with_message(
                &location,
                verify.request_id,
                &failure.diagnostic,
                &failure.message,
            );
            return;
        }
        let is_private = verify.is_private || self.history.is_private() || self.playlist.is_guest();
        let policy_isolated = is_private || self.is_replay_policy_isolated(Some(&location));
        let needs_extractor = url_resolver::needs_yt_dlp(&location);
        if needs_extractor && self.url_resolver.resolver_expected() {
            if !verify.is_playlist_preload
                && self.machine.machine().status() != PlaybackStatus::Idle
            {
                engine.stop_for_resolution();
            }
            if let Some(video_id) = okp_core::youtube_access::youtube_video_id(&location)
                && !self.url_resolver.account_open(&location)
                && self.history.saved_youtube_title(&location).is_none()
            {
                self.url_resolver.lookup_title(video_id);
            }
            self.url_resolver.start_when_ready(
                location.clone(),
                verify.resume_from,
                verify.request_id,
            );
        } else if url_resolver::requires_yt_dlp(&location) {
            if let Some(line) = crate::url_resolve::extractor_failure_log_line(
                "Open URL",
                &UrlResolveError::ToolMissing,
            ) {
                eprintln!("{line}");
            }
            let diagnostic = url_resolver::diagnose_resolve_error(&UrlResolveError::ToolMissing);
            self.fail_resolved_open(&location, verify.request_id, &diagnostic);
            return;
        } else {
            let source = MediaSource {
                kind: SourceKind::Url,
                location: location.clone(),
                path_bytes: None,
            };
            let forward_res = if verify.paused {
                engine.open_paused(&source, verify.resume_from.unwrap_or(0.0))
            } else {
                engine.forward(
                    &Command::Open {
                        source: source.clone(),
                        resume_from: verify.resume_from,
                        audio_track: None,
                        subtitle_track: None,
                    },
                    verify.request_id,
                )
            };
            match forward_res {
                Ok(entry) => self.load = entry,
                Err(message) => {
                    let diagnostic =
                        okp_core::playback_failure::PlaybackFailureDiagnostic::application(message);
                    self.fail_resolved_open(&location, verify.request_id, &diagnostic);
                    return;
                }
            }
        }
        if !policy_isolated && !verify.disarm_replay_cache {
            let yt_dlp = self.url_resolver.discover();
            let js_runtime = self.url_resolver.js_runtime_args();
            self.replay_cache.set_tools(yt_dlp, js_runtime);
            self.replay_cache.offer_stream(
                location,
                self.source_generation,
                verify.format_selector,
            );
        } else {
            self.replay_cache.disarm_generation(self.source_generation);
        }
        self.queue.push_once(Event::ReplayCacheChanged {});
    }

    fn poll_replay_cache(&mut self, engine: &dyn Engine, observation: &Observation) {
        let (current_url, snapshot_time_pos, snapshot_duration) = {
            let snapshot = self.machine.machine().snapshot();
            let current_url = match snapshot.source.as_ref() {
                Some(PlaylistItem::Url(url)) => Some(url.clone()),
                _ => None,
            };
            (current_url, snapshot.time_pos, snapshot.duration)
        };
        let isolated = self.is_replay_policy_isolated(current_url.as_deref())
            || self.is_unseekable_live(&observation.playback);
        if isolated {
            self.replay_cache.disarm_generation(self.source_generation);
            self.cancel_handoff_prep();
            self.abort_staging_cleanly(engine);
        }
        // A partial copy plays from disk and asks nothing of the network: its download
        // goes on through seeks, and one set aside earlier is taken up again.
        let partial = self.playing_partial().is_some();
        let playing = self.machine.machine().status() == PlaybackStatus::Playing
            && !isolated
            && !self.end_failed
            && !self.url_resolver.is_resolving()
            && (partial || self.replay_engine_path.is_none())
            && self.pending_local_handoff.is_none()
            && self.pending_commit_handoff.is_none();
        let effective_cache_duration = observation.playback.cache_duration.or_else(|| {
            (!engine.supports_local_handoff()
                && !observation.buffering
                && !observation.waiting_for_playback)
                .then(|| snapshot_duration.unwrap_or(10.0).max(10.0))
        });
        let demand = okp_core::replay_handoff::PlaybackDemand {
            playing,
            buffering: !partial && observation.buffering,
            waiting_for_playback: !partial && observation.waiting_for_playback,
            foreground_network_demand: !partial && engine.youtube_foreground_demand(),
            cache_duration: if partial {
                Some(snapshot_duration.unwrap_or(0.0).max(3600.0))
            } else {
                effective_cache_duration
            },
            time_pos: snapshot_time_pos,
            duration: snapshot_duration
                .or_else(|| self.active_resolved_meta.as_ref().and_then(|m| m.duration)),
            since_last_seek: self
                .effective_last_seek_at()
                .filter(|_| !partial)
                .map(|at| at.elapsed()),
            resolving: self.url_resolver.is_resolving(),
            guest_start_held: self.guest_start.is_some(),
        };
        let outcome = self.replay_cache.poll_with_demand(
            self.source_generation,
            current_url.as_deref(),
            &demand,
            self.resolved_is_live,
        );
        for notice in outcome.notices {
            self.queue.push(Event::Notice { text: notice });
        }
        if outcome.changed {
            self.queue.push_once(Event::ReplayCacheChanged {});
            // Progress updates are frequent. Only refresh the preview payload
            // once the download has stopped and the file may be available.
            if !self.replay_cache.is_downloading() {
                self.queue.push_once(Event::ChapterFramesChanged {});
                self.resync_preview_source();
                // An open Export Clip panel learns that the finished copy is there.
                if self.playing_partial().is_some() {
                    self.queue.push_once(Event::ClipExportChanged {});
                }
            }
        }
        self.poll_handoff_prep(isolated);
        self.poll_handoff_reverify(engine, observation, isolated);
        self.poll_local_handoff_staging(engine, observation);
        self.maybe_start_local_handoff(engine, observation, current_url.as_deref());
    }

    /// The copy still downloading that the engine plays now.
    fn playing_partial(&self) -> Option<&PartialReplay> {
        self.partial_replay
            .as_ref()
            .filter(|partial| self.replay_engine_path.as_deref() == Some(partial.video.as_path()))
    }

    /// Where a seek on the partial copy that plays leads, with the place it asks for.
    /// A relative seek counts from where the earlier ones are heading, as the readout
    /// does: the engine has not reported them yet.
    fn partial_seek_step(&self, seconds: f64, mode: SeekMode) -> Option<(PartialReplayStep, f64)> {
        let partial = self.playing_partial()?;
        let snapshot = self.machine.machine().snapshot();
        let duration = partial.boundary.duration_seconds();
        let target = match mode {
            SeekMode::Absolute => seconds,
            SeekMode::Relative => {
                let position = snapshot.time_pos.or(self.last_vod_position)?;
                seek_readout::advance_seek(position, seconds, duration, self.pending_nav)
                    .projected_target
            }
        };
        let step = partial.boundary.seek(target);
        let target = match step {
            PartialReplayStep::Reopen { at } => at,
            PartialReplayStep::Disk | PartialReplayStep::Finished => target,
        };
        Some((step, target))
    }

    /// Take a seek on the partial copy into account. Past what is on disk, the seek
    /// that settles the place opens the page there, and the newest one counts. A live
    /// seek of a drag opens nothing: its place is not the one the viewer wants yet.
    /// A seek back onto the disk takes the open back.
    fn note_partial_seek(
        &mut self,
        step: PartialReplayStep,
        target: f64,
        precision: SeekPrecision,
    ) {
        let (reported, source) = {
            let snapshot = self.machine.machine().snapshot();
            (snapshot.time_pos, snapshot.source.clone())
        };
        self.partial_seek_target = Some(PartialSeekTarget {
            at: target,
            reported_then: reported,
            held: matches!(step, PartialReplayStep::Reopen { .. }),
            asked: Instant::now(),
        });
        match step {
            PartialReplayStep::Reopen { at } if precision == SeekPrecision::Exact => {
                let Some(PlaylistItem::Url(url)) = source else {
                    return;
                };
                let earlier = self.pending_partial_exit.take();
                self.pending_partial_exit = Some(PartialExit {
                    url,
                    at,
                    bypass_replay_cache: earlier
                        .as_ref()
                        .is_some_and(|exit| exit.bypass_replay_cache),
                    from_seek: earlier.is_none_or(|exit| exit.from_seek),
                });
            }
            PartialReplayStep::Disk => {
                if self
                    .pending_partial_exit
                    .as_ref()
                    .is_some_and(|exit| exit.from_seek)
                {
                    self.pending_partial_exit = None;
                }
            }
            PartialReplayStep::Reopen { .. } | PartialReplayStep::Finished => {}
        }
    }

    /// The open that continues a partial copy the engine stopped playing: at the
    /// boundary of what is on disk, or after the engine failed on the files. `None`
    /// when the video itself ended or the stop was somebody's decision.
    fn partial_replay_exit(&self, end_of_file: bool, failed: bool) -> Option<PartialExit> {
        let partial = self.playing_partial()?;
        let snapshot = self.machine.machine().snapshot();
        let Some(PlaylistItem::Url(url)) = snapshot.source.clone() else {
            return None;
        };
        let last_position = snapshot
            .time_pos
            .or(self.last_vod_position)
            .filter(|position| position.is_finite() && *position >= 0.0);
        if failed {
            // Not this copy again: the open passes the replay cache by.
            return Some(PartialExit {
                url,
                at: last_position.unwrap_or(0.0),
                bypass_replay_cache: true,
                from_seek: false,
            });
        }
        if !end_of_file {
            return None;
        }
        match partial.boundary.ended(last_position) {
            // The end came before the engine reported where the last seek landed:
            // the place that seek asked for is where the viewer is going.
            PartialReplayStep::Reopen { at } => Some(PartialExit {
                url,
                at: self
                    .partial_seek_target
                    .filter(|target| {
                        !target.held || target.asked.elapsed() <= PARTIAL_SEEK_TARGET_HOLD
                    })
                    .map_or(at, |target| {
                        target.at.clamp(0.0, partial.boundary.duration_seconds())
                    }),
                bypass_replay_cache: false,
                from_seek: false,
            }),
            PartialReplayStep::Disk | PartialReplayStep::Finished => None,
        }
    }

    /// Open the page again where its partial copy ends. The boundary of an opened copy
    /// cannot move, so this open is also how playback reaches what the download added
    /// meanwhile: it finds the finished copy, or the partial copy when that now reaches
    /// much further, and only then the network. The download is neither stopped nor
    /// disarmed, and nothing is marked unusable: the copy was good as far as it went.
    fn leave_partial_replay(&mut self, engine: &dyn Engine, exit: PartialExit) {
        let Some(partial) = self.playing_partial() else {
            return;
        };
        let duration = partial.boundary.duration_seconds();
        // The place a seek asked for is the viewer's place from now on, even if the
        // page never loads. Where a copy merely ran out, the last position is.
        let asked_place = exit.from_seek.then_some((exit.at, duration));
        self.continue_page_at(
            engine,
            PartialContinuation {
                url: exit.url,
                duration,
                bypass_replay_cache: exit.bypass_replay_cache,
            },
            exit.at,
            asked_place,
        );
    }

    /// Open the page of a partial copy at `at`. `None` when another page is the source.
    fn continue_page_at(
        &mut self,
        engine: &dyn Engine,
        continuation: PartialContinuation,
        at: f64,
        asked_place: Option<(f64, f64)>,
    ) -> Option<DispatchResult> {
        let url = continuation.url.clone();
        let snapshot = self.machine.machine().snapshot();
        if !matches!(snapshot.source.as_ref(), Some(PlaylistItem::Url(current)) if *current == url)
        {
            return None;
        }
        okp_core::open_trace::mark("partial replay continues from the network");
        let prev_recovery_used = self.stream_recovery_used;
        let preserved = self.preserve_for_same_page_reopen(engine, &url, Some(at));
        let command = Command::Open {
            source: MediaSource {
                kind: SourceKind::Url,
                location: url,
                path_bytes: None,
            },
            resume_from: Some(at),
            audio_track: None,
            subtitle_track: None,
        };
        let result = self.forward_load_with_options(
            engine,
            &command,
            HistoryOpenIntent::Automatic,
            None,
            ForwardLoadOptions {
                paused: false,
                bypass_replay_cache: continuation.bypass_replay_cache,
                disarm_replay_cache: false,
                same_page: true,
                continues_partial: true,
                ..ForwardLoadOptions::default()
            },
            None,
        );
        self.stream_recovery_used = prev_recovery_used;
        if matches!(result, DispatchResult::Accepted { .. }) {
            self.ab_loop = preserved.ab_loop;
            self.observed_ab_loop = AbLoopPoints::default();
            self.pending_speed = Some(preserved.speed.clamp(0.25, 4.0));
            self.video_transform = preserved.video_transform;
            self.suppress_history_geometry_once = true;
            self.pending_rollback_restore = Some(preserved);
            self.history.continues_same_page(asked_place);
            self.partial_continuation = Some(continuation);
        }
        Some(result)
    }

    fn poll_handoff_reverify(
        &mut self,
        engine: &dyn Engine,
        observation: &Observation,
        isolated: bool,
    ) {
        let stale = match self.pending_handoff_reverify.as_ref() {
            Some(reverify) => {
                reverify.prepared.source_generation != self.source_generation
                    || self.local_handoff_attempted
                    || self.replay_engine_path.is_some()
                    || self.pending_local_handoff.is_some()
                    || self.pending_commit_handoff.is_some()
                    || isolated
                    || self.end_failed
                    || self.karaoke.view().mode == crate::karaoke::KaraokeMode::Instrumental
            }
            None => return,
        };
        if stale {
            if let Some(mut reverify) = self.pending_handoff_reverify.take() {
                reverify.cancelled.store(true, Ordering::Release);
                let _ = reverify.handle.take();
                drop(reverify.prepared.candidate);
            }
            self.local_handoff_attempted = true;
            return;
        }
        let recv = match self.pending_handoff_reverify.as_ref() {
            Some(reverify) => reverify.result_rx.try_recv(),
            None => return,
        };
        let verified = match recv {
            Ok(verified) => verified,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => None,
        };
        let Some(mut reverify) = self.pending_handoff_reverify.take() else {
            return;
        };
        reverify.handle.take();
        if reverify.prepared.source_generation != self.source_generation || isolated {
            drop(reverify.prepared.candidate);
            self.local_handoff_attempted = true;
            return;
        }
        match verified {
            Some(backings) => {
                self.attempt_in_place_local_commit(
                    engine,
                    observation,
                    reverify.prepared,
                    backings,
                    reverify.attempts,
                );
            }
            None => {
                okp_core::open_trace::mark(
                    "local handoff rejected reason=in_place_reverify_failed",
                );
                drop(reverify.prepared.candidate);
                self.local_handoff_attempted = true;
            }
        }
    }

    fn poll_handoff_prep(&mut self, isolated: bool) {
        let stale = match self.pending_handoff_prep.as_ref() {
            Some(prep) => {
                prep.source_generation != self.source_generation
                    || self.local_handoff_attempted
                    || self.replay_engine_path.is_some()
                    || self.pending_local_handoff.is_some()
                    || self.pending_commit_handoff.is_some()
                    || self.pending_handoff_reverify.is_some()
                    || isolated
            }
            None => return,
        };
        if stale {
            self.cancel_handoff_prep();
            return;
        }
        let recv = match self.pending_handoff_prep.as_ref() {
            Some(prep) => prep.result_rx.try_recv(),
            None => return,
        };
        let result = match recv {
            Ok(result) => result,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.pending_handoff_prep = None;
                self.local_handoff_attempted = true;
                return;
            }
        };
        let Some(mut prep) = self.pending_handoff_prep.take() else {
            return;
        };
        prep.handle.take();
        if prep.source_generation != self.source_generation || isolated {
            return;
        }
        match result {
            HandoffPrepResult::Verified {
                candidate,
                preprobe,
                prepared_backings,
            } => {
                self.prepared_handoff = Some(PreparedHandoff {
                    url: prep.url,
                    format_selector: prep.format_selector,
                    source_generation: prep.source_generation,
                    candidate,
                    preprobe,
                    prepared_backings,
                });
            }
            HandoffPrepResult::Corrupt { candidate, reason } => {
                okp_core::open_trace::mark(&format!(
                    "local handoff rejected reason=corrupt ({reason})"
                ));
                self.replay_cache
                    .quarantine_rejected_candidate(candidate, true, &reason);
                self.queue.push_once(Event::ReplayCacheChanged {});
                self.local_handoff_attempted = true;
            }
            HandoffPrepResult::PreprobeFailed {
                candidate,
                reason,
                permanently_unusable,
            } => {
                okp_core::open_trace::mark(&format!(
                    "local handoff rejected reason=preprobe_failed ({reason})"
                ));
                if permanently_unusable {
                    self.replay_cache
                        .quarantine_rejected_candidate(candidate, true, &reason);
                    self.queue.push_once(Event::ReplayCacheChanged {});
                } else {
                    drop(candidate);
                }
                self.local_handoff_attempted = true;
            }
            HandoffPrepResult::Transient { candidate, reason } => {
                okp_core::open_trace::mark(&format!(
                    "local handoff deferred reason=transient_verify_io ({reason})"
                ));
                drop(candidate);
                self.local_handoff_attempted = true;
            }
            HandoffPrepResult::Cancelled { candidate } => {
                drop(candidate);
            }
        }
    }

    fn explicit_audio_off_active(&self) -> bool {
        self.explicit_audio_off
            || matches!(
                self.pending_tracks
                    .iter()
                    .rev()
                    .find(|(kind, _)| *kind == TrackKind::Audio),
                Some((_, None))
            )
    }

    fn build_active_handoff_facts(
        &self,
        engine: &dyn Engine,
        observation: &Observation,
        url: &str,
        expected_selector: Option<String>,
    ) -> okp_core::replay_handoff::ActivePlaybackFacts {
        let snapshot = self.machine.machine().snapshot();
        let live_pos = engine
            .live_handoff_position()
            .or(observation.playback.time_pos)
            .or(snapshot.time_pos);
        let status = self.machine.machine().status();
        let active_meta = self.active_resolved_meta.as_ref().filter(|m| m.url == url);
        let active_isolated = self.is_policy_tainted_current()
            || self.webview_cookies_isolated
            || self.url_resolver.account_open(url)
            || self.url_resolver.signed_retry(url)
            || self.is_url_po_token_isolated(url)
            || active_meta.is_some_and(|m| m.authenticated_or_isolated);
        let secondary_sub_id = self
            .tracks
            .effective_secondary_subtitle_id(self.queue.published());
        let track_intents = local_handoff::extract_active_track_intents(
            observation,
            secondary_sub_id,
            self.explicit_audio_off_active(),
        );
        okp_core::replay_handoff::ActivePlaybackFacts {
            canonical_source_key: okp_core::replay_cache::replay_source_key(url),
            expected_youtube_video_id: okp_core::youtube_access::youtube_video_id(url),
            requires_youtube_video_id: okp_core::youtube_open::is_youtube_url(url),
            format_selector: expected_selector,
            cache_enabled: self.replay_cache.is_enabled(),
            private_session: self.history.is_private(),
            guest_queue: self.playlist.is_guest(),
            authenticated_or_isolated: active_isolated,
            is_live: self.resolved_is_live || self.is_unseekable_live(&observation.playback),
            karaoke_active: self.karaoke.view().mode == crate::karaoke::KaraokeMode::Instrumental,
            resolving: self.url_resolver.is_resolving(),
            guest_start_held: self.guest_start.is_some(),
            playing: status == PlaybackStatus::Playing,
            paused: status == PlaybackStatus::Paused,
            waiting_for_playback: observation.waiting_for_playback,
            buffering: observation.buffering,
            seeking: observation.seeking,
            time_pos: live_pos,
            duration: observation
                .playback
                .duration
                .or(snapshot.duration)
                .or_else(|| active_meta.and_then(|m| m.duration)),
            since_last_seek: self.effective_last_seek_at().map(|at| at.elapsed()),
            active_video_height: observation
                .video
                .and_then(|v| u64::try_from(v.height).ok())
                .or_else(|| active_meta.and_then(|m| m.video_height)),
            active_video_codec: observation.video_codec.clone(),
            active_container_fps: observation
                .playback
                .container_fps
                .filter(|fps| fps.is_finite() && *fps > 0.0),
            active_has_video: observation.video.is_some()
                || active_meta.is_some_and(|m| m.video_height.is_some()),
            active_has_audio: track_intents.active_has_audio,
            active_audio_intent: track_intents.audio_intent,
            sub_intent: track_intents.subtitle_intent,
            secondary_sub_intent: track_intents.secondary_subtitle_intent,
        }
    }

    fn precheck_handoff_policy_and_identity(
        active: &okp_core::replay_handoff::ActivePlaybackFacts,
        candidate_key: &str,
        candidate_video_id: Option<&str>,
        candidate_selector: Option<&str>,
        container_verified: bool,
    ) -> Result<(), okp_core::replay_handoff::HandoffRejectionReason> {
        use okp_core::replay_handoff::HandoffRejectionReason;
        if !active.cache_enabled {
            return Err(HandoffRejectionReason::CacheDisabled);
        }
        if active.private_session {
            return Err(HandoffRejectionReason::PrivateSession);
        }
        if active.guest_queue {
            return Err(HandoffRejectionReason::GuestQueue);
        }
        if active.authenticated_or_isolated {
            return Err(HandoffRejectionReason::IsolatedSession);
        }
        if active.is_live {
            return Err(HandoffRejectionReason::LiveStream);
        }
        if active.karaoke_active {
            return Err(HandoffRejectionReason::KaraokeActive);
        }
        let active_key = active.canonical_source_key.trim();
        let cand_key = candidate_key.trim();
        if active_key.is_empty() || cand_key.is_empty() || active_key != cand_key {
            return Err(HandoffRejectionReason::SourceKeyMismatch);
        }
        fn norm(raw: Option<&str>) -> Option<&str> {
            raw.map(str::trim).filter(|s| !s.is_empty())
        }
        let expected_id = norm(active.expected_youtube_video_id.as_deref());
        let cand_id = norm(candidate_video_id);
        if active.requires_youtube_video_id || expected_id.is_some() || cand_id.is_some() {
            if active.requires_youtube_video_id && (expected_id.is_none() || cand_id.is_none()) {
                return Err(HandoffRejectionReason::IdentityUnknown);
            }
            if expected_id != cand_id {
                return Err(HandoffRejectionReason::VideoIdMismatch);
            }
        }
        let active_fmt = norm(active.format_selector.as_deref());
        let cand_fmt = norm(candidate_selector);
        if active_fmt.is_none() || cand_fmt.is_none() || active_fmt != cand_fmt {
            return Err(HandoffRejectionReason::FormatMismatch);
        }
        if !container_verified {
            return Err(HandoffRejectionReason::UnverifiedContainer);
        }
        Ok(())
    }

    fn maybe_start_local_handoff(
        &mut self,
        engine: &dyn Engine,
        observation: &Observation,
        current_url: Option<&str>,
    ) {
        if !engine.supports_local_handoff()
            || self.replay_engine_path.is_some()
            || self.pending_local_handoff.is_some()
            || self.pending_commit_handoff.is_some()
            || self.local_handoff_attempted
            || self.pending_handoff_prep.is_some()
            || self.pending_handoff_reverify.is_some()
        {
            return;
        }
        let Some(url) = current_url else {
            return;
        };
        if self.is_replay_policy_isolated(Some(url)) {
            return;
        }

        let expected_selector =
            handoff_format_selector(url, self.url_resolver.replay_format_for(url).as_deref());
        let active_facts =
            self.build_active_handoff_facts(engine, observation, url, expected_selector);

        if self.prepared_handoff.is_none() {
            let Some(ready) = self.replay_cache.take_ready_handoff() else {
                return;
            };
            if ready.source_generation != self.source_generation
                || okp_core::replay_cache::replay_source_key(&ready.url)
                    != okp_core::replay_cache::replay_source_key(url)
            {
                return;
            }
            let cand_selector = handoff_format_selector(url, ready.format_selector.as_deref());
            let cand_vid = ready.metadata.as_ref().and_then(|m| m.video_id.as_deref());
            let container_verified = ready
                .metadata
                .as_ref()
                .is_some_and(|m| m.container_verified);
            if let Err(reason) = Self::precheck_handoff_policy_and_identity(
                &active_facts,
                &okp_core::replay_cache::replay_source_key(&ready.url),
                cand_vid,
                cand_selector.as_deref(),
                container_verified,
            ) {
                okp_core::open_trace::mark(&format!("local handoff rejected reason={reason:?}"));
                self.local_handoff_attempted = true;
                return;
            }
            let Some(candidate) = self
                .replay_cache
                .pin_candidate_for_handoff(url, ready.format_selector.as_deref())
            else {
                okp_core::open_trace::mark("local handoff rejected reason=pin_missing");
                self.local_handoff_attempted = true;
                return;
            };
            let cancelled = Arc::new(AtomicBool::new(false));
            let cancel_worker = Arc::clone(&cancelled);
            let signal = Arc::clone(&self.notify_signal);
            let requires_preprobe = engine.supports_local_preprobe();
            let okpyt_targets = engine.active_okpyt_targets();
            let (tx, rx) = std::sync::mpsc::channel();
            let handle = std::thread::Builder::new()
                .name("okp-handoff-prep".to_owned())
                .spawn(move || {
                    let result = match verify_pinned_candidate(&candidate, &cancel_worker) {
                        ReplayIntegrityVerdict::Verified => {
                            if requires_preprobe {
                                match local_handoff::probe_local_media_with_mpv_detailed(
                                    &candidate.path,
                                    &cancel_worker,
                                ) {
                                    Ok(preprobe) => {
                                        let prepared_backings = verify_local_backings_for_candidate(
                                            &okpyt_targets,
                                            &candidate,
                                            &cancel_worker,
                                        );
                                        if cancel_worker.load(Ordering::Acquire) {
                                            HandoffPrepResult::Cancelled { candidate }
                                        } else {
                                            HandoffPrepResult::Verified {
                                                candidate,
                                                preprobe: Some(preprobe),
                                                prepared_backings,
                                            }
                                        }
                                    }
                                    Err(local_handoff::LocalPreProbeError::Cancelled) => {
                                        HandoffPrepResult::Cancelled { candidate }
                                    }
                                    Err(local_handoff::LocalPreProbeError::Transient(reason)) => {
                                        HandoffPrepResult::Transient { candidate, reason }
                                    }
                                    Err(local_handoff::LocalPreProbeError::InvalidMedia(
                                        reason,
                                    )) => HandoffPrepResult::PreprobeFailed {
                                        candidate,
                                        reason,
                                        permanently_unusable: true,
                                    },
                                }
                            } else {
                                let prepared_backings = verify_local_backings_for_candidate(
                                    &okpyt_targets,
                                    &candidate,
                                    &cancel_worker,
                                );
                                if cancel_worker.load(Ordering::Acquire) {
                                    HandoffPrepResult::Cancelled { candidate }
                                } else {
                                    HandoffPrepResult::Verified {
                                        candidate,
                                        preprobe: None,
                                        prepared_backings,
                                    }
                                }
                            }
                        }
                        ReplayIntegrityVerdict::Cancelled => {
                            HandoffPrepResult::Cancelled { candidate }
                        }
                        ReplayIntegrityVerdict::CorruptOrInvalid(reason) => {
                            HandoffPrepResult::Corrupt { candidate, reason }
                        }
                        ReplayIntegrityVerdict::TransientIo(reason) => {
                            HandoffPrepResult::Transient { candidate, reason }
                        }
                    };
                    let _ = tx.send(result);
                    signal.notify();
                })
                .ok();
            if handle.is_none() {
                self.local_handoff_attempted = true;
                return;
            }
            self.pending_handoff_prep = Some(PendingHandoffPrep {
                url: ready.url,
                format_selector: ready.format_selector,
                source_generation: ready.source_generation,
                cancelled,
                result_rx: rx,
                handle,
            });
            return;
        }

        let Some(mut prepared) = self.prepared_handoff.take() else {
            return;
        };
        if prepared.source_generation != self.source_generation
            || okp_core::replay_cache::replay_source_key(&prepared.url)
                != okp_core::replay_cache::replay_source_key(url)
        {
            return;
        }
        let cand_selector =
            handoff_format_selector(&prepared.url, prepared.format_selector.as_deref());
        let cand_vid = prepared
            .candidate
            .metadata
            .as_ref()
            .and_then(|m| m.video_id.clone());
        let container_verified = prepared
            .candidate
            .metadata
            .as_ref()
            .is_some_and(|m| m.container_verified);

        if active_facts.resolving
            || active_facts.guest_start_held
            || (!active_facts.paused
                && (active_facts.waiting_for_playback || !active_facts.playing))
            || active_facts.buffering
            || active_facts.seeking
        {
            if let Err(reason) = Self::precheck_handoff_policy_and_identity(
                &active_facts,
                &okp_core::replay_cache::replay_source_key(&prepared.url),
                cand_vid.as_deref(),
                cand_selector.as_deref(),
                container_verified,
            ) {
                okp_core::open_trace::mark(&format!("local handoff rejected reason={reason:?}"));
                drop(prepared);
                self.local_handoff_attempted = true;
                return;
            }
            self.prepared_handoff = Some(prepared);
            return;
        }

        let candidate_facts = okp_core::replay_handoff::LocalCandidateFacts {
            source_key: okp_core::replay_cache::replay_source_key(&prepared.url),
            candidate_youtube_video_id: cand_vid,
            format_selector: cand_selector,
            container_verified,
            metadata: prepared.candidate.metadata.clone(),
            probed_by_player: prepared.preprobe.is_some(),
            probed_duration_secs: prepared.preprobe.as_ref().and_then(|p| p.duration_secs),
            probed_video_height: prepared.preprobe.as_ref().and_then(|p| p.video_height),
            probed_video_codec: prepared
                .preprobe
                .as_ref()
                .and_then(|p| p.video_codec.clone()),
            probed_container_fps: prepared.preprobe.as_ref().and_then(|p| p.container_fps),
            probed_has_video: prepared.preprobe.as_ref().map(|p| p.has_video),
            probed_has_audio: prepared.preprobe.as_ref().map(|p| p.has_audio),
            audio_tracks: prepared
                .preprobe
                .as_ref()
                .map(|p| p.audio_tracks.clone())
                .unwrap_or_default(),
            subtitle_tracks: prepared
                .preprobe
                .as_ref()
                .map(|p| p.subtitle_tracks.clone())
                .unwrap_or_default(),
        };
        match okp_core::replay_handoff::evaluate_local_handoff(&active_facts, &candidate_facts) {
            okp_core::replay_handoff::HandoffDecision::Ready => {}
            okp_core::replay_handoff::HandoffDecision::Defer(reason) => {
                okp_core::open_trace::mark(&format!("local handoff deferred reason={reason:?}"));
                self.prepared_handoff = Some(prepared);
                return;
            }
            okp_core::replay_handoff::HandoffDecision::Reject(reason) => {
                use okp_core::replay_handoff::HandoffRejectionReason;
                okp_core::open_trace::mark(&format!("local handoff rejected reason={reason:?}"));
                match reason {
                    HandoffRejectionReason::CacheDisabled
                    | HandoffRejectionReason::PrivateSession
                    | HandoffRejectionReason::GuestQueue
                    | HandoffRejectionReason::IsolatedSession
                    | HandoffRejectionReason::LiveStream
                    | HandoffRejectionReason::KaraokeActive => {
                        drop(prepared);
                    }
                    HandoffRejectionReason::TrackMismatch => {
                        self.replay_cache.quarantine_rejected_candidate(
                            prepared.candidate,
                            false,
                            "local handoff candidate tracks incompatible",
                        );
                        self.queue.push_once(Event::ReplayCacheChanged {});
                    }
                    _ => {
                        self.replay_cache.quarantine_rejected_candidate(
                            prepared.candidate,
                            true,
                            &format!("local handoff rejected ({reason:?})"),
                        );
                        self.queue.push_once(Event::ReplayCacheChanged {});
                    }
                }
                self.local_handoff_attempted = true;
                return;
            }
        }

        if !candidate_revisions_valid(&prepared.candidate) {
            okp_core::open_trace::mark("local handoff rejected reason=file_revision_changed");
            self.replay_cache.quarantine_rejected_candidate(
                prepared.candidate,
                true,
                "cached replay file revision changed before staging",
            );
            self.queue.push_once(Event::ReplayCacheChanged {});
            self.local_handoff_attempted = true;
            return;
        }

        if let Some(backings) = prepared.prepared_backings.take() {
            self.attempt_in_place_local_commit(engine, observation, prepared, backings, 0);
            return;
        }

        let snapshot_duration = self.machine.machine().snapshot().duration;
        let preserved = self.snapshot_current_playback_state(engine, observation, url);
        let chapters_ffmetadata = local_handoff::chapters_to_ffmetadata(
            &preserved.chapters,
            active_facts.duration.or(snapshot_duration),
        );
        let req = LocalHandoffLoad {
            local_path: prepared.candidate.path.clone(),
            start_seconds: preserved.position,
            paused: preserved.paused,
            speed: preserved.speed,
            title: preserved.title.clone(),
            chapters_ffmetadata,
            audio_off: matches!(
                preserved.audio_intent,
                Some(okp_core::replay_handoff::SelectedTrackIntent::Off)
            ),
            subtitle_off: matches!(
                preserved.subtitle_intent,
                okp_core::replay_handoff::SelectedTrackIntent::Off
            ),
        };
        let expected_duration_secs = prepared
            .preprobe
            .as_ref()
            .and_then(|p| p.duration_secs)
            .or_else(|| {
                prepared
                    .candidate
                    .metadata
                    .as_ref()
                    .and_then(|m| m.verified_duration_ms.or(m.duration_ms))
                    .map(|ms| ms as f64 / 1000.0)
            })
            .or(active_facts.duration);
        let expected_video_codec = prepared
            .preprobe
            .as_ref()
            .and_then(|p| p.video_codec.clone())
            .or(active_facts.active_video_codec);
        let expected_container_fps = prepared
            .preprobe
            .as_ref()
            .and_then(|p| p.container_fps)
            .or(active_facts.active_container_fps);

        okp_core::open_trace::mark(&format!(
            "local handoff staging begin pos={:.3} speed={:.2}",
            req.start_seconds, req.speed
        ));
        match engine.stage_local_handoff(&req) {
            Ok(()) => {
                let expected_revision = prepared.candidate.file_revision;
                let candidate_version = prepared.candidate.version();
                let local_path = prepared.candidate.path.clone();
                let effective_selector = prepared
                    .format_selector
                    .or_else(|| prepared.candidate.format_selector.clone());
                self.pending_local_handoff = Some(PendingLocalHandoff {
                    url: url.to_owned(),
                    format_selector: effective_selector,
                    source_generation: self.source_generation,
                    candidate: prepared.candidate,
                    local_path,
                    expected_revision,
                    candidate_version,
                    expected_duration_secs,
                    expected_video_codec,
                    expected_container_fps,
                    req,
                    started_at: Instant::now(),
                    preserved,
                    staging_structural_verified: false,
                    phase: PendingLocalHandoffPhase::Staging,
                });
            }
            Err(error) => {
                okp_core::open_trace::mark(&format!("local handoff staging rejected ({error})"));
                self.replay_cache
                    .quarantine_rejected_candidate(prepared.candidate, true, &error);
                self.queue.push_once(Event::ReplayCacheChanged {});
                self.local_handoff_attempted = true;
            }
        }
    }

    fn attempt_in_place_local_commit(
        &mut self,
        engine: &dyn Engine,
        observation: &Observation,
        mut prepared: PreparedHandoff,
        backings: Vec<okp_core::youtube_stream::VerifiedLocalStreamBacking>,
        attempt: u8,
    ) {
        if prepared.source_generation != self.source_generation
            || self.is_replay_policy_isolated(Some(&prepared.url))
            || self.end_failed
            || self.karaoke.view().mode == crate::karaoke::KaraokeMode::Instrumental
        {
            drop(prepared.candidate);
            self.local_handoff_attempted = true;
            return;
        }
        if !candidate_revisions_valid(&prepared.candidate) {
            okp_core::open_trace::mark("local handoff rejected reason=file_revision_changed");
            self.replay_cache.quarantine_rejected_candidate(
                prepared.candidate,
                true,
                "cached replay file revision changed before in-place commit",
            );
            self.queue.push_once(Event::ReplayCacheChanged {});
            self.local_handoff_attempted = true;
            return;
        }
        if let Some(dur) = observation
            .playback
            .duration
            .filter(|d| d.is_finite() && *d > 0.0)
            && let Some(pos) = engine
                .live_handoff_position()
                .or(observation.playback.time_pos)
            && (dur - pos) < 1.0
        {
            drop(prepared.candidate);
            self.local_handoff_attempted = true;
            return;
        }

        let is_split = backings.len() == 2;
        match engine.commit_in_place_local_backings(backings, &prepared.candidate.path) {
            okp_core::youtube_stream::CommitBackingsOutcome::Committed => {
                self.finish_in_place_local_commit(engine, observation, prepared, is_split);
            }
            okp_core::youtube_stream::CommitBackingsOutcome::NeedsReverify(backings) => {
                if attempt >= 8 {
                    okp_core::open_trace::mark(
                        "local handoff rejected reason=in_place_reverify_exhausted",
                    );
                    drop(prepared.candidate);
                    self.local_handoff_attempted = true;
                    return;
                }
                let cancelled = Arc::new(AtomicBool::new(false));
                let cancel_worker = Arc::clone(&cancelled);
                let signal = Arc::clone(&self.notify_signal);
                let (tx, rx) = std::sync::mpsc::channel();
                let handle = std::thread::Builder::new()
                    .name("okp-handoff-reverify".to_owned())
                    .spawn(move || {
                        let verified = okp_core::youtube_stream::reverify_local_backings(
                            backings,
                            &cancel_worker,
                        );
                        let _ = tx.send(verified);
                        signal.notify();
                    })
                    .ok();
                if handle.is_none() {
                    drop(prepared.candidate);
                    self.local_handoff_attempted = true;
                    return;
                }
                prepared.prepared_backings = None;
                self.pending_handoff_reverify = Some(PendingHandoffReverify {
                    prepared,
                    attempts: attempt + 1,
                    cancelled,
                    result_rx: rx,
                    handle,
                });
            }
            okp_core::youtube_stream::CommitBackingsOutcome::Ineligible => {
                okp_core::open_trace::mark("local handoff rejected reason=in_place_ineligible");
                drop(prepared.candidate);
                self.local_handoff_attempted = true;
            }
        }
    }

    fn finish_in_place_local_commit(
        &mut self,
        engine: &dyn Engine,
        observation: &Observation,
        prepared: PreparedHandoff,
        is_split: bool,
    ) {
        let preserved = self.snapshot_current_playback_state(engine, observation, &prepared.url);
        let candidate_version = prepared.candidate.version();
        let effective_selector = prepared
            .format_selector
            .clone()
            .or_else(|| prepared.candidate.format_selector.clone());
        if let Some(verified) = self.replay_cache.confirm_pinned(prepared.candidate) {
            self.url_resolver.cancel();
            self.replay_cache
                .note_acquired(&prepared.url, effective_selector.clone());
            self.replay_engine_path = Some(verified.acquired.path);
            self.replay_cache_pin = Some(verified.acquired.pin);
            self.replay_active_candidate = Some(ActiveCachedReplay {
                format_selector: effective_selector,
                version: candidate_version,
            });
            self.pending_ab_loop_restore = preserved
                .ab_loop
                .is_active()
                .then(|| (preserved.ab_loop, Instant::now() + Duration::from_secs(5)));
            self.cached_playback_state = Some(preserved);
            self.resolved_engine_url = None;
            self.youtube_handoff = None;
            self.guest_start = None;
            self.pending_stream_retry = None;
            self.pending_guest_resume = None;
            self.local_handoff_attempted = true;
            okp_core::open_trace::mark(if is_split {
                "local handoff complete in_place_split"
            } else {
                "local handoff complete in_place"
            });
            self.queue.push_once(Event::ReplayCacheChanged {});
            self.queue.push_once(Event::ChapterFramesChanged {});
        } else {
            self.local_handoff_attempted = true;
        }
    }

    fn poll_local_handoff_staging(&mut self, engine: &dyn Engine, observation: &Observation) {
        let (
            handoff_gen,
            handoff_started_at,
            handoff_url,
            active_has_audio,
            active_has_video,
            handoff_paused,
            structural_verified,
        ) = match self.pending_local_handoff.as_ref() {
            Some(h) if matches!(h.phase, PendingLocalHandoffPhase::Staging) => (
                h.source_generation,
                h.started_at,
                h.url.clone(),
                h.preserved.active_has_audio,
                h.preserved.active_has_video,
                h.preserved.paused,
                h.staging_structural_verified,
            ),
            _ => return,
        };
        if handoff_gen != self.source_generation
            || self.is_replay_policy_isolated(Some(&handoff_url))
            || self.end_failed
            || self.karaoke.view().mode == crate::karaoke::KaraokeMode::Instrumental
        {
            self.abort_staging_cleanly(engine);
            return;
        }
        if handoff_started_at.elapsed() >= Duration::from_secs(5) {
            okp_core::open_trace::mark("local handoff staging timeout");
            engine.abort_staged_handoff();
            let handoff = self.pending_local_handoff.take().expect("checked above");
            self.replay_cache.quarantine_rejected_candidate(
                handoff.candidate,
                true,
                "staged local target timed out before ready",
            );
            self.queue.push_once(Event::ReplayCacheChanged {});
            self.local_handoff_attempted = true;
            return;
        }
        let Some(snap) = engine.poll_staged_handoff() else {
            self.abort_staging_cleanly(engine);
            return;
        };
        if let Some(Err(reason)) = snap.ended {
            okp_core::open_trace::mark(&format!("local handoff staging target failed ({reason})"));
            engine.abort_staged_handoff();
            let handoff = self.pending_local_handoff.take().expect("checked above");
            self.replay_cache
                .quarantine_rejected_candidate(handoff.candidate, true, &reason);
            self.queue.push_once(Event::ReplayCacheChanged {});
            self.local_handoff_attempted = true;
            return;
        }
        if !structural_verified {
            let has_audio_track = snap
                .tracks
                .iter()
                .any(|t| t.kind == okp_mpv::TrackKind::Audio);
            let ready = snap.entry_loaded
                && snap.duration.is_some()
                && (!active_has_audio || has_audio_track)
                && (snap.playback_restarted
                    || (handoff_started_at.elapsed() >= Duration::from_millis(250)
                        && (!active_has_video || (handoff_paused && snap.video_height.is_some()))));
            if !ready {
                return;
            }

            let mut handoff = self.pending_local_handoff.take().expect("checked above");
            let validation_err = if let (Some(expected_dur), Some(actual_dur)) = (
                handoff
                    .expected_duration_secs
                    .filter(|d| d.is_finite() && *d > 0.0),
                snap.duration.filter(|d| d.is_finite() && *d > 0.0),
            ) && !durations_compatible(expected_dur, actual_dur)
            {
                Some((
                    true,
                    format!("staged duration mismatch ({actual_dur:.2}s vs {expected_dur:.2}s)"),
                ))
            } else if handoff.preserved.active_has_audio && !has_audio_track {
                Some((
                    true,
                    "staged target missing expected audio track".to_owned(),
                ))
            } else if handoff.preserved.active_has_video {
                if let (Some(expected_h), Some(actual_h)) = (
                    handoff.preserved.video_height,
                    snap.video_height.and_then(|h| u64::try_from(h).ok()),
                ) && actual_h > 0
                    && actual_h < expected_h
                {
                    Some((
                        true,
                        format!("staged video quality downgraded ({actual_h}p < {expected_h}p)"),
                    ))
                } else if let (Some(expected_codec), Some(actual_codec)) = (
                    handoff.expected_video_codec.as_deref(),
                    snap.video_codec.as_deref(),
                ) && actual_codec != expected_codec
                {
                    Some((
                        true,
                        format!("staged video codec mismatch ({actual_codec} != {expected_codec})"),
                    ))
                } else if let (Some(expected_fps), Some(actual_fps)) = (
                    handoff
                        .expected_container_fps
                        .filter(|fps| fps.is_finite() && *fps > 0.0),
                    snap.container_fps
                        .filter(|fps| fps.is_finite() && *fps > 0.0),
                ) && (expected_fps - actual_fps).abs() > 1.0_f64.max(expected_fps * 0.05)
                {
                    Some((
                        true,
                        format!(
                            "staged container fps mismatch ({actual_fps:.2} != {expected_fps:.2})"
                        ),
                    ))
                } else {
                    None
                }
            } else {
                None
            };

            if let Some((permanently_unusable, reason)) = validation_err {
                okp_core::open_trace::mark(&format!("local handoff staging invalid ({reason})"));
                engine.abort_staged_handoff();
                self.replay_cache.quarantine_rejected_candidate(
                    handoff.candidate,
                    permanently_unusable,
                    &reason,
                );
                self.queue.push_once(Event::ReplayCacheChanged {});
                self.local_handoff_attempted = true;
                return;
            }
            handoff.staging_structural_verified = true;
            self.pending_local_handoff = Some(handoff);
        }

        let mut handoff = self.pending_local_handoff.take().expect("checked above");
        match engine.poll_staged_selection(&handoff.preserved) {
            StagedSelectionPoll::Pending => {
                self.pending_local_handoff = Some(handoff);
                return;
            }
            StagedSelectionPoll::Failed(reason) => {
                let permanently_unusable =
                    !reason.contains("track") && !reason.contains("selection");
                okp_core::open_trace::mark(&format!(
                    "local handoff staging selection rejected ({reason})"
                ));
                engine.abort_staged_handoff();
                self.replay_cache.quarantine_rejected_candidate(
                    handoff.candidate,
                    permanently_unusable,
                    &reason,
                );
                self.queue.push_once(Event::ReplayCacheChanged {});
                self.local_handoff_attempted = true;
                return;
            }
            StagedSelectionPoll::Ready => {}
        }

        if self.is_replay_policy_isolated(Some(&handoff.url))
            || self.karaoke.view().mode == crate::karaoke::KaraokeMode::Instrumental
        {
            engine.abort_staged_handoff();
            drop(handoff.candidate);
            self.local_handoff_attempted = true;
            return;
        }
        if !candidate_revisions_valid(&handoff.candidate) {
            engine.abort_staged_handoff();
            self.replay_cache.quarantine_rejected_candidate(
                handoff.candidate,
                true,
                "cached file revision changed after staging",
            );
            self.queue.push_once(Event::ReplayCacheChanged {});
            self.local_handoff_attempted = true;
            return;
        }

        let live_preserved =
            self.snapshot_current_playback_state(engine, observation, &handoff.url);
        let live_pos = live_preserved.position;
        if let Some(dur) = snap.duration.filter(|d| d.is_finite() && *d > 0.0)
            && (dur - live_pos) < 1.0
        {
            engine.abort_staged_handoff();
            drop(handoff.candidate);
            self.local_handoff_attempted = true;
            return;
        }
        handoff.preserved.position = live_pos;
        handoff.preserved.paused = live_preserved.paused;
        handoff.preserved.speed = live_preserved.speed;
        handoff.req.start_seconds = live_pos;
        handoff.req.paused = live_preserved.paused;
        handoff.req.speed = live_preserved.speed;

        okp_core::open_trace::mark(&format!(
            "local handoff cutover pos={:.3} speed={:.2}",
            handoff.req.start_seconds, handoff.req.speed
        ));
        let previous_load = self.load;
        match engine.commit_staged_cutover(&handoff.req) {
            Ok(target_entry) => {
                self.load = target_entry;
                self.local_handoff_attempted = true;
                handoff.started_at = Instant::now();
                handoff.phase = PendingLocalHandoffPhase::Switching {
                    previous_load,
                    target_entry,
                    pending_seeks: Vec::new(),
                    pending_actions: Vec::new(),
                };
                self.pending_local_handoff = Some(handoff);
            }
            Err(error) => {
                okp_core::open_trace::mark(&format!("local handoff cutover rejected ({error})"));
                self.replay_cache
                    .quarantine_rejected_candidate(handoff.candidate, true, &error);
                self.queue.push_once(Event::ReplayCacheChanged {});
                self.local_handoff_attempted = true;
            }
        }
    }

    fn emit_switch_action_err(
        queue: &mut Coalescer,
        machine: &mut SessionMachine,
        req_id: u64,
        msg: String,
    ) {
        if req_id > 0 {
            queue.push(Event::Error {
                kind: ErrorKind::CommandFailed,
                message: msg.clone(),
                request_id: Some(req_id),
            });
            machine.apply_event(PlayerEvent::Reply(CommandReply {
                request_id: req_id,
                result: CommandResult::Failed(msg),
            }));
        }
    }

    /// After a rollback the stream still waits for its files. What is sent here is newer than what comes back
    /// with them.
    fn replay_switch_actions_and_seeks(
        &mut self,
        engine: &dyn Engine,
        base_position: f64,
        pending_actions: Vec<PendingSwitchAction>,
        pending_seeks: Vec<PendingSwitchSeek>,
    ) {
        for action in pending_actions {
            match action {
                PendingSwitchAction::SetPaused { paused, request_id } => {
                    if let Err(err) = engine.forward(&Command::SetPaused { paused }, request_id) {
                        Self::emit_switch_action_err(
                            &mut self.queue,
                            &mut self.machine,
                            request_id,
                            err,
                        );
                    }
                }
                PendingSwitchAction::SetSpeed { speed, request_id } => {
                    let clamped = speed.clamp(0.25, 4.0);
                    self.pending_speed = Some(clamped);
                    if let Err(err) =
                        engine.forward(&Command::SetSpeed { speed: clamped }, request_id)
                    {
                        Self::emit_switch_action_err(
                            &mut self.queue,
                            &mut self.machine,
                            request_id,
                            err,
                        );
                    }
                }
                PendingSwitchAction::SelectTrack {
                    kind,
                    id,
                    request_id,
                } => {
                    if kind == TrackKind::Audio {
                        self.explicit_audio_off = id.is_none();
                    }
                    let cmd = Command::SelectTrack { kind, id };
                    self.before_subtitle(engine, &cmd);
                    // The second subtitle becomes the first one.
                    let second = self.tracks.wanted_secondary();
                    let second = second.filter(|_| kind == TrackKind::Subtitle && second == id);
                    let cleared = match second {
                        Some(_) => engine.select_secondary_subtitle(None),
                        None => Ok(()),
                    };
                    let sent = cleared.and_then(|()| {
                        let sent = engine.forward(&cmd, request_id);
                        if sent.is_err() && second.is_some() {
                            let _ = engine.select_secondary_subtitle(second);
                        }
                        sent
                    });
                    match sent {
                        Ok(_) => {
                            self.tracks.forwarded(&cmd);
                            if second.is_some() {
                                self.tracks.set_asked_secondary(None);
                                self.history.record_secondary_subtitle(None, Instant::now());
                            }
                            if kind == TrackKind::Subtitle {
                                self.cue_sync = None;
                                self.handoff_remembers_subtitle(SubtitlePlace::First, id);
                                self.queue.push_once(Event::SubtitlesChanged {});
                            }
                        }
                        Err(err) => Self::emit_switch_action_err(
                            &mut self.queue,
                            &mut self.machine,
                            request_id,
                            err,
                        ),
                    }
                }
                PendingSwitchAction::SelectSecondarySubtitle { id, request_id } => {
                    self.before_second_subtitle(engine, id);
                    match engine.select_secondary_subtitle(id) {
                        Ok(()) => {
                            self.tracks.set_asked_secondary(id);
                            self.history.record_secondary_subtitle(id, Instant::now());
                            self.handoff_remembers_subtitle(SubtitlePlace::Second, id);
                            self.queue.push_once(Event::SubtitlesChanged {});
                        }
                        Err(err) => Self::emit_switch_action_err(
                            &mut self.queue,
                            &mut self.machine,
                            request_id,
                            err,
                        ),
                    }
                }
                PendingSwitchAction::AddSubtitle { path, request_id } => {
                    let cmd = Command::AddSubtitle { path: path.clone() };
                    self.before_subtitle(engine, &cmd);
                    if let Err(err) = engine.forward(&cmd, request_id) {
                        Self::emit_switch_action_err(
                            &mut self.queue,
                            &mut self.machine,
                            request_id,
                            err,
                        );
                    } else {
                        self.cue_sync = None;
                        self.tracks.forwarded(&cmd);
                        self.handoff_remembers_file(&path, request_id);
                        self.queue.push_once(Event::SubtitlesChanged {});
                    }
                }
                PendingSwitchAction::SetSubtitleDelay {
                    seconds,
                    request_id,
                } => {
                    let cmd = Command::SetSubtitleDelay { seconds };
                    if let Err(err) = engine.forward(&cmd, request_id) {
                        Self::emit_switch_action_err(
                            &mut self.queue,
                            &mut self.machine,
                            request_id,
                            err,
                        );
                    } else {
                        self.tracks.forwarded(&cmd);
                        self.handoff_remembers_delay(seconds);
                        self.queue.push_once(Event::SubtitlesChanged {});
                    }
                }
                PendingSwitchAction::SetSubtitleScale { scale, request_id } => {
                    let cmd = Command::SetSubtitleScale { scale };
                    if let Err(err) = engine.forward(&cmd, request_id) {
                        Self::emit_switch_action_err(
                            &mut self.queue,
                            &mut self.machine,
                            request_id,
                            err,
                        );
                    } else {
                        self.tracks.forwarded(&cmd);
                        self.queue.push_once(Event::SubtitlesChanged {});
                    }
                }
                PendingSwitchAction::SetAudioDelay {
                    seconds,
                    request_id,
                } => {
                    let cmd = Command::AudioSettings {
                        action: AudioSettingsAction::SetDelay { seconds },
                    };
                    if let Err(err) = engine.forward(&cmd, request_id) {
                        Self::emit_switch_action_err(
                            &mut self.queue,
                            &mut self.machine,
                            request_id,
                            err,
                        );
                    }
                }
                PendingSwitchAction::ToggleAbLoop { request_id } => {
                    if let Err(err) = engine.set_ab_loop_points(self.ab_loop.a, self.ab_loop.b) {
                        Self::emit_switch_action_err(
                            &mut self.queue,
                            &mut self.machine,
                            request_id,
                            err,
                        );
                    }
                }
                PendingSwitchAction::ClearAbLoop { request_id } => {
                    if let Err(err) = engine.clear_ab_loop() {
                        Self::emit_switch_action_err(
                            &mut self.queue,
                            &mut self.machine,
                            request_id,
                            err,
                        );
                    }
                    self.ab_loop = AbLoopPoints::default();
                }
            }
        }

        let mut pos = base_position;
        for seek in pending_seeks {
            pos = match seek.mode {
                SeekMode::Absolute => seek.target.unwrap_or(0.0).max(0.0),
                SeekMode::Relative => (pos + seek.delta).max(0.0),
            };
            let cmd = Command::Seek {
                seconds: pos,
                mode: SeekMode::Absolute,
                precision: seek.precision,
            };
            if let Err(err) = engine.forward(&cmd, seek.request_id) {
                Self::emit_switch_action_err(
                    &mut self.queue,
                    &mut self.machine,
                    seek.request_id,
                    err,
                );
            }
        }
    }

    fn finish_local_handoff_commit(
        &mut self,
        engine: &dyn Engine,
        observation: &Observation,
        commit: PendingCommitHandoff,
    ) {
        if commit.source_generation != self.source_generation {
            drop(commit.candidate);
            engine.abandon_retiring_handoff();
            return;
        }
        if self.is_replay_policy_isolated(Some(&commit.url))
            || self.karaoke.view().mode == crate::karaoke::KaraokeMode::Instrumental
        {
            self.recover_local_to_online_stream(
                engine,
                commit.url,
                commit.format_selector,
                Some(commit.candidate_version),
                Some(commit.candidate),
                false,
                false,
                "policy changed prior to final handoff commit",
                Some(commit.preserved),
                commit.pending_seeks,
                commit.pending_actions,
            );
            return;
        }
        if !verify_file_revision(&commit.local_path, &commit.expected_revision).unwrap_or(false) {
            self.recover_local_to_online_stream(
                engine,
                commit.url,
                commit.format_selector,
                Some(commit.candidate_version),
                Some(commit.candidate),
                true,
                true,
                "cached file revision changed before commit",
                Some(commit.preserved),
                commit.pending_seeks,
                commit.pending_actions,
            );
            return;
        }

        self.replay_switch_actions_and_seeks(
            engine,
            commit.preserved.position,
            commit.pending_actions,
            commit.pending_seeks,
        );

        let effective_selector = commit
            .format_selector
            .clone()
            .or_else(|| commit.candidate.format_selector.clone());
        let Some(verified) = self.replay_cache.confirm_pinned(commit.candidate) else {
            self.recover_local_to_online_stream(
                engine,
                commit.url,
                effective_selector,
                Some(commit.candidate_version),
                None,
                true,
                true,
                "failed to confirm verified replay pin at commit",
                Some(commit.preserved),
                Vec::new(),
                Vec::new(),
            );
            return;
        };

        engine.commit_local_handoff();
        self.url_resolver.cancel();
        self.replay_cache
            .note_acquired(&commit.url, effective_selector.clone());
        self.replay_engine_path = Some(verified.acquired.path);
        self.replay_cache_pin = Some(verified.acquired.pin);
        self.replay_active_candidate = Some(ActiveCachedReplay {
            format_selector: effective_selector,
            version: commit.candidate_version,
        });
        self.ab_loop = commit.preserved.ab_loop;
        self.pending_ab_loop_restore = commit.preserved.ab_loop.is_active().then(|| {
            (
                commit.preserved.ab_loop,
                Instant::now() + Duration::from_secs(5),
            )
        });
        self.cached_playback_state = Some(commit.preserved.clone());
        self.resolved_engine_url = None;
        self.youtube_handoff = None;
        self.guest_start = None;
        self.pending_stream_retry = None;
        self.pending_guest_resume = None;
        self.observed_paused = None;
        let final_pos = observation
            .playback
            .time_pos
            .unwrap_or(commit.preserved.position);
        okp_core::open_trace::mark(&format!(
            "local handoff complete pos={final_pos:.3} speed={:.2}",
            commit.preserved.speed
        ));
        self.queue.push_once(Event::ReplayCacheChanged {});
        self.queue.push_once(Event::ChapterFramesChanged {});
        self.queue.push_once(Event::SubtitlesChanged {});
        self.queue.push_once(Event::SeekDetailsChanged {});
        self.queue.push_once(Event::AudioSettingsChanged {});
    }

    #[allow(clippy::too_many_arguments)]
    fn recover_local_to_online_stream(
        &mut self,
        engine: &dyn Engine,
        url: String,
        format_selector: Option<String>,
        expected_version: Option<QuarantineVersion>,
        candidate: Option<PinnedReplayCandidate>,
        quarantine: bool,
        permanently_unusable: bool,
        reason: &str,
        preserved: Option<PreservedPlaybackState>,
        mut pending_seeks: Vec<PendingSwitchSeek>,
        pending_actions: Vec<PendingSwitchAction>,
    ) {
        engine.abort_staged_handoff();
        engine.abandon_retiring_handoff();
        let had_active_cached = self.replay_engine_path.is_some();
        self.replay_cache_pin = None;
        self.replay_engine_path = None;
        self.pending_handoff_subtitles = None;
        self.pending_commit_handoff = None;
        let active_meta = self.replay_active_candidate.take();
        let effective_selector = format_selector
            .or_else(|| active_meta.as_ref().and_then(|m| m.format_selector.clone()))
            .or_else(|| self.url_resolver.replay_format_for(&url));
        let expected_ver = expected_version.or_else(|| active_meta.as_ref().map(|m| m.version));

        if quarantine {
            if let Some(cand) = candidate {
                self.replay_cache
                    .quarantine_rejected_candidate(cand, permanently_unusable, reason);
            } else if let Some(pin_now) = self
                .replay_cache
                .pin_replay_for_open(&url, effective_selector.as_deref())
            {
                if expected_ver.is_none_or(|ver| pin_now.version() == ver) {
                    self.replay_cache.quarantine_rejected_candidate(
                        pin_now,
                        permanently_unusable,
                        reason,
                    );
                } else {
                    drop(pin_now);
                    self.replay_cache
                        .mark_rejected(&url, effective_selector.as_deref());
                }
            } else {
                self.replay_cache
                    .mark_rejected(&url, effective_selector.as_deref());
            }
            if had_active_cached {
                self.queue.push(Event::Notice {
                    text: "Cached replay unavailable — streaming instead".to_owned(),
                });
            }
            self.queue.push_once(Event::ChapterFramesChanged {});
            self.resync_preview_source();
            self.queue.push_once(Event::ReplayCacheChanged {});
        } else if let Some(cand) = candidate {
            drop(cand);
            self.resync_preview_source();
        }

        let mut preserved = preserved;
        if let Some(ref mut pres) = preserved {
            let mut pos = pres.position;
            for seek in &mut pending_seeks {
                pos = match seek.mode {
                    SeekMode::Absolute => seek.target.unwrap_or(0.0).max(0.0),
                    SeekMode::Relative => (pos + seek.delta).max(0.0),
                };
                seek.mode = SeekMode::Absolute;
                seek.target = Some(pos);
                seek.delta = 0.0;
            }
            pres.position = pos;
            for action in &pending_actions {
                match action {
                    PendingSwitchAction::SetPaused { paused, .. } => pres.paused = *paused,
                    PendingSwitchAction::SetSpeed { speed, .. } => {
                        pres.speed = speed.clamp(0.25, 4.0)
                    }
                    PendingSwitchAction::SelectTrack {
                        kind: TrackKind::Audio,
                        id: None,
                        ..
                    } => {
                        pres.audio_intent = Some(SelectedTrackIntent::Off);
                    }
                    PendingSwitchAction::SetSubtitleDelay { seconds, .. } => {
                        pres.subtitle_delay = *seconds
                    }
                    PendingSwitchAction::SetSubtitleScale { scale, .. } => {
                        pres.subtitle_scale = Some(*scale)
                    }
                    PendingSwitchAction::SetAudioDelay { seconds, .. } => {
                        pres.audio_delay = *seconds
                    }
                    PendingSwitchAction::ToggleAbLoop { .. } => pres.ab_loop = self.ab_loop,
                    PendingSwitchAction::ClearAbLoop { .. } => {
                        pres.ab_loop = AbLoopPoints::default()
                    }
                    _ => {}
                }
            }
        }
        let resume_at = preserved.as_ref().map(|p| p.position);
        let restored_audio_off = preserved
            .as_ref()
            .is_some_and(|p| matches!(p.audio_intent, Some(SelectedTrackIntent::Off)));

        let snapshot = self.machine.machine().snapshot();
        if !matches!(snapshot.source.as_ref(), Some(PlaylistItem::Url(current)) if *current == url)
        {
            for seek in pending_seeks {
                self.queue.push(Event::Error {
                    kind: ErrorKind::CommandFailed,
                    message: "Source closed before seek ran".to_owned(),
                    request_id: Some(seek.request_id),
                });
                self.machine.apply_event(PlayerEvent::Reply(CommandReply {
                    request_id: seek.request_id,
                    result: CommandResult::Failed("Source closed before seek ran".to_owned()),
                }));
            }
            return;
        }

        let prev_recovery_used = self.stream_recovery_used;
        let open_cmd = Command::Open {
            source: MediaSource {
                kind: SourceKind::Url,
                location: url,
                path_bytes: None,
            },
            resume_from: resume_at,
            audio_track: None,
            subtitle_track: None,
        };
        okp_core::open_trace::mark("recover local to online stream");
        let dispatch_res = self.forward_load_with_options(
            engine,
            &open_cmd,
            HistoryOpenIntent::Automatic,
            None,
            ForwardLoadOptions {
                paused: false,
                bypass_replay_cache: true,
                disarm_replay_cache: true,
                replaces_copy: true,
                ..ForwardLoadOptions::default()
            },
            None,
        );
        self.stream_recovery_used = prev_recovery_used;
        self.local_handoff_attempted = true;
        self.explicit_audio_off = restored_audio_off;

        if matches!(
            dispatch_res,
            DispatchResult::Failed { .. } | DispatchResult::Rejected { .. }
        ) {
            for seek in pending_seeks.drain(..) {
                let message = "Stream recovery open failed before seek ran".to_owned();
                self.queue.push(Event::Error {
                    kind: ErrorKind::CommandFailed,
                    message: message.clone(),
                    request_id: Some(seek.request_id),
                });
                self.machine.apply_event(PlayerEvent::Reply(CommandReply {
                    request_id: seek.request_id,
                    result: CommandResult::Failed(message),
                }));
            }
            return;
        }

        if let Some(pres) = preserved {
            self.ab_loop = pres.ab_loop;
            self.observed_ab_loop = AbLoopPoints::default();
            self.pending_speed = Some(pres.speed.clamp(0.25, 4.0));
            self.video_transform = pres.video_transform;
            self.suppress_history_geometry_once = true;
            self.pending_rollback_restore = Some(pres);
            self.pending_rollback_seeks = pending_seeks;
            self.pending_rollback_actions = pending_actions;
        }
    }

    fn rollback_local_handoff(&mut self, engine: &dyn Engine, handoff: PendingLocalHandoff) {
        let (pending_seeks, pending_actions) = match handoff.phase {
            PendingLocalHandoffPhase::Switching {
                pending_seeks,
                pending_actions,
                ..
            } => (pending_seeks, pending_actions),
            PendingLocalHandoffPhase::Staging => (Vec::new(), Vec::new()),
        };
        self.recover_local_to_online_stream(
            engine,
            handoff.url,
            handoff.format_selector,
            Some(handoff.candidate_version),
            Some(handoff.candidate),
            true,
            true,
            "local handoff cutover failed",
            Some(handoff.preserved),
            pending_seeks,
            pending_actions,
        );
    }

    fn fallback_cached_replay_to_stream(
        &mut self,
        engine: &dyn Engine,
        url: String,
        resume_from: Option<f64>,
    ) {
        let mut preserved = self.cached_playback_state.take();
        // A finished copy that was to continue a partial one and never loaded: the
        // viewer's place and choices still wait in the state kept for that open.
        if preserved.is_none() && self.partial_continuation.is_some() {
            preserved.clone_from(&self.pending_rollback_restore);
        }
        if let Some(ref mut pres) = preserved
            && let Some(pos) = resume_from
        {
            pres.position = pos;
        }
        if preserved.is_none()
            && (self.explicit_audio_off
                || self.ab_loop.is_active()
                || self.pending_speed.is_some()
                || self.video_transform != VideoTransform::default())
        {
            preserved = Some(PreservedPlaybackState {
                position: resume_from.unwrap_or(0.0),
                paused: self.machine.machine().status() == PlaybackStatus::Paused,
                speed: self
                    .pending_speed
                    .or(self.machine.machine().snapshot().speed)
                    .unwrap_or(1.0)
                    .clamp(0.25, 4.0),
                video_height: None,
                active_has_video: self.video_signal.has_video,
                active_has_audio: true,
                audio_intent: self.explicit_audio_off.then_some(SelectedTrackIntent::Off),
                subtitle_intent: SelectedTrackIntent::Off,
                secondary_subtitle_intent: SelectedTrackIntent::Off,
                external_subtitles: Vec::new(),
                subtitle_delay: self.tracks.delay(0.0),
                subtitle_scale: Some(self.tracks.scale()),
                audio_delay: self.audio.delay,
                ab_loop: self.ab_loop,
                chapters: Vec::new(),
                title: self.resolved_title.clone(),
                video_transform: self.video_transform,
            });
        }
        self.recover_local_to_online_stream(
            engine,
            url,
            None,
            None,
            None,
            true,
            true,
            "cached replay playback failed",
            preserved,
            Vec::new(),
            Vec::new(),
        );
    }

    fn reopen_with_fresh_stream_at(
        &mut self,
        engine: &dyn Engine,
        url: String,
        resume_from: Option<f64>,
        consume_stream_recovery: bool,
    ) {
        okp_core::open_trace::mark("reopen with a fresh stream");
        let snapshot = self.machine.machine().snapshot();
        if !matches!(snapshot.source.as_ref(), Some(PlaylistItem::Url(current)) if *current == url)
        {
            return;
        }
        let prev_recovery_used = self.stream_recovery_used;
        let preserved = self.preserve_for_same_page_reopen(engine, &url, resume_from);
        let command = Command::Open {
            source: MediaSource {
                kind: SourceKind::Url,
                location: url,
                path_bytes: None,
            },
            resume_from,
            audio_track: None,
            subtitle_track: None,
        };
        let result = self.forward_load_with_options(
            engine,
            &command,
            HistoryOpenIntent::Automatic,
            None,
            ForwardLoadOptions {
                paused: false,
                bypass_replay_cache: true,
                disarm_replay_cache: false,
                same_page: true,
                ..ForwardLoadOptions::default()
            },
            None,
        );
        self.stream_recovery_used = prev_recovery_used || consume_stream_recovery;
        // The reopen is not a user action. Restore what the user chose (A-B
        // loop, subtitles, speed, delays) once the fresh stream loads, the
        // same way a failed handoff's online fallback does.
        if matches!(result, DispatchResult::Accepted { .. }) {
            self.ab_loop = preserved.ab_loop;
            self.observed_ab_loop = AbLoopPoints::default();
            self.pending_speed = Some(preserved.speed.clamp(0.25, 4.0));
            self.video_transform = preserved.video_transform;
            self.suppress_history_geometry_once = true;
            self.pending_rollback_restore = Some(preserved);
            self.history.continues_same_page(None);
        }
    }

    /// Playback state to carry over when the page playing now is reopened
    /// with a fresh stream. The stream may already have ended, so per-file
    /// values libmpv has reset come from the session instead.
    fn preserve_for_same_page_reopen(
        &self,
        engine: &dyn Engine,
        url: &str,
        resume_from: Option<f64>,
    ) -> PreservedPlaybackState {
        // A reopen that has not loaded yet has nothing of its own to carry over: what
        // the viewer chose is still waiting in the state kept for it.
        if self.machine.machine().status() == PlaybackStatus::Opening
            && let Some(pending) = self.pending_rollback_restore.as_ref()
        {
            let mut preserved = pending.clone();
            preserved.position = resume_from.unwrap_or(preserved.position);
            return preserved;
        }
        let mut observation = engine.observe();
        if engine_media_unloading(&observation) || observation.tracks.is_empty() {
            observation.tracks.clone_from(&self.last_loaded_tracks);
            observation.audio_delay = self.audio.delay;
        }
        let mut preserved = self.snapshot_current_playback_state(engine, &observation, url);
        preserved.position = resume_from.unwrap_or(preserved.position);
        preserved
    }

    /// Open the page playing now again, from where it is, with a stream
    /// resolved afresh: YouTube refused the kept stream it started with, or
    /// the engine could not play it.
    fn reopen_with_fresh_stream(&mut self, engine: &dyn Engine, url: String) {
        let snapshot = self.machine.machine().snapshot();
        let resume_from = snapshot
            .time_pos
            .filter(|position| *position > 1.0)
            .or(self.last_vod_position)
            .or(self.resolved_resume_from);
        self.reopen_with_fresh_stream_at(engine, url, resume_from, true);
    }

    fn link_playback_summary(&self) -> PlaybackSummary {
        // The video that waits counts as open, also after it failed, but nothing can seek in it.
        if self.waiting_at().is_some()
            && let Some(PlaylistItem::Url(page)) = self.playlist.list().current().cloned()
        {
            return PlaybackSummary::opening(ok_player_uri::Target::Url(page));
        }
        integration::playback_summary(self.machine.machine(), self.end_failed)
    }

    fn handle_link(
        &mut self,
        _engine: &dyn Engine,
        uri: &str,
        origin: LinkOrigin,
    ) -> DispatchResult {
        let Some(parsed) = integration::parse_link(uri) else {
            return DispatchResult::Rejected {
                reason: RejectReason::InvalidArgument,
                message: "not an ok-player:// link".to_owned(),
            };
        };
        let action = match &parsed {
            Ok(request) => Some(request.action),
            Err((action, _)) => *action,
        };
        if !self.uri_scheme_handling_enabled {
            self.queue.push(Event::Notice {
                text: integration::LINK_DISABLED_MESSAGE.to_owned(),
            });
            self.link_dispatcher
                .record_summary(integration::format_handoff_summary(
                    action,
                    origin,
                    "declined (disabled)",
                ));
            return DispatchResult::NoOp {};
        }
        match parsed {
            Ok(request) => {
                self.link_dispatcher
                    .enqueue(request, origin, self.user_open_serial);
                DispatchResult::Applied {}
            }
            Err((action, reason)) => {
                self.queue.push(Event::Notice {
                    text: reason.message().to_owned(),
                });
                self.link_dispatcher
                    .record_summary(integration::format_handoff_summary(
                        action,
                        origin,
                        &format!("rejected ({})", reason.as_str()),
                    ));
                DispatchResult::Rejected {
                    reason: RejectReason::InvalidArgument,
                    message: reason.message().to_owned(),
                }
            }
        }
    }

    fn handle_launch_args(
        &mut self,
        engine: &dyn Engine,
        args: &[String],
        origin: LinkOrigin,
    ) -> DispatchResult {
        match ok_player_uri::launch_shape(args) {
            LaunchShape::Link(uri) => self.handle_link(engine, &uri, origin),
            LaunchShape::Rejected(reason) => {
                self.queue.push(Event::Notice {
                    text: reason.message().to_owned(),
                });
                self.link_dispatcher
                    .record_summary(integration::format_handoff_summary(
                        None,
                        origin,
                        &format!("rejected ({})", reason.as_str()),
                    ));
                DispatchResult::Rejected {
                    reason: RejectReason::InvalidArgument,
                    message: reason.message().to_owned(),
                }
            }
            LaunchShape::NoLink => {
                let parsed = launch_args::parse(args);
                let Some(source) = parsed
                    .files
                    .iter()
                    .find_map(|token| integration::classify_launch_target(token))
                else {
                    return DispatchResult::NoOp {};
                };
                let audio_track = match parsed.audio {
                    Some(TrackSelection::Id(id)) => Some(i64::from(id)),
                    _ => None,
                };
                let subtitle_track = match parsed.sub {
                    Some(TrackSelection::Id(id)) => Some(i64::from(id)),
                    _ => None,
                };
                let command = Command::Open {
                    source,
                    resume_from: parsed.resume_seconds,
                    audio_track,
                    subtitle_track,
                };
                if let Some(place) = self.page_to_play(&command) {
                    return self.play_page(engine, place);
                }
                self.replaced(!self.history.is_private());
                let result = self.forward(engine, &command);
                if matches!(result, DispatchResult::Accepted { .. }) {
                    if parsed.audio == Some(TrackSelection::Off) {
                        self.pending_tracks.push((TrackKind::Audio, None));
                    }
                    if parsed.sub == Some(TrackSelection::Off) {
                        self.pending_tracks.push((TrackKind::Subtitle, None));
                    }
                    self.link_dispatcher
                        .record_summary(format!("companion ({}): accepted", origin.as_str()));
                }
                self.playlist.follow(&command, &result);
                self.new_queue_open(&result);
                result
            }
        }
    }

    fn poll_link_dispatcher(&mut self, engine: &dyn Engine) {
        // What a link means depends on the video of the last launch.
        let guest = self.history.is_private() || self.playlist.is_guest();
        if !guest && self.relaunch.is_reading_page() {
            return;
        }
        let completed = self.link_dispatcher.poll();
        for evaluated in completed {
            if evaluated.user_open_serial < self.relaunch.privacy_serial {
                continue;
            }
            let validated = match evaluated.verdict {
                Ok(validated) => validated,
                Err(reason) => {
                    self.queue.push(Event::Notice {
                        text: reason.message().to_owned(),
                    });
                    self.link_dispatcher
                        .record_summary(integration::format_handoff_summary(
                            Some(evaluated.action),
                            evaluated.origin,
                            &format!("rejected ({})", reason.as_str()),
                        ));
                    continue;
                }
            };
            if !self.uri_scheme_handling_enabled {
                self.queue.push(Event::Notice {
                    text: integration::LINK_DISABLED_MESSAGE.to_owned(),
                });
                self.link_dispatcher
                    .record_summary(integration::format_handoff_summary(
                        Some(validated.action()),
                        evaluated.origin,
                        "declined (disabled)",
                    ));
                continue;
            }
            let playback = self.link_playback_summary();
            let Some(plan) = integration::plan_link(
                &validated,
                &playback,
                self.user_open_serial != evaluated.user_open_serial,
            ) else {
                self.link_dispatcher
                    .record_summary(integration::format_handoff_summary(
                        Some(validated.action()),
                        evaluated.origin,
                        "dropped (superseded)",
                    ));
                continue;
            };
            match plan {
                Plan::Open { target, start } => {
                    let command = Command::Open {
                        source: integration::target_to_media_source(&target),
                        resume_from: start,
                        audio_track: None,
                        subtitle_track: None,
                    };
                    if let Some(place) = self.page_to_play(&command) {
                        self.play_page(engine, place);
                    } else {
                        self.replaced(!self.history.is_private());
                        let result = self.forward(engine, &command);
                        self.playlist.follow(&command, &result);
                        self.new_queue_open(&result);
                    }
                    if validated.start_dropped() {
                        self.queue.push(Event::Notice {
                            text: integration::START_DROPPED_MESSAGE.to_owned(),
                        });
                    }
                    self.link_dispatcher
                        .record_summary(integration::format_handoff_summary(
                            Some(validated.action()),
                            evaluated.origin,
                            "open",
                        ));
                }
                Plan::Seek { start } => {
                    let _ = self.forward(
                        engine,
                        &Command::Seek {
                            seconds: start,
                            mode: SeekMode::Absolute,
                            precision: SeekPrecision::Exact,
                        },
                    );
                    self.link_dispatcher
                        .record_summary(integration::format_handoff_summary(
                            Some(validated.action()),
                            evaluated.origin,
                            "seek",
                        ));
                }
                Plan::Queue {
                    item,
                    mode,
                    start_ignored,
                } => {
                    let proto_mode = match mode {
                        LinkQueueMode::Append => QueueMode::Append,
                        LinkQueueMode::AfterCurrent => QueueMode::PlayNext,
                    };
                    let source = integration::target_to_media_source(&item);
                    let open = self.machine.machine().snapshot().source.clone();
                    let current = open.or_else(|| self.waiting_row());
                    match self.playlist.dispatch(
                        &PlaylistAction::Queue {
                            sources: vec![source.clone()],
                            mode: proto_mode,
                        },
                        current.as_ref(),
                    ) {
                        Step::Reply(DispatchResult::Applied {}) => {
                            if let Some(playlist) = self.changed_playlist() {
                                self.queue.set_playlist(playlist);
                            }
                            self.queue.push(Event::Notice {
                                text: integration::queued_link_notice(
                                    mode,
                                    start_ignored,
                                    &validated,
                                ),
                            });
                            self.link_dispatcher.record_summary(
                                integration::format_handoff_summary(
                                    Some(validated.action()),
                                    evaluated.origin,
                                    "queued",
                                ),
                            );
                        }
                        Step::Reply(DispatchResult::NoOp {}) => {
                            self.queue.push(Event::Notice {
                                text: integration::ALREADY_IN_UP_NEXT_MESSAGE.to_owned(),
                            });
                            self.link_dispatcher.record_summary(
                                integration::format_handoff_summary(
                                    Some(validated.action()),
                                    evaluated.origin,
                                    "already queued",
                                ),
                            );
                        }
                        Step::Open(open) => {
                            let _ = self.open_planned(engine, open, false);
                            self.link_dispatcher.record_summary(
                                integration::format_handoff_summary(
                                    Some(validated.action()),
                                    evaluated.origin,
                                    "open",
                                ),
                            );
                        }
                        Step::Reply(_) | Step::SavedM3u { .. } => {
                            let reason = match source.kind {
                                SourceKind::Local => Reason::NotMediaFile,
                                SourceKind::Url => Reason::InvalidUrl,
                            };
                            self.queue.push(Event::Notice {
                                text: reason.message().to_owned(),
                            });
                            self.link_dispatcher.record_summary(
                                integration::format_handoff_summary(
                                    Some(validated.action()),
                                    evaluated.origin,
                                    &format!("rejected ({})", reason.as_str()),
                                ),
                            );
                        }
                    }
                }
            }
        }
    }

    /// Validate `command` with the core state machine and, only if it accepts,
    /// hand it to the engine.
    /// The history has its say first: an open may resume where the media was
    /// left.
    fn forward(&mut self, engine: &dyn Engine, command: &Command) -> DispatchResult {
        self.forward_with_intent(engine, command, HistoryOpenIntent::Explicit, None)
    }

    fn forward_with_intent(
        &mut self,
        engine: &dyn Engine,
        command: &Command,
        intent: HistoryOpenIntent,
        playlist_request_id: Option<u64>,
    ) -> DispatchResult {
        self.before_subtitle(engine, command);
        self.forward_load_with_options(
            engine,
            command,
            intent,
            playlist_request_id,
            ForwardLoadOptions::default(),
            None,
        )
    }

    /// An ASS file needs its layout before the engine has it, see [`TextDirection::before`].
    fn before_subtitle(&mut self, engine: &dyn Engine, command: &Command) {
        let choice = match command {
            Command::SelectTrack {
                kind: TrackKind::Subtitle,
                id,
            } => id.map(|id| self.subtitle_choice(id)),
            Command::AddSubtitle { path } => Some(match self.tracks.subtitle_from(path) {
                Some(id) => self.subtitle_choice(id),
                None => Choice::File(path.into()),
            }),
            _ => return,
        };
        let second = self
            .tracks
            .effective_secondary_subtitle_id(self.queue.published());
        self.before_choice(engine, choice, second, SubtitlePlace::Second);
    }

    /// The same for the second subtitle, which shares the layout with the first.
    fn before_second_subtitle(&mut self, engine: &dyn Engine, id: Option<i64>) {
        let choice = id.map(|id| self.subtitle_choice(id));
        let first = subtitles::primary_track_id(&self.tracks, self.queue.published());
        self.before_choice(engine, choice, first, SubtitlePlace::First);
    }

    /// Both at once, for a film that gets back what was chosen: one change of the layout is enough.
    /// None leaves the first or the second one as it is.
    fn before_both_subtitles(
        &mut self,
        engine: &dyn Engine,
        first: Option<Option<i64>>,
        second: Option<Option<i64>>,
    ) {
        if (first, second) == (None, None) || !engine.offers_subtitle_text_direction() {
            return;
        }
        let published = self.queue.published();
        let second_now = self.tracks.effective_secondary_subtitle_id(published);
        let mut shown = self.tracks.shown_subtitles().into_iter();
        let first_now = shown.find(|it| Some(it.id) != second_now).map(|it| it.id);
        let shown = [first.unwrap_or(first_now), second.unwrap_or(second_now)];
        let choices = shown.map(|id| id.map(|id| self.subtitle_choice(id)));
        self.text_direction.engine_has(engine.subtitle_layout());
        self.text_direction
            .before_both(self.source_generation, choices, |layout| {
                engine.set_subtitle_layout(layout)
            });
    }

    fn subtitle_choice(&self, id: i64) -> Choice {
        let codec = self.tracks.subtitle_codec(id).map(str::to_owned);
        Choice::Track { id, codec }
    }

    /// `other` is the subtitle in the `staying` place as it was last seen. The one that the engine has
    /// there now keeps its lines when the layout changes for the new one. That is between the engine and this place only: neither History nor
    /// what goes along the queue hears of it, for the viewer has not touched that subtitle.
    fn before_choice(
        &mut self,
        engine: &dyn Engine,
        choice: Option<Choice>,
        other: Option<i64>,
        staying: SubtitlePlace,
    ) {
        if !engine.offers_subtitle_text_direction() {
            return;
        }
        let taken = match &choice {
            Some(Choice::Track { id, .. }) => Some(*id),
            _ => None,
        };
        let beside = other.is_some() && other != taken; // one track is not both
        let mut failed = None;
        self.text_direction.engine_has(engine.subtitle_layout());
        self.text_direction
            .before(self.source_generation, choice, beside, |layout| {
                engine
                    .set_subtitle_layout_beside(layout, staying, taken)
                    .inspect_err(|message| failed = Some(message.clone()))
            });
        // It may be off now, and the viewer did not ask for that.
        if let Some(message) = failed {
            self.queue.push(Event::Error {
                kind: ErrorKind::CommandFailed,
                message,
                request_id: None,
            });
        }
    }

    fn forward_load(
        &mut self,
        engine: &dyn Engine,
        command: &Command,
        intent: HistoryOpenIntent,
        playlist_request_id: Option<u64>,
        paused: bool,
        planned: Option<&PlannedOpen>,
    ) -> DispatchResult {
        self.forward_load_with_options(
            engine,
            command,
            intent,
            playlist_request_id,
            ForwardLoadOptions {
                paused,
                ..ForwardLoadOptions::default()
            },
            planned,
        )
    }

    fn forward_load_with_options(
        &mut self,
        engine: &dyn Engine,
        command: &Command,
        intent: HistoryOpenIntent,
        playlist_request_id: Option<u64>,
        load_options: ForwardLoadOptions,
        planned: Option<&PlannedOpen>,
    ) -> DispatchResult {
        // The seek that settles a place while the page of a partial copy is still
        // opening somewhere else: the open moves there instead of refusing the seek.
        if let Command::Seek {
            seconds,
            mode: SeekMode::Absolute,
            precision: SeekPrecision::Exact,
        } = command
            && self.machine.machine().status() == PlaybackStatus::Opening
            && let Some(continuation) = self.partial_continuation.clone()
        {
            let at = if seconds.is_finite() {
                seconds.clamp(0.0, continuation.duration.max(0.0))
            } else {
                0.0
            };
            let asked_place = Some((at, continuation.duration));
            if let Some(result) = self.continue_page_at(engine, continuation, at, asked_place) {
                return result;
            }
        }
        if matches!(command, Command::Seek { .. }) {
            self.round.sought(Instant::now());
            engine.started_again();
        }
        let paused = load_options.paused;
        // A page URL's start time (`?t=`, `#t=`) opens the video at that second;
        // the source is the URL without it, so History, posters and yt-dlp see one
        // video. A start the open itself carries (a History resume, a link's `t`)
        // wins over the URL's, which wins over the remembered position.
        let split_open = split_url_start(command);
        let command = split_open.as_ref().unwrap_or(command);
        // A volume nudge or a mute toggle becomes the level (or mute flag) it
        // stands for before anything else sees it.
        let (observed_volume, muted) = {
            let core = self.machine.machine().snapshot();
            (core.volume, core.mute)
        };
        let resolved = self.volume.resolve(command, observed_volume, muted);
        // And a subtitle size nudge becomes the size it stands for.
        let resolved = self.tracks.resolve(&resolved).into_owned();
        if let Some(message) = tracks::invalid_argument(&resolved) {
            return DispatchResult::Rejected {
                reason: RejectReason::InvalidArgument,
                message,
            };
        }
        let command = self.prepare(&resolved);
        let Route::Player(core) = command.route() else {
            // Playlist, history and registry commands never reach here.
            return rejected(RejectReason::Malformed);
        };
        if self.is_handoff_staging()
            && matches!(
                *command,
                Command::Seek { .. }
                    | Command::SetPaused { .. }
                    | Command::SetSpeed { .. }
                    | Command::TogglePause {}
                    | Command::SelectTrack { .. }
                    | Command::AddSubtitle { .. }
                    | Command::SetSubtitleDelay { .. }
                    | Command::SetSubtitleScale { .. }
                    | Command::AudioSettings {
                        action: AudioSettingsAction::SetDelay { .. }
                    }
            )
        {
            self.abort_staging_cleanly(engine);
        }
        let mut load = None;
        let mut resolving_url = false;
        let mut resolve_diagnostic: Option<okp_core::playback_failure::PlaybackFailureDiagnostic> =
            None;
        let mut pinned_open_replay: Option<PinnedOpenReplayCandidate> = None;
        let mut partial_open: Option<PartialReplay> = None;
        let mut replay_format_selector: Option<String> = None;
        // A fresh public Open replaces the old queue only *after* forwarding.
        // Navigation, retries and playlist expansion still belong to that queue.
        let is_private = self.history.is_private()
            || (self.playlist.is_guest()
                && (intent != HistoryOpenIntent::Explicit || playlist_request_id.is_some()));
        let in_private = self.history.is_private() || self.playlist.is_guest();
        let policy_isolated_base = self.is_open_policy_isolated(is_private, None);
        let prior_status = self.machine.machine().status();
        let current_secondary_id = self
            .tracks
            .effective_secondary_subtitle_id(self.queue.published());
        let mut cleared_secondary = false;
        let switching_in_flight = self.is_handoff_switching();
        let mut queued_switch_seek: Option<PendingSwitchSeek> = None;
        let mut queued_switch_action: Option<PendingSwitchAction> = None;
        let mut toggled_paused: Option<bool> = None;
        // A seek past what a partial copy has on disk is not for the engine: it would
        // run into the end set for it. The page is opened at that place instead.
        let partial_seek = match &*command {
            Command::Seek { seconds, mode, .. } => self.partial_seek_step(*seconds, *mode),
            _ => None,
        };
        let partial_seek_leaves =
            matches!(partial_seek, Some((PartialReplayStep::Reopen { .. }, _)));
        // Everything but a new choice of the viewer's belongs to the queue in front: the first video
        // of a page, and what the player opens by itself.
        let in_queue = match planned {
            Some(open) => !open.opens_new_queue(),
            None => intent != HistoryOpenIntent::Explicit || playlist_request_id.is_some(),
        };
        let retries_server_film = self.end_failed
            && matches!(&*command, Command::Open { source, .. } if
                okp_core::jellyfin::is_direct_play(&source.location)
                && self.machine.machine().snapshot().source.as_ref() == Some(&source.to_item()));
        let opens = if load_options.same_page || load_options.replaces_copy {
            Opens::Again
        } else if in_queue {
            Opens::InQueue
        } else {
            Opens::NewQueue
        };
        // Asked before the engine takes the options of the load, which say it.
        let subtitles_are_named = matches!(&*command, Command::Open { source, .. }
            if source.kind == SourceKind::Url
                && okp_core::jellyfin::names_subtitles(&source.location));
        // What the open itself names is not told: the layout changes for it later, as it always did.
        // So it does for the address of a page that is resolved first: that load comes later, from
        // somewhere else, and the word is taken back below.
        if let Command::Open {
            source,
            subtitle_track: None,
            ..
        } = &*command
            && engine.offers_subtitle_text_direction()
            && !page_names_tracks(&source.to_item()).1
        {
            let mut hand_picked = self.hand_picked.clone();
            hand_picked.opening(opens, is_private);
            if subtitles_are_named {
                hand_picked.subtitles_are_named();
            }
            let given = self.history.will_give(&source.to_item(), hand_picked);
            engine.expect_subtitles(Some(given));
        }
        let (outcome, engine_result) = {
            let machine = &mut self.machine;
            let url_resolver = &mut self.url_resolver;
            let replay_cache = &mut self.replay_cache;
            let isolated_po_tokens = &self.isolated_po_token_video_ids;
            let audio_device_hold = &mut self.audio_device_hold;
            let mut forward = |resolved: &PlayerCommand, request_id| match &*command {
                Command::Open {
                    source:
                        source @ MediaSource {
                            kind: SourceKind::Url,
                            location,
                            path_bytes: None,
                        },
                    resume_from,
                    audio_track,
                    subtitle_track,
                } => {
                    url_resolver.set_private(is_private);
                    replay_cache.set_private(is_private);
                    let needs_extractor = url_resolver::needs_yt_dlp(location);
                    let playlist = PlaylistPage::parse(location);
                    let selector = url_resolver.replay_format_for(location);
                    replay_format_selector = selector.clone();

                    let url_po_isolated = okp_core::youtube_access::youtube_video_id(location)
                        .is_some_and(|vid| {
                            isolated_po_tokens
                                .get(&vid)
                                .is_some_and(|exp| *exp > Instant::now())
                        });
                    let open_isolated = policy_isolated_base
                        || url_resolver.account_open(location)
                        || url_resolver.signed_retry(location)
                        || url_resolver.has_session_po_token()
                        || url_po_isolated;

                    // Any open of a page saved before pins the saved copy and verifies its
                    // integrity asynchronously off-lock before loading it.
                    if !load_options.bypass_replay_cache
                        && playlist.is_none()
                        && !open_isolated
                        && let Some(candidate) = replay_cache
                            .pin_replay_for_open(location, selector.as_deref())
                            .or_else(|| {
                                if url_resolver.permits_legacy_replay(location)
                                    && (!url_resolver.prefers_audio_language()
                                        || !url_resolver.resolver_expected())
                                {
                                    return replay_cache.pin_legacy_replay(location);
                                }
                                None
                            })
                    {
                        url_resolver.cancel();
                        pinned_open_replay = Some(PinnedOpenReplayCandidate {
                            selector: candidate.format_selector.clone(),
                            candidate,
                            location: location.clone(),
                            resume_from: *resume_from,
                            req_id: playlist_request_id.unwrap_or(request_id),
                            audio_track: *audio_track,
                            subtitle_track: *subtitle_track,
                            is_playlist_preload: playlist_request_id.is_some(),
                            disarm_replay_cache: load_options.disarm_replay_cache,
                        });
                        return Ok(());
                    }

                    // A copy that is still downloading plays from disk as far as it
                    // reaches (#1130). Refused by the rule, or not loaded by the
                    // engine, the open goes on to the network below as it always did.
                    if !load_options.bypass_replay_cache
                        && !paused
                        && playlist.is_none()
                        && playlist_request_id.is_none()
                        && !open_isolated
                        && engine.supports_partial_replay()
                        && let Some(partial) = if load_options.continues_partial {
                            replay_cache.continue_partial_replay(
                                location,
                                selector.as_deref(),
                                resume_from.unwrap_or(0.0),
                            )
                        } else {
                            replay_cache.open_partial_replay(
                                location,
                                selector.as_deref(),
                                resume_from.unwrap_or(0.0),
                            )
                        }
                        && let Ok(entry) = engine.forward_partial_replay(
                            &partial.video,
                            &partial.audio,
                            *resume_from,
                            partial.boundary.engine_end(),
                        )
                    {
                        url_resolver.cancel();
                        load = entry;
                        partial_open = Some(partial);
                        return Ok(());
                    }

                    // While the first managed yt-dlp is being installed the
                    // open waits for it instead of being refused (#1230).
                    if needs_extractor && url_resolver.resolver_expected() {
                        let stop_previous =
                            playlist_request_id.is_none() && prior_status != PlaybackStatus::Idle;
                        // An explicit YouTube open can resolve while mpv tears down
                        // the old file. Only the session can consume the worker's
                        // result, and it holds the state lock through stop_sync.
                        let overlap = stop_previous
                            && prior_status.is_active()
                            && intent == HistoryOpenIntent::Explicit
                            && !paused
                            && playlist.is_none()
                            && okp_core::youtube_open::is_youtube_url(location);
                        if stop_previous && !overlap {
                            engine.stop_for_resolution();
                        }
                        // Keep Cancel valid through the first track's stream lookup.
                        url_resolver.start_when_ready(
                            location.clone(),
                            *resume_from,
                            playlist_request_id.unwrap_or(request_id),
                        );
                        if overlap {
                            engine.stop_for_resolution();
                        }
                        resolving_url = true;
                        Ok(())
                    } else if url_resolver::requires_yt_dlp(location) {
                        url_resolver.cancel();
                        if let Some(line) = crate::url_resolve::extractor_failure_log_line(
                            "Open URL",
                            &UrlResolveError::ToolMissing,
                        ) {
                            eprintln!("{line}");
                        }
                        let diagnostic =
                            url_resolver::diagnose_resolve_error(&UrlResolveError::ToolMissing);
                        let message = diagnostic.message.clone();
                        resolve_diagnostic = Some(diagnostic);
                        Err(message)
                    } else {
                        url_resolver.cancel();
                        if paused && let Some(seconds) = *resume_from {
                            engine
                                .open_paused(source, seconds)
                                .map(|entry| load = entry)
                        } else {
                            engine
                                .forward(&command, request_id)
                                .map(|entry| load = entry)
                        }
                    }
                }
                Command::Open {
                    source,
                    resume_from: Some(seconds),
                    ..
                } if paused => {
                    url_resolver.cancel();
                    engine
                        .open_paused(source, *seconds)
                        .map(|entry| load = entry)
                }
                Command::Open { .. } | Command::Close {} => {
                    url_resolver.cancel();
                    engine
                        .forward(&command, request_id)
                        .map(|entry| load = entry)
                }
                Command::SelectTrack {
                    kind: TrackKind::Audio,
                    id: Some(id),
                } if okp_core::jellyfin::is_sidecar_choice(*id) => {
                    let track = self
                        .queue
                        .published()
                        .source
                        .as_ref()
                        .and_then(|source| {
                            okp_core::jellyfin::audio_choices(&source.location)
                                .into_iter()
                                .find(|track| track.id == *id)
                        })
                        .ok_or_else(|| {
                            "The translation is no longer available for this movie.".to_owned()
                        })?;
                    engine.select_jellyfin_audio(&track, request_id)?;
                    self.tracks.pending_audio_request = Some(request_id);
                    Ok(())
                }
                Command::SelectTrack { kind, id } if switching_in_flight => {
                    queued_switch_action = Some(PendingSwitchAction::SelectTrack {
                        kind: *kind,
                        id: *id,
                        request_id,
                    });
                    Ok(())
                }
                Command::SelectTrack {
                    kind: TrackKind::Subtitle,
                    id: Some(track_id),
                } if current_secondary_id == Some(*track_id) => {
                    engine.select_secondary_subtitle(None)?;
                    let result = engine.forward(&command, request_id);
                    if result.is_ok() {
                        cleared_secondary = true;
                    } else {
                        let _ = engine.select_secondary_subtitle(current_secondary_id);
                    }
                    result.map(|entry| load = entry)
                }
                Command::Seek { .. } if partial_seek_leaves => Ok(()),
                Command::Seek {
                    seconds,
                    mode,
                    precision,
                } if switching_in_flight => {
                    queued_switch_seek = Some(PendingSwitchSeek {
                        target: (*mode == SeekMode::Absolute).then_some((*seconds).max(0.0)),
                        delta: if *mode == SeekMode::Relative {
                            *seconds
                        } else {
                            0.0
                        },
                        mode: *mode,
                        precision: *precision,
                        request_id,
                    });
                    Ok(())
                }
                Command::SetPaused { paused } if switching_in_flight => {
                    queued_switch_action = Some(PendingSwitchAction::SetPaused {
                        paused: *paused,
                        request_id,
                    });
                    Ok(())
                }
                Command::SetSpeed { speed } if switching_in_flight => {
                    queued_switch_action = Some(PendingSwitchAction::SetSpeed {
                        speed: *speed,
                        request_id,
                    });
                    Ok(())
                }
                Command::AddSubtitle { path } if switching_in_flight => {
                    queued_switch_action = Some(PendingSwitchAction::AddSubtitle {
                        path: path.clone(),
                        request_id,
                    });
                    Ok(())
                }
                Command::SetSubtitleDelay { seconds } if switching_in_flight => {
                    queued_switch_action = Some(PendingSwitchAction::SetSubtitleDelay {
                        seconds: *seconds,
                        request_id,
                    });
                    Ok(())
                }
                Command::SetSubtitleScale { scale } if switching_in_flight => {
                    queued_switch_action = Some(PendingSwitchAction::SetSubtitleScale {
                        scale: *scale,
                        request_id,
                    });
                    Ok(())
                }
                Command::AudioSettings {
                    action: AudioSettingsAction::SetDelay { seconds },
                } if switching_in_flight => {
                    queued_switch_action = Some(PendingSwitchAction::SetAudioDelay {
                        seconds: *seconds,
                        request_id,
                    });
                    Ok(())
                }
                // The core resolved the toggle; the engine sets that flag rather
                // than cycling its own, which may not include an earlier toggle yet.
                Command::TogglePause {} => {
                    let paused = matches!(resolved, PlayerCommand::SetPaused(true));
                    toggled_paused = Some(paused);
                    if switching_in_flight {
                        queued_switch_action =
                            Some(PendingSwitchAction::SetPaused { paused, request_id });
                        Ok(())
                    } else {
                        engine
                            .forward(&Command::SetPaused { paused }, request_id)
                            .map(|entry| load = entry)
                    }
                }
                _ => engine
                    .forward(&command, request_id)
                    .map(|entry| load = entry),
            };
            machine.dispatch(&core, |resolved, request_id| {
                // Take the device back while the output is still silent, before
                // the resume or the open that starts playing reaches the engine.
                // An open that restores a paused position leaves the device alone.
                let starts_playing = match resolved {
                    PlayerCommand::SetPaused(paused) => !paused,
                    PlayerCommand::Open(_) => !paused,
                    _ => false,
                };
                if starts_playing && let Some(held) = audio_device_hold.before_playing() {
                    let _ = engine.set_audio_device_hold(held);
                }
                forward(resolved, request_id)
            })
        };
        if let CommandOutcome::Accepted { .. } = outcome
            && engine_result.is_ok()
            && let Some(handoff) = &mut self.pending_local_handoff
            && let PendingLocalHandoffPhase::Switching {
                pending_seeks,
                pending_actions,
                ..
            } = &mut handoff.phase
        {
            if let Some(seek) = queued_switch_seek {
                pending_seeks.push(seek);
            }
            if let Some(action) = queued_switch_action {
                pending_actions.push(action);
            }
        }
        if engine_result.is_ok() {
            self.track_load(&command, outcome, load);
            if matches!(outcome, CommandOutcome::Accepted { .. }) {
                self.dialogue_command(engine, &command);
                if !switching_in_flight {
                    self.tracks.forwarded(&command);
                }
                if let Command::SetSpeed { speed } = *command {
                    let clamped = speed.clamp(0.25, 4.0);
                    self.pending_speed = Some(clamped);
                    if let Some(cached) = &mut self.cached_playback_state {
                        cached.speed = clamped;
                    }
                }
                match &*command {
                    Command::SetSubtitleDelay { seconds } => self.handoff_remembers_delay(*seconds),
                    Command::SelectTrack {
                        kind: TrackKind::Subtitle,
                        id,
                    } => {
                        self.handoff_remembers_subtitle(SubtitlePlace::First, *id);
                        if cleared_secondary {
                            self.handoff_remembers_subtitle(SubtitlePlace::Second, None);
                        }
                    }
                    Command::AddSubtitle { path } => {
                        if let CommandOutcome::Accepted { request_id } = outcome {
                            self.handoff_remembers_file(path, request_id);
                        }
                    }
                    Command::SetSubtitleScale { scale } => {
                        if let Some(commit) = &mut self.pending_commit_handoff {
                            commit.preserved.subtitle_scale = Some(*scale);
                        }
                    }
                    _ => {}
                }
                if let Some(cached) = &mut self.cached_playback_state {
                    match &*command {
                        Command::SetPaused { paused } => cached.paused = *paused,
                        Command::TogglePause {} => {
                            if let Some(p) = toggled_paused {
                                cached.paused = p;
                            }
                        }
                        Command::SetSubtitleDelay { seconds } => cached.subtitle_delay = *seconds,
                        Command::SetSubtitleScale { scale } => cached.subtitle_scale = Some(*scale),
                        Command::AudioSettings {
                            action: AudioSettingsAction::SetDelay { seconds },
                        } => cached.audio_delay = *seconds,
                        Command::AddSubtitle { path }
                            if !cached.external_subtitles.iter().any(|p| p == path) =>
                        {
                            cached.external_subtitles.push(path.clone());
                        }
                        _ => {}
                    }
                }
                match &*command {
                    Command::SelectTrack {
                        kind: TrackKind::Audio,
                        id,
                    } => {
                        self.hand_picked.picked(TrackSlot::Audio, *id, in_private);
                        self.explicit_audio_off = id.is_none();
                        let snapshot = self.machine.machine().snapshot();
                        if !in_private
                            && let Some(PlaylistItem::Url(url)) = snapshot.source.as_ref()
                        {
                            let audio = snapshot
                                .tracks
                                .iter()
                                .filter(|track| track.kind == CoreTrackKind::Audio)
                                .map(|track| (track.id, track.lang.as_deref()));
                            self.url_resolver
                                .remember_youtube_audio_choice(url, *id, audio);
                        }
                        if let Some(cached) = &mut self.cached_playback_state
                            && id.is_none()
                        {
                            cached.audio_intent = Some(SelectedTrackIntent::Off);
                        }
                    }
                    // Invalidate immediately, even before the engine reports the switch.
                    Command::SelectTrack {
                        kind: TrackKind::Subtitle,
                        id,
                    } => {
                        self.hand_picked
                            .picked(TrackSlot::Subtitle, *id, in_private);
                        if !in_private {
                            let tracks = &self.machine.machine().snapshot().tracks;
                            let mut tracks = tracks.iter();
                            let chosen = id.map(|id| {
                                tracks.find(|t| t.kind == CoreTrackKind::Subtitle && t.id == id)
                            });
                            match chosen {
                                None => self.hand_picked.chose(None),
                                Some(Some(track)) => self.hand_picked.chose(Some(track)),
                                Some(None) => {}
                            }
                        }
                        self.cue_sync = None;
                    }
                    Command::AddSubtitle { .. } => {
                        self.hand_picked.subtitle_added(in_private);
                        self.cue_sync = None;
                    }
                    Command::SetSubtitleDelay { .. } => {
                        if let Some(sync) = &mut self.cue_sync {
                            sync.undo = None;
                        }
                    }
                    _ => {}
                }
                if matches!(*command, Command::Open { .. })
                    && let Some(scale) = self.default_subtitle_scale
                    && engine
                        .forward(&Command::SetSubtitleScale { scale }, 0)
                        .is_ok()
                {
                    self.tracks.set_asked_scale(scale);
                }
                if cleared_secondary {
                    self.tracks.set_asked_secondary(None);
                    self.history.record_secondary_subtitle(None, Instant::now());
                }
                if matches!(
                    *command,
                    Command::SelectTrack {
                        kind: TrackKind::Subtitle,
                        ..
                    } | Command::SetSubtitleDelay { .. }
                        | Command::SetSubtitleScale { .. }
                        | Command::AddSubtitle { .. }
                ) {
                    self.queue.push_once(Event::SubtitlesChanged {});
                }
            }
        } else if matches!(*command, Command::SetVolume { .. }) {
            self.volume.forget();
        }
        if matches!(outcome, CommandOutcome::Accepted { .. }) {
            self.history_dispatched(&command, engine_result.is_ok(), intent, engine);
        }
        if let CommandOutcome::Accepted { request_id } = outcome
            && matches!(*command, Command::AddSubtitle { .. })
            && let Some(added) = &mut self.file_delays.added
        {
            added.request_id = Some(request_id);
        }
        if matches!(*command, Command::Open { .. }) {
            // For a load that did not come: the next one may be another film.
            engine.expect_subtitles(None);
        }
        if let CommandOutcome::Accepted { request_id } = outcome
            && matches!(*command, Command::Open { .. } | Command::Close {})
        {
            // Whatever the engine makes of it, the previous source is gone, and
            // with it any fit still owed to it and any failure it showed.
            engine.abort_staged_handoff();
            engine.abandon_retiring_handoff();
            self.source_generation = self.source_generation.wrapping_add(1);
            if self.last_picture != self.machine.machine().snapshot().source {
                self.last_picture = None;
            }
            self.subtitle_again = opens == Opens::Again || retries_server_film;
            self.round.opened();
            self.end_failure = None;
            engine.started_again();
            if matches!(*command, Command::Close {}) {
                self.hand_picked.closed();
                self.subtitle_run += 1;
            } else {
                self.hand_picked.opening(opens, is_private);
                if subtitles_are_named {
                    self.hand_picked.subtitles_are_named();
                }
                // The queue of a private session is private to its end, so it ends with a new one.
                if opens == Opens::NewQueue || is_private {
                    self.subtitle_run += 1;
                }
            }
            self.video_click.cancel();
            self.click_undo = None;
            self.cue_sync = None;
            self.dialogue.source_changed();
            self.pending_speed = None;
            // An open that goes on with the page of a partial copy goes on with its
            // chapters and frames, and with the state of having played.
            let same_page =
                (load_options.same_page || load_options.replaces_copy) && engine_result.is_ok();
            let continues_playback = same_page
                && match prior_status {
                    PlaybackStatus::Opening => self.continues_playback,
                    status => load_options.continues_partial && status.is_active(),
                };
            let kept = self
                .kept_chapters
                .take()
                .filter(|_| same_page)
                .map(|chapters| {
                    (
                        chapters,
                        self.chapter_frames.take(),
                        self.preview_storyboard.take(),
                    )
                });
            self.clear_resolved_url();
            self.continues_playback = continues_playback;
            if let Some((chapters, frames, storyboard)) = kept {
                self.kept_chapters = Some(chapters);
                self.chapter_frames = frames;
                self.preview_storyboard = storyboard;
                self.machine
                    .apply_event(PlayerEvent::Chapters(self.kept_chapter_infos()));
            }
            self.replay_cache_pin = None;
            self.replay_engine_path = None;
            self.partial_replay = None;
            self.partial_seek_target = None;
            self.partial_continuation = None;
            self.pending_replay_fallback = None;
            self.pending_stream_retry = None;
            self.replay_cache.source_changed();
            self.end_failed = false;
            self.pending_subtitles = None;
            if !load_options.same_page {
                self.fit.begin_source();
            }
            self.status.begin_source();
            if engine_result.is_ok()
                && let Command::Open { source, .. } = &*command
                && source.kind == SourceKind::Url
            {
                use okp_core::youtube_access::{self, AccessStep};
                let video_id = youtube_access::youtube_video_id(&source.location);
                let thumbnail_url = video_id
                    .as_deref()
                    .and_then(youtube_access::preview_thumbnail);
                let step = TimedUrlStep::new(
                    playlist_request_id.unwrap_or(request_id),
                    if resolving_url && self.url_resolver.installing_managed_tools() {
                        UrlOpenStep::InstallingTools {}
                    } else if resolving_url {
                        UrlOpenStep::Resolve {
                            access: AccessStep::Default,
                        }
                    } else {
                        UrlOpenStep::OpeningStream {}
                    },
                    None,
                );
                // The resolver reports its own steps; the wait for the tools
                // and the stream open are reported here.
                if !matches!(step.progress.step, UrlOpenStep::Resolve { .. }) {
                    self.queue.push(Event::UrlOpenProgress {
                        progress: step.progress.clone(),
                    });
                }
                self.status.begin_url_open(step, thumbnail_url);
                // The playlist cursor moves only once the open is accepted.
                // Use the target occurrence for the initial preview too.
                let title = match planned {
                    Some(open) => self.playlist.planned_title(open),
                    None => self
                        .machine
                        .machine()
                        .snapshot()
                        .source
                        .as_ref()
                        .and_then(|item| self.playlist.entry_title(item)),
                }
                .or_else(|| {
                    (pinned_open_replay.is_some() || partial_open.is_some())
                        .then(|| self.history.saved_youtube_title(&source.location))
                        .flatten()
                        .map(str::to_owned)
                });
                if let Some(title) = title {
                    self.status.url_title(title);
                    self.queue.push_once(Event::UrlOpenPreviewChanged {});
                } else if let Some(video_id) = video_id
                    && pinned_open_replay.is_none()
                    && partial_open.is_none()
                    && !self.url_resolver.account_open(&source.location)
                {
                    self.url_resolver.lookup_title(video_id);
                }
            }
            if engine_result.is_ok()
                && let Some(partial) = partial_open.take()
            {
                okp_core::open_trace::mark("partial replay from disk");
                self.replay_engine_path = Some(partial.video.clone());
                self.partial_replay = Some(partial);
                // A page without chapters may have been read again since, with them.
                if self.kept_chapters.as_ref().is_none_or(Vec::is_empty)
                    && let Command::Open { source, .. } = &*command
                {
                    self.restore_page_details(&source.location);
                }
                self.queue.push_once(Event::ReplayCacheChanged {});
            }
            if !load_options.same_page {
                self.legacy_replay_on_failure = resolving_url
                    && self.url_resolver.prefers_audio_language()
                    && matches!(&*command, Command::Open { source, .. }
                        if self.url_resolver.permits_legacy_replay(&source.location)
                            && !self.is_open_policy_isolated(is_private, Some(&source.location)));
            }
            if engine_result.is_ok() {
                if let Some(open) = pinned_open_replay {
                    self.verify_open_replay(engine, open, paused, is_private, None);
                } else if let Command::Open {
                    source:
                        MediaSource {
                            kind: SourceKind::Url,
                            location,
                            path_bytes: None,
                        },
                    ..
                } = &*command
                {
                    if !load_options.disarm_replay_cache
                        && !self.is_open_policy_isolated(is_private, Some(location))
                    {
                        let yt_dlp = self.url_resolver.discover();
                        let js_runtime = self.url_resolver.js_runtime_args();
                        self.replay_cache.set_tools(yt_dlp, js_runtime);
                        if load_options.same_page {
                            self.replay_cache.offer_continued_stream(
                                location.clone(),
                                self.source_generation,
                                replay_format_selector,
                            );
                        } else {
                            self.replay_cache.offer_stream(
                                location.clone(),
                                self.source_generation,
                                replay_format_selector,
                            );
                        }
                    } else {
                        self.replay_cache.disarm_generation(self.source_generation);
                    }
                }
            }
            self.queue.push_once(Event::ReplayCacheChanged {});
            if self.lyrics.begin_source() {
                self.queue.push_once(Event::LyricsChanged {});
            }
            if self.karaoke.begin_source() {
                self.queue.push_once(Event::KaraokeChanged {});
            }
            self.pending_nav = None;
            self.container_fps = None;
            self.ab_loop = AbLoopPoints::default();
            self.observed_ab_loop = AbLoopPoints::default();
            self.pending_ab_loop = None;
            self.pending_ab_loop_restore = None;
            self.last_loaded_tracks.clear();
            let preview_source = match &*command {
                Command::Open { source, .. } => Some(source),
                _ => None,
            };
            let preview_source = preview_source.cloned();
            self.sync_preview_source(preview_source.as_ref());
            self.queue.push_once(Event::SeekDetailsChanged {});
        }
        match (outcome, engine_result) {
            (CommandOutcome::Accepted { request_id }, Ok(())) => {
                if matches!(*command, Command::Seek { .. }) {
                    self.last_vod_position = None;
                    self.last_seek_at = Some(Instant::now());
                    self.seek_generation = self.seek_generation.wrapping_add(1);
                }
                if let Command::Seek { precision, .. } = &*command
                    && let Some((step, target)) = partial_seek
                {
                    self.note_partial_seek(step, target, *precision);
                }
                let notice = match &*command {
                    Command::Seek {
                        seconds,
                        mode: SeekMode::Relative,
                        ..
                    } => self.machine.machine().snapshot().time_pos.map(|pos| {
                        let duration = self.machine.machine().snapshot().duration.unwrap_or(0.0);
                        let next =
                            seek_readout::advance_seek(pos, *seconds, duration, self.pending_nav);
                        self.pending_nav = Some(next);
                        seek_readout::format_readout(next.projected_target, self.container_fps)
                    }),
                    Command::Seek {
                        mode: SeekMode::Absolute,
                        ..
                    } => {
                        self.pending_nav = None;
                        None
                    }
                    _ => status::command_notice(&command, self.machine.machine().snapshot()),
                };
                if let Some(text) = notice {
                    self.queue.push(Event::Notice { text });
                }
                DispatchResult::Accepted { request_id }
            }
            (CommandOutcome::Accepted { request_id }, Err(message)) => {
                if let PlayerCommand::Open(request) = &core {
                    let diagnostic = resolve_diagnostic.unwrap_or_else(|| {
                        okp_core::playback_failure::PlaybackFailureDiagnostic::application(
                            message.clone(),
                        )
                    });
                    self.status.failed(&request.source, &diagnostic);
                    self.end_failed = true;
                    self.failed_at = request.resume_from;
                    self.keep_failed_row();
                }
                self.queue.push(Event::Error {
                    kind: if matches!(core, PlayerCommand::Open(_)) {
                        ErrorKind::LoadFailed
                    } else {
                        ErrorKind::CommandFailed
                    },
                    message: message.clone(),
                    request_id: Some(request_id),
                });
                DispatchResult::Failed {
                    request_id,
                    message,
                }
            }
            (CommandOutcome::NoOp, _) => DispatchResult::NoOp {},
            (CommandOutcome::Rejected(reason), _) => rejected(reason.into()),
        }
    }

    fn dispatch_playlist(
        &mut self,
        engine: &dyn Engine,
        action: &PlaylistAction,
    ) -> DispatchResult {
        let opening = matches!(
            action,
            PlaylistAction::Open { .. }
                | PlaylistAction::OpenTitle { .. }
                | PlaylistAction::OpenSaved { .. }
        );
        let previous_subtitles = if opening {
            std::mem::take(&mut self.pending_subtitles)
        } else {
            None
        };
        let open = self.machine.machine().snapshot().source.clone();
        let current = open.or_else(|| self.waiting_row());
        let mut saved_count = None;
        let result = if self.has_no_room(action) {
            DispatchResult::Rejected {
                reason: RejectReason::Unavailable,
                message: "Up Next is full. Remove something and try again.".to_owned(),
            }
        } else if let PlaylistAction::LibraryChanged { change } = action {
            self.library_leaves(engine, *change)
        } else if self.films_wait_first(action) || self.removes_front(action) {
            DispatchResult::Applied {}
        } else {
            match self.playlist.dispatch(action, current.as_ref()) {
                Step::Reply(result) => result,
                Step::Open(open) => self.open_planned(engine, open, opening),
                Step::SavedM3u { count } => {
                    saved_count = Some(count);
                    DispatchResult::Applied {}
                }
            }
        };
        if !matches!(
            result,
            DispatchResult::Rejected { .. } | DispatchResult::Failed { .. }
        ) {
            self.wanted_again(action);
        }
        if matches!(
            result,
            DispatchResult::NoOp {} | DispatchResult::Rejected { .. }
        ) && opening
        {
            self.pending_subtitles = previous_subtitles;
        }
        if opening {
            self.new_queue_open(&result);
        }
        if matches!(action, PlaylistAction::Queue { .. }) {
            self.added_again();
        }
        self.follow_waiting();
        if let Some(count) = saved_count {
            self.queue.push(Event::Notice {
                text: status::saved_playlist_notice(count),
            });
        } else if let Some(text) = status::playlist_notice(action, &result) {
            self.queue.push(Event::Notice { text });
        }
        self.sync_round(engine);
        self.sync_queue_prefetch();
        result
    }

    /// A queue that is longer than this would be lost at the next quit, all of it.
    fn has_no_room(&self, action: &PlaylistAction) -> bool {
        let PlaylistAction::Queue { sources, .. } = action else {
            return false;
        };
        let new = self.playlist.new_rows(sources);
        new > 0 && self.playlist.list().len() + new > okp_core::queue_resume::MAX_ENTRIES
    }

    /// Speculatively resolve the next queued YouTube watch URL while the
    /// current item plays, so manual Next and EOF advance adopt it (#1242). Uses
    /// the resolver's queue slot, so the Open URL dialog's prefetch survives.
    fn sync_queue_prefetch(&mut self) {
        let core = self.machine.machine();
        let target = queue_prefetch::queue_prefetch_target(
            matches!(
                core.status(),
                PlaybackStatus::Playing | PlaybackStatus::Paused
            ),
            self.history.is_private() || self.playlist.is_guest(),
            self.playlist.list(),
            core.snapshot().source.as_ref(),
            &self.url_resolver,
            &mut self.replay_cache,
        );
        self.url_resolver.prefetch_queue(target.as_deref());
    }

    /// Open an item the playlist chose, as an `open` command would.
    fn open_planned(
        &mut self,
        engine: &dyn Engine,
        open: PlannedOpen,
        new_queue: bool,
    ) -> DispatchResult {
        if !new_queue && !open.is_automatic() && self.keeps_waiting(open.item()) {
            return self.goes_on_waiting();
        }
        let guest = !new_queue && self.playlist.is_guest();
        if guest {
            // As it is loaded: a row can name a start time, which History does not know it by.
            let command = open.command();
            let loads = split_url_start(&command).unwrap_or(command);
            if let Command::Open { source, .. } = loads {
                self.history.suppress_guest_item(&source.to_item());
            }
        }
        let intent = if open.is_automatic() && !guest && !open.opens_new_queue() {
            HistoryOpenIntent::QueueAdvance
        } else if open.is_automatic() || guest {
            HistoryOpenIntent::Automatic
        } else {
            HistoryOpenIntent::Explicit
        };
        let result = self.forward_load_with_options(
            engine,
            &open.command(),
            intent,
            None,
            ForwardLoadOptions::default(),
            Some(&open),
        );
        if let DispatchResult::Accepted { request_id } = result {
            let mut paths = Vec::new();
            for path in open.subtitles() {
                let path = path.to_string_lossy().into_owned();
                if !paths.contains(&path) {
                    paths.push(path);
                }
            }
            if !paths.is_empty() {
                self.pending_subtitles = Some(PendingSubtitles { request_id, paths });
            }
        }
        self.playlist.opened_with(open, &result);
        result
    }

    /// Play what finished folder reads and an end of file call for, and queue
    /// the playlist if it changed.
    fn advance_playlist(&mut self, engine: &dyn Engine) {
        let core = self.machine.machine();
        let ended = (core.status() == PlaybackStatus::Ended)
            .then(|| core.snapshot().source.clone())
            .flatten();
        for step in self.playlist.poll(ended.as_ref()) {
            match step {
                Background::Open(open) => {
                    // A late folder read or automatic advance cannot release
                    // a Private or forget guard from a newer boundary.
                    let fresh = !open.is_automatic() && self.relaunch.public_scan;
                    if open.opens_new_queue() {
                        // Whose open it is does not depend on what was forgotten since.
                        let own = fresh || !self.playlist.is_guest();
                        self.replaced(own && !self.history.is_private());
                    }
                    self.retry_restored(None); // another row, also of the same film
                    let result = self.open_planned(engine, open, fresh);
                    if fresh {
                        self.new_queue_open(&result);
                    }
                }
                // The core machine reports the end itself.
                Background::NothingNext => {}
                Background::NothingPlayable { .. } => {
                    self.queue.push(Event::Error {
                        kind: ErrorKind::NothingPlayable,
                        message: "nothing playable was found".to_owned(),
                        request_id: None,
                    });
                    self.queue.push(Event::Notice {
                        text: status::NOTHING_PLAYABLE.to_owned(),
                    });
                }
            }
        }
        self.page_waits_again();
        if let Some(playlist) = self.changed_playlist() {
            self.queue.set_playlist(playlist);
        }
    }

    /// Remember what a forwarded command means for the current load.
    fn track_load(&mut self, command: &Command, outcome: CommandOutcome, load: Option<i64>) {
        if !matches!(outcome, CommandOutcome::Accepted { .. }) {
            return;
        }
        if matches!(command, Command::Open { .. } | Command::Close {}) {
            self.replaced_load = self.replaced_load.max(self.seen_load).max(self.load);
        }
        match command {
            Command::Open {
                source,
                audio_track,
                subtitle_track,
                ..
            } => {
                self.opened_film(source);
                self.load = load;
                self.pending_tracks = [
                    (TrackKind::Audio, *audio_track),
                    (TrackKind::Subtitle, *subtitle_track),
                ]
                .into_iter()
                .filter_map(|(kind, id)| id.map(|id| (kind, Some(id))))
                .collect();
            }
            Command::Close {} => {
                self.load = None;
                self.pending_tracks.clear();
            }
            _ => {}
        }
    }

    /// Whether an event about engine load `entry` is about the current load.
    /// Load ids only grow, and the entries a playlist file expands into come
    /// after it, so an older id is media the shell has already replaced. Without
    /// ids either way, the caller decides from the event itself.
    fn is_current_load(&self, entry: Option<i64>) -> bool {
        match (entry, self.load) {
            (Some(entry), Some(load)) => entry >= load,
            _ => true,
        }
    }

    /// Whether `entry` was there before this source was opened. While the stream of this source is
    /// looked for, or its copy is checked, nothing of it is loaded, so every entry is from before: one
    /// that a playlist file has expanded into can have an id that nobody has seen.
    fn is_replaced_load(&self, entry: Option<i64>) -> bool {
        let waits = self.load.is_none()
            && (self.url_resolver.is_resolving() || self.pending_open_replay_verify.is_some());
        entry.is_some() && (waits || entry <= self.replaced_load)
    }

    /// Select the tracks the open asked for, now that the file has loaded. A
    /// track the file does not have leaves the engine's own choice: forcing a
    /// missing id would turn that kind off, and for audio-only media leave
    /// nothing to play.
    /// Bring the lyrics panel and the engine's audio (track or vocal blend graph) to the
    /// karaoke state.
    fn sync_karaoke(&mut self, engine: &dyn Engine) {
        if let Some((source, lyrics)) = self.karaoke.take_lyrics()
            && self.lyrics.set_karaoke(source.as_ref(), lyrics)
        {
            self.queue.push_once(Event::LyricsChanged {});
        }
        let guide = self
            .lyrics
            .practice
            .phrase
            .as_ref()
            .and_then(|phrase| phrase.guide_percent());
        if guide.is_some() && !self.karaoke.view().can_blend {
            self.cancel_vocal_guide();
        }
        let step = self.karaoke.plan_with_guide(&self.karaoke_tracks, guide);
        if matches!(step, Some(EngineStep::SetGraph(_))) {
            // `KaraokeView.audio_graph` changes with the graph, often on a later observation
            // (once the engine lists the vocals track) rather than in the dispatch that asked.
            self.queue.push_once(Event::KaraokeChanged {});
        }
        let result = match step {
            None => return,
            Some(EngineStep::AddInstrumental(path)) => engine.add_external_audio(
                &path.to_string_lossy(),
                okp_core::karaoke::INSTRUMENTAL_TRACK_TITLE,
                true,
            ),
            Some(EngineStep::AddVocals(path)) => engine.add_external_audio(
                &path.to_string_lossy(),
                okp_core::karaoke::VOCALS_TRACK_TITLE,
                false,
            ),
            Some(EngineStep::SetGraph(graph)) => engine.set_audio_graph(&graph),
            Some(EngineStep::SelectAudio(id)) => engine
                .forward(
                    &Command::SelectTrack {
                        kind: TrackKind::Audio,
                        id,
                    },
                    0,
                )
                .map(|_| ()),
        };
        if let Err(message) = result {
            self.queue.push(Event::Error {
                kind: ErrorKind::CommandFailed,
                message,
                request_id: None,
            });
        }
    }

    fn jellyfin_subtitle_playback(
        &self,
        snapshot: &SessionSnapshot,
        actual: Option<&(u64, [Option<i64>; 2], f64)>,
    ) -> Option<okp_core::jellyfin::SubtitlePlayback> {
        let source = snapshot.source.as_ref()?;
        if !okp_core::jellyfin::is_direct_play(&source.location) {
            return None;
        }
        let (tracks, [selected, other]) = self.open_subtitles();
        let actual = actual.filter(|(opening, _, _)| *opening == self.source_generation);
        let carried_second = self
            .subtitle_second_carried
            .filter(|(generation, _)| *generation == self.source_generation);
        Some(okp_core::jellyfin::SubtitlePlayback {
            location: source.location.clone(),
            opening: self.source_generation,
            again: self.subtitle_again,
            active: matches!(snapshot.status, Status::Playing | Status::Paused),
            run: self.subtitle_run,
            private_session: self.history.is_private() || self.playlist.is_guest(),
            tracks,
            selected: actual.map_or(selected, |(_, [first, _], _)| *first),
            other: actual.map_or(other, |(_, [_, second], _)| *second),
            carried: self.subtitle_carried == Some(self.source_generation),
            carried_second: carried_second.is_some(),
            carried_second_id: carried_second.and_then(|(_, id)| id),
            delay: actual.map_or(snapshot.subtitle_delay, |(_, _, delay)| *delay),
            asked_delay: self.tracks.delay(snapshot.subtitle_delay),
            preferred: self.hand_picked.languages(),
        })
    }

    /// The subtitles that the engine has, and which of them is the first one and the second.
    fn open_subtitles(&self) -> (Vec<okp_core::jellyfin::OpenTrack>, [Option<i64>; 2]) {
        let second = self.tracks.observed_secondary();
        let tracks = self.machine.machine().snapshot().tracks.iter();
        let tracks = tracks.filter(|track| track.kind == CoreTrackKind::Subtitle);
        let mut on = tracks.clone().filter(|track| track.selected);
        let first = on.find(|track| Some(track.id) != second);
        let first = first.map(|track| track.id);
        let tracks = tracks.map(|track| okp_core::jellyfin::OpenTrack {
            id: track.id,
            language: track.lang.clone(),
            rank: okp_core::subtitle_kind::SubtitleKind {
                forced: track.forced,
                hearing_impaired: track.hearing_impaired,
            }
            .rank(),
            file: track.external.then(|| {
                let file = self.tracks.external_filename(track.id);
                file.unwrap_or_default().to_owned()
            }),
        });
        (tracks.collect(), [first, second])
    }

    /// The delay that a subtitle will have when it comes on. That of a film of a server is known only
    /// from when it was on in this opening: its rules are not here.
    fn delay_of_subtitle(&mut self, id: i64) -> f64 {
        if self.has_file_delays() {
            return self.with_file_delays(|rules, shown| rules.delay_of(id, shown));
        }
        self.shown_delays.1.get(&id).copied().unwrap_or_default()
    }

    fn note_shown_delay(&mut self) {
        let snapshot = self.machine.machine().snapshot();
        // Those of a file are asked of their rules.
        if !is_loaded(snapshot.status) || self.has_file_delays() {
            return;
        }
        let delay = self.tracks.delay(snapshot.subtitle_delay);
        if self.shown_delays.0 != self.source_generation {
            self.shown_delays = (self.source_generation, BTreeMap::new());
        }
        if let (_, [Some(first), _]) = self.open_subtitles() {
            self.shown_delays.1.insert(first, delay);
        }
    }

    /// Whether the delays of the subtitles that are open are those of a file or a link. The film of
    /// a server has rules of its own.
    fn has_file_delays(&self) -> bool {
        let snapshot = self.machine.machine().snapshot();
        let source = snapshot.source.as_ref();
        self.file_delays.opening == Some(self.source_generation)
            && is_loaded(snapshot.status)
            && source.is_some_and(|source| !is_server_film(source))
    }

    /// Ask the rules of the file about what is on now. `then` gets them and what is on.
    fn with_file_delays<T>(
        &mut self,
        then: impl FnOnce(&mut FileSubtitleDelays, &Shown) -> T,
    ) -> T {
        let (tracks, [mut first, mut second]) = self.open_subtitles();
        let mut is_off = false;
        // The engine tells of what it was asked for a moment later.
        if let Some((asked, at)) = self.file_delays.asked {
            // Without any track, Off looks as if it had come already.
            let has_come = asked == first && !tracks.is_empty();
            if has_come || at.elapsed() > crate::tracks::ANSWERS {
                self.file_delays.asked = None;
            } else {
                first = asked;
                is_off = asked.is_none();
            }
        }
        let wanted = self.tracks.wanted_secondary();
        if wanted != second {
            // The one that was the second is on no more, and is not the first one either.
            second = wanted;
        }
        if second == first {
            second = None;
        }
        let snapshot = self.machine.machine().snapshot();
        let film = match &snapshot.source {
            Some(PlaylistItem::Local(film)) => Some(film.as_path()),
            _ => None,
        };
        let shown = Shown {
            film,
            tracks: &tracks,
            first,
            second,
            is_off,
            delay: self.tracks.delay(snapshot.subtitle_delay),
            private: self.history.is_private() || self.playlist.is_guest(),
        };
        then(&mut self.file_delays.rules, &shown)
    }

    /// Give the subtitle that is on its own delay (#1880).
    fn follow_file_delays(&mut self, engine: &dyn Engine, now: Instant) {
        if self.is_handoff_switching() || self.is_handoff_staging() {
            return;
        }
        let kept = self.history.take_loaded_choices();
        // The state machine can have the tracks of the file before until the new one has loaded.
        if self.file_delays.opening != Some(self.source_generation)
            && is_loaded(self.machine.machine().status())
        {
            self.file_delays = FileDelays {
                opening: Some(self.source_generation),
                ..FileDelays::default()
            };
            let kept = kept.unwrap_or_default();
            if self.has_file_delays() {
                self.with_file_delays(|rules, shown| {
                    *rules = FileSubtitleDelays::loaded(&kept, shown);
                });
            }
        }
        if !self.has_file_delays() {
            return;
        }
        self.look_for_added_file(now);
        let chosen = self.file_delays.chosen;
        let answer = self.with_file_delays(|rules, shown| rules.look(shown, chosen));
        if answer.keep.is_some() {
            self.file_delays.chosen = false;
        }
        if let Some(keep) = answer.keep {
            self.history.record_choice(keep, now);
        }
        if let Some(seconds) = answer.delay {
            let command = Command::SetSubtitleDelay { seconds };
            match engine.forward(&command, 0) {
                Ok(_) => {
                    self.tracks.forwarded(&command);
                    if chosen {
                        // A handoff that waits for its files would give back the delay of the one before.
                        self.handoff_remembers_delay(seconds);
                    }
                    self.queue.push_once(Event::SubtitlesChanged {});
                }
                Err(message) => self.queue.push(Event::Error {
                    kind: ErrorKind::CommandFailed,
                    message,
                    request_id: None,
                }),
            }
        }
    }

    /// The file that was added is there, or it does not come: then the delay that was asked for meanwhile is
    /// of what is on.
    fn look_for_added_file(&mut self, now: Instant) {
        let Some(added) = &self.file_delays.added else {
            return;
        };
        let is_there = self.tracks.subtitle_from(&added.path).is_some();
        if !is_there && now < added.until {
            return;
        }
        let delay = added.delay.filter(|_| !is_there);
        self.file_delays.added = None;
        if let Some(seconds) = delay {
            let keep = self.with_file_delays(|rules, shown| rules.moved(seconds, shown));
            if let Some(keep) = keep {
                self.history.record_choice(keep, now);
            }
        }
    }

    /// The engine has refused a command. The file of an earlier one says nothing of the last.
    fn added_file_refused(&mut self, request_id: u64) {
        let added = self.file_delays.added.as_mut();
        if let Some(added) = added.filter(|it| it.request_id == Some(request_id)) {
            added.until = Instant::now();
        }
    }

    /// The viewer turned another subtitle on, or moved the one that is on.
    fn file_delays_dispatched(&mut self, command: &Command, engine: &dyn Engine) {
        if !self.has_file_delays() {
            return;
        }
        match command {
            Command::SelectTrack {
                kind: TrackKind::Subtitle,
                id,
            } => {
                self.look_for_added_file(Instant::now()); // it may be over already
                self.file_delays.asked = Some((*id, Instant::now()));
                self.file_delays.added = None;
                self.file_delays.chosen = true;
                self.follow_file_delays(engine, Instant::now());
            }
            Command::AddSubtitle { path } => {
                self.file_delays.chosen = true;
                let is_there = self.tracks.subtitle_from(path).is_some();
                self.file_delays.added = (!is_there).then(|| AddedFile {
                    path: path.clone(),
                    delay: None,
                    until: Instant::now() + ADDED_FILE_COMES,
                    request_id: None,
                });
            }
            Command::SetSubtitleDelay { seconds } => {
                self.look_for_added_file(Instant::now());
                let added = self.file_delays.added.as_mut().map(|added| {
                    added.delay = Some(*seconds);
                    added.path.clone()
                });
                let keep = self.with_file_delays(|rules, shown| match &added {
                    Some(path) => rules.moved_for_added(path, *seconds, shown),
                    None => rules.moved(*seconds, shown),
                });
                if let Some(keep) = keep {
                    self.history.record_choice(keep, Instant::now());
                }
            }
            _ => {}
        }
    }

    /// The next entry of the queue has loaded: it gets the tracks the viewer picked by hand in an
    /// earlier one, see `okp_core::hand_picked_tracks`. They are its own choices from then on.
    /// What its own open named still wins.
    fn give_hand_picked_tracks(&mut self, engine: &dyn Engine, now: Instant) {
        let tracks = &self.machine.machine().snapshot().tracks;
        // A film of Play Next brings those that were chosen on its page.
        let source = self.machine.machine().snapshot().source.as_ref();
        let page = source.map_or((false, false), page_names_tracks);
        let without_named = |mut picks: PickedTracks| {
            for (kind, _) in &self.pending_tracks {
                match kind {
                    TrackKind::Audio => picks.audio = None,
                    TrackKind::Subtitle => picks.subtitle = None,
                }
            }
            if page.0 {
                picks.audio = None;
            }
            if page.1 {
                picks.subtitle = None;
            }
            picks
        };
        let known = self.history.own_tracks(tracks).map(without_named);
        let mut picked = without_named(self.hand_picked.loaded(tracks, known)).fitting(tracks);
        if self.defer_server_secondary_subtitle
            && matches!(self.machine.machine().snapshot().source.as_ref(),
                Some(PlaylistItem::Url(url)) if okp_core::jellyfin::is_direct_play(url))
            && let Some(id) = picked.secondary_subtitle.take()
        {
            // The shared rules restore this film's own primary subtitle before giving the second slot its track.
            self.subtitle_second_carried = Some((self.source_generation, id));
        }
        let mut named = self.pending_tracks.iter().map(|(kind, _)| *kind);
        if known.is_none()
            && !page.1
            && !named.any(|kind| kind == TrackKind::Subtitle)
            && self.hand_picked.subtitles_stay_off()
        {
            // Also without a track to turn off: the files of a server come later.
            self.subtitle_carried = Some(self.source_generation);
        }
        self.before_both_subtitles(engine, picked.subtitle, picked.secondary_subtitle);
        let mut failed = None;
        for (kind, pick) in [
            (TrackKind::Audio, picked.audio),
            (TrackKind::Subtitle, picked.subtitle),
        ] {
            let Some(id) = pick else { continue };
            let select = Command::SelectTrack { kind, id };
            if let Err(message) = engine.forward(&select, 0) {
                failed = Some(message);
                continue;
            }
            let slot = match kind {
                TrackKind::Audio => {
                    self.explicit_audio_off = id.is_none();
                    TrackSlot::Audio
                }
                TrackKind::Subtitle => {
                    if !self.hand_picked.gave_last() {
                        self.subtitle_carried = Some(self.source_generation);
                    }
                    TrackSlot::Subtitle
                }
            };
            if slot == TrackSlot::Subtitle && self.hand_picked.gave_last() {
                // Not a choice for this file: it follows the next one as well.
                continue;
            }
            let choice = PickedTracks::only(slot, id).into();
            self.history.record_choice(choice, now);
        }
        if let Some(id) = picked.secondary_subtitle {
            match engine.select_secondary_subtitle(id) {
                Ok(()) => {
                    self.subtitle_second_carried = Some((self.source_generation, id));
                    self.tracks.set_asked_secondary(id);
                    self.history.record_secondary_subtitle(id, now);
                }
                Err(message) => failed = Some(message),
            }
        }
        if let Some(message) = failed {
            self.queue.push(Event::Error {
                kind: ErrorKind::CommandFailed,
                message,
                request_id: None,
            });
        }
    }

    fn select_pending_tracks(&mut self, engine: &dyn Engine) {
        for (kind, id) in std::mem::take(&mut self.pending_tracks) {
            if let Some(track_id) = id {
                let available = &self.machine.machine().snapshot().tracks;
                let core_kind = match kind {
                    TrackKind::Audio => CoreTrackKind::Audio,
                    TrackKind::Subtitle => CoreTrackKind::Subtitle,
                };
                if !available
                    .iter()
                    .any(|track| track.kind == core_kind && track.id == track_id)
                {
                    continue;
                }
            }
            let select = Command::SelectTrack { kind, id };
            self.before_subtitle(engine, &select);
            match engine.forward(&select, 0) {
                Ok(_) => {
                    if kind == TrackKind::Audio {
                        self.explicit_audio_off = id.is_none();
                    }
                }
                Err(message) => {
                    self.queue.push(Event::Error {
                        kind: ErrorKind::CommandFailed,
                        message,
                        request_id: None,
                    });
                }
            }
        }
    }

    /// Follow the open page, add the text that the viewer chose once it is there, and tell the shell
    /// what has changed.
    fn poll_captions(&mut self, engine: &dyn Engine) {
        let loaded = is_loaded(self.machine.machine().status());
        let source = self.machine.machine().snapshot().source.as_ref();
        let page = source.and_then(|source| match source {
            PlaylistItem::Url(url) if okp_core::youtube_open::is_youtube_url(url) => Some(url),
            _ => None,
        });
        self.captions.follow(page.map(String::as_str));
        if loaded {
            // A copy opens without a word from YouTube.
            if self.replay_engine_path.is_some() && !self.history.is_private() {
                self.captions.look_up();
            }
            if let Some(Ok(path)) = self.captions.poll() {
                let named = okp_core::youtube_captions::named(&path);
                let path = path.to_string_lossy().into_owned();
                if let DispatchResult::Rejected { message, .. } =
                    self.forward(engine, &Command::AddSubtitle { path })
                {
                    self.queue.push(Event::Error {
                        kind: ErrorKind::CommandFailed,
                        message,
                        request_id: None,
                    });
                } else if let Some((_, language)) = named
                    && !self.history.is_private()
                    && !self.playlist.is_guest()
                {
                    // An added file says nothing of its language, but the viewer chose this one by it.
                    self.hand_picked.chose_language(&language);
                }
            }
        }
        let offers = self.caption_offers();
        if offers != self.told_captions {
            self.told_captions = offers;
            self.queue.push_once(Event::CaptionsChanged {});
        }
    }

    fn caption_offers(&self) -> Vec<crate::youtube_captions::CaptionOffer> {
        let tracks = &self.queue.published().tracks;
        self.captions.offers(|title, language| {
            tracks.iter().any(|track| {
                track.kind == TrackKind::Subtitle
                    && track.external
                    && track.title.as_deref() == Some(title)
                    && track.lang.as_deref() == Some(language)
            })
        })
    }

    /// Attach a selection's external subtitles only to the load that accepted
    /// them. Replacement/close clears this list, and failed loads discard it.
    fn add_pending_subtitles(&mut self, engine: &dyn Engine) {
        if !is_loaded(self.machine.machine().status()) {
            return;
        }
        let Some(pending) = self.pending_subtitles.take() else {
            return;
        };
        for path in pending.paths {
            if let DispatchResult::Rejected { message, .. } =
                self.forward(engine, &Command::AddSubtitle { path })
            {
                self.queue.push(Event::Error {
                    kind: ErrorKind::CommandFailed,
                    message,
                    request_id: None,
                });
            }
        }
    }

    fn accept_loaded(&mut self, engine: &dyn Engine, observation: &Observation) {
        self.legacy_replay_on_failure = false;
        self.legacy_replay_loading = None;
        self.url_resolver.current_file_loaded();
        self.pending_guest_resume = None;
        self.machine.apply_event(PlayerEvent::Loaded {
            duration: (!self.is_unseekable_live(&observation.playback))
                .then_some(observation.playback.duration)
                .flatten(),
        });
        // Media Information counts the chapters the engine knows.
        if let Some(chapters) = self.kept_chapters.as_deref()
            && !chapters.is_empty()
            && observation.chapters.is_empty()
        {
            engine.apply_resolved_chapters(chapters);
        }
        // Pause persists across loads in the engine; take its current
        // value for the new media whatever it was before.
        self.observed_paused = None;
        if let Some(preserved) = self.pending_rollback_restore.take() {
            let pending_seeks = std::mem::take(&mut self.pending_rollback_seeks);
            let pending_actions = std::mem::take(&mut self.pending_rollback_actions);
            self.ab_loop = preserved.ab_loop;
            self.observed_ab_loop = AbLoopPoints::default();
            self.pending_ab_loop_restore = preserved
                .ab_loop
                .is_active()
                .then(|| (preserved.ab_loop, Instant::now() + Duration::from_secs(5)));
            self.explicit_audio_off =
                matches!(preserved.audio_intent, Some(SelectedTrackIntent::Off));
            self.suppress_history_geometry_once = true;
            let files = local_handoff::apply_preserved_after_rollback(
                engine,
                observation,
                &preserved,
                &mut self.tracks,
                &mut self.pending_speed,
                &mut self.video_transform,
            );
            self.handoff_waits_for(files);
            self.replay_switch_actions_and_seeks(
                engine,
                preserved.position,
                pending_actions,
                pending_seeks,
            );
            if self.pending_handoff_subtitles.is_some() {
                self.queue.push_once(Event::SubtitlesChanged {});
            }
            self.queue.push_once(Event::SeekDetailsChanged {});
            self.queue.push_once(Event::AudioSettingsChanged {});
            self.queue.push_once(Event::VideoSettingsChanged {});
        }
    }

    fn recover_resolved_stream(&mut self, interrupted: bool, refused: bool) -> bool {
        if self.stream_recovery_used || self.resolved_engine_url.is_none() {
            return false;
        }
        let core = self.machine.machine();
        let Some(PlaylistItem::Url(url)) = core.snapshot().source.as_ref() else {
            return false;
        };
        let recovery = self.url_resolver.recover_stream(url, interrupted, refused);
        if recovery == StreamRecovery::Guest {
            self.stream_recovery_used = true;
            if core.status().is_active() {
                self.pending_guest_resume = Some(
                    core.snapshot()
                        .time_pos
                        .or(self.last_vod_position)
                        .or(self.resolved_resume_from)
                        .unwrap_or(0.0),
                );
            }
            okp_core::open_trace::mark("guest stream failed: the racing extractor takes over");
            return true;
        }
        if recovery == StreamRecovery::Resolve {
            self.pending_stream_retry = Some(url.clone());
            return true;
        }
        false
    }

    /// A terminal refusal can arrive before the first audible sample, long
    /// before mpv drains the playable prefix and emits a clean EOF.
    fn check_youtube_transport(
        &mut self,
        engine: &dyn Engine,
        observation: &Observation,
        now: Instant,
    ) -> bool {
        let status = self.machine.machine().status();
        // Transport runs before reconciliation. The first resume observation
        // may be the only wake we get. An unconfirmed user pause still wins.
        let resuming = status == PlaybackStatus::Paused && self.observed_paused == Some(true);
        if !self.stream_recovery_used
            && self.pending_local_handoff.is_none()
            && self.pending_commit_handoff.is_none()
            && self.replay_engine_path.is_none()
            && self.youtube_handoff.is_some()
            && !self.url_resolver.is_resolving()
            && (self.guest_start.is_some()
                || ((status == PlaybackStatus::Playing || resuming)
                    && !observation.playback.paused))
            && let Some(code) = engine.youtube_handoff_refusal()
        {
            // Keep playing a useful prefix while a replacement is prepared.
            // The startup hold, on the other hand, must never be released.
            if self.guest_start.is_none()
                && self.url_resolver.waiting_for_guest_replacement()
                && observation
                    .playback
                    .cache_duration
                    .is_some_and(|ahead| ahead > 2.0)
            {
                return false;
            }
            okp_core::open_trace::mark(&format!("youtube handoff refused {code}"));
            if self.recover_resolved_stream(true, true) {
                if let Some(active) = &mut self.youtube_handoff {
                    active.refused = true;
                    if self.guest_start.take().is_some() {
                        if self.pending_stream_retry.is_none() {
                            engine.stop_for_resolution();
                        }
                    } else if let Some(url) = self.pending_stream_retry.as_ref()
                        && let Some(executable) = self.url_resolver.discover()
                    {
                        okp_core::open_trace::mark("youtube preparing replacement");
                        active.preparing = true;
                        self.stream_recovery_used = true;
                        self.url_resolver
                            .start(executable, url.clone(), None, active.request_id);
                        self.pending_stream_retry = None;
                    }
                }
                return false;
            }
        }
        if !self.guest_start.as_mut().is_some_and(|start| {
            start.ready(now, observation.playback.paused, || {
                engine.release_guest_start().is_ok()
            })
        }) {
            return false;
        }
        self.guest_start = None;
        self.accept_loaded(engine, observation);
        true
    }

    /// mpv can report a clean EOF when a network response runs out of bytes.
    /// Compare the pump's final duration with the last position *before*
    /// unloading. A seek to the end can leave that position stale.
    fn interrupted_youtube_vod(&self, last_duration: Option<f64>) -> bool {
        let snapshot = self.machine.machine().snapshot();
        snapshot.status == PlaybackStatus::Playing
            && !self.resolved_is_live
            && !self.history.awaiting_play()
            && self.resolved_engine_url.is_some()
            && self.replay_engine_path.is_none()
            && matches!(snapshot.source.as_ref(), Some(PlaylistItem::Url(url))
                if okp_core::youtube_open::is_youtube_url(url))
            && premature_vod_end(self.last_vod_position, last_duration, self.last_seek_at)
    }

    fn interrupted_cached_replay(&self, last_duration: Option<f64>) -> bool {
        let snapshot = self.machine.machine().snapshot();
        let duration = last_duration
            .or(snapshot.duration)
            .or_else(|| self.active_resolved_meta.as_ref().and_then(|m| m.duration));
        let last_pos = snapshot
            .time_pos
            .filter(|position| position.is_finite() && *position >= 0.0)
            .or(self.last_vod_position);
        snapshot.status == PlaybackStatus::Playing
            && !self.resolved_is_live
            && !self.history.awaiting_play()
            && self.replay_engine_path.is_some()
            && matches!(snapshot.source.as_ref(), Some(PlaylistItem::Url(_)))
            && premature_vod_end(last_pos, duration, self.last_seek_at)
    }

    /// Fold one engine event in. Returns whether it was the current file
    /// finishing its load.
    fn reconcile_event(
        &mut self,
        engine: &dyn Engine,
        event: EntryEvent,
        observation: &Observation,
    ) -> bool {
        let EntryEvent {
            event,
            playlist_entry_id: entry,
        } = event;
        self.seen_load = self.seen_load.max(entry);
        match event {
            MpvEvent::FileLoaded { video_dimensions } => {
                okp_core::open_trace::mark("mpv file-loaded");
                if self.is_handoff_switching() {
                    let Some(handoff) = self.pending_local_handoff.as_ref() else {
                        return false;
                    };
                    let target_entry = match &handoff.phase {
                        PendingLocalHandoffPhase::Switching { target_entry, .. } => *target_entry,
                        PendingLocalHandoffPhase::Staging => None,
                    };
                    let is_target = match target_entry {
                        Some(target) => entry == Some(target),
                        None => self.is_current_load(entry),
                    };
                    if !is_target {
                        return false;
                    }
                    let mut handoff = self.pending_local_handoff.take().expect("checked above");
                    let (pending_seeks, pending_actions) = match std::mem::replace(
                        &mut handoff.phase,
                        PendingLocalHandoffPhase::Staging,
                    ) {
                        PendingLocalHandoffPhase::Switching {
                            pending_seeks,
                            pending_actions,
                            ..
                        } => (pending_seeks, pending_actions),
                        PendingLocalHandoffPhase::Staging => (Vec::new(), Vec::new()),
                    };
                    if handoff.source_generation != self.source_generation {
                        drop(handoff.candidate);
                        engine.abandon_retiring_handoff();
                        return false;
                    }
                    if self.is_replay_policy_isolated(Some(&handoff.url))
                        || self.karaoke.view().mode == crate::karaoke::KaraokeMode::Instrumental
                    {
                        self.recover_local_to_online_stream(
                            engine,
                            handoff.url,
                            handoff.format_selector,
                            Some(handoff.candidate_version),
                            Some(handoff.candidate),
                            false,
                            false,
                            "policy changed during handoff switching",
                            Some(handoff.preserved),
                            pending_seeks,
                            pending_actions,
                        );
                        return false;
                    }
                    if !verify_file_revision(&handoff.local_path, &handoff.expected_revision)
                        .unwrap_or(false)
                    {
                        self.recover_local_to_online_stream(
                            engine,
                            handoff.url,
                            handoff.format_selector,
                            Some(handoff.candidate_version),
                            Some(handoff.candidate),
                            true,
                            true,
                            "cached file revision changed during handoff switching",
                            Some(handoff.preserved),
                            pending_seeks,
                            pending_actions,
                        );
                        return false;
                    }

                    let pending_subs = match local_handoff::restore_after_handoff_loaded(
                        engine,
                        &handoff,
                        observation,
                        video_dimensions,
                        &mut self.tracks,
                        &mut self.pending_speed,
                        &mut self.video_transform,
                    ) {
                        Ok(subs) => subs,
                        Err(reason) => {
                            okp_core::open_trace::mark(&format!(
                                "local handoff rollback reason=post_load_validation ({reason})"
                            ));
                            let permanently_unusable = !reason.contains("track missing");
                            self.recover_local_to_online_stream(
                                engine,
                                handoff.url,
                                handoff.format_selector,
                                Some(handoff.candidate_version),
                                Some(handoff.candidate),
                                true,
                                permanently_unusable,
                                &reason,
                                Some(handoff.preserved),
                                pending_seeks,
                                pending_actions,
                            );
                            return false;
                        }
                    };

                    let commit = PendingCommitHandoff {
                        url: handoff.url,
                        format_selector: handoff.format_selector,
                        source_generation: handoff.source_generation,
                        candidate: handoff.candidate,
                        local_path: handoff.local_path,
                        expected_revision: handoff.expected_revision,
                        candidate_version: handoff.candidate_version,
                        preserved: handoff.preserved,
                        pending_seeks,
                        pending_actions,
                    };
                    if let Some(subs) = pending_subs {
                        self.handoff_waits_for(Some(subs));
                        self.pending_commit_handoff = Some(commit);
                    } else {
                        self.finish_local_handoff_commit(engine, observation, commit);
                    }
                    return false;
                }
                if self.url_resolver.is_resolving()
                    || !self.is_current_load(entry)
                    || self.is_replaced_load(entry)
                {
                    return false;
                }
                if let Some(guest) = &mut self.guest_start {
                    // The first request may succeed even when the immediately
                    // following range is refused. Keep the entry silent only
                    // for the public guest's first read-ahead window.
                    guest.loaded(Instant::now());
                    return false;
                }
                self.accept_loaded(engine, observation);
                return true;
            }
            MpvEvent::EndFile {
                reason,
                diagnostic_messages,
                path,
                last_duration,
            } => {
                let mut error = endfile_error(reason, &diagnostic_messages)
                    .or_else(|| self.end_failure.map(|(message, _)| message.to_owned()))
                    .or_else(|| {
                        let source = self.machine.machine().snapshot().source.as_ref();
                        let source = source.filter(|_| reason == EndFileReason::Eof)?;
                        let reason = if engine.broke_off(source) {
                            Some(repeat_round::reason(source))
                        } else if self.reads_plain_address(source) {
                            repeat_round::web_reason(engine.web_end())
                        } else {
                            None
                        };
                        reason.map(str::to_owned)
                    });
                let current =
                    self.ends_current_media(entry, reason, error.is_some(), path.as_deref());
                okp_core::open_trace::mark(&format!(
                    "mpv end-file reason={reason:?} entry={entry:?} load={:?} current={current} error={error:?}",
                    self.load
                ));
                if let Some(handoff) = self.pending_local_handoff.as_ref()
                    && let PendingLocalHandoffPhase::Switching {
                        previous_load,
                        target_entry,
                        ..
                    } = handoff.phase
                {
                    if previous_load.is_some() && entry == previous_load && target_entry != entry {
                        return false;
                    }
                    if (target_entry.is_some() && entry == target_entry) || current {
                        let handoff = self.pending_local_handoff.take().expect("checked above");
                        okp_core::open_trace::mark("local handoff rollback reason=target_end_file");
                        self.rollback_local_handoff(engine, handoff);
                    }
                    return false;
                }
                if self.pending_commit_handoff.is_some() && current {
                    let commit = self.pending_commit_handoff.take().expect("checked above");
                    okp_core::open_trace::mark(
                        "local handoff rollback reason=commit_wait_end_file",
                    );
                    self.recover_local_to_online_stream(
                        engine,
                        commit.url,
                        commit.format_selector,
                        Some(commit.candidate_version),
                        Some(commit.candidate),
                        true,
                        true,
                        "local target ended before commit completed",
                        Some(commit.preserved),
                        commit.pending_seeks,
                        commit.pending_actions,
                    );
                    return false;
                }
                if !current {
                    return false;
                }
                self.guest_start = None;
                // A film of the server whose connection broke has the same end as a whole one (#1762).
                let broke = error.as_deref().is_some_and(repeat_round::is_break);
                let end_failure = self.end_failure.take();
                engine.started_again();
                self.round.opened();
                if (error.is_some() || reason == EndFileReason::Eof)
                    && let Some((request_id, failure)) = self.legacy_replay_loading.take()
                    && let Some(PlaylistItem::Url(url)) =
                        self.machine.machine().snapshot().source.clone()
                {
                    self.replay_cache_pin = None;
                    self.replay_engine_path = None;
                    self.fail_resolved_open_with_message(
                        &url,
                        request_id,
                        &failure.diagnostic,
                        &failure.message,
                    );
                    return false;
                }
                if let Some(exit) =
                    self.partial_replay_exit(reason == EndFileReason::Eof, error.is_some())
                {
                    okp_core::open_trace::mark("partial replay reached its boundary");
                    if self.pending_partial_exit.is_none() {
                        self.pending_partial_exit = Some(exit);
                    }
                    return false;
                }
                let interrupted_cached = reason == EndFileReason::Eof
                    && error.is_none()
                    && self.interrupted_cached_replay(last_duration);
                let interrupted = !interrupted_cached
                    && reason == EndFileReason::Eof
                    && error.is_none()
                    && self.interrupted_youtube_vod(last_duration);
                if interrupted {
                    okp_core::open_trace::mark("youtube premature eof");
                    error = Some("The YouTube stream ended before the video finished.".into());
                }
                // Automatic advance reached a saved Jellyfin row that the server
                // withdrew after Play. Keep the row for Retry and move on.
                let skipped = error.is_some()
                    && self
                        .machine
                        .machine()
                        .snapshot()
                        .source
                        .as_ref()
                        .is_some_and(|source| self.playlist.skips_failed_load(source));
                if skipped {
                    okp_core::open_trace::mark("skip withdrawn saved jellyfin row");
                    error = None;
                }
                if (error.is_some() || interrupted_cached)
                    && self.replay_engine_path.is_some()
                    && let Some(PlaylistItem::Url(url)) =
                        self.machine.machine().snapshot().source.clone()
                {
                    if interrupted_cached {
                        okp_core::open_trace::mark("cached replay premature eof");
                    }
                    let resume_from = self
                        .machine
                        .machine()
                        .snapshot()
                        .time_pos
                        .filter(|position| *position > 1.0)
                        .or(self.last_vod_position);
                    self.pending_replay_fallback = Some((url, resume_from));
                    return false;
                }
                if error.is_some()
                    && self.recover_resolved_stream(
                        interrupted,
                        okp_core::playback_failure::mpv_stream_refusal(&diagnostic_messages)
                            .is_some(),
                    )
                {
                    return false;
                }
                if self.legacy_replay_on_failure
                    && let Some(message) = error.as_ref()
                    && let Some(request_id) = self.status.url_open_request_id()
                    && let Some(PlaylistItem::Url(url)) =
                        self.machine.machine().snapshot().source.clone()
                {
                    let diagnostic = status::diagnose_end(reason, &diagnostic_messages)
                        .unwrap_or_else(|| {
                            okp_core::playback_failure::PlaybackFailureDiagnostic::application(
                                message.clone(),
                            )
                        });
                    if self.try_legacy_open_after_failure(
                        engine,
                        &url,
                        request_id,
                        self.place_of_failure(),
                        LegacyOpenFailure {
                            diagnostic,
                            message: message.clone(),
                        },
                    ) {
                        return false;
                    }
                }
                self.pending_subtitles = None;
                self.pending_guest_resume = None;
                self.end_failed = error.is_some();
                self.failed_at = match end_failure {
                    Some((_, place)) => place,
                    // Nothing else says where it was: the last report can be the target of a seek.
                    None if broke => engine.last_place(),
                    None => self.end_failed.then(|| self.place_of_failure()).flatten(),
                };
                if broke && let Some(place) = self.failed_at {
                    self.history.cut_short(place);
                }
                self.keep_failed_row();
                if (reason == EndFileReason::Eof || skipped)
                    && error.is_none()
                    && !self.history.awaiting_play()
                {
                    self.playlist.end_of_file();
                    // The snapshot tells a shell only of what the queue opens next.
                    let ended = self.machine.machine().snapshot();
                    if !skipped
                        && !interrupted_cached
                        && let Some(source) = &ended.source
                    {
                        let duration = last_duration.or(ended.duration);
                        self.queue.push(Event::FilmEnded {
                            source: MediaSource::from_item(source),
                            duration: duration.filter(|it| it.is_finite() && *it > 0.0),
                        });
                    }
                }
                // No library keeps the place of a song.
                if error.as_deref() == Some(repeat_round::BROKE_OFF)
                    && let Some(place) = self.failed_at
                {
                    self.queue.push(Event::FilmCutShort { place });
                }
                if let Some(mut message) = error {
                    if let Some(source) = self.machine.machine().snapshot().source.clone() {
                        let diagnostic = if let PlaylistItem::Url(url) = &source
                            && let Some(refusal) = okp_core::jellyfin::saved_open_failure(url)
                                .or_else(|| okp_core::jellyfin::server_unavailable(url))
                        {
                            message.clone_from(&refusal.message);
                            refusal
                        } else {
                            repeat_round::failure(&message)
                                .or_else(|| status::diagnose_end(reason, &diagnostic_messages))
                                .unwrap_or_else(|| okp_core::playback_failure::PlaybackFailureDiagnostic::application(message.clone()))
                        };
                        self.status.failed(&source, &diagnostic);
                    }
                    self.machine.apply_event(PlayerEvent::Error(PlayerError {
                        kind: PlayerErrorKind::LoadFailed,
                        message: message.clone(),
                    }));
                    self.queue.push(Event::Error {
                        kind: ErrorKind::LoadFailed,
                        message,
                        request_id: None,
                    });
                }
                self.machine.apply_event(PlayerEvent::Ended(
                    if interrupted || broke || end_failure.is_some() {
                        CoreEndReason::Error
                    } else if skipped {
                        CoreEndReason::Eof
                    } else {
                        core_end_reason(reason)
                    },
                ));
            }
            MpvEvent::ScreenshotRawReply { request_id, frame } => {
                let Some(frame) = self.url_posters.take_frame(request_id, frame) else {
                    return false;
                };
                let current_context = self.capture_eligibility().ok().map(|(_, ctx)| ctx);
                if let Some(Some(event)) =
                    self.screenshots
                        .handle_raw_screenshot_reply(request_id, frame, current_context)
                {
                    self.queue.push(Event::Screenshot { event });
                }
                return false;
            }
            MpvEvent::CommandReply { request_id, error } => {
                if self.url_posters.fail_frame(request_id) {
                    return false;
                }
                let current_context = self.capture_eligibility().ok().map(|(_, ctx)| ctx);
                if let Some(maybe_event) =
                    self.screenshots
                        .handle_command_reply(request_id, error, current_context)
                {
                    if let Some(event) = maybe_event {
                        self.queue.push(Event::Screenshot { event });
                    }
                    return false;
                }
                let external_audio = self.tracks.pending_audio_request == Some(request_id);
                if external_audio {
                    self.tracks.pending_audio_request = None;
                }
                let result = if error < 0 {
                    if self.click_undo.is_some_and(|(id, _)| id == request_id) {
                        self.video_click.cancel();
                        self.click_undo = None;
                        self.observed_paused = None;
                    }
                    self.dialogue.failed(request_id);
                    self.added_file_refused(request_id);
                    self.handoff_file_answered(request_id, true);
                    if self
                        .pending_subtitles
                        .as_ref()
                        .is_some_and(|pending| pending.request_id == request_id)
                    {
                        self.pending_subtitles = None;
                    }
                    let message = if external_audio {
                        "Could not play the translation. Check the M4A file and the OK Player Audio plugin on Jellyfin.".to_owned()
                    } else {
                        error_description(error)
                    };
                    self.queue.push(Event::Error {
                        kind: ErrorKind::CommandFailed,
                        message: message.clone(),
                        request_id: Some(request_id),
                    });
                    CommandResult::Failed(message)
                } else {
                    self.handoff_file_answered(request_id, false);
                    CommandResult::Ok
                };
                self.machine
                    .apply_event(PlayerEvent::Reply(CommandReply { request_id, result }));
            }
            MpvEvent::Shutdown => {
                self.machine
                    .apply_event(PlayerEvent::Ended(CoreEndReason::Quit));
                self.queue.push(Event::Shutdown {});
            }
            MpvEvent::AudioGraphFailed { message } => {
                // `refresh` re-plans karaoke after the events, now with the plain track switch.
                if self.karaoke.graph_failed(&message) {
                    self.queue.push_once(Event::KaraokeChanged {});
                }
            }
            MpvEvent::PlaybackRestart { .. } => {
                okp_core::open_trace::mark("mpv playback-restart");
                if self.is_current_load(entry) && !self.is_replaced_load(entry) {
                    self.presented_generation = Some(self.source_generation);
                    self.last_picture = self.machine.machine().snapshot().source.clone();
                }
                if self.last_seek_at.is_some() {
                    self.last_seek_completed_at = Some(Instant::now());
                }
            }
            MpvEvent::VideoReconfig { .. } => okp_core::open_trace::mark("mpv video-reconfig"),
            MpvEvent::DecoderWarning { .. } => {}
            MpvEvent::ExternalFileFailed {
                diagnostic_messages,
                ..
            } => {
                // The separate audio stream of a resolved page was refused: the
                // video would play on silent, so resolve the page again (#1273).
                okp_core::open_trace::mark("mpv external file failed");
                // The audio of a partial copy did not open, or was moved away while
                // the copy loaded: the picture would play on silent to its end. A
                // subtitle file that fails logs the same line and ends nothing.
                if self.is_current_load(entry)
                    && self.pending_partial_exit.is_none()
                    && let Some(partial) = self.playing_partial()
                    && let Some(audio) = partial.audio.to_str()
                    && diagnostic_messages.iter().any(|line| {
                        okp_core::playback_failure::is_mpv_external_file_failure(line)
                            && line.contains(audio)
                    })
                    && let Some(exit) = self.partial_replay_exit(false, true)
                {
                    okp_core::open_trace::mark("partial replay lost its audio");
                    self.pending_partial_exit = Some(exit);
                    return false;
                }
                if !self.stream_recovery_used
                    && self.pending_local_handoff.is_none()
                    && self.pending_commit_handoff.is_none()
                    && self.replay_engine_path.is_none()
                    && !self.url_resolver.is_resolving()
                    && self.is_current_load(entry)
                    && self.resolved_engine_url.is_some()
                    && okp_core::playback_failure::mpv_stream_refusal(&diagnostic_messages)
                        .is_some()
                    && let Some(PlaylistItem::Url(url)) =
                        self.machine.machine().snapshot().source.clone()
                    && self.url_resolver.retry_after_engine_refusal(&url)
                {
                    self.pending_stream_retry = Some(url);
                }
            }
        }
        false
    }

    /// Whether the engine plays the address of `source` itself, and neither a stream that was looked
    /// up for it nor a copy.
    fn reads_plain_address(&self, source: &PlaylistItem) -> bool {
        repeat_round::is_plain_address(source)
            && self.resolved_engine_url.is_none()
            && self.replay_engine_path.is_none()
            && !self.resolved_is_live
    }

    fn stream_broke_off(&self, engine: &dyn Engine) -> bool {
        let source = self.machine.machine().snapshot().source.as_ref();
        source.is_some_and(|source| engine.broke_off(source))
    }

    /// Follow a film that repeats to its end and back to its start.
    fn follow_round(&mut self, engine: &dyn Engine, observation: &Observation, now: Instant) {
        if !is_loaded(self.machine.machine().status()) || self.end_failure.is_some() {
            return;
        }
        let position = observation
            .engine_position
            .or(observation.playback.time_pos);
        let look = Look {
            position,
            seeking: observation.seeking,
            end: observation.end,
            paused: observation.playback.paused,
            broke: observation.end.is_some() && self.stream_broke_off(engine),
            again: self.repeats_in_place(),
        };
        let starting = self.round.is_starting();
        match self.round.look(look, now) {
            RoundStep::Nothing => {
                if starting && !self.round.is_starting() {
                    engine.started_again();
                }
            }
            RoundStep::LetGo => self.hold_round(engine, false),
            RoundStep::Failed(message) => {
                let place = match message {
                    repeat_round::NOT_STARTED => Some(0.0),
                    // The engine itself can stand at the end of the film by now.
                    _ => engine.last_place(),
                };
                self.fail_round(engine, message, place);
            }
            RoundStep::Again { watched } => {
                if watched && !self.history.awaiting_play() {
                    self.queue.push(Event::FilmRepeated {});
                }
                if let Err(error) = engine.start_again() {
                    eprintln!("[okp-session] the film could not start again: {error}");
                    self.fail_round(engine, repeat_round::NOT_STARTED, Some(0.0));
                }
            }
        }
    }

    /// End the open film with `message`. Retry goes on at `place`, if the film ever had one.
    fn fail_round(&mut self, engine: &dyn Engine, message: &'static str, place: Option<f64>) {
        self.end_failure = Some((message, place));
        self.hold_round(engine, false);
        engine.stop_for_resolution();
    }

    fn hold_round(&mut self, engine: &dyn Engine, wanted: bool) {
        if let Some(hold) = self.round.hold(wanted) {
            engine.hold_at_end(hold);
        }
    }

    /// Whether the open film follows itself in its open stream.
    fn repeats_in_place(&self) -> bool {
        let core = self.machine.machine();
        is_loaded(core.status())
            && self.end_failure.is_none()
            && self.resolved_engine_url.is_none()
            && self.replay_engine_path.is_none()
            && !self.resolved_is_live
            && core.snapshot().duration.is_some()
            && core.snapshot().source.as_ref().is_some_and(|source| {
                repeat_round::repeats_in_place(source) && self.playlist.repeats_current(source)
            })
    }

    /// Keep the engine at the end of a film that repeats, and nowhere else. An end that is held
    /// when something else follows by now is let go, and the file ends as any other.
    fn sync_round(&mut self, engine: &dyn Engine) {
        let wanted = self.repeats_in_place();
        self.hold_round(engine, wanted);
    }

    /// Whether an end-of-file ends the current media, rather than media it
    /// replaced (whose end arrives once the new open is already under way).
    fn ends_current_media(
        &self,
        entry: Option<i64>,
        reason: EndFileReason,
        failed: bool,
        path: Option<&str>,
    ) -> bool {
        if self.url_resolver.is_resolving()
            || self
                .pending_open_replay_verify
                .as_ref()
                .is_some_and(|verify| verify.failure.is_some())
            || (self.end_failed && self.load.is_none())
            || self.is_replaced_load(entry)
        {
            return false;
        }
        let core = self.machine.machine();
        let Some(source) = core.snapshot().source.as_ref() else {
            return false;
        };
        // The load goes on with the entries a playlist file expanded into.
        if reason == EndFileReason::Redirect || !self.is_current_load(entry) {
            return false;
        }
        if entry.is_some() && self.load.is_some() {
            return true;
        }
        // Without load ids, judge by the event. Until the new media has
        // loaded, an ordinary end can only be the replaced media stopping; a
        // failure is the new media's unless the path it names is another one.
        // The path is read after the fact, so it is no proof of a match.
        if core.status() == PlaybackStatus::Opening && !failed {
            return false;
        }
        if self
            .resolved_engine_url
            .as_deref()
            .is_some_and(|resolved| path.is_some_and(|p| p == resolved))
        {
            return true;
        }
        if self
            .replay_engine_path
            .as_deref()
            .is_some_and(|cached| path.is_some_and(|p| p == cached.to_string_lossy()))
        {
            return true;
        }
        event_matches_source(Some(source), path)
    }

    fn reconcile_observation(&mut self, engine: &dyn Engine, observation: &Observation) {
        self.tracks
            .observe(observation, is_loaded(self.machine.machine().status()));
        let playback = observation.playback;
        self.volume.observe(playback.volume);
        if self.pending_speed == playback.speed {
            self.pending_speed = None;
        }
        // Volume and speed are engine-global and hold without media.
        self.machine
            .apply_event(PlayerEvent::Property(PropertyChange::Volume(
                playback.volume,
            )));
        self.machine
            .apply_event(PlayerEvent::Property(PropertyChange::Speed(playback.speed)));
        if self.observed_mute != Some(playback.mute) {
            self.observed_mute = Some(playback.mute);
            self.machine
                .apply_event(PlayerEvent::Property(PropertyChange::Mute(playback.mute)));
        }
        if self.observed_seeking && !observation.seeking && self.last_seek_at.is_some() {
            self.last_seek_completed_at = Some(Instant::now());
        }
        self.observed_seeking = observation.seeking;
        if self.is_handoff_switching() {
            if let Some(ref handoff) = self.pending_local_handoff
                && handoff.started_at.elapsed() >= std::time::Duration::from_secs(5)
            {
                let handoff = self.pending_local_handoff.take().expect("checked above");
                okp_core::open_trace::mark("local handoff rollback reason=timeout");
                self.rollback_local_handoff(engine, handoff);
            }
            return;
        }
        // Until the engine has loaded the current media, its per-file report
        // still describes the previous one.
        if !is_loaded(self.machine.machine().status()) || self.pending_guest_resume.is_some() {
            return;
        }
        if self.pending_handoff_subtitles.is_some() {
            match local_handoff::finish_pending_handoff_subtitles(
                engine,
                observation,
                &self.handoff_files,
                &mut self.pending_handoff_subtitles,
                &mut self.tracks,
            ) {
                Ok(true) => {
                    self.queue.push_once(Event::SubtitlesChanged {});
                    if let Some(commit) = self.pending_commit_handoff.take() {
                        self.finish_local_handoff_commit(engine, observation, commit);
                    }
                }
                Ok(false) => {}
                Err(reason) => {
                    if let Some(commit) = self.pending_commit_handoff.take() {
                        let permanently_unusable = !reason.contains("track");
                        self.recover_local_to_online_stream(
                            engine,
                            commit.url,
                            commit.format_selector,
                            Some(commit.candidate_version),
                            Some(commit.candidate),
                            true,
                            permanently_unusable,
                            &reason,
                            Some(commit.preserved),
                            commit.pending_seeks,
                            commit.pending_actions,
                        );
                    }
                }
            }
        }
        if self.replay_engine_path.is_some()
            && self.pending_commit_handoff.is_none()
            && !engine_media_unloading(observation)
            && let Some(PlaylistItem::Url(url)) = self.machine.machine().snapshot().source.as_ref()
        {
            let refreshed = self.snapshot_current_playback_state(engine, observation, url);
            self.cached_playback_state = Some(refreshed);
        }
        if self.machine.machine().status().is_active()
            && (self.resolved_engine_url.is_some() || self.replay_engine_path.is_some())
            && !self.is_unseekable_live(&playback)
            && playback.duration.is_some()
            && let Some(at) = playback.time_pos.filter(|at| at.is_finite() && *at >= 0.0)
        {
            self.last_vod_position = Some(at);
            // A seek the engine was given is answered by its next position. One kept
            // from it is not: its place stands until the next seek.
            if self
                .partial_seek_target
                .is_some_and(|target| !target.held && target.reported_then != Some(at))
            {
                self.partial_seek_target = None;
            }
        }
        self.machine
            .apply_event(PlayerEvent::Property(PropertyChange::TimePos(
                playback.time_pos,
            )));
        self.machine
            .apply_event(PlayerEvent::Property(PropertyChange::Duration(
                if self.is_unseekable_live(&playback) {
                    None
                } else {
                    playback.duration
                },
            )));
        // A changed report goes to the core. So does an unchanged one that the core
        // disagrees with once no pause of its own is in flight: the core ignored
        // it as stale while one was, and the engine has since settled (#1300).
        let core = self.machine.machine();
        let disagrees = core.pause_request().is_none()
            && core.status().is_active()
            && (core.status() == PlaybackStatus::Paused) != playback.paused;
        if self.observed_paused != Some(playback.paused) || disagrees {
            self.observed_paused = Some(playback.paused);
            self.machine
                .apply_event(PlayerEvent::Property(PropertyChange::Paused(
                    playback.paused,
                )));
        }
        // Release the audio device once playback has settled paused, so a paused
        // player does not keep the output running (#1187).
        let settling = self.machine.machine().pause_request().is_some();
        if let Some(held) = self.audio_device_hold.observe(playback.paused, settling) {
            let _ = engine.set_audio_device_hold(held);
        }
        self.machine
            .apply_event(PlayerEvent::Property(PropertyChange::SubtitleDelay(
                observation.subtitle_delay,
            )));
        self.machine.apply_event(PlayerEvent::Tracks(
            observation.tracks.iter().map(tracks::core_track).collect(),
        ));
        // The engine has no chapters of a partial copy until the session hands them over,
        // and drops them before it reports the end of a file.
        let chapters =
            if observation.chapters.is_empty() && self.machine.machine().status().is_active() {
                self.kept_chapter_infos()
            } else {
                observation
                    .chapters
                    .iter()
                    .map(|chapter| ChapterInfo {
                        index: chapter.index,
                        time: chapter.time,
                        title: chapter.title.clone(),
                    })
                    .collect()
            };
        self.machine.apply_event(PlayerEvent::Chapters(chapters));
    }

    fn is_unseekable_live(&self, playback: &okp_mpv::PlaybackState) -> bool {
        self.resolved_is_live || playback.seekable == Some(false)
    }

    fn project(&self, observation: &Observation) -> SessionSnapshot {
        let core = self.machine.machine().snapshot();
        let opening_title = || {
            core.source.as_ref().map(|item| {
                self.playlist
                    .entry_title(item)
                    .unwrap_or_else(|| source_title(item))
            })
        };
        let idle = core.status == PlaybackStatus::Idle;
        let loaded = is_loaded(core.status);
        let presented = self.presented_generation == Some(self.source_generation);
        SessionSnapshot {
            status: core.status.into(),
            source: core.source.as_ref().map(MediaSource::from_item),
            time_pos: core.time_pos,
            duration: if self.is_unseekable_live(&observation.playback) {
                None
            } else {
                core.duration
            },
            volume: core.volume,
            mute: core.mute,
            speed: core.speed,
            subtitle_delay: core.subtitle_delay,
            tracks: core.tracks.iter().map(Track::from).collect(),
            chapters: core.chapters.iter().map(Into::into).collect(),
            end_reason: core.end_reason.map(Into::into),
            title: if idle {
                None
            } else if self.url_resolver.is_resolving()
                || matches!(&core.source, Some(PlaylistItem::Url(url))
                    if okp_core::jellyfin::is_saved_playlist_stream(url))
            {
                // A retry can acquire its title after libmpv started the load.
                // Keep the queue and Now Playing on the same verified label.
                opening_title()
            } else {
                let cached_filename = self
                    .replay_engine_path
                    .as_deref()
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str());
                let observed_title = observation
                    .title
                    .clone()
                    .filter(|title| cached_filename.is_none_or(|name| title != name));
                if loaded {
                    observed_title
                        .or_else(|| self.resolved_title.clone())
                        .or_else(opening_title)
                } else {
                    self.resolved_title
                        .clone()
                        .or(observed_title)
                        .or_else(opening_title)
                }
            },
            video: observation
                .video
                .filter(|_| loaded)
                .map(|video| VideoGeometry {
                    width: video.width,
                    height: video.height,
                    display_aspect: f64::from(video.width) / f64::from(video.height),
                }),
            buffering: !idle
                && (observation.buffering
                    || self.pending_guest_resume.is_some()
                    || (observation.playback.time_pos.is_none()
                        && self
                            .youtube_handoff
                            .as_ref()
                            .is_some_and(|active| active.preparing))),
            cache_ahead: observation.playback.cache_duration.filter(|_| loaded),
            seeking: loaded && observation.seeking,
            presented: loaded && presented,
            picture_kept: !presented
                && matches!(
                    core.status,
                    PlaybackStatus::Opening | PlaybackStatus::Playing | PlaybackStatus::Paused
                )
                && self.last_picture.is_some(),
        }
    }
}

/// Whether the sound and the subtitles of this row were chosen on the page of the film.
fn page_names_tracks(source: &PlaylistItem) -> (bool, bool) {
    source
        .url()
        .map_or((false, false), okp_core::jellyfin::names_tracks)
}

/// A file that the viewer added last, until the engine has it.
struct AddedFile {
    path: String,
    /// The delay that was asked for meanwhile.
    delay: Option<f64>,
    until: Instant,
    request_id: Option<u64>,
}

/// How long the engine may read a file that was added. A drive can be slow.
const ADDED_FILE_COMES: Duration = Duration::from_secs(10);

/// The delays of the subtitles of the file or the link that is open.
#[derive(Default)]
struct FileDelays {
    /// The opening that `rules` are of.
    opening: Option<u64>,
    rules: FileSubtitleDelays,
    /// The first subtitle that the engine was asked for, until it tells of it.
    asked: Option<(Option<i64>, Instant)>,
    added: Option<AddedFile>,
    /// The viewer has asked for another one, and it is not seen yet.
    chosen: bool,
}

/// The film of a server has rules of its own for its subtitles.
pub(crate) fn is_server_film(source: &PlaylistItem) -> bool {
    matches!(source, PlaylistItem::Url(url) if okp_core::jellyfin::is_direct_play(url))
}

fn is_loaded(status: PlaybackStatus) -> bool {
    matches!(
        status,
        PlaybackStatus::Playing | PlaybackStatus::Paused | PlaybackStatus::Ended
    )
}

/// Whether the engine report was read while libmpv is unloading the file the
/// session still considers loaded. libmpv drops the demuxer (no `time-pos`, no
/// `duration`) and then restores the `reset-on-next-file` options (A-B loop
/// endpoints, audio and subtitle delay) before it queues `END_FILE`, so the
/// pump can publish that report a pass ahead of the event. Its per-file values
/// describe no file and must not overwrite what the session preserves.
fn engine_media_unloading(observation: &Observation) -> bool {
    observation.playback.time_pos.is_none() && observation.playback.duration.is_none()
}

/// A title for media the engine has not named yet: the file name, or the URL.
pub(crate) fn source_title(source: &PlaylistItem) -> String {
    match source {
        PlaylistItem::Local(path) => path
            .file_name()
            .map_or_else(|| path.to_string_lossy(), |name| name.to_string_lossy())
            .into_owned(),
        PlaylistItem::Url(url) => url.clone(),
    }
}

fn rejected(reason: RejectReason) -> DispatchResult {
    DispatchResult::Rejected {
        reason,
        message: reason.describe().to_owned(),
    }
}

fn validate_config(config: &SessionConfig) -> Result<(), String> {
    if config.schema_version != SCHEMA_VERSION {
        return Err(format!(
            "schema_version {} is not supported; this session speaks {SCHEMA_VERSION}",
            config.schema_version
        ));
    }
    for (name, dir) in [
        ("data_dir", &config.data_dir),
        ("config_dir", &config.config_dir),
        ("cache_dir", &config.cache_dir),
    ] {
        if !Path::is_absolute(dir) {
            return Err(format!("{name} must be an absolute path"));
        }
    }
    Ok(())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Network paths can be signed streams or local playback routes. Only a
/// verified public page can stand in for them in the sheet and Copy All.
fn media_info_sheet(
    state: &State,
    snapshot: &SessionSnapshot,
    source: &MediaSource,
    mut info: okp_core::media_info::MediaInfo,
    app_build: &str,
    platform: &str,
) -> crate::media_info::MediaInfoSheet {
    let (title, youtube, web_page) = if let Some(path) = source.local_path() {
        info.path = Some(path.to_string_lossy().into_owned());
        let title = okp_core::nfo_metadata::display_title(
            None,
            Some(snapshot.title.as_deref().unwrap_or(&info.title)),
            &PlaylistItem::Local(path).display_name(),
        );
        (title, None, None)
    } else {
        let youtube = YoutubeVideo::from_page(&source.location, None, None).and_then(|mut page| {
            if state.replay_engine_path.is_some() {
                // A disk replay skips resolution. Only borrow a description
                // from this session for the exact public page and format.
                if !state.playlist.is_guest()
                    && let Some(cached) = state.url_resolver.replay_youtube(&source.location)
                {
                    page.update_details(cached.clone());
                }
                Some(page)
            } else {
                state
                    .resolved_youtube
                    .as_ref()
                    .filter(|video| video.page_url == page.page_url)
                    .cloned()
            }
        });
        let web_page = WebPage::from_page(&source.location).and_then(|page| {
            if state.replay_engine_path.is_some() {
                let cached = (!state.playlist.is_guest())
                    .then(|| state.url_resolver.replay_web_page(&source.location))
                    .flatten();
                return Some(cached.cloned().unwrap_or(page));
            }
            state
                .resolved_web_page
                .clone()
                .filter(|resolved| resolved.page_url == page.page_url)
        });
        info.path = youtube
            .as_ref()
            .map(|video| video.page_url.clone())
            .or_else(|| web_page.as_ref().map(|page| page.page_url.clone()));
        // libmpv can repeat its path as a File row, the title or an
        // external audio track. Remove it before building clipboard text.
        crate::media_info::remove_network_addresses(&mut info);
        if let Some(partial) = state.playing_partial() {
            let audio = partial.audio.file_name().and_then(|name| name.to_str());
            crate::media_info::remove_partial_copy_details(&mut info, audio.unwrap_or_default());
        }
        let fallback = if youtube.is_some() {
            "YouTube"
        } else {
            web_page
                .as_ref()
                .map_or("Network media", |page| page.site.as_str())
        };
        let name = state
            .resolved_title
            .as_deref()
            .or(snapshot.title.as_deref())
            .filter(|text| !crate::media_info::is_address(text));
        (
            okp_core::nfo_metadata::display_title(None, name, fallback),
            youtube,
            web_page,
        )
    };
    let mut sheet =
        crate::media_info::MediaInfoSheet::from_input(&crate::media_info::MediaInfoInput {
            info: &info,
            display_title: Some(&title),
            hdr_handling: None,
            app_build,
            platform,
        });
    sheet.youtube = youtube;
    sheet.web_page = web_page;
    sheet.describe(snapshot.duration.filter(|_| !state.resolved_is_live));
    sheet
}

/// Split start time from the URL, and keep only the list id for playlist pages.
fn split_url_start(command: &Command) -> Option<Command> {
    let Command::Open {
        source:
            MediaSource {
                kind: SourceKind::Url,
                location,
                path_bytes: None,
            },
        resume_from,
        audio_track,
        subtitle_track,
    } = command
    else {
        return None;
    };
    let split = okp_core::url_start::split_start_time(location);
    let page = PlaylistPage::parse(&split.url);
    if split.start.is_none() && page.is_none() {
        return None;
    }
    Some(Command::Open {
        source: MediaSource {
            kind: SourceKind::Url,
            location: page.map_or(split.url, PlaylistPage::into_url),
            path_bytes: None,
        },
        resume_from: resume_from.or(split.start),
        audio_track: *audio_track,
        subtitle_track: *subtitle_track,
    })
}

#[cfg(test)]
impl Session {
    /// True while the queue's next-track prefetch resolves `url`.
    pub(crate) fn test_prefetching_url(&self, url: &str) -> bool {
        lock(&self.shared.state)
            .url_resolver
            .queue_prefetch_url()
            .is_some_and(|prefetched| prefetched == url)
    }

    /// True once the queue's next-track prefetch has resolved.
    pub(crate) fn test_queue_prefetch_ready(&self) -> bool {
        lock(&self.shared.state).url_resolver.queue_prefetch_ready()
    }

    /// The URL the Open URL dialog's prefetch resolves, if any.
    pub(crate) fn test_dialog_prefetch_url(&self) -> Option<String> {
        lock(&self.shared.state)
            .url_resolver
            .dialog_prefetch_url()
            .map(str::to_owned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::WAIT_LIMIT;
    use crate::engine::ChangeListener;
    use crate::protocol::{EndReason, SnapshotChange, SourceKind, Status};
    use okp_core::web_stream::WebEnd;
    use okp_mpv::{Chapter, VideoDimensions};
    use std::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize};
    use std::time::Duration;

    /// A partial copy as the engine was asked to load it: video, audio, start, end.
    type PartialLoad = (PathBuf, PathBuf, Option<f64>, Option<f64>);

    /// A scripted engine. The test keeps the `Arc<FakeState>` and plays the part
    /// of the libmpv event pump through [`FakeState::publish`].
    #[derive(Default)]
    struct FakeState {
        forwarded: Mutex<Vec<(Command, u64)>>,
        youtube_refusal: Mutex<Option<u16>>,
        isolated_opens: Mutex<Vec<bool>>,
        resolved_opens: Mutex<Vec<(okp_core::url_resolver::ResolvedUrlStream, Option<f64>)>>,
        stopped_for_resolution: AtomicUsize,
        on_resolution_stop: Mutex<Option<Box<dyn FnOnce() + Send>>>,
        observation: Mutex<Observation>,
        /// A–B writes carried out, which the published report may not include yet.
        ab_loop_writes: AtomicU64,
        /// The endpoints in the engine while its reports lag behind the writes:
        /// a write then changes only this, until the test publishes a report.
        lagging_ab_loop: Mutex<Option<okp_mpv::AbLoopState>>,
        events: Mutex<Vec<EntryEvent>>,
        /// Give each open a load id, as libmpv 0.33 and later do.
        report_loads: AtomicBool,
        loads: AtomicI64,
        listener: Mutex<Option<ChangeListener>>,
        refuse_with: Mutex<Option<String>>,
        refuse_second: AtomicBool,
        observations: AtomicUsize,
        dropped: AtomicBool,
        /// The render side: the installed update callback, whether a frame is
        /// due, and the swaps reported.
        render_update: Mutex<Option<RenderUpdate>>,
        frame_due: AtomicBool,
        swaps: AtomicUsize,
        frame_steps: Mutex<Vec<bool>>,
        screenshots: Mutex<Vec<(bool, u64)>>,
        screenshot_refuse: Mutex<Option<String>>,
        secondary_subtitles: Mutex<Vec<Option<i64>>>,
        preloaded_subtitles: Mutex<Vec<(String, String, String)>>,
        /// What the engine answers when it is asked itself, and what happens before it does.
        subtitle_now: Mutex<Option<(Option<i64>, f64)>>,
        on_question: Mutex<Option<Box<dyn FnOnce() + Send>>>,
        subtitle_styles: Mutex<Vec<Vec<(String, String)>>>,
        subtitle_layouts: Mutex<Vec<okp_mpv::SubtitleLayout>>,
        /// What was said of the next load, and what the last load took of it.
        expects: Mutex<Option<okp_mpv::AskGiven>>,
        expected: Mutex<Option<okp_mpv::AskGiven>>,
        /// What the engine has, also when a film that loaded has set it.
        layout_now: Mutex<Option<okp_mpv::SubtitleLayout>>,
        /// The subtitles that stayed on the screen while the layout changed.
        stayed: Mutex<Vec<(SubtitlePlace, i64)>>,
        /// The first subtitle that this engine was asked for since it opened the film. What it reports
        /// is only what a test publishes, and that can be older.
        asked_first: Mutex<Option<Option<i64>>>,
        refuse_layout: AtomicBool,
        /// What the engine takes for the next film before anybody looks again.
        guess_at_open: Mutex<Option<okp_mpv::SubtitleLayout>>,
        no_text_direction: AtomicBool,
        subtitle_positions: Mutex<Vec<f64>>,
        subtitle_languages: Mutex<Vec<String>>,
        subtitle_autoloads: Mutex<Vec<bool>>,
        subtitle_cue_steps: Mutex<Vec<i32>>,
        audio_edits: Mutex<Vec<okp_core::settings_store::AudioSettingsEdit>>,
        audio_refuse: Mutex<Option<String>>,
        video_transforms: Mutex<Vec<VideoTransform>>,
        picture_adjustments: Mutex<Vec<(PictureAdjustment, f64)>>,
        decoder_requests: Mutex<Vec<String>>,
        media_info: Mutex<Option<(i64, okp_mpv::MediaInfo)>>,
        supports_local_handoff: AtomicBool,
        supports_partial_replay: AtomicBool,
        /// The partial copies loaded: video, audio, start and end.
        partial_loads: Mutex<Vec<PartialLoad>>,
        /// The chapter lists handed to the engine for the loaded file.
        applied_chapters: Mutex<Vec<Vec<ResolvedChapter>>>,
        staged_snapshot: Mutex<Option<crate::engine::StagedHandoffSnapshot>>,
        staged_selection_poll: Mutex<Option<StagedSelectionPoll>>,
        staged_aborted: AtomicUsize,
        staged_commits: Mutex<Vec<LocalHandoffLoad>>,
        /// Each audio device hold the session applied, with how many commands
        /// had been forwarded before it.
        device_holds: Mutex<Vec<(bool, usize)>>,
        /// What the session said about holding the end of the file, and its seeks to the start.
        end_holds: Mutex<Vec<bool>>,
        restarts: AtomicUsize,
        last_place: Mutex<Option<f64>>,
        /// The last read of the stream failed.
        broke: AtomicBool,
        /// The web address that ended last had lost its server.
        web_end: Mutex<WebEnd>,
    }

    impl FakeState {
        /// Change what the engine reports, queue lifecycle events without a load
        /// id, and notify the session the way the pump does after each pass.
        fn write_ab_loop(&self, points: okp_mpv::AbLoopState) {
            let mut obs = lock(&self.observation);
            let writes = self.ab_loop_writes.fetch_add(1, Ordering::SeqCst) + 1;
            match &mut *lock(&self.lagging_ab_loop) {
                Some(engine) => *engine = points,
                None => {
                    obs.ab_loop = points;
                    obs.ab_loop_writes = writes;
                }
            }
        }

        fn publish(&self, change: impl FnOnce(&mut Observation), events: Vec<MpvEvent>) {
            self.publish_for_loads(
                change,
                events.into_iter().map(|event| (event, None)).collect(),
            );
        }

        /// [`FakeState::publish`] with each event's load id.
        fn publish_for_loads(
            &self,
            change: impl FnOnce(&mut Observation),
            events: Vec<(MpvEvent, Option<i64>)>,
        ) {
            change(&mut lock(&self.observation));
            lock(&self.events).extend(events.into_iter().map(|(event, playlist_entry_id)| {
                EntryEvent {
                    event,
                    playlist_entry_id,
                }
            }));
            let listener = lock(&self.listener).clone();
            if let Some(listener) = listener {
                listener();
            }
        }

        /// The number of a load, when this engine numbers them. Taken before the load is
        /// recorded: a test waits for the record and reads `loads` right after it.
        fn number_load(&self) -> Option<i64> {
            let reports = self.report_loads.load(Ordering::SeqCst);
            reports.then(|| self.loads.fetch_add(1, Ordering::SeqCst) + 1)
        }

        fn forwarded(&self) -> Vec<Command> {
            lock(&self.forwarded)
                .iter()
                .map(|(command, _)| command.clone())
                .collect()
        }
    }

    struct FakeEngine(Arc<FakeState>);

    impl Engine for FakeEngine {
        fn apply_resolved_chapters(&self, chapters: &[ResolvedChapter]) {
            lock(&self.0.applied_chapters).push(chapters.to_vec());
        }

        fn supports_partial_replay(&self) -> bool {
            self.0.supports_partial_replay.load(Ordering::SeqCst)
        }

        fn forward_partial_replay(
            &self,
            video: &Path,
            audio: &Path,
            resume_from: Option<f64>,
            end: Option<f64>,
        ) -> Result<Option<i64>, String> {
            lock(&self.0.partial_loads).push((
                video.to_path_buf(),
                audio.to_path_buf(),
                resume_from,
                end,
            ));
            Ok(self.0.number_load())
        }

        fn set_audio_device_hold(&self, held: bool) -> Result<(), String> {
            let forwarded = lock(&self.0.forwarded).len();
            lock(&self.0.device_holds).push((held, forwarded));
            Ok(())
        }

        fn forward(&self, command: &Command, request_id: u64) -> Result<Option<i64>, String> {
            let refused = lock(&self.0.refuse_with).take();
            let entry = (refused.is_none() && matches!(command, Command::Open { .. }))
                .then(|| self.0.number_load())
                .flatten();
            lock(&self.0.forwarded).push((command.clone(), request_id));
            if let Some(message) = refused {
                return Err(message);
            }
            // libmpv reports its mute flag back, as the pump observes it.
            if let Command::SetMute { muted } = command {
                lock(&self.0.observation).playback.mute = *muted;
            }
            if matches!(command, Command::Open { .. }) {
                *lock(&self.0.expected) = lock(&self.0.expects).take();
                *lock(&self.0.asked_first) = None;
            }
            if let Command::SelectTrack {
                kind: TrackKind::Subtitle,
                id,
            } = command
            {
                *lock(&self.0.asked_first) = Some(*id);
            }
            if matches!(command, Command::Open { .. })
                && let Some(guess) = lock(&self.0.guess_at_open).take()
            {
                *lock(&self.0.layout_now) = Some(guess);
            }
            if matches!(command, Command::Open { .. } | Command::Close {}) {
                lock(&self.0.observation).ab_loop = okp_mpv::AbLoopState::default();
            }
            Ok(entry)
        }

        fn open_paused(&self, source: &MediaSource, seconds: f64) -> Result<Option<i64>, String> {
            let mut observation = lock(&self.0.observation);
            observation.playback.paused = true;
            observation.playback.time_pos = Some(seconds);
            drop(observation);
            self.forward(
                &Command::Open {
                    source: source.clone(),
                    resume_from: Some(seconds),
                    audio_track: None,
                    subtitle_track: None,
                },
                0,
            )
        }

        fn forward_resolved_url(
            &self,
            resolved: &okp_core::url_resolver::ResolvedUrlStream,
            resume_from: Option<f64>,
            private: bool,
        ) -> Result<(Option<i64>, String), String> {
            let refused = lock(&self.0.refuse_with).take();
            let entry = refused.is_none().then(|| self.0.number_load()).flatten();
            lock(&self.0.isolated_opens).push(private);
            lock(&self.0.resolved_opens).push((resolved.clone(), resume_from));
            match refused {
                Some(message) => Err(message),
                None => Ok((entry, resolved.media_url.clone())),
            }
        }

        fn youtube_handoff_refusal(&self) -> Option<u16> {
            *lock(&self.0.youtube_refusal)
        }

        fn hold_at_end(&self, hold: bool) {
            lock(&self.0.end_holds).push(hold);
        }

        fn last_place(&self) -> Option<f64> {
            *lock(&self.0.last_place)
        }

        fn web_end(&self) -> WebEnd {
            *lock(&self.0.web_end)
        }

        fn broke_off(&self, _source: &PlaylistItem) -> bool {
            self.0.broke.load(Ordering::SeqCst)
        }

        fn start_again(&self) -> Result<(), String> {
            self.0.restarts.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn stop_for_resolution(&self) {
            self.0.stopped_for_resolution.fetch_add(1, Ordering::SeqCst);
            if let Some(on_stop) = lock(&self.0.on_resolution_stop).take() {
                on_stop();
            }
        }

        fn frame_step(&self, forward: bool, _request_id: u64) -> Result<(), String> {
            if let Some(message) = lock(&self.0.refuse_with).take() {
                return Err(message);
            }
            lock(&self.0.frame_steps).push(forward);
            Ok(())
        }

        fn toggle_ab_loop(&self) -> Result<okp_mpv::AbLoopState, String> {
            if let Some(message) = lock(&self.0.refuse_with).take() {
                return Err(message);
            }
            let next = {
                let obs = lock(&self.0.observation);
                let current = lock(&self.0.lagging_ab_loop).unwrap_or(obs.ab_loop);
                let current = AbLoopPoints::new(current.a, current.b);
                let pos = obs.playback.time_pos.unwrap_or(0.0);
                ab_loop::next_cycle_state(current, pos, obs.playback.duration)
            };
            let next = okp_mpv::AbLoopState {
                a: next.a,
                b: next.b,
            };
            self.0.write_ab_loop(next);
            Ok(next)
        }

        fn set_ab_loop(&self, start: f64, end: f64) -> Result<(), String> {
            self.0.write_ab_loop(okp_mpv::AbLoopState {
                a: Some(start),
                b: Some(end),
            });
            Ok(())
        }

        fn set_ab_loop_points(&self, a: Option<f64>, b: Option<f64>) -> Result<(), String> {
            lock(&self.0.observation).ab_loop = okp_mpv::AbLoopState { a, b };
            Ok(())
        }

        fn ab_loop_writes(&self) -> u64 {
            self.0.ab_loop_writes.load(Ordering::SeqCst)
        }

        fn clear_ab_loop(&self) -> Result<okp_mpv::AbLoopState, String> {
            // Synchronous readback only: the pump's cached report keeps
            // showing the previous endpoints until it publishes again.
            self.0.ab_loop_writes.fetch_add(1, Ordering::SeqCst);
            if let Some(engine) = &mut *lock(&self.0.lagging_ab_loop) {
                *engine = okp_mpv::AbLoopState::default();
            }
            Ok(okp_mpv::AbLoopState::default())
        }

        fn screenshot_raw(&self, include_subtitles: bool, request_id: u64) -> Result<(), String> {
            if let Some(message) = lock(&self.0.screenshot_refuse).clone() {
                return Err(message);
            }
            lock(&self.0.screenshots).push((include_subtitles, request_id));
            Ok(())
        }

        fn preload_jellyfin_subtitle(
            &self,
            path: &str,
            title: &str,
            language: &str,
        ) -> Result<(), String> {
            let file = (path.to_owned(), title.to_owned(), language.to_owned());
            lock(&self.0.preloaded_subtitles).push(file);
            Ok(())
        }

        fn subtitle_and_delay_now(&self) -> Option<(Option<i64>, f64)> {
            let meanwhile = lock(&self.0.on_question).take();
            if let Some(meanwhile) = meanwhile {
                meanwhile();
            }
            *lock(&self.0.subtitle_now)
        }

        fn subtitles_and_delay_now(&self) -> Option<([Option<i64>; 2], f64)> {
            let (first, delay) = self.subtitle_and_delay_now()?;
            Some((
                [first, lock(&self.0.observation).secondary_subtitle_id],
                delay,
            ))
        }

        fn select_secondary_subtitle(&self, id: Option<i64>) -> Result<(), String> {
            if self.0.refuse_second.load(Ordering::Acquire) {
                return Err("no second subtitle".to_owned());
            }
            if let Some(message) = lock(&self.0.refuse_with).take() {
                return Err(message);
            }
            lock(&self.0.secondary_subtitles).push(id);
            lock(&self.0.observation).secondary_subtitle_id = id;
            Ok(())
        }

        fn set_subtitle_style(&self, options: &[(&str, &str)]) -> Result<(), String> {
            if let Some(message) = lock(&self.0.refuse_with).take() {
                return Err(message);
            }
            lock(&self.0.subtitle_styles).push(
                options
                    .iter()
                    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                    .collect(),
            );
            Ok(())
        }

        fn expect_subtitles(&self, given: Option<okp_mpv::AskGiven>) {
            *lock(&self.0.expects) = given;
        }

        fn offers_subtitle_text_direction(&self) -> bool {
            !self.0.no_text_direction.load(Ordering::SeqCst)
        }

        fn set_subtitle_layout(&self, layout: okp_mpv::SubtitleLayout) -> Result<(), String> {
            if self.0.refuse_layout.load(Ordering::SeqCst) {
                return Err("refused".to_owned());
            }
            lock(&self.0.subtitle_layouts).push(layout);
            *lock(&self.0.layout_now) = Some(layout);
            Ok(())
        }

        fn set_subtitle_layout_beside(
            &self,
            layout: okp_mpv::SubtitleLayout,
            staying: SubtitlePlace,
            choosing: Option<i64>,
        ) -> Result<(), String> {
            let on = {
                let seen = lock(&self.0.observation);
                let second = seen.secondary_subtitle_id;
                let first = || {
                    let mut shown = seen
                        .tracks
                        .iter()
                        .filter(|it| it.kind == okp_mpv::TrackKind::Subtitle && it.selected);
                    shown.find(|it| Some(it.id) != second).map(|it| it.id)
                };
                match staying {
                    SubtitlePlace::First => lock(&self.0.asked_first).unwrap_or_else(first),
                    SubtitlePlace::Second => second,
                }
            };
            if let Some(id) = on.filter(|id| Some(*id) != choosing) {
                lock(&self.0.stayed).push((staying, id));
            }
            self.set_subtitle_layout(layout)
        }

        fn subtitle_layout(&self) -> okp_mpv::SubtitleLayout {
            let now = *lock(&self.0.layout_now);
            now.unwrap_or(okp_mpv::SubtitleLayout::FollowText)
        }

        fn set_subtitle_position(&self, position: f64) -> Result<(), String> {
            if let Some(message) = lock(&self.0.refuse_with).take() {
                return Err(message);
            }
            lock(&self.0.subtitle_positions).push(position);
            Ok(())
        }

        fn set_subtitle_language_preference(&self, languages: &str) -> Result<(), String> {
            if let Some(message) = lock(&self.0.refuse_with).take() {
                return Err(message);
            }
            lock(&self.0.subtitle_languages).push(languages.to_owned());
            Ok(())
        }

        fn set_external_subtitle_autoload(&self, enabled: bool) -> Result<(), String> {
            if let Some(message) = lock(&self.0.refuse_with).take() {
                return Err(message);
            }
            lock(&self.0.subtitle_autoloads).push(enabled);
            Ok(())
        }

        fn seek_subtitle_cue(&self, step: i32, _request_id: u64) -> Result<(), String> {
            if let Some(message) = lock(&self.0.refuse_with).take() {
                return Err(message);
            }
            lock(&self.0.subtitle_cue_steps).push(step);
            Ok(())
        }

        fn set_video_geometry(&self, geometry: VideoTransform) -> Result<(), String> {
            if let Some(message) = lock(&self.0.refuse_with).take() {
                return Err(message);
            }
            lock(&self.0.video_transforms).push(geometry);
            Ok(())
        }

        fn set_picture_adjustment(
            &self,
            adjustment: PictureAdjustment,
            value: f64,
        ) -> Result<(), String> {
            if let Some(message) = lock(&self.0.refuse_with).take() {
                return Err(message);
            }
            lock(&self.0.picture_adjustments).push((adjustment, value));
            Ok(())
        }

        fn set_hardware_decoder(&self, value: &str) -> Result<(), String> {
            lock(&self.0.decoder_requests).push(value.to_owned());
            Ok(())
        }

        fn observe(&self) -> Observation {
            self.0.observations.fetch_add(1, Ordering::SeqCst);
            lock(&self.0.observation).clone()
        }

        fn apply_audio_setting(
            &self,
            edit: &okp_core::settings_store::AudioSettingsEdit,
        ) -> Result<(), String> {
            lock(&self.0.audio_edits).push(edit.clone());
            if let Some(message) = lock(&self.0.audio_refuse).take() {
                return Err(message);
            }
            Ok(())
        }

        fn take_events(&self) -> Vec<EntryEvent> {
            std::mem::take(&mut *lock(&self.0.events))
        }

        fn inspect_media_info(&self) -> Option<(i64, okp_mpv::MediaInfo)> {
            lock(&self.0.media_info).clone()
        }

        fn set_listener(&self, listener: Option<ChangeListener>) {
            *lock(&self.0.listener) = listener;
        }

        fn render_create(&self, on_update: RenderUpdate) -> Result<(), String> {
            lock(&self.0.render_update).get_or_insert(on_update);
            Ok(())
        }

        fn render_update(&self) -> bool {
            self.0.frame_due.swap(false, Ordering::SeqCst)
        }

        fn render_report_swap(&self) -> u64 {
            self.0.swaps.fetch_add(1, Ordering::SeqCst) as u64 + 1
        }

        fn render_destroy(&self) {
            lock(&self.0.render_update).take();
        }

        fn supports_local_handoff(&self) -> bool {
            self.0.supports_local_handoff.load(Ordering::SeqCst)
        }

        fn poll_staged_handoff(&self) -> Option<crate::engine::StagedHandoffSnapshot> {
            lock(&self.0.staged_snapshot).clone()
        }

        fn poll_staged_selection(
            &self,
            _preserved: &PreservedPlaybackState,
        ) -> StagedSelectionPoll {
            lock(&self.0.staged_selection_poll)
                .clone()
                .unwrap_or(StagedSelectionPoll::Ready)
        }

        fn abort_staged_handoff(&self) {
            self.0.staged_aborted.fetch_add(1, Ordering::SeqCst);
        }

        fn commit_staged_cutover(&self, req: &LocalHandoffLoad) -> Result<Option<i64>, String> {
            let entry = self.0.number_load();
            lock(&self.0.staged_commits).push(req.clone());
            Ok(entry)
        }
    }

    impl Drop for FakeEngine {
        fn drop(&mut self) {
            self.0.dropped.store(true, Ordering::SeqCst);
        }
    }

    fn fake_session() -> (Session, Arc<FakeState>) {
        let state = Arc::new(FakeState::default());
        lock(&state.observation).playback.volume = Some(100.0);
        let session = Session::with_engine(Box::new(FakeEngine(Arc::clone(&state))));
        (session, state)
    }

    fn counting_wakeup(session: &Session) -> Arc<AtomicUsize> {
        let count = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&count);
        session.set_wakeup(Some(Box::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        })));
        count
    }

    /// What the fakes that must not time out give `yt-dlp`: more than
    /// [`WAIT_LIMIT`], and the most the resolver accepts.
    const UNHURRIED_RESOLVE_MS: u64 = 100_000;

    fn wait_for(mut condition: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + WAIT_LIMIT;
        while Instant::now() < deadline {
            if condition() {
                return true;
            }
            thread::sleep(Duration::from_millis(2));
        }
        condition()
    }

    /// Publish like the pump, then wait until the event thread has read it.
    fn publish_and_settle(engine: &FakeState, change: impl FnOnce(&mut Observation)) {
        let seen = engine.observations.load(Ordering::SeqCst);
        engine.publish(change, vec![]);
        assert!(
            wait_for(|| engine.observations.load(Ordering::SeqCst) > seen),
            "the event thread never processed the change"
        );
        // Let the pass that read it finish deciding whether to wake the shell.
        thread::sleep(Duration::from_millis(30));
    }

    fn open(path: &str) -> Command {
        Command::Open {
            source: MediaSource {
                kind: SourceKind::Local,
                location: path.to_owned(),
                path_bytes: None,
            },
            resume_from: None,
            audio_track: None,
            subtitle_track: None,
        }
    }

    fn loaded(engine: &FakeState, duration: f64) {
        engine.publish(
            |observation| observation.playback.duration = Some(duration),
            vec![MpvEvent::FileLoaded {
                video_dimensions: None,
            }],
        );
    }

    fn changes(events: &[Event]) -> Vec<SnapshotChange> {
        events
            .iter()
            .filter_map(|event| match event {
                Event::SnapshotChanged { changes } => Some(changes.clone()),
                _ => None,
            })
            .flatten()
            .collect()
    }

    #[test]
    fn enhanced_lyrics_only_return_word_cues_for_the_stage_query() {
        let dir = okp_test_fixtures::unique_temp_dir("okp-stage-query");
        let song = dir.path().join("stage.mp3");
        std::fs::write(&song, b"audio").unwrap();
        std::fs::write(
            song.with_extension("lrc"),
            "[00:01.30]<00:01>hello <00:01.50>hello <00:02>",
        )
        .unwrap();
        let (session, engine) = fake_session();
        assert!(matches!(
            session.dispatch(&open(song.to_str().unwrap())),
            DispatchResult::Accepted { .. }
        ));
        engine.publish(
            |obs| {
                obs.playback.duration = Some(5.0);
                obs.audio_metadata = Some(okp_mpv::AudioMetadata {
                    title: Some("Stage".to_owned()),
                    artist: None,
                    album: None,
                });
            },
            vec![MpvEvent::FileLoaded {
                video_dimensions: None,
            }],
        );
        let at = Some(1.1);
        assert!(wait_for(|| matches!(
            session.query(&Query::LyricsLookup { at }),
            QueryResult::LyricsLookup { lyrics } if !lyrics.lines.is_empty()
        )));
        let native = lock(&session.shared.state).lyrics.lookup_view(at);
        assert_eq!(native.lines[0].words.len(), 2);
        assert_eq!(native.lines[0].words[1].time_seconds, 1.5);
        let stage = serde_json::to_value(session.query(&Query::LyricsStage { at })).unwrap();
        let payload = &stage["lyrics_stage"]["lyrics"];
        assert_eq!(payload["lines"][0]["time_seconds"], 1.0);
        assert_eq!(payload["active_index"], 0);
        assert_eq!(payload["stage"][0]["word"]["length"], 5);

        // A prior Stage query must not affect the legacy v1 document or seek points.
        let old = serde_json::to_value(session.query(&Query::LyricsLookup { at })).unwrap();
        let payload = &old["lyrics_lookup"]["lyrics"];
        assert!(payload.get("stage").is_none());
        assert_eq!(payload["active_index"], serde_json::Value::Null);
        assert_eq!(
            payload["lines"],
            serde_json::json!([{"time_seconds": 1.3, "text": "hello hello", "is_gap": false}])
        );
    }

    #[test]
    fn the_engines_render_updates_reach_the_shell_until_the_context_is_destroyed() {
        let (session, engine) = fake_session();
        let fired = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&fired);
        session
            .render_create(Box::new(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            }))
            .expect("the fake engine renders");
        let fire = || {
            if let Some(on_update) = lock(&engine.render_update).as_ref() {
                on_update();
            }
        };

        fire();
        assert_eq!(fired.load(Ordering::SeqCst), 1);
        assert!(!session.render_update(), "no frame is due yet");
        engine.frame_due.store(true, Ordering::SeqCst);
        assert!(
            session.render_update(),
            "the engine's due frame is reported"
        );
        assert_eq!(
            session.render_report_swap(),
            1,
            "the engine's swap count comes back to the shell"
        );
        assert_eq!(session.render_report_swap(), 2);
        assert_eq!(engine.swaps.load(Ordering::SeqCst), 2);

        session.render_destroy();
        fire();
        assert_eq!(
            fired.load(Ordering::SeqCst),
            1,
            "a destroyed render context no longer wakes the shell"
        );
    }

    #[test]
    fn a_rejected_command_never_reaches_the_engine() {
        let (session, engine) = fake_session();
        for command in [
            Command::TogglePause {},
            Command::SetPaused { paused: true },
            Command::Seek {
                seconds: 5.0,
                mode: crate::protocol::SeekMode::Relative,
                precision: crate::protocol::SeekPrecision::Keyframe,
            },
            Command::SelectTrack {
                kind: TrackKind::Audio,
                id: Some(1),
            },
            Command::SetSubtitleDelay { seconds: 0.5 },
        ] {
            assert_eq!(
                session.dispatch(&command),
                DispatchResult::Rejected {
                    reason: RejectReason::NoActiveMedia,
                    message: RejectReason::NoActiveMedia.describe().to_owned(),
                },
                "{command:?}"
            );
        }
        assert_eq!(
            session.dispatch(&Command::Close {}),
            DispatchResult::NoOp {}
        );
        assert!(engine.forwarded().is_empty(), "{:?}", engine.forwarded());

        // The same commands go through once media is loaded.
        assert!(matches!(
            session.dispatch(&open("/media/a.mkv")),
            DispatchResult::Accepted { request_id: 1 }
        ));
        loaded(&engine, 10.0);
        assert!(wait_for(|| session.snapshot().status == Status::Playing));
        assert!(matches!(
            session.dispatch(&Command::TogglePause {}),
            DispatchResult::Accepted { request_id: 2 }
        ));
        assert_eq!(
            engine.forwarded(),
            vec![open("/media/a.mkv"), Command::SetPaused { paused: true }]
        );
    }

    #[test]
    fn video_click_dispatches_before_return_and_restores_either_state_on_double_click() {
        let (session, engine) = fake_session();
        session.dispatch(&open("/media/clip.mp4"));
        loaded(&engine, 10.0);
        assert!(wait_for(|| session.snapshot().status == Status::Playing));
        for paused in [false, true] {
            session.dispatch(&Command::SetPaused { paused });
            assert!(!session.video_click(1));
            assert_eq!(
                engine.forwarded().last(),
                Some(&Command::SetPaused { paused: !paused })
            );
            assert!(session.video_click(2));
            assert_eq!(
                engine.forwarded().last(),
                Some(&Command::SetPaused { paused })
            );
            let count = engine.forwarded().len();
            assert!(!session.video_click(3));
            assert_eq!(engine.forwarded().len(), count);
        }
    }

    #[test]
    fn video_click_does_not_undo_a_drag_reopen_or_failed_command() {
        let (session, engine) = fake_session();
        let reopen = || {
            session.dispatch(&open("/media/clip.mp4"));
            loaded(&engine, 10.0);
            assert!(wait_for(|| session.snapshot().status == Status::Playing));
        };
        let fullscreen_only = || {
            let before = engine.forwarded();
            assert!(session.video_click(2));
            assert_eq!(engine.forwarded(), before);
        };
        assert!(!session.video_click(1));
        fullscreen_only();
        reopen();
        assert!(!session.video_click(1));
        assert!(!session.video_click(0));
        fullscreen_only();
        assert!(!session.video_click(1));
        reopen();
        fullscreen_only();
        *lock(&engine.refuse_with) = Some("pause refused".to_owned());
        assert!(!session.video_click(1));
        fullscreen_only();
        assert!(wait_for(|| session.snapshot().status == Status::Playing));
        assert!(!session.video_click(1));
        let request_id = lock(&engine.forwarded).last().unwrap().1;
        engine.publish(
            |_| {},
            vec![MpvEvent::CommandReply {
                request_id,
                error: -12,
            }],
        );
        assert!(wait_for(|| session.snapshot().status == Status::Playing));
        fullscreen_only();
    }

    #[test]
    fn volume_nudges_reach_the_engine_as_levels_built_on_the_level_asked_for() {
        let (session, engine) = fake_session();
        assert!(wait_for(|| session.snapshot().volume == Some(100.0)));
        let nudge = |delta| session.dispatch(&Command::NudgeVolume { delta });

        // The engine has not reported either change yet: the second nudge still
        // builds on the first, so no step is lost.
        assert!(matches!(nudge(1.0), DispatchResult::Accepted { .. }));
        assert!(matches!(nudge(1.0), DispatchResult::Accepted { .. }));
        publish_and_settle(&engine, |observation| {
            observation.playback.volume = Some(102.0);
        });
        assert!(matches!(nudge(-5.0), DispatchResult::Accepted { .. }));
        assert!(matches!(nudge(40.0), DispatchResult::Accepted { .. }));
        assert_eq!(
            engine.forwarded(),
            [101.0, 102.0, 97.0, 130.0].map(|volume| Command::SetVolume { volume }),
            "nudges are clamped to the core's 0-130 % range"
        );

        assert_eq!(
            nudge(f64::INFINITY),
            DispatchResult::Rejected {
                reason: RejectReason::NotFinite,
                message: RejectReason::NotFinite.describe().to_owned(),
            }
        );
        assert_eq!(
            engine.forwarded().len(),
            4,
            "a refused nudge reaches nothing"
        );
    }

    #[test]
    fn toggle_mute_follows_the_core_mute_level_and_restores_the_level_before_it() {
        let (session, engine) = fake_session();
        assert!(wait_for(|| session.snapshot().volume == Some(100.0)));
        let accepted = |command: Command| {
            let reply = session.dispatch(&command);
            assert!(
                matches!(reply, DispatchResult::Accepted { .. }),
                "{command:?}: {reply:?}"
            );
        };
        accepted(Command::SetVolume { volume: 72.5 });
        // Faster than the engine reports: the second toggle builds on the first.
        accepted(Command::ToggleMute {});
        accepted(Command::ToggleMute {});
        // The slider dragged to 0 %: the button brings the sound back.
        accepted(Command::SetVolume { volume: 0.0 });
        publish_and_settle(&engine, |observation| {
            observation.playback.volume = Some(0.0);
        });
        accepted(Command::ToggleMute {});
        // Muted with the button, a nudge up is audible again.
        publish_and_settle(&engine, |observation| {
            observation.playback.volume = Some(72.5);
        });
        accepted(Command::ToggleMute {});
        accepted(Command::NudgeVolume { delta: 1.0 });
        assert_eq!(
            engine.forwarded(),
            [72.5, 0.0, 72.5, 0.0, 72.5, 0.0, 1.0].map(|volume| Command::SetVolume { volume })
        );
        assert!(!session.snapshot().mute, "libmpv's mute flag is left alone");

        // A client that set libmpv's mute flag: the first toggle clears it.
        accepted(Command::SetMute { muted: true });
        accepted(Command::ToggleMute {});
        assert_eq!(
            engine.forwarded()[7..],
            [
                Command::SetMute { muted: true },
                Command::SetMute { muted: false }
            ]
        );
        assert!(!session.snapshot().mute);
    }

    #[test]
    fn the_transport_query_projects_the_current_state() {
        let (session, engine) = fake_session();
        let transport = |query: &str| -> TransportView {
            let reply: crate::protocol::QueryReply =
                serde_json::from_str(&session.query_json(query)).expect("a query reply");
            match reply.result {
                QueryResult::Transport { transport } => transport,
                other => panic!("not a transport reply: {other:?}"),
            }
        };
        let idle = transport(r#"{"schema_version":1,"query":{"transport":{}}}"#);
        assert!(!idle.osc.revealed.visible, "no media, no controls");
        assert!(!idle.seekable);

        assert!(matches!(
            session.dispatch(&open("/media/a.mkv")),
            DispatchResult::Accepted { .. }
        ));
        loaded(&engine, 120.0);
        publish_and_settle(&engine, |observation| {
            observation.playback.time_pos = Some(45.5);
            observation.playback.cache_duration = Some(15.0);
        });
        assert!(wait_for(|| session.snapshot().time_pos == Some(45.5)));

        let now = transport(r#"{"schema_version":1,"query":{"transport":{"at":null}}}"#);
        assert_eq!(
            now,
            TransportView::project(&session.snapshot(), None),
            "the reply is the projection of the snapshot"
        );
        assert_eq!(
            (now.elapsed.as_str(), now.remaining.as_str()),
            ("00:45", "-01:14")
        );
        assert!(now.seekable);
        assert!(now.osc.auto_hide);
        assert_eq!(now.buffered, 60.5 / 120.0);

        let dragged = transport(r#"{"schema_version":1,"query":{"transport":{"at":90}}}"#);
        assert_eq!(
            (dragged.elapsed.as_str(), dragged.progress),
            ("01:30", 0.75)
        );
    }

    #[test]
    fn the_wakeup_fires_once_per_coalesced_batch() {
        let (session, engine) = fake_session();
        let wakeups = counting_wakeup(&session);
        assert!(wait_for(|| wakeups.load(Ordering::SeqCst) == 1));

        // More changes before the shell drains join the announced batch.
        for volume in [10.0, 20.0, 30.0] {
            publish_and_settle(&engine, |observation| {
                observation.playback.volume = Some(volume);
            });
        }
        assert_eq!(wakeups.load(Ordering::SeqCst), 1);

        // The initial 100 % and the three updates collapse into the latest value.
        assert_eq!(
            session.drain_events(),
            vec![Event::SnapshotChanged {
                changes: vec![SnapshotChange::Volume { value: Some(30.0) }],
            }]
        );

        // Draining re-arms it: the next change is a new batch with a new wakeup.
        engine.publish(
            |observation| observation.playback.volume = Some(40.0),
            vec![],
        );
        assert!(wait_for(|| wakeups.load(Ordering::SeqCst) == 2));
        thread::sleep(Duration::from_millis(30));
        assert_eq!(wakeups.load(Ordering::SeqCst), 2);
        assert_eq!(
            changes(&session.drain_events()),
            vec![SnapshotChange::Volume { value: Some(40.0) }]
        );
    }

    #[test]
    fn dropping_a_session_with_pending_events_stops_the_wakeup_and_the_engine() {
        let (session, engine) = fake_session();
        let wakeups = counting_wakeup(&session);
        assert!(matches!(
            session.dispatch(&open("/media/a.mkv")),
            DispatchResult::Accepted { .. }
        ));
        assert!(wait_for(|| wakeups.load(Ordering::SeqCst) == 1));
        engine.publish(
            |observation| observation.playback.volume = Some(5.0),
            vec![],
        );

        drop(session);
        assert!(
            engine.dropped.load(Ordering::SeqCst),
            "the engine shut down"
        );
        assert!(
            lock(&engine.listener).is_none(),
            "the engine listener is gone"
        );
        let after_drop = wakeups.load(Ordering::SeqCst);
        engine.publish(
            |observation| observation.playback.volume = Some(6.0),
            vec![],
        );
        thread::sleep(Duration::from_millis(30));
        assert_eq!(wakeups.load(Ordering::SeqCst), after_drop);
    }

    #[test]
    fn a_new_wakeup_learns_of_the_waiting_batch_and_the_old_one_goes_quiet() {
        let (session, engine) = fake_session();
        let first = counting_wakeup(&session);
        assert!(wait_for(|| first.load(Ordering::SeqCst) == 1));

        // The first batch is still undrained when the wakeup is replaced.
        let second = counting_wakeup(&session);
        assert!(
            wait_for(|| second.load(Ordering::SeqCst) == 1),
            "the new wakeup was not told about the waiting batch"
        );
        session.drain_events();
        engine.publish(
            |observation| observation.playback.volume = Some(7.0),
            vec![],
        );
        assert!(wait_for(|| second.load(Ordering::SeqCst) == 2));
        assert_eq!(first.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn tracks_chapters_and_media_facts_arrive_once_the_file_has_loaded() {
        let (session, engine) = fake_session();
        // The engine still describes the previous file while the new one opens.
        engine.publish(
            |observation| {
                observation.tracks = vec![okp_mpv::Track {
                    id: 9,
                    kind: okp_mpv::TrackKind::Audio,
                    selected: true,
                    external: false,
                    external_filename: None,
                    default: false,
                    forced: false,
                    hearing_impaired: false,
                    visual_impaired: false,
                    title: Some("stale".to_owned()),
                    lang: None,
                    codec: None,
                    audio_channels: None,
                }];
                observation.video = Some(VideoDimensions {
                    width: 4,
                    height: 3,
                });
            },
            vec![],
        );
        let _ = session.dispatch(&open("/media/film.mkv"));
        let opening = session.snapshot();
        assert_eq!(opening.status, Status::Opening);
        assert!(opening.tracks.is_empty(), "no stale tracks while opening");
        assert_eq!(opening.video, None);
        assert_eq!(opening.title.as_deref(), Some("film.mkv"));

        engine.publish(
            |observation| {
                observation.tracks = vec![
                    okp_mpv::Track {
                        id: 1,
                        kind: okp_mpv::TrackKind::Audio,
                        selected: true,
                        external: false,
                        external_filename: None,
                        default: true,
                        forced: false,
                        hearing_impaired: false,
                        visual_impaired: false,
                        title: None,
                        lang: Some("eng".to_owned()),
                        codec: Some("aac".to_owned()),
                        audio_channels: None,
                    },
                    okp_mpv::Track {
                        id: 1,
                        kind: okp_mpv::TrackKind::Subtitle,
                        selected: false,
                        external: true,
                        external_filename: Some("/media/film.srt".to_owned()),
                        default: false,
                        forced: false,
                        hearing_impaired: false,
                        visual_impaired: false,
                        title: None,
                        lang: None,
                        codec: Some("subrip".to_owned()),
                        audio_channels: None,
                    },
                ];
                observation.chapters = vec![Chapter {
                    index: 0,
                    time: 0.0,
                    title: Some("Intro".to_owned()),
                }];
                observation.video = Some(VideoDimensions {
                    width: 1920,
                    height: 800,
                });
                observation.title = Some("Film".to_owned());
                observation.playback.duration = Some(60.0);
                observation.playback.cache_duration = Some(12.5);
                observation.buffering = true;
            },
            vec![MpvEvent::FileLoaded {
                video_dimensions: None,
            }],
        );
        let wakeups = counting_wakeup(&session);
        assert!(wait_for(|| wakeups.load(Ordering::SeqCst) == 1));
        let mut state = opening;
        for change in changes(&session.drain_events()) {
            state.apply(&change);
        }
        assert_eq!(state.status, Status::Playing);
        assert_eq!(state.tracks.len(), 2);
        assert_eq!(state.tracks[1].kind, TrackKind::Subtitle);
        assert!(state.tracks[1].external);
        assert_eq!(state.chapters[0].title.as_deref(), Some("Intro"));
        assert_eq!(state.title.as_deref(), Some("Film"));
        assert_eq!(state.duration, Some(60.0));
        assert_eq!(state.cache_ahead, Some(12.5));
        assert!(state.buffering);
        let video = state.video.clone().expect("video geometry is reported");
        assert_eq!((video.width, video.height), (1920, 800));
        assert_eq!(video.display_aspect, 2.4);
        assert_eq!(state, session.snapshot(), "events and query agree");
    }

    #[test]
    fn a_stale_engine_report_does_not_undo_a_pause() {
        let (session, engine) = fake_session();
        let _ = session.dispatch(&open("/media/a.mkv"));
        loaded(&engine, 10.0);
        assert!(wait_for(|| session.snapshot().status == Status::Playing));

        let _ = session.dispatch(&Command::SetPaused { paused: true });
        // A pass from before the engine processed the pause still says playing.
        publish_and_settle(&engine, |observation| {
            observation.playback.time_pos = Some(1.0);
        });
        assert_eq!(session.snapshot().status, Status::Paused);

        // A change in the engine's own report does win.
        publish_and_settle(&engine, |observation| observation.playback.paused = true);
        publish_and_settle(&engine, |observation| observation.playback.paused = false);
        assert_eq!(session.snapshot().status, Status::Playing);
    }

    /// #1300: pause, then resume before the engine reports the pause. The late
    /// `paused` report must not show Paused again, and the engine is told the
    /// flag the core decided on rather than a relative cycle.
    #[test]
    fn a_late_pause_report_after_a_quick_resume_does_not_flip_the_status() {
        let (session, engine) = fake_session();
        let _ = session.dispatch(&open("/media/a.mkv"));
        loaded(&engine, 10.0);
        assert!(wait_for(|| session.snapshot().status == Status::Playing));

        let DispatchResult::Accepted { request_id: pause } =
            session.dispatch(&Command::TogglePause {})
        else {
            panic!("pause rejected")
        };
        let DispatchResult::Accepted { request_id: resume } =
            session.dispatch(&Command::TogglePause {})
        else {
            panic!("resume rejected")
        };
        assert_eq!(session.snapshot().status, Status::Playing);
        assert_eq!(
            engine.forwarded()[1..],
            [
                Command::SetPaused { paused: true },
                Command::SetPaused { paused: false },
            ]
        );

        // The engine has carried out only the pause so far.
        engine.publish(
            |observation| observation.playback.paused = true,
            vec![MpvEvent::CommandReply {
                request_id: pause,
                error: 0,
            }],
        );
        assert_eq!(session.snapshot().status, Status::Playing);

        // The resume lands.
        engine.publish(
            |observation| observation.playback.paused = false,
            vec![MpvEvent::CommandReply {
                request_id: resume,
                error: 0,
            }],
        );
        assert_eq!(session.snapshot().status, Status::Playing);

        // End of file with keep-open, a media key or mpv itself pausing applies
        // at once again.
        engine.publish(|observation| observation.playback.paused = true, vec![]);
        assert_eq!(session.snapshot().status, Status::Paused);
    }

    #[test]
    fn an_engine_pause_hidden_behind_a_resume_applies_once_the_resume_settles() {
        let (session, engine) = fake_session();
        let _ = session.dispatch(&open("/media/a.mkv"));
        loaded(&engine, 10.0);
        assert!(wait_for(|| session.snapshot().status == Status::Playing));
        let _ = session.dispatch(&Command::SetPaused { paused: true });
        publish_and_settle(&engine, |observation| observation.playback.paused = true);
        assert_eq!(session.snapshot().status, Status::Paused);

        let DispatchResult::Accepted { request_id: resume } =
            session.dispatch(&Command::TogglePause {})
        else {
            panic!("resume rejected")
        };
        assert_eq!(session.snapshot().status, Status::Playing);
        // The engine resumed and paused again on its own before the pump read the
        // flag: its report never changes, only the reply arrives.
        engine.publish(
            |_| {},
            vec![MpvEvent::CommandReply {
                request_id: resume,
                error: 0,
            }],
        );
        assert_eq!(session.snapshot().status, Status::Paused);
    }

    #[test]
    fn an_engine_refusal_answers_failed_and_ends_the_load_with_an_error_event() {
        let (session, engine) = fake_session();
        *lock(&engine.refuse_with) = Some("loadfile refused".to_owned());
        let reply = session.dispatch(&open("/media/a.mkv"));
        assert_eq!(
            reply,
            DispatchResult::Failed {
                request_id: 1,
                message: "loadfile refused".to_owned(),
            }
        );
        let snapshot = session.snapshot();
        assert_eq!(snapshot.status, Status::Ended);
        assert_eq!(snapshot.end_reason, Some(EndReason::Error));
        let events = session.drain_events();
        assert!(events.contains(&Event::Error {
            kind: ErrorKind::LoadFailed,
            message: "loadfile refused".to_owned(),
            request_id: Some(1),
        }));
    }

    #[test]
    fn asynchronous_failures_and_shutdown_become_events() {
        let (session, engine) = fake_session();
        let _ = session.dispatch(&open("/media/a.mkv"));
        loaded(&engine, 10.0);
        engine.publish(
            |_| {},
            vec![
                MpvEvent::CommandReply {
                    request_id: 1,
                    error: -12,
                },
                // A failure of a source the user already replaced is dropped.
                MpvEvent::EndFile {
                    reason: EndFileReason::Error(-13),
                    path: Some("/media/old.mkv".to_owned()),
                    diagnostic_messages: vec![],
                    last_duration: None,
                },
                MpvEvent::Shutdown,
            ],
        );
        // A query folds in the engine's report on the calling thread.
        assert_eq!(session.snapshot().end_reason, Some(EndReason::Quit));
        let events = session.drain_events();
        let errors: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                Event::Error {
                    kind, request_id, ..
                } => Some((*kind, *request_id)),
                _ => None,
            })
            .collect();
        assert_eq!(errors, vec![(ErrorKind::CommandFailed, Some(1))]);
        assert_eq!(events.last(), Some(&Event::Shutdown {}));
    }

    fn ended(reason: EndFileReason) -> MpvEvent {
        MpvEvent::EndFile {
            reason,
            path: None,
            diagnostic_messages: vec![],
            last_duration: None,
        }
    }

    fn file_loaded() -> MpvEvent {
        MpvEvent::FileLoaded {
            video_dimensions: None,
        }
    }

    /// Every status the drained events step through, in order.
    fn statuses_of(events: &[Event]) -> Vec<Status> {
        changes(events)
            .into_iter()
            .filter_map(|change| match change {
                SnapshotChange::Status { value } => Some(value),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn media_information_hides_a_late_snapshot_even_after_the_new_file_loaded() {
        let (session, engine) = fake_session();
        engine.report_loads.store(true, Ordering::SeqCst);
        let store_info = |entry, container| {
            let mut file = okp_mpv::InfoSection::new("File");
            file.add("Container", container);
            *lock(&engine.media_info) = Some((
                entry,
                okp_mpv::MediaInfo {
                    title: String::new(),
                    path: None,
                    sections: vec![file],
                    tracks: vec![],
                },
            ));
        };
        let query = || match session.query(&Query::MediaInformation {
            app_build: String::new(),
            platform: String::new(),
        }) {
            QueryResult::MediaInformation {
                source_generation,
                information,
                ..
            } => (source_generation, information),
            other => panic!("expected media information: {other:?}"),
        };

        assert!(query().1.is_none());
        let _ = session.dispatch(&open("/media/a.mkv"));
        store_info(1, "Matroska (MKV)");
        engine.publish_for_loads(|_| {}, vec![(file_loaded(), Some(1))]);
        let (first_generation, first) = query();
        assert_eq!(first.unwrap().title, "a.mkv");

        let _ = session.dispatch(&open("/media/b.wav"));
        assert!(query().1.is_none());
        engine.publish_for_loads(|_| {}, vec![(file_loaded(), Some(2))]);
        let (second_generation, late) = query();
        assert_ne!(second_generation, first_generation);
        assert!(
            late.is_none(),
            "new media inherited the previous entry: {late:?}"
        );

        store_info(2, "WAV");
        let second = query().1.unwrap();
        assert_eq!(second.title, "b.wav");
        assert_eq!(second.streams[0].rows[0].value, "WAV");
        assert_eq!(second.path.as_deref(), Some("/media/b.wav"));

        let _ = session.dispatch(&Command::Close {});
        assert!(query().1.is_none());
    }

    #[test]
    fn late_events_of_a_replaced_load_leave_the_new_one_opening() {
        let (session, engine) = fake_session();
        engine.report_loads.store(true, Ordering::SeqCst);
        let _ = session.dispatch(&open("/media/a.mkv"));
        engine.publish_for_loads(|_| {}, vec![(file_loaded(), Some(1))]);
        assert!(wait_for(|| session.snapshot().status == Status::Playing));
        session.drain_events();

        let _ = session.dispatch(&open("/media/b.mkv"));
        // The first file stops, and even fails, after the second open; its path
        // is read late, so it names nothing or the new file.
        engine.publish_for_loads(
            |_| {},
            vec![
                (ended(EndFileReason::Stop), Some(1)),
                (file_loaded(), Some(1)),
                (ended(EndFileReason::Error(-13)), Some(1)),
            ],
        );
        let snapshot = session.snapshot();
        assert_eq!(snapshot.status, Status::Opening);
        assert_eq!(snapshot.end_reason, None);
        let events = session.drain_events();
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::Error { .. })),
            "{events:?}"
        );
        assert_eq!(statuses_of(&events), vec![Status::Opening]);

        engine.publish_for_loads(|_| {}, vec![(file_loaded(), Some(2))]);
        assert!(wait_for(|| session.snapshot().status == Status::Playing));
    }

    #[test]
    fn without_load_ids_only_a_failure_ends_an_opening_load() {
        let (session, engine) = fake_session();
        let _ = session.dispatch(&open("/media/a.mkv"));
        loaded(&engine, 10.0);
        assert!(wait_for(|| session.snapshot().status == Status::Playing));
        session.drain_events();

        let _ = session.dispatch(&open("/media/b.mkv"));
        engine.publish(|_| {}, vec![ended(EndFileReason::Stop)]);
        assert_eq!(session.snapshot().status, Status::Opening);
        assert_eq!(statuses_of(&session.drain_events()), vec![Status::Opening]);

        // The new file failing still ends the load.
        engine.publish(|_| {}, vec![ended(EndFileReason::Error(-13))]);
        let snapshot = session.snapshot();
        assert_eq!(snapshot.status, Status::Ended);
        assert_eq!(snapshot.end_reason, Some(EndReason::Error));
    }

    #[test]
    fn an_opens_tracks_are_selected_after_load_only_if_the_file_has_them() {
        let (session, engine) = fake_session();
        let _ = session.dispatch(&Command::Open {
            source: MediaSource {
                kind: SourceKind::Local,
                location: "/media/film.mkv".to_owned(),
                path_bytes: None,
            },
            resume_from: None,
            audio_track: Some(2),
            subtitle_track: Some(5),
        });
        let audio = |id| okp_mpv::Track {
            id,
            kind: okp_mpv::TrackKind::Audio,
            selected: id == 1,
            external: false,
            external_filename: None,
            default: id == 1,
            forced: false,
            hearing_impaired: false,
            visual_impaired: false,
            title: None,
            lang: None,
            codec: None,
            audio_channels: None,
        };
        engine.publish(
            |observation| observation.tracks = vec![audio(1), audio(2)],
            vec![file_loaded()],
        );
        assert!(wait_for(|| session.snapshot().status == Status::Playing));
        assert_eq!(
            engine.forwarded()[1..],
            [Command::SelectTrack {
                kind: TrackKind::Audio,
                id: Some(2),
            }],
            "only the audio track the file has is selected"
        );
        // The choice belongs to that load: a later report does not repeat it.
        publish_and_settle(&engine, |observation| {
            observation.playback.time_pos = Some(1.0);
        });
        assert_eq!(engine.forwarded().len(), 2);
    }

    const SCREEN: crate::protocol::WindowRect = crate::protocol::WindowRect {
        x: 0,
        y: 0,
        width: 1512,
        height: 945,
    };

    fn initial_fit(session: &Session) -> Option<crate::protocol::WindowRect> {
        match session.query(&Query::InitialWindowFit {
            backing_scale: 1.0,
            visible_frame: SCREEN,
            min_size: None,
            chrome: None,
        }) {
            QueryResult::WindowFit { frame } => frame,
            other => panic!("not a fit: {other:?}"),
        }
    }

    fn fitted(width: i32, height: i32) -> Option<crate::protocol::WindowRect> {
        window::fit_window(
            crate::protocol::WindowSize { width, height },
            1.0,
            SCREEN,
            None,
            None,
        )
    }

    /// Load the current open with a video of `width` by `height` and wait until
    /// the session reports it playing.
    fn loaded_with_video(session: &Session, engine: &FakeState, width: i32, height: i32) {
        engine.publish(
            |observation| {
                observation.video = Some(VideoDimensions { width, height });
                observation.playback.duration = Some(60.0);
            },
            vec![file_loaded()],
        );
        assert!(wait_for(|| {
            let snapshot = session.snapshot();
            snapshot.status == Status::Playing
                && snapshot
                    .video
                    .is_some_and(|video| (video.width, video.height) == (width, height))
        }));
    }

    #[test]
    fn each_open_is_owed_one_initial_fit_to_its_own_video_size() {
        let (session, engine) = fake_session();
        assert_eq!(initial_fit(&session), None, "nothing is open");

        let _ = session.dispatch(&open("/media/film.mkv"));
        assert_eq!(initial_fit(&session), None, "the size is not known yet");
        loaded_with_video(&session, &engine, 1920, 800);
        assert_eq!(initial_fit(&session), fitted(1920, 800));
        assert_eq!(initial_fit(&session), None, "the fit is taken once");

        // The engine still reports the film while the portrait clip opens, and
        // the session folds that report in (the snapshot query refreshes).
        let _ = session.dispatch(&open("/media/portrait.mp4"));
        let opening = session.snapshot();
        assert_eq!((opening.status, opening.video), (Status::Opening, None));
        assert_eq!(
            initial_fit(&session),
            None,
            "the film's size is no fit for the clip"
        );
        loaded_with_video(&session, &engine, 1080, 1920);
        assert_eq!(initial_fit(&session), fitted(1080, 1920));
    }

    /// #1179: a rotated phone video is first reported as its stored landscape
    /// frame and only then upright. The shell that asks for the fit after the
    /// snapshot shows the upright size gets an upright window, whatever the
    /// order of opens before it; landscape sources stay landscape.
    #[test]
    fn a_rotated_video_reported_landscape_first_is_fitted_to_its_upright_size() {
        let (session, engine) = fake_session();
        for (open_index, portrait) in [
            true, false, true, true, false, true, false, true, true, true,
        ]
        .into_iter()
        .enumerate()
        {
            let _ = session.dispatch(&open(if portrait {
                "/media/phone.mov"
            } else {
                "/media/film.mp4"
            }));
            if portrait {
                // The container's size before the first frame carries its rotation.
                loaded_with_video(&session, &engine, 3840, 2160);
                publish_and_settle(&engine, |observation| {
                    observation.video = Some(VideoDimensions {
                        width: 2160,
                        height: 3840,
                    });
                });
                let video = session.snapshot().video.expect("a loaded video");
                assert_eq!((video.width, video.height), (2160, 3840));
                assert_eq!(
                    initial_fit(&session),
                    fitted(2160, 3840),
                    "open {open_index}: the fit follows the upright size the snapshot shows"
                );
            } else {
                loaded_with_video(&session, &engine, 1920, 1080);
                assert_eq!(
                    initial_fit(&session),
                    fitted(1920, 1080),
                    "open {open_index}: a landscape source stays landscape"
                );
            }
            assert_eq!(initial_fit(&session), None, "the fit is taken once");
            // A later resize of the stream never refits the window.
            publish_and_settle(&engine, |observation| {
                observation.video = Some(VideoDimensions {
                    width: 640,
                    height: 360,
                });
            });
            assert_eq!(initial_fit(&session), None);
        }
    }

    #[test]
    fn a_fit_still_owed_when_the_next_source_opens_or_the_source_closes_is_dropped() {
        let (session, engine) = fake_session();
        let _ = session.dispatch(&open("/media/film.mkv"));
        loaded_with_video(&session, &engine, 1920, 800);
        // The shell has not asked yet when the next file opens.
        let _ = session.dispatch(&open("/media/portrait.mp4"));
        assert_eq!(session.snapshot().status, Status::Opening);
        assert_eq!(initial_fit(&session), None);
        loaded_with_video(&session, &engine, 1080, 1920);
        assert_eq!(initial_fit(&session), fitted(1080, 1920));

        let _ = session.dispatch(&open("/media/film.mkv"));
        loaded_with_video(&session, &engine, 1920, 800);
        assert_eq!(
            session.dispatch(&Command::Close {}),
            DispatchResult::Accepted { request_id: 4 }
        );
        assert_eq!(
            initial_fit(&session),
            None,
            "a closed source is owed nothing"
        );
    }

    #[test]
    fn mute_is_owned_by_the_session_and_forwarded() {
        let (session, engine) = fake_session();
        assert!(matches!(
            session.dispatch(&Command::SetMute { muted: true }),
            DispatchResult::Accepted { .. }
        ));
        assert!(session.snapshot().mute);
        assert_eq!(engine.forwarded(), vec![Command::SetMute { muted: true }]);
    }

    #[test]
    fn an_engine_that_starts_muted_shows_muted_until_it_reports_otherwise() {
        let state = Arc::new(FakeState::default());
        {
            let mut observation = lock(&state.observation);
            observation.playback.volume = Some(100.0);
            // `--start-muted` sets libmpv's mute option before any media.
            observation.playback.mute = true;
        }
        let session = Session::with_engine(Box::new(FakeEngine(Arc::clone(&state))));
        assert!(
            wait_for(|| session.snapshot().mute),
            "the first report shows muted"
        );

        // Reports that leave the flag alone keep it.
        publish_and_settle(&state, |observation| {
            observation.playback.volume = Some(90.0);
        });
        assert!(session.snapshot().mute);

        // The first toggle clears libmpv's flag, and the report agrees.
        assert!(matches!(
            session.dispatch(&Command::ToggleMute {}),
            DispatchResult::Accepted { .. }
        ));
        assert!(!session.snapshot().mute);
        publish_and_settle(&state, |_| {});
        assert!(!session.snapshot().mute);
        assert_eq!(state.forwarded(), vec![Command::SetMute { muted: false }]);

        // A mute libmpv turned on by itself shows too.
        publish_and_settle(&state, |observation| observation.playback.mute = true);
        assert!(session.snapshot().mute);
    }

    #[test]
    fn json_documents_are_checked_before_dispatch() {
        let (session, engine) = fake_session();
        let reply = session.dispatch_json(r#"{"schema_version":1,"command":{"set_volume":{}}}"#);
        assert!(reply.contains(r#""reason":"malformed""#), "{reply}");
        let reply = session.dispatch_json(r#"{"schema_version":9,"command":{"close":{}}}"#);
        assert!(
            reply.contains(r#""reason":"unsupported_schema_version""#),
            "{reply}"
        );
        assert!(engine.forwarded().is_empty());

        let reply = session
            .dispatch_json(r#"{"schema_version":1,"command":{"set_volume":{"volume":55.0}}}"#);
        assert_eq!(
            reply,
            r#"{"schema_version":1,"result":{"accepted":{"request_id":1}}}"#
        );
    }

    #[test]
    fn a_config_needs_absolute_directories_and_the_current_schema() {
        let root = if cfg!(windows) { "C:/" } else { "/" };
        let mut config = SessionConfig {
            schema_version: SCHEMA_VERSION,
            app: okp_core::app::AppIdentity {
                name: "OK Player".to_owned(),
                platform: okp_core::app::Platform::MacOs,
            },
            data_dir: format!("{root}data").into(),
            config_dir: "relative/config".into(),
            cache_dir: format!("{root}cache").into(),
            hwdec: None,
            mpv_options: Vec::new(),
            shell_commands: Vec::new(),
        };
        assert_eq!(
            validate_config(&config),
            Err("config_dir must be an absolute path".to_owned())
        );
        config.config_dir = format!("{root}config").into();
        assert_eq!(validate_config(&config), Ok(()));
        config.schema_version = 2;
        assert!(validate_config(&config).is_err());
    }

    fn invoke(id: &str) -> Command {
        Command::InvokeCommand { id: id.to_owned() }
    }

    fn registry_row(session: &Session, id: &str) -> crate::protocol::RegistryCommand {
        let QueryResult::CommandRegistry { commands } = session.query(&Query::CommandRegistry {
            fullscreen: false,
            mini_player: false,
        }) else {
            panic!("the registry query answers with the registry");
        };
        commands
            .into_iter()
            .find(|command| command.id == id)
            .expect("the command is in the registry")
    }

    #[test]
    fn invoked_registry_commands_run_through_the_session_or_go_back_to_the_shell() {
        let (mut session, engine) = fake_session();
        session.commands = Mutex::new(
            CommandRegistry::new(okp_core::app::Platform::MacOs, &["open-file".to_owned()])
                .expect("open-file is a registry command"),
        );

        // Refused invocations reach nothing.
        for (id, expected) in [
            ("open-url", RejectReason::Unavailable),
            ("eject", RejectReason::UnknownCommand),
        ] {
            let reply = session.dispatch(&invoke(id));
            assert!(
                matches!(reply, DispatchResult::Rejected { reason, .. } if reason == expected),
                "{id}: {reply:?}"
            );
        }
        // A command the shell carries out goes back to it.
        assert_eq!(
            session.dispatch(&invoke("open-file")),
            DispatchResult::Perform {}
        );
        // A session command is validated like any other: nothing to pause yet.
        assert_eq!(
            session.dispatch(&invoke("play-pause")),
            rejected(RejectReason::NoActiveMedia)
        );
        assert!(engine.forwarded().is_empty(), "{:?}", engine.forwarded());

        // Mute works without media: the level goes to 0, which shows checked once
        // libmpv reports it, and the next one brings the level back.
        assert!(!registry_row(&session, "mute").checked);
        assert!(matches!(
            session.dispatch(&invoke("mute")),
            DispatchResult::Accepted { .. }
        ));
        publish_and_settle(&engine, |observation| {
            observation.playback.volume = Some(0.0);
        });
        assert!(registry_row(&session, "mute").checked);
        let reply = session
            .dispatch_json(r#"{"schema_version":1,"command":{"invoke_command":{"id":"mute"}}}"#);
        assert!(reply.contains(r#""accepted""#), "{reply}");
        publish_and_settle(&engine, |observation| {
            observation.playback.volume = Some(100.0);
        });
        assert!(!registry_row(&session, "mute").checked);
        assert!(matches!(
            session.dispatch(&invoke("volume-up")),
            DispatchResult::Accepted { .. }
        ));
        assert_eq!(
            engine.forwarded(),
            [0.0, 100.0, 105.0].map(|volume| Command::SetVolume { volume })
        );

        // Once media plays, play-pause is enabled and pauses it.
        assert!(!registry_row(&session, "play-pause").enabled);
        let _ = session.dispatch(&open("/media/a.mkv"));
        loaded(&engine, 10.0);
        assert!(wait_for(|| session.snapshot().status == Status::Playing));
        assert!(registry_row(&session, "play-pause").enabled);
        assert!(matches!(
            session.dispatch(&invoke("play-pause")),
            DispatchResult::Accepted { .. }
        ));
        assert_eq!(session.snapshot().status, Status::Paused);
        assert_eq!(
            engine.forwarded().last(),
            Some(&Command::SetPaused { paused: true })
        );
    }

    #[test]
    fn the_mute_command_and_the_transport_mute_button_share_one_mute() {
        let (session, engine) = fake_session();
        assert!(wait_for(|| session.snapshot().volume == Some(100.0)));
        let accepted = |command: Command| {
            let reply = session.dispatch(&command);
            assert!(
                matches!(reply, DispatchResult::Accepted { .. }),
                "{command:?}: {reply:?}"
            );
        };
        let report = |level| {
            publish_and_settle(&engine, |observation| {
                observation.playback.volume = Some(level);
            });
        };
        let checked = || registry_row(&session, "mute").checked;

        accepted(Command::SetVolume { volume: 70.0 });
        report(70.0);
        // The button mutes: the menu shows it, and M brings the level back.
        accepted(Command::ToggleMute {});
        report(0.0);
        assert!(checked(), "the button's mute is checked in the menu");
        accepted(invoke("mute"));
        report(70.0);
        assert!(!checked());
        // M mutes, and the button brings the level back.
        accepted(invoke("mute"));
        report(0.0);
        assert!(checked());
        accepted(Command::ToggleMute {});
        assert_eq!(
            engine.forwarded(),
            [70.0, 0.0, 70.0, 0.0, 70.0].map(|volume| Command::SetVolume { volume })
        );

        // libmpv's own mute flag is checked too, and M clears it first.
        report(70.0);
        accepted(Command::SetMute { muted: true });
        assert!(checked());
        accepted(invoke("mute"));
        assert_eq!(
            engine.forwarded()[5..],
            [
                Command::SetMute { muted: true },
                Command::SetMute { muted: false }
            ]
        );
        assert!(!checked());
    }

    #[test]
    fn volume_keys_pressed_faster_than_the_engine_reports_all_count() {
        let (session, engine) = fake_session();
        assert!(wait_for(|| session.snapshot().volume == Some(100.0)));
        // A held Up: libmpv has reported none of the steps yet.
        for id in ["volume-up", "volume-up", "volume-down", "volume-up"] {
            assert!(
                matches!(
                    session.dispatch(&invoke(id)),
                    DispatchResult::Accepted { .. }
                ),
                "{id}"
            );
        }
        assert_eq!(
            engine.forwarded(),
            [105.0, 110.0, 105.0, 110.0].map(|volume| Command::SetVolume { volume })
        );
    }

    #[test]
    fn macos_speed_shortcuts_build_on_unreported_menu_and_keyboard_changes() {
        let (mut session, engine) = fake_session();
        session.commands =
            Mutex::new(CommandRegistry::new(okp_core::app::Platform::MacOs, &[]).unwrap());
        let _ = session.dispatch(&open("/media/film.mkv"));
        loaded(&engine, 60.0);
        assert!(wait_for(|| session.snapshot().status == Status::Playing));
        let before = engine.forwarded().len();

        // An off-menu speed, followed by a held key before the engine catches up.
        let _ = session.dispatch(&Command::SetSpeed { speed: 1.1 });
        for id in ["speed-up", "speed-up", "speed-up"] {
            assert!(matches!(
                session.dispatch(&invoke(id)),
                DispatchResult::Accepted { .. }
            ));
        }
        assert_eq!(
            session.dispatch(&invoke("speed-up")),
            DispatchResult::NoOp {}
        );
        let _ = session.dispatch(&invoke("speed-down"));
        assert_eq!(
            engine.forwarded()[before..],
            [1.1, 1.25, 1.5, 2.0, 1.5].map(|speed| Command::SetSpeed { speed })
        );

        // After acknowledgement, a change from outside the shortcut handler wins.
        publish_and_settle(&engine, |report| report.playback.speed = Some(1.5));
        publish_and_settle(&engine, |report| report.playback.speed = Some(0.9));
        let _ = session.dispatch(&invoke("speed-down"));
        assert_eq!(
            engine.forwarded().last(),
            Some(&Command::SetSpeed { speed: 0.75 })
        );
        assert_eq!(session.snapshot().status, Status::Playing);
    }

    #[test]
    fn the_registry_enables_a_session_command_exactly_when_invoking_it_is_accepted() {
        fn play(session: &Session, engine: &FakeState) {
            let _ = session.dispatch(&open("/media/a.mkv"));
            loaded(engine, 10.0);
            assert!(wait_for(|| session.snapshot().status == Status::Playing));
        }
        /// Bring a fresh session to one state.
        type Reach = fn(&Session, &FakeState);
        // Each state the session can be in. The source stays set while opening
        // and after either kind of end.
        let states: [(&str, Reach); 6] = [
            ("idle", |_, _| {}),
            ("opening", |session, _| {
                let _ = session.dispatch(&open("/media/a.mkv"));
            }),
            ("playing", play),
            ("paused", |session, engine| {
                play(session, engine);
                let _ = session.dispatch(&Command::SetPaused { paused: true });
                assert_eq!(session.snapshot().status, Status::Paused);
            }),
            ("ended", |session, engine| {
                play(session, engine);
                engine.publish(|_| {}, vec![ended(EndFileReason::Eof)]);
                assert!(wait_for(|| session.snapshot().status == Status::Ended));
            }),
            ("failed to load", |session, engine| {
                *lock(&engine.refuse_with) = Some("loadfile refused".to_owned());
                let _ = session.dispatch(&open("/media/a.mkv"));
                assert_eq!(session.snapshot().status, Status::Ended);
            }),
        ];
        for (state, reach) in states {
            for &id in crate::commands::SESSION_COMMANDS {
                let (session, engine) = fake_session();
                reach(&session, &engine);
                let enabled = registry_row(&session, id).enabled;
                let reply = session.dispatch(&invoke(id));
                assert_eq!(
                    enabled,
                    matches!(reply, DispatchResult::Accepted { .. }),
                    "{id} while {state}: {reply:?}"
                );
            }
        }
    }

    mod audio_device_hold;
    mod audio_settings;
    /// Chapters and persistent bookmarks through the session.
    mod chapters;
    /// Clip export eligibility, execution, cancellation, and duration verification.
    mod clip_export;
    mod karaoke_quit;
    /// The open panel's types and the plan for opened paths, through the session.
    mod open_paths;
    /// The playlist through the session: folder scans, auto-advance, commands.
    mod playlist;
    mod relaunch;
    mod repeat_round;
    /// Asynchronous Save Video download, staging, cancellation, and privacy.
    mod save_video;
    /// Clean/subtitled screenshots, clipboard capture, and screenshot settings.
    mod screenshots;
    /// Seek details, hover preview scheduling, and A-B loop through the session.
    mod seek_details;
    /// The status surface and notices through the session.
    mod status;
    /// Subtitle settings, secondary tracks, cue navigation, search, and providers.
    mod subtitles;
    /// The track menus, the subtitle delay and size through the session.
    mod tracks;
    mod video_settings;

    #[cfg(unix)]
    mod url_resolver_session_tests {
        use super::*;
        use crate::history::{HistoryQuery, HistoryQueryResult};
        use crate::protocol::{OpenUrlPlan, UrlResolverMode};
        use crate::status::StatusSurface;
        use std::fs;
        use std::path::{Path, PathBuf};
        use std::sync::atomic::AtomicU64;

        struct TestDir(PathBuf);

        impl TestDir {
            fn new() -> Self {
                static COUNTER: AtomicU64 = AtomicU64::new(0);
                let id = COUNTER.fetch_add(1, Ordering::Relaxed);
                let path = std::env::temp_dir()
                    .join(format!("okp-session-url-test-{}-{id}", std::process::id()));
                fs::create_dir_all(&path).expect("create test tempdir");
                Self(path)
            }

            fn path(&self) -> &Path {
                &self.0
            }
        }

        impl Drop for TestDir {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        /// The fake records each invocation's arguments in
        /// [`fake_invocations`] before it runs `script`, so a failed wait can
        /// tell whether the executable started at all.
        fn write_fake_yt_dlp(dir: &Path, script: &str) -> String {
            let path = dir.join("fake-yt-dlp");
            let invocations = dir.join(FAKE_INVOCATIONS);
            okp_test_fixtures::write_executable(
                &path,
                format!(
                    "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n{script}\n",
                    invocations.display()
                ),
            );
            path.to_string_lossy().into_owned()
        }

        const FAKE_INVOCATIONS: &str = "fake-yt-dlp.invocations";

        fn fake_invocations(dir: &Path) -> String {
            fs::read_to_string(dir.join(FAKE_INVOCATIONS))
                .unwrap_or_else(|_| "<the fake yt-dlp never started>".to_owned())
        }

        /// Wait until the resolver hands a stream to the engine. On a timeout
        /// panic with what the resolver did instead (#1220): the session
        /// status, its status surface (a failure card names the resolver
        /// error) and the fake's invocations.
        fn wait_for_resolved_open(session: &Session, engine: &FakeState, dir: &Path) {
            if wait_for(|| !lock(&engine.resolved_opens).is_empty()) {
                return;
            }
            let snapshot = session.snapshot();
            let surface = session.query(&Query::StatusSurface {});
            panic!(
                "the engine received no resolved stream within the wait\n\
                 status: {:?}\nsource: {:?}\nstatus surface: {surface:?}\n\
                 fake yt-dlp invocations:\n{}",
                snapshot.status,
                snapshot.source.as_ref().map(|source| &source.location),
                fake_invocations(dir),
            );
        }

        fn open_url_cmd(url: &str) -> Command {
            Command::Open {
                source: MediaSource {
                    kind: SourceKind::Url,
                    location: url.to_owned(),
                    path_bytes: None,
                },
                resume_from: None,
                audio_track: None,
                subtitle_track: None,
            }
        }

        fn configure_web_access(session: &Session, fake: &str) {
            struct Offline;
            impl okp_core::managed_tools::ReleaseSource for Offline {
                fn fetch(&self, _: &str, _: &str, _: u64) -> std::io::Result<Vec<u8>> {
                    Err(std::io::Error::other("offline"))
                }
            }
            assert_eq!(
                session.dispatch(&Command::ConfigureUrlResolver {
                    mode: UrlResolverMode::System,
                    executable: None,
                    timeout_ms: Some(UNHURRIED_RESOLVE_MS),
                }),
                DispatchResult::Applied {}
            );
            let data = Path::new(fake).parent().unwrap();
            let tool = data.join("tools/yt-dlp");
            fs::create_dir_all(&tool).unwrap();
            fs::copy(fake, tool.join("yt-dlp")).unwrap();
            {
                let mut state = lock(&session.shared.state);
                state.url_resolver.set_data_dir(Some(data.to_owned()));
                state.url_resolver.set_release_source(Arc::new(Offline));
            }
            assert_eq!(
                session.dispatch(&Command::YoutubeAccess {
                    action: crate::youtube_access::YoutubeAccessAction::Configure {
                        web_view: true,
                        managed_yt_dlp: true,
                    }
                }),
                DispatchResult::Applied {}
            );
            lock(&session.shared.state)
                .url_resolver
                .wait_for_managed_update();
        }

        #[test]
        fn connected_account_expiry_notifies_once_and_points_to_settings_on_a_bot_check() {
            use crate::youtube_access::{YoutubeAccessAction, YoutubeAccessEvent};
            let dir = TestDir::new();
            let fake = write_fake_yt_dlp(
                dir.path(),
                r#"echo "ERROR: [youtube] fixture0001: Sign in to confirm you are not a bot. Use --cookies" >&2
exit 1"#,
            );
            let (session, _engine) = fake_session();
            configure_web_access(&session, &fake);
            let send = |action| session.dispatch(&Command::YoutubeAccess { action });
            send(YoutubeAccessAction::Account { connected: true });
            session.dispatch(&open_url_cmd("https://youtu.be/fixture0001"));
            let mut notices = Vec::new();
            let mut failure = None;
            assert!(wait_for(|| {
                for event in session.drain_events() {
                    match event {
                        Event::YoutubeAccess {
                            event: YoutubeAccessEvent::AccountCookies { generation },
                        } => {
                            send(YoutubeAccessAction::AccountCookies {
                                generation,
                                cookies: Vec::new(),
                            });
                        }
                        Event::YoutubeAccess {
                            event: YoutubeAccessEvent::MintPoToken { video_id },
                        } => {
                            send(YoutubeAccessAction::PoTokenUnavailable { video_id });
                        }
                        Event::Notice { text } if text.contains("without your account") => {
                            notices.push(text)
                        }
                        Event::Error { message, .. } => failure = Some(message),
                        _ => {}
                    }
                }
                failure.is_some()
            }));
            assert_eq!(notices.len(), 1);
            assert!(
                failure
                    .unwrap()
                    .contains("Settings → Integration → YouTube")
            );
        }

        #[test]
        fn connected_account_recovers_audio_and_media_refusals_once_at_the_current_position() {
            use crate::youtube_access::{YoutubeAccessAction, YoutubeAccessEvent};
            use okp_core::youtube_access::WebCookie;
            for failure in ["audio", "media", "early_eof"] {
                let dir = TestDir::new();
                let fake = write_fake_yt_dlp(
                    dir.path(),
                    r#"case "$*" in
  *--cookies*) printf '{"title":"Fixture","duration":120,"requested_formats":[{"url":"http://127.0.0.1:9/video.mp4","vcodec":"avc1","acodec":"none"},{"url":"http://127.0.0.1:9/audio.m4a","vcodec":"none","acodec":"mp4a"}]}' ;;
  *) exit 1 ;;
esac"#,
                );
                let (session, engine) = fake_session();
                engine.report_loads.store(true, Ordering::SeqCst);
                configure_web_access(&session, &fake);
                session.dispatch(&Command::YoutubeAccess {
                    action: YoutubeAccessAction::Account { connected: true },
                });
                let page = "https://youtu.be/fixture0001";
                session.dispatch(&open_url_cmd(page));
                let complete_signed_open = |count| {
                    assert!(wait_for(|| {
                        for event in session.drain_events() {
                            if let Event::YoutubeAccess { event } = event {
                                let YoutubeAccessEvent::AccountCookies { generation } = event
                                else {
                                    panic!("unexpected guest access");
                                };
                                session.dispatch(&Command::YoutubeAccess {
                                    action: YoutubeAccessAction::AccountCookies {
                                        generation,
                                        cookies: vec![WebCookie {
                                            name: "SAPISID".to_owned(),
                                            value: "fixture".to_owned(),
                                            domain: ".youtube.com".to_owned(),
                                            path: "/".to_owned(),
                                            secure: true,
                                            http_only: true,
                                            expires: None,
                                        }],
                                    },
                                });
                            }
                        }
                        lock(&engine.resolved_opens).len() == count
                    }));
                };
                complete_signed_open(1);
                assert!(lock(&engine.resolved_opens)[0].0.audio_url.is_some());
                engine.publish_for_loads(
                    |obs| {
                        obs.playback.duration = Some(120.0);
                        obs.playback.time_pos = Some(31.0);
                    },
                    vec![(
                        MpvEvent::FileLoaded {
                            video_dimensions: None,
                        },
                        Some(1),
                    )],
                );
                assert!(wait_for(|| session.snapshot().time_pos == Some(31.0)));
                let refused = if failure == "audio" {
                    MpvEvent::ExternalFileFailed {
                        path: None,
                        diagnostic_messages: vec!["HTTP error 403 Forbidden".to_owned()],
                    }
                } else if failure == "early_eof" {
                    MpvEvent::EndFile {
                        reason: EndFileReason::Eof,
                        path: None,
                        diagnostic_messages: Vec::new(),
                        last_duration: Some(120.0),
                    }
                } else {
                    MpvEvent::EndFile {
                        reason: EndFileReason::Error(-13),
                        path: None,
                        diagnostic_messages: vec!["HTTP error 410 Gone".to_owned()],
                        last_duration: Some(120.0),
                    }
                };
                engine.publish_for_loads(|_| {}, vec![(refused.clone(), Some(1))]);
                complete_signed_open(2);
                assert_eq!(*lock(&engine.isolated_opens), [true, true]);
                assert_eq!(lock(&engine.resolved_opens)[1].1, Some(31.0));
                engine.publish_for_loads(|_| {}, vec![(refused, Some(2))]);
                publish_and_settle(&engine, |_| {});
                assert!(
                    !session
                        .drain_events()
                        .iter()
                        .any(|e| matches!(e, Event::YoutubeAccess { .. }))
                );
                let calls = fake_invocations(dir.path());
                assert_eq!(calls.lines().count(), 2);
                assert!(calls.lines().all(|line| line.contains("--cookies")));
            }
        }

        #[test]
        fn url_open_reports_every_bot_wall_phase_before_opening_the_stream() {
            use crate::youtube_access::{YoutubeAccessAction, YoutubeAccessEvent};
            use okp_core::youtube_access::{AccessStep, WebCookie};

            let dir = TestDir::new();
            let fake = write_fake_yt_dlp(
                dir.path(),
                r#"case "$*" in
  *--cookies*) printf '{"title":"Recovered","url":"http://127.0.0.1:9/video.mp4"}'; exit 0 ;;
esac
echo "ERROR: [youtube] test: Sign in to confirm you're not a bot." >&2
exit 1"#,
            );
            let (session, engine) = fake_session();
            configure_web_access(&session, &fake);
            let id = "fixture0001";
            let DispatchResult::Accepted { request_id } =
                session.dispatch(&open_url_cmd(&format!("https://youtu.be/{id}")))
            else {
                panic!("URL open should be accepted");
            };
            let mut phases = Vec::new();
            assert!(wait_for(|| {
                for event in session.drain_events() {
                    match event {
                        Event::UrlOpenProgress { progress } => phases.push(progress),
                        Event::YoutubeAccess {
                            event: YoutubeAccessEvent::MintPoToken { video_id },
                        } => {
                            assert_eq!(video_id, id);
                            let QueryResult::StatusSurface {
                                surface: StatusSurface::UrlOpening { view },
                            } = session.query(&Query::StatusSurface {})
                            else {
                                panic!("verification should be visible while the shell answers");
                            };
                            assert_eq!(view.progress.step, UrlOpenStep::WaitingForVerification {});
                            assert_eq!(
                                view.thumbnail_url.as_deref(),
                                Some("https://i.ytimg.com/vi/fixture0001/mqdefault.jpg")
                            );
                            session.dispatch(&Command::YoutubeAccess {
                                action: YoutubeAccessAction::PoToken {
                                    video_id,
                                    visitor_data: None,
                                    content_token: "VALID".to_owned(),
                                    session_token: None,
                                    lifetime_seconds: 600,
                                },
                            });
                        }
                        Event::YoutubeAccess {
                            event: YoutubeAccessEvent::ExportCookies {},
                        } => {
                            session.dispatch(&Command::YoutubeAccess {
                                action: YoutubeAccessAction::Cookies {
                                    cookies: vec![WebCookie {
                                        name: "SAPISID".to_owned(),
                                        value: "fixture".to_owned(),
                                        domain: ".youtube.com".to_owned(),
                                        path: "/".to_owned(),
                                        secure: true,
                                        http_only: true,
                                        expires: Some(1_900_000_000),
                                    }],
                                },
                            });
                        }
                        _ => {}
                    }
                }
                !lock(&engine.resolved_opens).is_empty()
                    && phases
                        .last()
                        .is_some_and(|phase| phase.step == UrlOpenStep::OpeningStream {})
            }));
            assert!(
                phases
                    .iter()
                    .all(|phase| phase.request_id == request_id && phase.started_at_unix_ms > 0)
            );
            assert!(
                phases
                    .windows(2)
                    .all(|pair| pair[0].started_at_unix_ms <= pair[1].started_at_unix_ms)
            );
            assert_eq!(
                phases
                    .iter()
                    .map(|phase| (phase.step, phase.attempt, phase.max_attempts))
                    .collect::<Vec<_>>(),
                [
                    (
                        UrlOpenStep::Resolve {
                            access: AccessStep::Default
                        },
                        Some(1),
                        Some(4)
                    ),
                    (
                        UrlOpenStep::Resolve {
                            access: AccessStep::AlternativeClients
                        },
                        Some(2),
                        Some(4)
                    ),
                    (UrlOpenStep::WaitingForVerification {}, Some(3), Some(4)),
                    (
                        UrlOpenStep::Resolve {
                            access: AccessStep::PoToken
                        },
                        Some(3),
                        Some(4)
                    ),
                    (UrlOpenStep::CheckingSignIn {}, Some(4), Some(4)),
                    (
                        UrlOpenStep::Resolve {
                            access: AccessStep::SignedIn
                        },
                        Some(4),
                        Some(4)
                    ),
                    (UrlOpenStep::OpeningStream {}, None, None),
                ],
            );
        }

        #[test]
        fn a_first_open_on_a_fresh_profile_says_it_waits_for_the_tools_download() {
            use okp_core::managed_tools::ReleaseSource;
            use okp_core::youtube_access::AccessStep;
            use std::sync::Condvar;

            /// A release whose downloads hang until the gate opens, then fail.
            struct Gated(Arc<(Mutex<bool>, Condvar)>);
            impl ReleaseSource for Gated {
                fn fetch(&self, _: &str, name: &str, _: u64) -> std::io::Result<Vec<u8>> {
                    let (open, changed) = &*self.0;
                    let mut open = lock(open);
                    while !*open {
                        open = changed.wait(open).unwrap_or_else(|p| p.into_inner());
                    }
                    Err(std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        name.to_owned(),
                    ))
                }
            }

            let dir = TestDir::new();
            let fake = write_fake_yt_dlp(
                dir.path(),
                r#"printf '{"title":"Fresh","url":"http://127.0.0.1:9/fresh.mp4"}'"#,
            );
            let (session, engine) = fake_session();
            configure_fake(&session, fake);
            let gate = Arc::new((Mutex::new(false), Condvar::new()));
            {
                let mut state = lock(&session.shared.state);
                state
                    .url_resolver
                    .set_data_dir(Some(dir.path().join("data")));
                state
                    .url_resolver
                    .set_release_source(Arc::new(Gated(Arc::clone(&gate))));
                state.url_resolver.configure_access(false, true);
                assert!(state.url_resolver.installing_managed_tools());
            }
            let DispatchResult::Accepted { request_id } =
                session.dispatch(&open_url_cmd("https://youtu.be/fixture0001"))
            else {
                panic!("URL open should be accepted");
            };
            let QueryResult::StatusSurface {
                surface: StatusSurface::UrlOpening { view },
            } = session.query(&Query::StatusSurface {})
            else {
                panic!("the open shows its progress while the tools download");
            };
            assert_eq!(view.progress.step, UrlOpenStep::InstallingTools {});
            assert_eq!(view.progress.request_id, request_id);
            assert_eq!(
                view.label,
                "Downloading yt-dlp and Deno for the first web link…"
            );
            assert!(lock(&engine.resolved_opens).is_empty());

            let (open, changed) = &*gate;
            *lock(open) = true;
            changed.notify_all();
            let mut phases = Vec::new();
            assert!(wait_for(|| {
                for event in session.drain_events() {
                    if let Event::UrlOpenProgress { progress } = event {
                        phases.push(progress.step);
                    }
                }
                !lock(&engine.resolved_opens).is_empty()
            }));
            assert_eq!(phases.first(), Some(&UrlOpenStep::InstallingTools {}));
            assert!(
                phases.contains(&UrlOpenStep::Resolve {
                    access: AccessStep::Default
                }),
                "{phases:?}"
            );
        }

        #[test]
        fn cancel_url_open_stops_the_resolver_and_stale_cancel_leaves_the_next_open_alone() {
            let dir = TestDir::new();
            // Keep one PID across the shell and sleep so the test can observe
            // reaping without depending on how the shell handles signal traps.
            // It outlasts every wait, so only Cancel can end it.
            let fake = write_fake_yt_dlp(
                dir.path(),
                r#"printf '%s\n' "$$" > "$0.pid"
exec sleep 600"#,
            );
            let (session, engine) = fake_session();
            assert_eq!(
                session.dispatch(&Command::ConfigureUrlResolver {
                    mode: UrlResolverMode::Executable,
                    executable: Some(fake),
                    timeout_ms: Some(UNHURRIED_RESOLVE_MS),
                }),
                DispatchResult::Applied {}
            );
            let DispatchResult::Accepted { request_id } =
                session.dispatch(&open_url_cmd("https://youtu.be/fixture0001"))
            else {
                panic!("URL open should be accepted");
            };
            let pid_file = dir.path().join("fake-yt-dlp.pid");
            let mut pid = None;
            assert!(wait_for(|| {
                pid = fs::read_to_string(&pid_file)
                    .ok()
                    .and_then(|text| text.trim().parse::<libc::pid_t>().ok())
                    .filter(|pid| *pid > 1);
                pid.is_some()
            }));
            let pid = pid.expect("fake yt-dlp recorded its PID");
            let process_exited = || {
                // SAFETY: The fixture provides a positive PID and signal 0
                // only checks whether the process exists.
                let result = unsafe { libc::kill(pid, 0) };
                result == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            };
            assert!(
                !process_exited(),
                "the extractor should be alive before Cancel"
            );
            let cancel = Command::CancelUrlOpen { request_id };
            assert!(matches!(
                session.dispatch(&cancel),
                DispatchResult::Accepted { .. }
            ));
            assert!(
                wait_for(process_exited),
                "Cancel should stop and reap the extractor"
            );
            assert_eq!(session.snapshot().status, Status::Idle);
            assert_eq!(
                session.query(&Query::StatusSurface {}),
                QueryResult::StatusSurface {
                    surface: StatusSurface::Clear {}
                },
            );
            let next = "https://example.com/next.mp4";
            session.dispatch(&open_url_cmd(next));
            assert_eq!(session.dispatch(&cancel), DispatchResult::NoOp {});
            assert_eq!(session.snapshot().source.unwrap().location, next);
            assert!(lock(&engine.resolved_opens).is_empty());
        }

        #[test]
        fn open_url_state_and_plan_respect_configured_resolver() {
            let (session, _engine) = fake_session();
            assert_eq!(
                session.dispatch(&Command::ConfigureUrlResolver {
                    mode: UrlResolverMode::Missing,
                    executable: None,
                    timeout_ms: None,
                }),
                DispatchResult::Applied {}
            );
            let QueryResult::OpenUrlState { state } = session.query(&Query::OpenUrlState {}) else {
                panic!("expected OpenUrlState");
            };
            assert!(!state.yt_dlp_available);
            assert!(state.yt_dlp_hint.contains("yt-dlp"));

            let QueryResult::OpenUrlPlan { plan } = session.query(&Query::PlanOpenUrl {
                text: "https://www.youtube.com/watch?v=abc123".to_owned(),
            }) else {
                panic!("expected OpenUrlPlan");
            };
            assert!(matches!(plan, OpenUrlPlan::ToolingMissing { .. }));

            let QueryResult::OpenUrlPlan { plan } = session.query(&Query::PlanOpenUrl {
                text: "https://example.com/clip.mp4".to_owned(),
            }) else {
                panic!("expected OpenUrlPlan");
            };
            assert_eq!(
                plan,
                OpenUrlPlan::PlayDirect {
                    url: "https://example.com/clip.mp4".to_owned()
                }
            );
        }

        #[test]
        fn pasting_youtube_while_active_starts_resolution_before_stop_returns() {
            for private in [false, true] {
                let dir = TestDir::new();
                let fake = write_fake_yt_dlp(
                    dir.path(),
                    r#": > "$0.started"
while [ ! -f "$0.release" ]; do sleep 0.01; done
printf '{"title":"Replacement","duration":120,"url":"http://127.0.0.1:9/next.mp4"}'"#,
                );
                let started = PathBuf::from(format!("{fake}.started"));
                let release = PathBuf::from(format!("{fake}.release"));
                let (session, engine) = fake_session();
                configure_fake(&session, fake);
                if private {
                    session.dispatch(&Command::History {
                        action: HistoryAction::SetPrivate { enabled: true },
                    });
                }
                session.dispatch(&open("/media/old.mkv"));
                loaded(&engine, 300.0);
                assert!(wait_for(|| session.snapshot().status == Status::Playing));
                if private {
                    session.dispatch(&Command::SetPaused { paused: true });
                    assert_eq!(session.snapshot().status, Status::Paused);
                }

                // Hold the synchronous stop until the child actually runs.
                // No speculative prefetch precedes a paste onto the player.
                let (send, observed) = std::sync::mpsc::channel();
                *lock(&engine.on_resolution_stop) = Some(Box::new(move || {
                    send.send(wait_for(|| started.is_file())).unwrap();
                }));
                // A short fixture id avoids a public title lookup.
                let DispatchResult::Accepted { request_id } =
                    session.dispatch(&open_url_cmd("https://youtu.be/ID0000001?t=42"))
                else {
                    panic!("replacement should open");
                };
                assert_eq!(observed.try_recv(), Ok(true), "stop serialized extraction");
                assert_eq!(engine.stopped_for_resolution.load(Ordering::SeqCst), 1);
                assert!(lock(&engine.resolved_opens).is_empty());
                assert_eq!(lock(&session.shared.state).playlist.is_guest(), private);
                if private {
                    assert!(matches!(
                        session.dispatch(&Command::CancelUrlOpen { request_id }),
                        DispatchResult::Accepted { .. }
                    ));
                    assert_eq!(session.snapshot().status, Status::Idle);
                    assert!(lock(&engine.resolved_opens).is_empty());
                } else {
                    fs::write(release, "").unwrap();
                    assert!(wait_for(|| !lock(&engine.resolved_opens).is_empty()));
                    let opens = lock(&engine.resolved_opens);
                    assert_eq!(opens.len(), 1);
                    assert_eq!(opens[0].1, Some(42.0));
                    assert_eq!(opens[0].0.original_url, "https://youtu.be/ID0000001");
                }
            }
        }

        #[test]
        fn opening_a_prefetched_youtube_url_adopts_the_in_flight_resolve() {
            let tmp = TestDir::new();
            let fake = write_fake_yt_dlp(
                tmp.path(),
                r#"
cd "$(dirname "$0")" || exit 1
printf '%s\n' "$*" >> calls
while [ ! -f release ]; do sleep 0.02; done
printf '{"title":"Prefetched","duration":120,"url":"http://127.0.0.1:9/video.mp4"}'
"#,
            );
            let (session, engine) = fake_session();
            assert_eq!(
                session.dispatch(&Command::ConfigureUrlResolver {
                    mode: UrlResolverMode::Executable,
                    executable: Some(fake),
                    timeout_ms: Some(UNHURRIED_RESOLVE_MS),
                }),
                DispatchResult::Applied {}
            );
            let url = "https://www.youtube.com/watch?v=fixture0001&t=12";
            let calls = tmp.path().join("calls");
            for _ in 0..2 {
                assert_eq!(
                    session.dispatch(&Command::PrefetchUrl {
                        url: Some(url.to_owned())
                    }),
                    DispatchResult::Applied {}
                );
            }
            assert!(wait_for(|| calls.is_file()), "yt-dlp starts before Open");
            assert!(session.snapshot().source.is_none());
            assert!(lock(&engine.resolved_opens).is_empty());
            assert!(
                !session
                    .drain_events()
                    .iter()
                    .any(|event| matches!(event, Event::UrlOpenProgress { .. }))
            );

            let DispatchResult::Accepted { request_id } = session.dispatch(&open_url_cmd(url))
            else {
                panic!("prefetched open should be accepted");
            };
            assert!(
                wait_for(|| session.drain_events().iter().any(|event| matches!(
                    event,
                    Event::UrlOpenProgress { progress } if progress.request_id == request_id
                        && progress.attempt == Some(1)
                ))),
                "the in-flight prefetch reports its phase on adoption"
            );
            fs::write(tmp.path().join("release"), "").unwrap();
            wait_for_resolved_open(&session, &engine, tmp.path());
            let opens = lock(&engine.resolved_opens);
            assert_eq!(opens[0].0.title.as_deref(), Some("Prefetched"));
            assert_eq!(opens[0].1, Some(12.0));
            let calls = fs::read_to_string(calls).unwrap();
            assert_eq!(calls.lines().count(), 1, "Open must adopt the first run");
            assert!(calls.trim_end().ends_with("?v=fixture0001"));
        }

        mod clip_export;
        mod media_information;
        mod playlist;
        mod seek_preview_storyboard;
        mod youtube_captions;
        mod youtube_interruptions;

        #[test]
        fn youtube_url_resolves_off_thread_preserves_original_identity_and_records_history() {
            let tmp = TestDir::new();
            let fake = write_fake_yt_dlp(
                tmp.path(),
                r#"printf '{"title":"Fixture YouTube","duration":120,"is_live":false,"requested_formats":[{"url":"http://127.0.0.1:9001/video.mp4","vcodec":"avc1","acodec":"none","http_headers":{"User-Agent":"FakeUA/1.0","Referer":"https://www.youtube.com/"}},{"url":"http://127.0.0.1:9001/audio.m4a","vcodec":"none","acodec":"mp4a"}]}'"#,
            );
            let (session, engine) = fake_session();
            engine.report_loads.store(true, Ordering::SeqCst);
            assert_eq!(
                session.dispatch(&Command::ConfigureUrlResolver {
                    mode: UrlResolverMode::Executable,
                    executable: Some(fake),
                    timeout_ms: Some(UNHURRIED_RESOLVE_MS),
                }),
                DispatchResult::Applied {}
            );

            let original = "https://www.youtube.com/watch?v=fixture01";
            assert!(matches!(
                session.dispatch(&open_url_cmd(original)),
                DispatchResult::Accepted { .. }
            ));

            wait_for_resolved_open(&session, &engine, tmp.path());
            let resolved_opens = lock(&engine.resolved_opens).clone();
            assert_eq!(resolved_opens.len(), 1);
            assert_eq!(
                resolved_opens[0].0.media_url,
                "http://127.0.0.1:9001/video.mp4"
            );
            assert_eq!(
                resolved_opens[0].0.audio_url.as_deref(),
                Some("http://127.0.0.1:9001/audio.m4a")
            );
            assert_eq!(
                resolved_opens[0].0.title.as_deref(),
                Some("Fixture YouTube")
            );
            assert_eq!(
                resolved_opens[0].0.user_agent.as_deref(),
                Some("FakeUA/1.0")
            );
            assert_eq!(
                resolved_opens[0].0.referrer.as_deref(),
                Some("https://www.youtube.com/")
            );

            engine.publish_for_loads(
                |obs| {
                    obs.playback.duration = Some(120.0);
                    obs.playback.time_pos = Some(10.0);
                    // libmpv has no title while the stream is switching.
                    obs.title = Some("Untitled media".to_owned());
                },
                vec![(
                    MpvEvent::FileLoaded {
                        video_dimensions: None,
                    },
                    Some(1),
                )],
            );
            assert!(wait_for(|| session.snapshot().status == Status::Playing));

            let snap = session.snapshot();
            assert_eq!(
                snap.source,
                Some(MediaSource {
                    kind: SourceKind::Url,
                    location: original.to_owned(),
                    path_bytes: None
                })
            );
            assert_eq!(snap.title.as_deref(), Some("Fixture YouTube"));
            assert_eq!(snap.duration, Some(120.0));

            engine.publish_for_loads(
                |obs| {
                    obs.playback.time_pos = Some(77.0);
                    obs.title = Some("videoplayback".to_owned());
                },
                vec![],
            );
            assert!(wait_for(|| session.snapshot().time_pos == Some(77.0)));
            engine.publish_for_loads(
                |obs| {
                    obs.playback.time_pos = None;
                    obs.playback.duration = None;
                    obs.title = Some("Untitled media".to_owned());
                },
                vec![(
                    MpvEvent::EndFile {
                        reason: EndFileReason::Eof,
                        path: None,
                        diagnostic_messages: vec![],
                        last_duration: None,
                    },
                    Some(1),
                )],
            );
            assert!(wait_for(|| session.snapshot().status == Status::Ended));
            let QueryResult::History {
                result: HistoryQueryResult::WelcomeShelf { entries, .. },
            } = session.query(&Query::History {
                query: HistoryQuery::WelcomeShelf {
                    limit: 5,
                    utc_offset_seconds: 0,
                },
            })
            else {
                panic!("expected WelcomeShelf");
            };
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].source.location, original);
            assert_eq!(entries[0].title, "Fixture YouTube");
        }

        #[test]
        fn live_resolved_url_suppresses_finite_duration() {
            let tmp = TestDir::new();
            let fake = write_fake_yt_dlp(
                tmp.path(),
                r#"printf '{"title":"Live Stream","is_live":true,"url":"http://127.0.0.1:9002/live.m3u8"}'"#,
            );
            let (session, engine) = fake_session();
            engine.report_loads.store(true, Ordering::SeqCst);
            assert_eq!(
                session.dispatch(&Command::ConfigureUrlResolver {
                    mode: UrlResolverMode::Executable,
                    executable: Some(fake),
                    timeout_ms: Some(UNHURRIED_RESOLVE_MS),
                }),
                DispatchResult::Applied {}
            );
            let original = "https://www.youtube.com/watch?v=live01";
            assert!(matches!(
                session.dispatch(&open_url_cmd(original)),
                DispatchResult::Accepted { .. }
            ));
            wait_for_resolved_open(&session, &engine, tmp.path());
            engine.publish_for_loads(
                |obs| {
                    obs.playback.duration = Some(60.0);
                    obs.playback.time_pos = Some(2.0);
                    obs.title = Some("Live Stream".to_owned());
                },
                vec![(
                    MpvEvent::FileLoaded {
                        video_dimensions: None,
                    },
                    Some(1),
                )],
            );
            assert!(wait_for(|| session.snapshot().status == Status::Playing));
            assert_eq!(session.snapshot().duration, None);
            assert_eq!(
                session
                    .snapshot()
                    .source
                    .as_ref()
                    .map(|s| s.location.as_str()),
                Some(original)
            );
        }

        /// #1117: opening a URL again after it failed, the same one included and
        /// whichever way it arrives (a browser or `open -a` handoff, Open URL),
        /// resolves it afresh and replaces the failure card.
        #[test]
        fn reopening_a_failed_url_resolves_it_again_and_replaces_the_card() {
            let tmp = TestDir::new();
            let calls = tmp.path().join("calls");
            let fake = write_fake_yt_dlp(
                tmp.path(),
                &format!(
                    r#"echo run >> '{}'
n=$(wc -l < '{}')
if [ "$n" -eq 1 ]; then echo "ERROR: [youtube] LZNGC4dc8jM: Unable to extract player response" >&2; exit 1; fi
printf '{{"title":"Recovered","url":"http://127.0.0.1:9004/v.mp4"}}'"#,
                    calls.display(),
                    calls.display()
                ),
            );
            let runs = || {
                fs::read_to_string(&calls)
                    .map(|text| text.lines().count())
                    .unwrap_or(0)
            };
            let (session, engine) = fake_session();
            session.dispatch(&Command::ConfigureUrlResolver {
                mode: UrlResolverMode::Executable,
                executable: Some(fake),
                timeout_ms: Some(UNHURRIED_RESOLVE_MS),
            });
            let url = "https://www.youtube.com/watch?v=LZNGC4dc8jM";
            let failed = || {
                matches!(
                    session.query(&Query::StatusSurface {}),
                    QueryResult::StatusSurface {
                        surface: StatusSurface::Failed { .. }
                    }
                )
            };
            assert!(matches!(
                session.dispatch(&open_url_cmd(url)),
                DispatchResult::Accepted { .. }
            ));
            assert!(wait_for(failed), "the first attempt fails");
            assert_eq!(runs(), 1);

            // The same URL again, as a browser or `open -a` handoff delivers it.
            session.dispatch(&Command::HandleLaunchArgs {
                args: vec![url.to_owned()],
                origin: LinkOrigin::LaunchServices,
            });
            assert!(wait_for(|| runs() == 2), "a fresh resolve ran");
            wait_for_resolved_open(&session, &engine, tmp.path());
            assert!(!failed(), "the old card is gone");

            // And once more through a plain open: never deduplicated. The
            // stream that just resolved is reused, so no third yt-dlp run.
            assert!(matches!(
                session.dispatch(&open_url_cmd(url)),
                DispatchResult::Accepted { .. }
            ));
            assert!(wait_for(|| lock(&engine.resolved_opens).len() == 2));
            assert_eq!(runs(), 2);
        }

        /// #1117: YouTube's bot wall goes through the shell's web view steps and
        /// ends, when nothing helps, on a card that offers the player's sign-in.
        #[test]
        fn the_youtube_bot_wall_asks_the_shell_then_offers_sign_in() {
            use crate::protocol::{
                FailureAction, FailureKind, YoutubeAccessAction, YoutubeAccessEvent,
            };
            let tmp = TestDir::new();
            let fake = write_fake_yt_dlp(
                tmp.path(),
                r#"printf 'ERROR: [youtube] yAOEZbQL2H0: Sign in to confirm you are not a bot. Use --cookies\n' >&2; exit 1"#,
            );
            let (session, _engine) = fake_session();
            configure_web_access(&session, &fake);
            let original = "https://youtu.be/yAOEZbQL2H0";
            assert!(matches!(
                session.dispatch(&open_url_cmd(original)),
                DispatchResult::Accepted { .. }
            ));
            let mut seen = Vec::new();
            let access = |seen: &mut Vec<YoutubeAccessEvent>, want: &YoutubeAccessEvent| {
                wait_for(|| {
                    for event in session.drain_events() {
                        if let Event::YoutubeAccess { event } = event {
                            seen.push(event);
                        }
                    }
                    seen.contains(want)
                })
            };
            assert!(access(
                &mut seen,
                &YoutubeAccessEvent::MintPoToken {
                    video_id: "yAOEZbQL2H0".to_owned()
                }
            ));
            assert_eq!(session.snapshot().status, Status::Opening);
            session.dispatch(&Command::YoutubeAccess {
                action: YoutubeAccessAction::PoTokenUnavailable {
                    video_id: "yAOEZbQL2H0".to_owned(),
                },
            });
            assert!(access(&mut seen, &YoutubeAccessEvent::ExportCookies {}));
            session.dispatch(&Command::YoutubeAccess {
                action: YoutubeAccessAction::Cookies {
                    cookies: Vec::new(),
                },
            });
            assert!(wait_for(|| matches!(
                session.query(&Query::StatusSurface {}),
                QueryResult::StatusSurface {
                    surface: StatusSurface::Failed { .. }
                }
            )));
            let QueryResult::StatusSurface {
                surface: StatusSurface::Failed { card },
            } = session.query(&Query::StatusSurface {})
            else {
                panic!("expected failed status surface");
            };
            assert_eq!(card.kind, FailureKind::SignInRequired);
            assert_eq!(
                card.actions
                    .iter()
                    .map(|view| view.action)
                    .collect::<Vec<_>>(),
                [
                    FailureAction::SignInToYoutube,
                    FailureAction::Retry,
                    FailureAction::CopyDetails
                ]
            );
            assert_eq!(card.actions[0].label, "Sign in to YouTube");
            assert!(!card.message.contains("--cookies"), "{}", card.message);
            assert!(card.message.contains("OK Player tried"), "{}", card.message);
        }

        #[test]
        fn stale_yt_dlp_completion_cannot_replace_newer_source() {
            let tmp = TestDir::new();
            let fake = write_fake_yt_dlp(
                tmp.path(),
                r#"sleep 0.4; printf '{"title":"Late Video","url":"http://127.0.0.1:9003/late.mp4"}'"#,
            );
            let (session, engine) = fake_session();
            engine.report_loads.store(true, Ordering::SeqCst);
            assert_eq!(
                session.dispatch(&Command::ConfigureUrlResolver {
                    mode: UrlResolverMode::Executable,
                    executable: Some(fake),
                    timeout_ms: Some(UNHURRIED_RESOLVE_MS),
                }),
                DispatchResult::Applied {}
            );

            let slow_yt = "https://www.youtube.com/watch?v=slow01";
            assert!(matches!(
                session.dispatch(&open_url_cmd(slow_yt)),
                DispatchResult::Accepted { .. }
            ));
            // Immediately open a direct local file before the slow yt-dlp finishes.
            assert!(matches!(
                session.dispatch(&open("/media/winner.mkv")),
                DispatchResult::Accepted { .. }
            ));
            engine.publish_for_loads(
                |obs| obs.playback.duration = Some(30.0),
                vec![(
                    MpvEvent::FileLoaded {
                        video_dimensions: None,
                    },
                    Some(1),
                )],
            );
            assert!(wait_for(|| session.snapshot().status == Status::Playing));
            thread::sleep(Duration::from_millis(500));
            assert_eq!(
                session.snapshot().source,
                Some(MediaSource {
                    kind: SourceKind::Local,
                    location: "/media/winner.mkv".to_owned(),
                    path_bytes: None
                })
            );
            assert!(lock(&engine.resolved_opens).is_empty());
        }

        #[test]
        fn missing_yt_dlp_and_outdated_error_keep_original_url_in_failure_card() {
            let (session, _engine) = fake_session();
            assert_eq!(
                session.dispatch(&Command::ConfigureUrlResolver {
                    mode: UrlResolverMode::Missing,
                    executable: None,
                    timeout_ms: None,
                }),
                DispatchResult::Applied {}
            );
            let original = "https://www.youtube.com/watch?v=missing01";
            assert!(matches!(
                session.dispatch(&open_url_cmd(original)),
                DispatchResult::Failed { .. }
            ));
            let QueryResult::StatusSurface {
                surface: StatusSurface::Failed { card },
            } = session.query(&Query::StatusSurface {})
            else {
                panic!("expected failed status surface");
            };
            assert_eq!(card.source.location, original);
            assert!(card.message.contains("yt-dlp"));

            // Outdated yt-dlp stderr classification.
            let tmp = TestDir::new();
            let fake = write_fake_yt_dlp(
                tmp.path(),
                r#"echo "ERROR: Unable to extract uploader id; please report this issue" >&2; exit 1"#,
            );
            assert_eq!(
                session.dispatch(&Command::ConfigureUrlResolver {
                    mode: UrlResolverMode::Executable,
                    executable: Some(fake),
                    timeout_ms: Some(UNHURRIED_RESOLVE_MS),
                }),
                DispatchResult::Applied {}
            );
            let outdated_url = "https://www.youtube.com/watch?v=outdated01";
            assert!(matches!(
                session.dispatch(&open_url_cmd(outdated_url)),
                DispatchResult::Accepted { .. }
            ));
            assert!(wait_for(|| session.snapshot().status == Status::Ended));
            let QueryResult::StatusSurface {
                surface: StatusSurface::Failed { card },
            } = session.query(&Query::StatusSurface {})
            else {
                panic!("expected failed status surface");
            };
            assert_eq!(card.source.location, outdated_url);
            assert!(card.message.contains("Update yt-dlp"));
        }

        fn youtube_audio_policy_open(preference: Option<&str>, has_russian: bool, expected: &str) {
            let tmp = TestDir::new();
            let (session, engine) = youtube_audio_policy_session(&tmp, has_russian);
            if let Some(language) = preference {
                choose_audio_language(&session, language);
            }
            open_youtube_audio_fixture(&session, &["https://www.youtube.com/watch?v=fixture0001"]);
            wait_for_resolved_open(&session, &engine, tmp.path());
            let opens = lock(&engine.resolved_opens);
            eprintln!("resolved loadfile count: {}", opens.len());
            assert_eq!(opens.len(), 1);
            assert_youtube_pair(&opens[0].0, expected);
        }

        #[test]
        fn youtube_audio_policy_viewer_choice_opens_1080p_once() {
            youtube_audio_policy_open(Some("ru"), true, "ru");
        }

        #[test]
        fn youtube_audio_policy_without_choice_opens_original() {
            youtube_audio_policy_open(None, true, "eng");
        }

        #[test]
        fn youtube_audio_policy_missing_choice_falls_back_to_original() {
            youtube_audio_policy_open(Some("ru"), false, "eng");
        }

        #[test]
        fn youtube_audio_policy_changes_resolved_cache_and_prefetch_identity() {
            let tmp = TestDir::new();
            let (session, engine) = youtube_audio_policy_session(&tmp, true);
            fs::write(tmp.path().join("default-original"), "").unwrap();
            let urls = [
                "https://www.youtube.com/watch?v=fixture0001",
                "https://www.youtube.com/watch?v=fixture0002",
                "https://www.youtube.com/watch?v=fixture0003",
            ];
            choose_audio_language(&session, "eng");
            open_youtube_audio_fixture(&session, &urls);
            wait_for_resolved_open(&session, &engine, tmp.path());
            loaded(&engine, 30.0);
            assert!(wait_for(|| session.test_queue_prefetch_ready()));
            assert_eq!(
                session.dispatch(&Command::PrefetchUrl {
                    url: Some(urls[2].to_owned())
                }),
                DispatchResult::Applied {}
            );
            assert!(wait_for(|| {
                let mut state = lock(&session.shared.state);
                state.url_resolver.poll_prefetch();
                state.url_resolver.cached_streams() == 2
            }));
            choose_audio_language(&session, "ru");
            for (open_count, index) in [1, 2, 0].into_iter().enumerate() {
                session.dispatch(&Command::Playlist {
                    action: PlaylistAction::Jump { index },
                });
                assert!(wait_for(
                    || lock(&engine.resolved_opens).len() > open_count + 1
                ));
                loaded(&engine, 30.0);
            }
            let opens = lock(&engine.resolved_opens);
            eprintln!("resolved loadfile count for four opens: {}", opens.len());
            assert_eq!(opens.len(), 4);
            assert_youtube_pair(&opens[0].0, "eng");
            for (open, expected_url) in opens[1..].iter().zip([urls[1], urls[2], urls[0]]) {
                assert_eq!(open.0.original_url, expected_url);
                assert_youtube_pair(&open.0, "ru");
            }
        }

        fn open_youtube_audio_fixture(session: &Session, urls: &[&str]) {
            let sources = urls
                .iter()
                .map(|url| MediaSource {
                    kind: SourceKind::Url,
                    location: (*url).to_owned(),
                    path_bytes: None,
                })
                .collect();
            let result = session.dispatch(&Command::Playlist {
                action: PlaylistAction::OpenSaved {
                    sources,
                    index: 0,
                    youtube_titles: vec![Some("Local fixture".to_owned()); urls.len()],
                },
            });
            assert!(
                matches!(result, DispatchResult::Accepted { .. }),
                "{result:?}"
            );
        }

        fn choose_audio_language(session: &Session, language: &str) {
            assert_eq!(
                session.dispatch(&Command::AudioSettings {
                    action: AudioSettingsAction::SetLanguage {
                        language: language.to_owned(),
                    },
                }),
                DispatchResult::Applied {}
            );
        }

        fn assert_youtube_pair(stream: &url_resolver::ResolvedUrlStream, audio: &str) {
            let expected = format!("http://127.0.0.1:9/{audio}.m4a");
            assert_eq!(stream.video_height, Some(1080));
            assert_eq!(stream.media_url, "http://127.0.0.1:9/1080.mp4");
            assert_eq!(stream.audio_url.as_deref(), Some(expected.as_str()));
        }

        fn youtube_audio_policy_session(
            tmp: &TestDir,
            has_russian: bool,
        ) -> (Session, Arc<FakeState>) {
            let engine = Arc::new(FakeState::default());
            let session = Session::start(
                Box::new(FakeEngine(Arc::clone(&engine))),
                SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
                Some(SettingsStore::open_at(tmp.path().join("settings.json"))),
            );
            if has_russian {
                fs::write(tmp.path().join("russian"), "").unwrap();
            }
            // Model the extractor's available pairs: 480p/eng, 1080p/eng
            // and (optionally) 1080p/ru. With no audio clause the extractor
            // defaults to a dub, which is not the viewer's choice.
            let fake = write_fake_yt_dlp(
                tmp.path(),
                r#"
while [ "$#" -gt 0 ]; do
    if [ "$1" = --format ]; then format=$2; break; fi
    shift
done
case "$format" in
    *'language~='*ru*) if [ -f "$(dirname "$0")/russian" ]; then audio=ru; else audio=eng; fi ;;
    *'language_preference>=10'*) audio=eng ;;
    *) if [ -f "$(dirname "$0")/default-original" ]; then audio=eng; else audio=es; fi ;;
esac
case "$format" in
    *'bestvideo[resolution~='*1080*|*'height<=1080'*) height=1080 ;;
    *) height=480 ;;
esac
printf '{"title":"Fixture","duration":30,"requested_formats":[{"url":"http://127.0.0.1:9/%s.mp4","height":%s,"vcodec":"avc1","acodec":"none"},{"url":"http://127.0.0.1:9/%s.m4a","vcodec":"none","acodec":"mp4a"}]}
' "$height" "$height" "$audio"
"#,
            );
            configure_fake(&session, fake);
            (session, engine)
        }

        fn configure_fake(session: &Session, fake: String) {
            assert_eq!(
                session.dispatch(&Command::ConfigureUrlResolver {
                    mode: UrlResolverMode::Executable,
                    executable: Some(fake),
                    timeout_ms: Some(UNHURRIED_RESOLVE_MS),
                }),
                DispatchResult::Applied {}
            );
        }

        #[test]
        fn any_web_page_resolves_through_yt_dlp() {
            let tmp = TestDir::new();
            let fake = write_fake_yt_dlp(
                tmp.path(),
                r#"printf '{"title":"Story","duration":15,"url":"http://127.0.0.1:9005/story.mp4"}'"#,
            );
            let (session, engine) = fake_session();
            configure_fake(&session, fake);
            let story = "https://www.facebook.com/stories/100064123456789/UzpfSVNDOjE2/";
            assert!(matches!(
                session.dispatch(&open_url_cmd(story)),
                DispatchResult::Accepted { .. }
            ));
            wait_for_resolved_open(&session, &engine, tmp.path());
            let resolved = lock(&engine.resolved_opens)[0].0.clone();
            assert_eq!(resolved.original_url, story);
            assert_eq!(resolved.media_url, "http://127.0.0.1:9005/story.mp4");
            assert!(
                engine.forwarded().is_empty(),
                "the page itself never reaches libmpv"
            );
        }

        #[test]
        fn unsupported_page_falls_back_to_a_direct_open_and_other_failures_explain_themselves() {
            let tmp = TestDir::new();
            let fake = write_fake_yt_dlp(
                tmp.path(),
                r#"case "$*" in
  *login*) echo "ERROR: [facebook] 1: You need to log in to access this content" >&2 ;;
  *) echo "ERROR: Unsupported URL: $*" >&2 ;;
esac
exit 1"#,
            );
            let (session, engine) = fake_session();
            configure_fake(&session, fake);

            let stream = "http://127.0.0.1:9006/live";
            assert!(matches!(
                session.dispatch(&open_url_cmd(stream)),
                DispatchResult::Accepted { .. }
            ));
            assert!(wait_for(|| !engine.forwarded().is_empty()));
            assert_eq!(engine.forwarded(), vec![open_url_cmd(stream)]);
            assert_eq!(session.snapshot().status, Status::Opening);
            assert!(lock(&engine.resolved_opens).is_empty());

            let login = "https://www.facebook.com/watch/?v=login";
            assert!(matches!(
                session.dispatch(&open_url_cmd(login)),
                DispatchResult::Accepted { .. }
            ));
            assert!(wait_for(|| session.snapshot().status == Status::Ended));
            let QueryResult::StatusSurface {
                surface: StatusSurface::Failed { card },
            } = session.query(&Query::StatusSurface {})
            else {
                panic!("expected failed status surface");
            };
            assert_eq!(card.source.location, login);
            assert!(card.detail.contains("log in"), "{card:?}");
            assert_eq!(engine.forwarded(), vec![open_url_cmd(stream)]);
        }

        /// #1251: a failed `yt-dlp` lookup puts yt-dlp's reason on the card,
        /// classified and without cookies, tokens or private query parameters.
        #[test]
        fn extractor_failures_show_a_sanitized_classified_reason_on_the_card() {
            let tmp = TestDir::new();
            let fake = write_fake_yt_dlp(
                tmp.path(),
                r#"case "$*" in
  *agegate*) echo "ERROR: [youtube] agegate001: Sign in to confirm your age. Cookie: SAPISID=SAPISIDsecret1" >&2 ;;
  *) echo "[debug] Authorization: Bearer ya29.SecretBearer" >&2
     echo "ERROR: [youtube] gone000001: Video unavailable. This video has been removed (https://www.youtube.com/watch?v=gone000001&si=sharetracker&pot=MnNlY3JldA)" >&2 ;;
esac
exit 1"#,
            );
            let (session, _engine) = fake_session();
            configure_fake(&session, fake);
            let card_for = |url: &str| {
                assert!(matches!(
                    session.dispatch(&open_url_cmd(url)),
                    DispatchResult::Accepted { .. }
                ));
                assert!(wait_for(|| matches!(
                    session.query(&Query::StatusSurface {}),
                    QueryResult::StatusSurface {
                        surface: StatusSurface::Failed { ref card },
                    } if card.source.location == url
                )));
                let QueryResult::StatusSurface {
                    surface: StatusSurface::Failed { card },
                } = session.query(&Query::StatusSurface {})
                else {
                    unreachable!();
                };
                card
            };

            let gone = card_for("https://www.youtube.com/watch?v=gone000001");
            assert_eq!(gone.title, "No playable video found");
            assert!(
                gone.message.ends_with(
                    "\nyt-dlp: [youtube] gone000001: Video unavailable. This video has been removed (https://www.youtube.com/watch?v=gone000001&…)"
                ),
                "{gone:?}"
            );
            let age = card_for("https://www.youtube.com/watch?v=agegate001");
            assert_eq!(age.title, "Sign-in required");
            assert!(
                age.message
                    .contains("yt-dlp: [youtube] agegate001: Sign in to confirm your age."),
                "{age:?}"
            );
            for card in [&gone, &age] {
                for text in [&card.title, &card.message] {
                    for secret in ["SAPISIDsecret1", "ya29", "sharetracker", "MnNlY3JldA"] {
                        assert!(!text.contains(secret), "{secret} leaked into {text}");
                    }
                }
            }
            // The on-screen card message carries the sanitized resolver line (#1251),
            // while Copy details stays shareable without URLs, IDs, or resolver text (#1312).
            assert!(age.message.contains("Cookie: [redacted]"), "{age:?}");
            assert_eq!(
                gone.source.location,
                "https://www.youtube.com/watch?v=gone000001"
            );
            assert_eq!(
                age.source.location,
                "https://www.youtube.com/watch?v=agegate001"
            );
            assert_eq!(
                gone.detail,
                "OK Player could not open the stream.\nSource: Network stream\nReason: This link does not point to a playable video stream."
            );
            assert_eq!(
                age.detail,
                "OK Player could not open the stream.\nSource: Network stream\nReason: This site only plays this link for a signed-in account."
            );
            for card in [&gone, &age] {
                for leaked in [
                    "SAPISIDsecret1",
                    "Cookie:",
                    "yt-dlp:",
                    "gone000001",
                    "agegate001",
                    "https://",
                    "sharetracker",
                    "MnNlY3JldA",
                ] {
                    assert!(
                        !card.detail.contains(leaked),
                        "{leaked} leaked into {card:?}"
                    );
                }
            }
        }

        #[test]
        fn extractor_failure_log_lines_name_the_class_and_skip_cancellation() {
            let error = okp_core::url_resolver::classify_yt_dlp_stderr(
                "ERROR: [youtube] x: Video unavailable (https://www.youtube.com/watch?v=x&si=sharetracker)\n",
                Some(1),
            );
            assert_eq!(
                crate::url_resolve::extractor_failure_log_line("Open URL", &error).as_deref(),
                Some(
                    "Open URL: yt-dlp resolve failed: class=unavailable reason=\"[youtube] x: Video unavailable (https://www.youtube.com/watch?v=x&…)\""
                )
            );
            assert_eq!(
                crate::url_resolve::extractor_failure_log_line(
                    "Open URL",
                    &UrlResolveError::Cancelled
                ),
                None
            );
        }

        /// Serve `body` as `image/png` to every request until the test ends.
        fn serve_png(body: Vec<u8>) -> (String, Arc<AtomicUsize>) {
            use std::io::{Read as _, Write as _};
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
            let address = listener.local_addr().expect("address");
            let hits = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&hits);
            thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { continue };
                    let mut request = [0u8; 2048];
                    let _ = stream.read(&mut request);
                    counter.fetch_add(1, Ordering::SeqCst);
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&body);
                }
            });
            (format!("http://{address}/thumb.png"), hits)
        }

        fn png_bytes() -> Vec<u8> {
            let picture = image::RgbImage::from_pixel(320, 180, image::Rgb([200, 40, 40]));
            let mut bytes = std::io::Cursor::new(Vec::new());
            image::DynamicImage::ImageRgb8(picture)
                .write_to(&mut bytes, image::ImageFormat::Png)
                .expect("encode png");
            bytes.into_inner()
        }

        fn session_with_cache(cache: &Path) -> (Session, Arc<FakeState>) {
            let state = Arc::new(FakeState::default());
            let session = Session::start_with_cache(
                Box::new(FakeEngine(Arc::clone(&state))),
                SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
                None,
                Some(cache.to_path_buf()),
            );
            (session, state)
        }

        #[test]
        fn resolved_page_thumbnail_becomes_the_url_history_poster() {
            let tmp = TestDir::new();
            let (thumbnail, _hits) = serve_png(png_bytes());
            let fake = write_fake_yt_dlp(
                tmp.path(),
                &format!(
                    r#"printf '{{"title":"Poster","duration":30,"url":"http://127.0.0.1:9007/v.mp4","thumbnail":"{thumbnail}"}}'"#
                ),
            );
            let cache = tmp.path().join("cache");
            let (session, engine) = session_with_cache(&cache);
            configure_fake(&session, fake);
            let original = "https://vimeo.com/123456";
            assert!(matches!(
                session.dispatch(&open_url_cmd(original)),
                DispatchResult::Accepted { .. }
            ));
            wait_for_resolved_open(&session, &engine, tmp.path());
            let poster = okp_core::url_poster::url_poster_path(&cache, original);
            assert!(wait_for(|| poster.is_file()), "{}", poster.display());
            let bytes = fs::read(&poster).expect("poster");
            let decoded = image::load_from_memory(&bytes).expect("poster decodes");
            assert_eq!(
                image::guess_format(&bytes).ok(),
                Some(image::ImageFormat::Jpeg)
            );
            assert_eq!((decoded.width(), decoded.height()), (320, 180));
        }

        /// Answer the capture the session asked for with a plain frame of `luma`.
        fn answer_capture(engine: &FakeState, count: usize, luma: u8) {
            assert!(wait_for(|| lock(&engine.screenshots).len() == count));
            let (subtitles, request_id) = lock(&engine.screenshots)[count - 1];
            assert!(!subtitles);
            let frame = okp_mpv::RawScreenshot {
                width: 32,
                height: 18,
                stride: 128,
                bgr0: vec![luma; 128 * 18],
            };
            engine.publish(
                |_| {},
                vec![MpvEvent::ScreenshotRawReply { request_id, frame }],
            );
        }

        /// #1922: the next film has to find its stream or to check its copy first and has no load yet.
        /// What the engine still says of the film before is no picture of the next one, and does not load it.
        #[test]
        fn late_events_of_the_film_before_do_not_count_for_an_open_that_has_no_load_yet() {
            let tmp = TestDir::new();
            let fake = write_fake_yt_dlp(tmp.path(), "sleep 5");
            let (session, engine) = session_with_cache(&tmp.path().join("cache"));
            engine.report_loads.store(true, Ordering::SeqCst);
            configure_fake(&session, fake);
            // Nothing is heard of the film before it is closed.
            let _ = session.dispatch(&open("/media/red.mkv"));
            let _ = session.dispatch(&Command::Close {});
            let _ = session.dispatch(&open_url_cmd("https://vimeo.com/123457"));
            assert_eq!(lock(&session.shared.state).load, None);
            // The second one is an entry of a playlist file.
            let restart = || MpvEvent::PlaybackRestart { path: None };
            engine.publish_for_loads(|_| {}, vec![(restart(), Some(1)), (restart(), Some(2))]);
            publish_and_settle(&engine, |_| {});
            {
                let mut state = lock(&session.shared.state);
                assert_ne!(state.presented_generation, Some(state.source_generation));
                assert!(state.last_picture.is_none());
                // As while a copy on the disk is checked: nothing is resolved, and there is no load.
                state.url_resolver.cancel();
            }
            engine.publish_for_loads(|_| {}, vec![(file_loaded(), Some(1))]);
            publish_and_settle(&engine, |_| {});
            assert_eq!(session.snapshot().status, Status::Opening);
        }

        #[test]
        fn a_page_without_a_thumbnail_gets_a_lit_frame_and_loses_it_with_its_entry() {
            let tmp = TestDir::new();
            let fake = write_fake_yt_dlp(
                tmp.path(),
                r#"printf '{"title":"Clip","duration":4000,"url":"http://127.0.0.1:9007/v.mp4"}'"#,
            );
            let cache = tmp.path().join("cache");
            let (session, engine) = session_with_cache(&cache);
            engine.report_loads.store(true, Ordering::SeqCst);
            configure_fake(&session, fake);
            let original = "https://vimeo.com/123457";
            let _ = session.dispatch(&open_url_cmd(original));
            lock(&engine.observation).video = Some(okp_mpv::VideoDimensions {
                width: 640,
                height: 360,
            });
            play_resolved(&session, &engine, 1);
            // The decoder may still hold the previous video: nothing is asked for yet.
            for _ in 0..3 {
                publish_and_settle(&engine, |_| {});
            }
            assert!(lock(&engine.screenshots).is_empty());
            let restart = || MpvEvent::PlaybackRestart { path: None };
            engine.publish_for_loads(|_| {}, vec![(restart(), Some(1))]);
            let poll_at = |position: f64, count: usize| {
                assert!(wait_for(|| {
                    publish_and_settle(&engine, |obs| obs.playback.time_pos = Some(position));
                    lock(&engine.screenshots).len() == count
                }));
            };
            poll_at(130.0, 1);
            answer_capture(&engine, 1, 0);
            poll_at(134.0, 2);
            let poster = okp_core::url_poster::url_poster_path(&cache, original);
            assert!(!poster.exists(), "the first frame was black");
            answer_capture(&engine, 2, 180);
            assert!(wait_for(|| poster.is_file()));
            // A capture is not a screenshot of the viewer.
            assert!(
                !session
                    .drain_events()
                    .iter()
                    .any(|event| matches!(event, Event::Screenshot { .. } | Event::Error { .. }))
            );

            let source = MediaSource {
                kind: SourceKind::Url,
                location: original.to_owned(),
                path_bytes: None,
            };
            let _ = session.dispatch(&Command::History {
                action: HistoryAction::Remove { source },
            });
            assert!(!poster.exists());
            for position in [200.0, 300.0] {
                publish_and_settle(&engine, |obs| obs.playback.time_pos = Some(position));
            }
            assert_eq!(lock(&engine.screenshots).len(), 2);

            let other =
                okp_core::url_poster::store_url_poster(&png_bytes(), &cache, "https://vimeo.com/7");
            let _ = session.dispatch(&Command::History {
                action: HistoryAction::Clear {},
            });
            assert!(!other.unwrap().exists());
        }

        #[test]
        fn private_session_fetches_no_url_poster() {
            let tmp = TestDir::new();
            let (thumbnail, hits) = serve_png(png_bytes());
            let fake = write_fake_yt_dlp(
                tmp.path(),
                &format!(
                    r#"printf '{{"title":"Hidden","duration":30,"url":"http://127.0.0.1:9008/v.mp4","thumbnail":"{thumbnail}"}}'"#
                ),
            );
            let cache = tmp.path().join("cache");
            let (session, engine) = session_with_cache(&cache);
            configure_fake(&session, fake);
            let _ = session.dispatch(&Command::History {
                action: HistoryAction::SetPrivate { enabled: true },
            });
            let original = "https://vimeo.com/654321";
            assert!(matches!(
                session.dispatch(&open_url_cmd(original)),
                DispatchResult::Accepted { .. }
            ));
            wait_for_resolved_open(&session, &engine, tmp.path());
            thread::sleep(Duration::from_millis(300));
            assert_eq!(hits.load(Ordering::SeqCst), 0);
            assert!(!okp_core::url_poster::url_poster_path(&cache, original).exists());
        }

        #[test]
        fn leaving_private_while_resolving_keeps_the_queue_out_of_public_caches() {
            let tmp = TestDir::new();
            let (thumbnail, hits) = serve_png(png_bytes());
            let gate = tmp.path().join("release");
            let fake = write_fake_yt_dlp(
                tmp.path(),
                &format!(
                    r#"while [ ! -f '{}' ]; do sleep 0.01; done
printf '{{"title":"Item","duration":30,"url":"http://127.0.0.1:9008/v.mp4","thumbnail":"{thumbnail}"}}'"#,
                    gate.display()
                ),
            );
            let cache = tmp.path().join("cache");
            let (session, engine) = session_with_cache(&cache);
            engine.report_loads.store(true, Ordering::SeqCst);
            configure_fake(&session, fake);
            let set_private = |enabled| {
                session.dispatch(&Command::History {
                    action: HistoryAction::SetPrivate { enabled },
                })
            };
            let source = |url: &str| MediaSource {
                kind: SourceKind::Url,
                location: url.to_owned(),
                path_bytes: None,
            };
            let first = "https://vimeo.com/654321";
            let next = "https://vimeo.com/654322";
            let public = "https://vimeo.com/654323";
            set_private(true);
            assert!(matches!(
                session.dispatch(&Command::Playlist {
                    action: PlaylistAction::Open {
                        sources: vec![source(first), source(next)],
                        subtitles: Vec::new(),
                    },
                }),
                DispatchResult::Accepted { .. }
            ));
            set_private(false);
            fs::write(&gate, b"go").unwrap();
            play_resolved(&session, &engine, 1);
            assert!(matches!(
                session.dispatch(&Command::Playlist {
                    action: PlaylistAction::Next {},
                }),
                DispatchResult::Accepted { .. }
            ));
            assert!(wait_for(|| lock(&engine.resolved_opens).len() == 2));
            {
                let state = lock(&session.shared.state);
                assert!(state.replay_cache.is_private());
                assert!(state.replay_cache.armed_url().is_none());
            }
            assert!(matches!(
                session.dispatch(&open_url_cmd(public)),
                DispatchResult::Accepted { .. }
            ));
            let poster = okp_core::url_poster::url_poster_path(&cache, public);
            assert!(wait_for(|| poster.is_file()));
            assert_eq!(hits.load(Ordering::SeqCst), 1);
            for url in [first, next] {
                assert!(!okp_core::url_poster::url_poster_path(&cache, url).exists());
            }
            let state = lock(&session.shared.state);
            assert!(!state.replay_cache.is_private());
            assert_eq!(state.replay_cache.armed_url(), Some(public));
        }

        fn open_url_at(url: &str, resume_from: Option<f64>) -> Command {
            let Command::Open {
                source,
                audio_track,
                subtitle_track,
                ..
            } = open_url_cmd(url)
            else {
                unreachable!()
            };
            Command::Open {
                source,
                resume_from,
                audio_track,
                subtitle_track,
            }
        }

        fn play_resolved(session: &Session, engine: &FakeState, count: usize) {
            assert!(wait_for(|| lock(&engine.resolved_opens).len() == count));
            engine.publish_for_loads(
                |obs| {
                    obs.playback.duration = Some(4000.0);
                    obs.playback.time_pos = Some(130.0);
                    obs.title = Some("Timed".to_owned());
                },
                vec![(
                    MpvEvent::FileLoaded {
                        video_dimensions: None,
                    },
                    Some(i64::try_from(count).unwrap()),
                )],
            );
            assert!(wait_for(|| session.snapshot().status == Status::Playing));
        }

        #[test]
        fn a_guest_failure_after_file_loaded_uses_the_waiting_extractor_at_the_current_position() {
            let dir = TestDir::new();
            let fake = write_fake_yt_dlp(
                dir.path(),
                r#"printf '{"title":"Guest","duration":4000,"url":"http://127.0.0.1:9009/first.mp4"}'"#,
            );
            let (session, engine) = fake_session();
            engine.report_loads.store(true, Ordering::SeqCst);
            configure_fake(&session, fake);
            // Use a fixture page without a YouTube title request. Inject the
            // successful parallel result only after the first load is playing.
            let page = "https://vimeo.com/987654";
            let DispatchResult::Accepted { request_id } =
                session.dispatch(&open_url_at(page, Some(12.0)))
            else {
                panic!("initial open rejected");
            };
            play_resolved(&session, &engine, 1);
            assert_eq!(session.snapshot().time_pos, Some(130.0));
            let mut replacement = lock(&engine.resolved_opens)[0].0.clone();
            replacement.media_url = "http://127.0.0.1:9010/full.mp4".into();
            lock(&session.shared.state)
                .url_resolver
                .stage_guest_fallback(replacement.clone(), request_id, Some(12.0));
            engine.publish_for_loads(
                |_| {},
                vec![(
                    MpvEvent::EndFile {
                        reason: EndFileReason::Error(-13),
                        diagnostic_messages: vec!["HTTP error 403 Forbidden".to_owned()],
                        path: Some("http://127.0.0.1:9009/first.mp4".to_owned()),
                        last_duration: None,
                    },
                    Some(1),
                )],
            );
            assert!(wait_for(|| lock(&engine.resolved_opens).len() == 2));
            assert!(session.snapshot().buffering);
            play_resolved(&session, &engine, 2);
            let opens = lock(&engine.resolved_opens);
            assert_eq!(opens[1].0.media_url, replacement.media_url);
            assert_eq!(opens[1].1, Some(130.0));
            drop(opens);
            assert!(wait_for(|| !session.snapshot().buffering));
            assert_eq!(session.snapshot().source.unwrap().location, page);
        }

        /// A reopen plays the page's kept stream without a `yt-dlp` run; when
        /// the engine cannot play it, the page resolves afresh once, and a
        /// failure of that fresh stream is final.
        #[test]
        fn an_engine_failure_on_a_kept_stream_resolves_the_page_afresh_once() {
            let tmp = TestDir::new();
            let log = tmp.path().join("args.log");
            let fake = write_fake_yt_dlp(
                tmp.path(),
                &format!(
                    r#"echo "$*" >> '{}'
printf '{{"title":"Retried","duration":600,"url":"http://127.0.0.1:9011/v.mp4"}}'"#,
                    log.display()
                ),
            );
            let runs = || fs::read_to_string(&log).unwrap_or_default().lines().count();
            let (session, engine) = fake_session();
            engine.report_loads.store(true, Ordering::SeqCst);
            configure_fake(&session, fake);
            let url = "https://youtu.be/ID0000002";
            let fail = |load: i64| {
                engine.publish_for_loads(
                    |_| {},
                    vec![(
                        MpvEvent::EndFile {
                            reason: EndFileReason::Error(-13),
                            diagnostic_messages: vec!["HTTP error 403 Forbidden".to_owned()],
                            path: Some("http://127.0.0.1:9011/v.mp4".to_owned()),
                            last_duration: None,
                        },
                        Some(load),
                    )],
                );
            };
            assert!(matches!(
                session.dispatch(&open_url_cmd(url)),
                DispatchResult::Accepted { .. }
            ));
            assert!(wait_for(|| lock(&engine.resolved_opens).len() == 1));
            assert!(matches!(
                session.dispatch(&open_url_cmd(url)),
                DispatchResult::Accepted { .. }
            ));
            assert!(wait_for(|| lock(&engine.resolved_opens).len() == 2));
            assert_eq!(runs(), 1, "the reopen used the kept stream");

            fail(2);
            assert!(
                wait_for(|| lock(&engine.resolved_opens).len() == 3),
                "the page resolved afresh"
            );
            assert_eq!(runs(), 2);

            fail(3);
            thread::sleep(Duration::from_millis(300));
            assert_eq!(lock(&engine.resolved_opens).len(), 3, "no further attempt");
            assert_eq!(runs(), 2);
        }

        #[test]
        fn a_url_start_time_opens_the_same_video_at_that_second() {
            let tmp = TestDir::new();
            let log = tmp.path().join("args.log");
            let fake = write_fake_yt_dlp(
                tmp.path(),
                &format!(
                    r#"for last; do :; done; echo "$last" >> '{}'
printf '{{"title":"Timed","duration":4000,"url":"http://127.0.0.1:9009/v.mp4"}}'"#,
                    log.display()
                ),
            );
            let (session, engine) = fake_session();
            engine.report_loads.store(true, Ordering::SeqCst);
            configure_fake(&session, fake);
            let video = "https://youtu.be/ID0000001";

            assert!(matches!(
                session.dispatch(&open_url_cmd(video)),
                DispatchResult::Accepted { .. }
            ));
            play_resolved(&session, &engine, 1);
            assert!(matches!(
                session.dispatch(&open_url_cmd("https://youtu.be/ID0000001?t=1h2m3s")),
                DispatchResult::Accepted { .. }
            ));
            play_resolved(&session, &engine, 2);
            assert!(matches!(
                session.dispatch(&open_url_at(
                    "https://youtu.be/ID0000001#t=1:30",
                    Some(10.0)
                )),
                DispatchResult::Accepted { .. }
            ));
            play_resolved(&session, &engine, 3);

            let opens = lock(&engine.resolved_opens).clone();
            assert!(
                opens
                    .iter()
                    .all(|(resolved, _)| resolved.original_url == video)
            );
            assert_eq!(
                opens[1].1,
                Some(3723.0),
                "the URL's time wins over the saved position"
            );
            assert_eq!(
                opens[2].1,
                Some(10.0),
                "the open's own start wins over the URL's"
            );
            assert_eq!(
                fs::read_to_string(&log).expect("yt-dlp log"),
                format!("{video}\n"),
                "yt-dlp resolves the whole video, once: the timed reopens reuse it"
            );
            assert_eq!(
                session.snapshot().source.map(|source| source.location),
                Some(video.to_owned())
            );

            let QueryResult::History {
                result: HistoryQueryResult::WelcomeShelf { entries, .. },
            } = session.query(&Query::History {
                query: HistoryQuery::WelcomeShelf {
                    limit: 5,
                    utc_offset_seconds: 0,
                },
            })
            else {
                panic!("expected WelcomeShelf");
            };
            assert_eq!(entries.len(), 1, "{entries:?}");
            assert_eq!(entries[0].source.location, video);
        }

        #[test]
        fn private_session_suppresses_url_history_writes() {
            let tmp = TestDir::new();
            let fake = write_fake_yt_dlp(
                tmp.path(),
                r#"printf '{"title":"Private Clip","duration":45,"url":"http://127.0.0.1:9004/v.mp4"}'"#,
            );
            let (session, engine) = fake_session();
            engine.report_loads.store(true, Ordering::SeqCst);
            assert_eq!(
                session.dispatch(&Command::ConfigureUrlResolver {
                    mode: UrlResolverMode::Executable,
                    executable: Some(fake),
                    timeout_ms: Some(UNHURRIED_RESOLVE_MS),
                }),
                DispatchResult::Applied {}
            );
            let _ = session.dispatch(&Command::History {
                action: HistoryAction::SetPrivate { enabled: true },
            });
            let original = "https://www.youtube.com/watch?v=private01";
            assert!(matches!(
                session.dispatch(&open_url_cmd(original)),
                DispatchResult::Accepted { .. }
            ));
            wait_for_resolved_open(&session, &engine, tmp.path());
            engine.publish_for_loads(
                |obs| {
                    obs.playback.duration = Some(45.0);
                    obs.playback.time_pos = Some(10.0);
                    obs.title = Some("Private Clip".to_owned());
                },
                vec![(
                    MpvEvent::FileLoaded {
                        video_dimensions: None,
                    },
                    Some(1),
                )],
            );
            assert!(wait_for(|| session.snapshot().status == Status::Playing));
            let QueryResult::History {
                result:
                    HistoryQueryResult::WelcomeShelf {
                        entries,
                        private_session,
                    },
            } = session.query(&Query::History {
                query: HistoryQuery::WelcomeShelf {
                    limit: 5,
                    utc_offset_seconds: 0,
                },
            })
            else {
                panic!("expected WelcomeShelf");
            };
            assert!(private_session);
            assert!(entries.is_empty());
        }
    }

    mod integration_handoffs {
        use super::*;
        use crate::protocol::{
            IntegrationCapabilityId, IntegrationProbe, LinkAction, LinkOrigin, PlaylistAction,
            Query, QueryResult,
        };
        use std::fs;
        use std::path::PathBuf;
        use std::sync::atomic::AtomicU64;

        struct TestDir(PathBuf);

        impl TestDir {
            fn new() -> Self {
                static COUNTER: AtomicU64 = AtomicU64::new(0);
                let id = COUNTER.fetch_add(1, Ordering::Relaxed);
                let dir = std::env::temp_dir()
                    .join(format!("okp-integration-test-{}-{id}", std::process::id()));
                let _ = fs::remove_dir_all(&dir);
                fs::create_dir_all(&dir).expect("create temp test dir");
                Self(dir)
            }

            fn path(&self) -> &std::path::Path {
                &self.0
            }
        }

        impl Drop for TestDir {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        #[test]
        fn ok_player_links_open_seek_add_next_and_reject_unsafe_targets() {
            let tmp = TestDir::new();
            let dir_a = tmp.path().join("a");
            let dir_b = tmp.path().join("b");
            let dir_c = tmp.path().join("c");
            fs::create_dir_all(&dir_a).unwrap();
            fs::create_dir_all(&dir_b).unwrap();
            fs::create_dir_all(&dir_c).unwrap();
            let clip_a = dir_a.join("alpha.mp4");
            let clip_b = dir_b.join("beta.mp4");
            let clip_c = dir_c.join("gamma.mp4");
            let note = tmp.path().join("notes.txt");
            fs::write(&clip_a, b"mp4").unwrap();
            fs::write(&clip_b, b"mp4").unwrap();
            fs::write(&clip_c, b"mp4").unwrap();
            fs::write(&note, b"txt").unwrap();

            let (session, engine) = fake_session();
            engine.report_loads.store(true, Ordering::SeqCst);

            let open_uri = format!("ok-player://open?path={}&t=42", clip_a.display());
            let QueryResult::LinkInspection { inspection } = session.query(&Query::InspectLink {
                uri: open_uri.clone(),
            }) else {
                panic!("expected LinkInspection");
            };
            assert!(inspection.is_link);
            assert_eq!(inspection.action, Some(LinkAction::Open));
            assert!(inspection.presents_window);

            assert_eq!(
                session.dispatch(&Command::HandleLink {
                    uri: open_uri,
                    origin: LinkOrigin::LaunchServices,
                }),
                DispatchResult::Applied {}
            );
            assert!(wait_for(|| {
                session
                    .snapshot()
                    .source
                    .as_ref()
                    .is_some_and(|s| s.location == clip_a.to_string_lossy())
            }));
            engine.publish_for_loads(
                |obs| {
                    obs.playback.duration = Some(120.0);
                    obs.playback.time_pos = Some(42.0);
                },
                vec![(
                    MpvEvent::FileLoaded {
                        video_dimensions: None,
                    },
                    Some(1),
                )],
            );
            assert!(wait_for(|| session.snapshot().status == Status::Playing));

            // `add` while playing must not raise the window (`presents_window == false`).
            let add_uri = format!("ok-player://add?path={}", clip_b.display());
            let QueryResult::LinkInspection { inspection } = session.query(&Query::InspectLink {
                uri: add_uri.clone(),
            }) else {
                panic!("expected LinkInspection");
            };
            assert!(!inspection.presents_window);
            assert_eq!(inspection.action, Some(LinkAction::Add));

            // Queue `beta` (`add`) and then `gamma` (`next` -> plays right after current `alpha`).
            assert_eq!(
                session.dispatch(&Command::HandleLink {
                    uri: add_uri,
                    origin: LinkOrigin::BrowserBridge,
                }),
                DispatchResult::Applied {}
            );
            assert_eq!(
                session.dispatch(&Command::HandleLink {
                    uri: format!("ok-player://next?path={}", clip_c.display()),
                    origin: LinkOrigin::LaunchServices,
                }),
                DispatchResult::Applied {}
            );
            assert!(wait_for(|| {
                let QueryResult::Playlist { playlist } = session.query(&Query::Playlist {}) else {
                    return false;
                };
                playlist.items.len() >= 3
                    && playlist
                        .items
                        .iter()
                        .any(|i| i.source.location == clip_b.to_string_lossy())
                    && playlist
                        .items
                        .iter()
                        .any(|i| i.source.location == clip_c.to_string_lossy())
            }));
            let QueryResult::Playlist { playlist } = session.query(&Query::Playlist {}) else {
                panic!("expected playlist");
            };
            let current_idx = playlist.current_index.expect("current index");
            assert_eq!(
                playlist.items[current_idx + 1].source.location,
                clip_c.to_string_lossy(),
                "next must insert immediately after current"
            );

            // Re-opening the same active target with a new timestamp seeks instead of reloading.
            let opens_before = lock(&engine.forwarded)
                .iter()
                .filter(|(cmd, _)| matches!(cmd, Command::Open { .. }))
                .count();
            assert_eq!(
                session.dispatch(&Command::HandleLink {
                    uri: format!("ok-player://open?path={}&t=75", clip_a.display()),
                    origin: LinkOrigin::LaunchServices,
                }),
                DispatchResult::Applied {}
            );
            assert!(wait_for(|| {
                lock(&engine.forwarded).iter().any(|(cmd, _)| {
                    matches!(
                        cmd,
                        Command::Seek {
                            seconds,
                            mode: SeekMode::Absolute,
                            ..
                        } if (*seconds - 75.0).abs() < 0.01
                    )
                })
            }));
            let opens_after = lock(&engine.forwarded)
                .iter()
                .filter(|(cmd, _)| matches!(cmd, Command::Open { .. }))
                .count();
            assert_eq!(
                opens_before, opens_after,
                "same target + t= must seek without reloading"
            );

            // Hostile / invalid links (non-media file, unsupported scheme, command injection)
            // must be rejected with fixed link-free notices and never disturb active playback.
            let _ = session.drain_events();
            assert_eq!(
                session.dispatch(&Command::HandleLink {
                    uri: format!("ok-player://open?path={}", note.display()),
                    origin: LinkOrigin::LaunchServices,
                }),
                DispatchResult::Applied {}
            );
            assert!(wait_for(|| {
                session.drain_events().into_iter().any(|ev| {
                    matches!(ev, Event::Notice { text } if text.starts_with("Link ignored:") && !text.contains("notes.txt"))
                })
            }));
            assert!(matches!(
                session.dispatch(&Command::HandleLink {
                    uri: "ok-player://exec?cmd=rm".to_owned(),
                    origin: LinkOrigin::LaunchServices,
                }),
                DispatchResult::Rejected { .. }
            ));
            assert_eq!(
                session
                    .snapshot()
                    .source
                    .as_ref()
                    .map(|s| s.location.as_str()),
                Some(clip_a.to_string_lossy().as_ref()),
                "rejected links must never disrupt active playback"
            );
        }

        #[test]
        fn disabling_uri_scheme_handling_declines_links_and_reports_off_in_status() {
            let tmp = TestDir::new();
            let clip = tmp.path().join("clip.mp4");
            fs::write(&clip, b"mp4").unwrap();
            let settings = SettingsStore::open_at(tmp.path().join("settings.json"));
            let fake = Arc::new(FakeState::default());
            let session = Session::start(
                Box::new(FakeEngine(Arc::clone(&fake))),
                SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
                Some(settings),
            );

            assert_eq!(
                session.dispatch(&Command::SetUriSchemeHandling { enabled: false }),
                DispatchResult::Applied {}
            );
            let _ = session.drain_events();
            assert_eq!(
                session.dispatch(&Command::HandleLink {
                    uri: format!("ok-player://open?path={}", clip.display()),
                    origin: LinkOrigin::LaunchServices,
                }),
                DispatchResult::NoOp {}
            );
            let notices: Vec<String> = session
                .drain_events()
                .into_iter()
                .filter_map(|e| match e {
                    Event::Notice { text } => Some(text),
                    _ => None,
                })
                .collect();
            assert!(notices.iter().any(|n| n.contains("disabled in Settings")));
            assert_eq!(session.snapshot().source, None);

            let mut probe = IntegrationProbe::default();
            probe.uri_scheme.bundle_registered = true;
            let QueryResult::IntegrationStatus { status } =
                session.query(&Query::IntegrationStatus { probe })
            else {
                panic!("expected IntegrationStatus");
            };
            assert!(!status.uri_scheme_handling_enabled);
            let uri_row = status
                .rows
                .iter()
                .find(|r| r.id == IntegrationCapabilityId::UriScheme)
                .unwrap();
            assert_eq!(uri_row.value, "Off");
        }

        #[test]
        fn companion_launch_args_apply_resume_and_track_selection_and_reject_mixed_link_argv() {
            let tmp = TestDir::new();
            let clip = tmp.path().join("episode.mkv");
            fs::write(&clip, b"mkv").unwrap();
            let (session, engine) = fake_session();
            engine.report_loads.store(true, Ordering::SeqCst);

            // Link mixed with extra CLI switches is rejected as a whole.
            assert!(matches!(
                session.dispatch(&Command::HandleLaunchArgs {
                    args: vec![
                        "--resume".to_owned(),
                        "15".to_owned(),
                        format!("ok-player://open?path={}", clip.display()),
                    ],
                    origin: LinkOrigin::CommandLine,
                }),
                DispatchResult::Rejected { .. }
            ));
            assert_eq!(session.snapshot().source, None);

            // Companion launch with --resume, --audio 2, --sub off opens and selects tracks on load.
            assert!(matches!(
                session.dispatch(&Command::HandleLaunchArgs {
                    args: vec![
                        clip.to_string_lossy().into_owned(),
                        "--resume".to_owned(),
                        "1:30".to_owned(),
                        "--audio".to_owned(),
                        "2".to_owned(),
                        "--sub".to_owned(),
                        "off".to_owned(),
                    ],
                    origin: LinkOrigin::CommandLine,
                }),
                DispatchResult::Accepted { .. }
            ));
            let opened = lock(&engine.forwarded)
                .iter()
                .find_map(|(cmd, _)| match cmd {
                    Command::Open {
                        source,
                        resume_from,
                        audio_track,
                        ..
                    } => Some((source.clone(), *resume_from, *audio_track)),
                    _ => None,
                })
                .expect("expected Open forwarded");
            assert_eq!(opened.0.location, clip.to_string_lossy());
            assert_eq!(opened.1, Some(90.0));
            assert_eq!(opened.2, Some(2));

            engine.publish_for_loads(
                |obs| {
                    obs.playback.duration = Some(600.0);
                    obs.tracks = vec![
                        okp_mpv::Track {
                            id: 1,
                            kind: okp_mpv::TrackKind::Audio,
                            selected: true,
                            external: false,
                            default: true,
                            forced: false,
                            hearing_impaired: false,
                            visual_impaired: false,
                            title: Some("English".to_owned()),
                            lang: Some("eng".to_owned()),
                            codec: None,
                            audio_channels: None,
                            external_filename: None,
                        },
                        okp_mpv::Track {
                            id: 2,
                            kind: okp_mpv::TrackKind::Audio,
                            selected: false,
                            external: false,
                            default: false,
                            forced: false,
                            hearing_impaired: false,
                            visual_impaired: false,
                            title: Some("Japanese".to_owned()),
                            lang: Some("jpn".to_owned()),
                            codec: None,
                            audio_channels: None,
                            external_filename: None,
                        },
                        okp_mpv::Track {
                            id: 1,
                            kind: okp_mpv::TrackKind::Subtitle,
                            selected: true,
                            external: false,
                            default: true,
                            forced: false,
                            hearing_impaired: false,
                            visual_impaired: false,
                            title: Some("English".to_owned()),
                            lang: Some("eng".to_owned()),
                            codec: None,
                            audio_channels: None,
                            external_filename: None,
                        },
                    ];
                },
                vec![(
                    MpvEvent::FileLoaded {
                        video_dimensions: None,
                    },
                    Some(1),
                )],
            );
            assert!(wait_for(|| session.snapshot().status == Status::Playing));
            let forwarded = lock(&engine.forwarded);
            assert!(forwarded.iter().any(|(c, _)| matches!(
                c,
                Command::SelectTrack {
                    kind: TrackKind::Audio,
                    id: Some(2)
                }
            )));
            assert!(forwarded.iter().any(|(c, _)| matches!(
                c,
                Command::SelectTrack {
                    kind: TrackKind::Subtitle,
                    id: None
                }
            )));
            drop(forwarded);

            // Query IntegrationStatus under private session vs normal session.
            let _ = session.dispatch(&Command::History {
                action: HistoryAction::SetPrivate { enabled: true },
            });
            let mut probe = IntegrationProbe::default();
            probe.companion_handoff.cli_handoff_supported = true;
            let QueryResult::IntegrationStatus { status } =
                session.query(&Query::IntegrationStatus { probe })
            else {
                panic!("expected IntegrationStatus");
            };
            let comp = status
                .rows
                .iter()
                .find(|r| r.id == IntegrationCapabilityId::CompanionHandoff)
                .unwrap();
            assert_eq!(comp.value, "Paused (Private)");
            assert!(
                !status.diagnostics_text.contains("episode.mkv"),
                "diagnostics must never leak raw media paths"
            );
            let _ = session.dispatch(&Command::Playlist {
                action: PlaylistAction::ClearQueue {},
            });
        }
    }

    mod replay_cache_session_tests {
        use super::*;
        use std::fs;
        use std::io::{BufRead, BufReader, Write as _};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicU64, AtomicUsize};

        use crate::replay_cache::ReplayCacheSourceState;
        #[cfg(unix)]
        use crate::replay_cache::ReplayCacheStatusKind;

        /// The chapters, the frames and Up Next while a partial copy plays (#1600).
        #[cfg(unix)]
        mod partial_copy_page;

        struct TestDir(PathBuf);

        impl TestDir {
            fn new() -> Self {
                static COUNTER: AtomicU64 = AtomicU64::new(0);
                let id = COUNTER.fetch_add(1, Ordering::Relaxed);
                let dir = std::env::temp_dir()
                    .join(format!("okp-replay-cache-test-{}-{id}", std::process::id()));
                let _ = fs::remove_dir_all(&dir);
                fs::create_dir_all(&dir).expect("create temp test dir");
                Self(dir)
            }

            fn path(&self) -> &Path {
                &self.0
            }
        }

        impl Drop for TestDir {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        fn make_fake_engine() -> (Box<dyn Engine>, Arc<FakeState>) {
            let state = Arc::new(FakeState::default());
            state.report_loads.store(true, Ordering::SeqCst);
            (Box::new(FakeEngine(Arc::clone(&state))), state)
        }

        #[cfg(unix)]
        #[test]
        fn legacy_youtube_copy_opens_offline_after_upgrade() {
            open_legacy_youtube_copy("");
        }

        #[cfg(unix)]
        #[test]
        fn legacy_youtube_copy_opens_after_the_preferred_language_fails() {
            open_legacy_youtube_copy("jpn");
        }

        #[cfg(unix)]
        fn seed_legacy_youtube_copy(cache_dir: &Path) -> PathBuf {
            use okp_core::media_download::{DownloadJobId, DownloadedMedia};
            use okp_core::replay_cache::ReplayCache;
            use okp_core::replay_handoff::{CachedMediaMetadata, compute_content_fingerprint};

            let url = "https://www.youtube.com/watch?v=fixture0001";
            let cache = ReplayCache::open(cache_dir.join("replay-cache"), 1024 * 1024).unwrap();
            let staging = cache
                .begin_download_for_format(
                    url,
                    DownloadJobId(1),
                    Some(url_resolver::DEFAULT_YTDL_FORMAT),
                )
                .unwrap();
            let media = staging
                .download_target()
                .staging_directory
                .join("media.mp4");
            // The fake engine does not decode, but the replay must pass the real
            // container verifier. Supply a complete MP4 box layout.
            let boxes = [
                b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00isommp41".as_slice(),
                b"\x00\x00\x00\x20moov\x00\x00\x00\x18mvhd\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00",
                b"\x00\x00\x00\x0cmdat\x00\x00\x00\x00",
            ];
            fs::write(&media, boxes.concat()).unwrap();
            let length = fs::metadata(&media).unwrap().len();
            let fingerprint = compute_content_fingerprint(&media).unwrap();
            cache
                .complete_download_with_metadata(
                    staging,
                    DownloadedMedia::new(media, length).unwrap(),
                    1,
                    Some(fingerprint),
                    Some(CachedMediaMetadata {
                        video_id: Some("fixture0001".into()),
                        availability: Some("public".into()),
                        container_verified: true,
                        has_video: Some(true),
                        has_audio: Some(false),
                        verified_duration_ms: Some(1000),
                        ..CachedMediaMetadata::default()
                    }),
                )
                .unwrap();
            let pinned = cache
                .pin_for_verification(url, Some(url_resolver::DEFAULT_YTDL_FORMAT))
                .unwrap()
                .expect("valid legacy replay fixture");
            assert!(matches!(
                verify_pinned_candidate(&pinned, &AtomicBool::new(false)),
                ReplayIntegrityVerdict::Verified
            ));
            pinned.path.clone()
        }

        #[cfg(unix)]
        fn open_legacy_youtube_copy(language: &str) {
            let root = TestDir::new();
            let cache_dir = root.path().join("cache");
            let url = "https://www.youtube.com/watch?v=fixture0001";
            seed_legacy_youtube_copy(&cache_dir);
            let (engine, _) = make_fake_engine();
            let session = Session::start_with_cache(
                engine,
                SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
                Some(SettingsStore::open_at(root.path().join("settings.json"))),
                Some(cache_dir),
            );
            let tool = root.path().join("fake-yt-dlp");
            okp_test_fixtures::write_executable(
                &tool,
                "#!/bin/sh\ntouch \"$0.attempted\"\nexit 1\n",
            );
            use_yt_dlp(&session, Some(&tool));
            assert_eq!(
                session.dispatch(&Command::AudioSettings {
                    action: AudioSettingsAction::SetLanguage {
                        language: language.to_owned(),
                    },
                }),
                DispatchResult::Applied {}
            );
            assert!(matches!(
                session.dispatch(&history_open_url_cmd(url)),
                DispatchResult::Accepted { .. }
            ));
            assert!(
                wait_for(|| {
                    replay_query(&session).active_source_state
                        == ReplayCacheSourceState::PlayingCached
                }),
                "legacy copy did not play with preference {language:?}"
            );
            assert_eq!(
                tool.with_extension("attempted").exists(),
                !language.is_empty()
            );
        }

        #[cfg(unix)]
        #[test]
        fn legacy_stream_failure_replays_after_second_403() {
            legacy_stream_failure(LegacyFailure::SecondRefusal);
        }

        #[cfg(unix)]
        #[test]
        fn legacy_stream_failure_replays_after_connection_drop() {
            legacy_stream_failure(LegacyFailure::Disconnected);
        }

        #[cfg(unix)]
        #[test]
        fn legacy_stream_failure_keeps_original_error_if_copy_is_corrupt() {
            legacy_stream_failure(LegacyFailure::CorruptCopy);
        }

        #[cfg(unix)]
        #[test]
        fn legacy_stream_failure_does_not_replay_after_file_loaded() {
            legacy_stream_failure(LegacyFailure::AfterFileLoaded);
        }

        #[cfg(unix)]
        #[test]
        fn legacy_guest_start_replays_after_page_resolve_fails() {
            legacy_stream_failure(LegacyFailure::HeldResolveFailed);
        }

        #[cfg(unix)]
        #[test]
        fn legacy_guest_start_replays_after_second_403() {
            legacy_stream_failure(LegacyFailure::HeldSecondRefusal);
        }

        #[cfg(unix)]
        #[test]
        fn legacy_guest_start_does_not_replay_after_release() {
            legacy_stream_failure(LegacyFailure::AfterGuestRelease);
        }

        #[cfg(unix)]
        #[derive(Clone, Copy)]
        enum LegacyFailure {
            SecondRefusal,
            Disconnected,
            CorruptCopy,
            AfterFileLoaded,
            HeldResolveFailed,
            HeldSecondRefusal,
            AfterGuestRelease,
        }

        #[cfg(unix)]
        fn legacy_stream_failure(scenario: LegacyFailure) {
            use LegacyFailure::*;
            let corrupt = matches!(scenario, CorruptCopy);
            let loaded = matches!(scenario, AfterFileLoaded | AfterGuestRelease);
            let retry = matches!(
                scenario,
                SecondRefusal | HeldResolveFailed | HeldSecondRefusal
            );
            let message = if retry {
                "HTTP error 403 Forbidden"
            } else {
                "Connection reset by peer"
            };
            let root = TestDir::new();
            let cache_dir = root.path().join("cache");
            let cached = seed_legacy_youtube_copy(&cache_dir);
            if corrupt {
                let modified = fs::metadata(&cached).unwrap().modified().unwrap();
                let mut bytes = fs::read(&cached).unwrap();
                bytes[4] = 0;
                fs::write(&cached, bytes).unwrap();
                // Keep the index's file revision so corruption is found by the
                // verifier after the candidate has been pinned.
                fs::File::options()
                    .write(true)
                    .open(&cached)
                    .unwrap()
                    .set_modified(modified)
                    .unwrap();
            }
            let (engine, handle) = make_fake_engine();
            let session = Session::start_with_cache(
                engine,
                SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
                Some(SettingsStore::open_at(root.path().join("settings.json"))),
                Some(cache_dir),
            );
            let tool = root.path().join("fake-yt-dlp");
            let stream = "http://127.0.0.1:9009/stream.mp4";
            okp_test_fixtures::write_executable(
                &tool,
                format!(
                    r#"#!/bin/sh
printf '%s' '{{"title":"Fixture","duration":120,"url":"{stream}"}}'
"#
                ),
            );
            use_yt_dlp(&session, Some(&tool));
            assert_eq!(
                session.dispatch(&Command::AudioSettings {
                    action: AudioSettingsAction::SetLanguage {
                        language: "jpn".into(),
                    },
                }),
                DispatchResult::Applied {}
            );
            let url = "https://www.youtube.com/watch?v=fixture0001";
            {
                // This fixture tests playback. Supply the opening title and
                // disable poster fetching so both preview paths stay offline.
                let mut state = lock(&session.shared.state);
                state.playlist.set_url_title(url.into(), "Fixture".into());
                state.url_posters = crate::url_poster::SessionUrlPosters::new(None);
            }
            let Command::Open { source, .. } = open_url_cmd(url) else {
                unreachable!();
            };
            let DispatchResult::Accepted { request_id } = session.dispatch(&Command::Open {
                source,
                resume_from: Some(12.0),
                audio_track: None,
                subtitle_track: None,
            }) else {
                panic!("open rejected");
            };
            assert!(wait_for(|| lock(&handle.resolved_opens).len() == 1));
            let next = root.path().join("next.mp4");
            fs::write(&next, b"queued").unwrap();
            assert_eq!(
                session.dispatch(&Command::Playlist {
                    action: PlaylistAction::Queue {
                        sources: vec![MediaSource::local(&next)],
                        mode: QueueMode::Append,
                    },
                }),
                DispatchResult::Applied {}
            );
            let diagnostic_messages = vec![message.to_owned()];
            let reason = EndFileReason::Error(-13);
            let failure = || MpvEvent::EndFile {
                reason,
                diagnostic_messages: diagnostic_messages.clone(),
                path: Some(stream.to_owned()),
                last_duration: None,
            };
            let resolve_fails = matches!(scenario, HeldResolveFailed);
            if resolve_fails {
                okp_test_fixtures::write_executable(&tool, "#!/bin/sh\nexit 1\n");
            }
            let held = matches!(scenario, HeldResolveFailed | HeldSecondRefusal);
            if held || matches!(scenario, AfterGuestRelease) {
                // The fake engine normally opens without holding guest playback.
                // Keep FileLoaded and the pre-release refusal under one lock.
                let engine = session.shared.engine.as_ref();
                let observation = engine.observe();
                let mut state = lock(&session.shared.state);
                state.guest_start = Some(GuestStart::Loading);
                assert!(!state.reconcile_event(
                    engine,
                    EntryEvent {
                        event: MpvEvent::FileLoaded {
                            video_dimensions: None,
                        },
                        playlist_entry_id: Some(1),
                    },
                    &observation,
                ));
                assert_eq!(state.machine.machine().status(), PlaybackStatus::Opening);
                if held {
                    assert!(!state.reconcile_event(
                        engine,
                        EntryEvent {
                            event: failure(),
                            playlist_entry_id: Some(1),
                        },
                        &observation,
                    ));
                    assert_eq!(state.pending_stream_retry.as_deref(), Some(url));
                    state.notify_signal.notify();
                } else {
                    let now = Instant::now() + Duration::from_secs(1);
                    assert!(!state.check_youtube_transport(engine, &observation, now));
                    assert!(matches!(state.guest_start, Some(GuestStart::Releasing(_))));
                    assert!(state.check_youtube_transport(
                        engine,
                        &observation,
                        now + Duration::from_secs(1),
                    ));
                    assert_eq!(state.machine.machine().status(), PlaybackStatus::Playing);
                }
            } else if loaded {
                play_loaded(&handle, 1);
                assert!(wait_for(|| session.snapshot().status == Status::Playing));
            }

            if !held {
                session.drain_events();
            }
            if retry {
                if !held {
                    lock(&session.shared.state)
                        .playlist
                        .set_url_title(url.into(), "Fixture".into());
                    handle.publish_for_loads(|_| {}, vec![(failure(), Some(1))]);
                }
                if !resolve_fails {
                    assert!(wait_for(|| lock(&handle.resolved_opens).len() == 2));
                    assert_eq!(session.snapshot().status, Status::Opening);
                }
            }
            let load = if retry && !resolve_fails { 2 } else { 1 };
            if corrupt {
                // Hold reconciliation through both reports so verification cannot finish
                // between observing the first failure and checking the waiting state.
                let engine = session.shared.engine.as_ref();
                let observation = engine.observe();
                let mut state = lock(&session.shared.state);
                for _ in 0..2 {
                    state.reconcile_event(
                        engine,
                        EntryEvent {
                            event: failure(),
                            playlist_entry_id: Some(load),
                        },
                        &observation,
                    );
                    assert_eq!(state.machine.machine().status(), PlaybackStatus::Opening);
                    assert!(!state.end_failed);
                }
                state.notify_signal.notify();
            } else if !resolve_fails {
                handle.publish_for_loads(|_| {}, vec![(failure(), Some(load))]);
            }

            if !corrupt && !loaded {
                assert!(
                    wait_for(|| {
                        lock(&handle.forwarded).iter().any(|(command, _)| {
                            matches!(command, Command::Open { source, resume_from, .. }
                            if source == &MediaSource::local(&cached) && *resume_from == Some(12.0))
                        })
                    }),
                    "legacy copy was never opened at the requested position"
                );
                play_loaded(&handle, load + 1);
                assert!(wait_for(|| session.snapshot().status == Status::Playing));
                let events = session.drain_events();
                assert!(!statuses_of(&events).contains(&Status::Ended));
                assert!(!events.iter().any(|event| matches!(
                    event,
                    Event::Error {
                        kind: ErrorKind::LoadFailed,
                        ..
                    }
                )));
            } else {
                assert!(wait_for(|| session.snapshot().status == Status::Ended));
                let errors = session
                    .drain_events()
                    .into_iter()
                    .filter_map(|event| match event {
                        Event::Error {
                            kind: ErrorKind::LoadFailed,
                            message,
                            request_id,
                        } => Some((message, request_id)),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                assert_eq!(
                    errors,
                    vec![(
                        endfile_error(reason, &diagnostic_messages).unwrap(),
                        corrupt.then_some(request_id),
                    )],
                );
                assert!(forwarded_open_after(&handle, 0).is_none());
            }
            let QueryResult::Playlist { playlist } = session.query(&Query::Playlist {}) else {
                panic!("expected playlist");
            };
            assert_eq!(playlist.current_index, Some(0));
            let locations = playlist
                .items
                .iter()
                .map(|item| item.source.location.as_str())
                .collect::<Vec<_>>();
            assert_eq!(locations, [url, next.to_str().unwrap()]);
        }

        fn replay_query(session: &Session) -> ReplayCacheView {
            match session.query(&Query::ReplayCache {}) {
                QueryResult::ReplayCache { replay_cache } => replay_cache,
                other => panic!("expected ReplayCache query result, got {other:?}"),
            }
        }

        fn open_url_cmd(url: &str) -> Command {
            Command::Open {
                source: MediaSource {
                    kind: SourceKind::Url,
                    location: url.to_owned(),
                    path_bytes: None,
                },
                resume_from: None,
                audio_track: None,
                subtitle_track: None,
            }
        }

        /// The History page's (or Continue watching shelf's) reopen of `url`.
        fn history_open_url_cmd(url: &str) -> Command {
            Command::History {
                action: HistoryAction::Open {
                    source: MediaSource {
                        kind: SourceKind::Url,
                        location: url.to_owned(),
                        path_bytes: None,
                    },
                    resume_from: None,
                },
            }
        }

        /// The source of the first `Open` the engine received after `skip` commands.
        fn forwarded_open_after(handle: &FakeState, skip: usize) -> Option<MediaSource> {
            lock(&handle.forwarded)
                .iter()
                .skip(skip)
                .find_map(|(cmd, _)| match cmd {
                    Command::Open { source, .. } => Some(source.clone()),
                    _ => None,
                })
        }

        fn spawn_media_server(
            clips: Vec<(&'static str, Vec<u8>)>,
        ) -> (String, Arc<AtomicUsize>, Arc<AtomicBool>, JoinHandle<()>) {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let addr = listener.local_addr().unwrap();
            let hits = Arc::new(AtomicUsize::new(0));
            let stop = Arc::new(AtomicBool::new(false));
            let hits_bg = Arc::clone(&hits);
            let stop_bg = Arc::clone(&stop);
            let handle = thread::spawn(move || {
                while !stop_bg.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let mut reader = BufReader::new(stream.try_clone().unwrap());
                            let mut line = String::new();
                            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                                continue;
                            }
                            let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
                            loop {
                                let mut header = String::new();
                                if reader.read_line(&mut header).unwrap_or(0) == 0
                                    || header == "\r\n"
                                {
                                    break;
                                }
                            }
                            hits_bg.fetch_add(1, Ordering::AcqRel);
                            if let Some((_, body)) = clips.iter().find(|(p, _)| *p == path) {
                                let _ = write!(
                                    stream,
                                    "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                    body.len()
                                );
                                let _ = stream.write_all(body);
                            } else {
                                let _ = write!(
                                    stream,
                                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                                );
                            }
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(10));
                        }
                        Err(_) => break,
                    }
                }
            });
            (format!("http://{addr}"), hits, stop, handle)
        }

        #[test]
        fn karaoke_vocal_level_persists_across_sessions() {
            let root = TestDir::new();
            let settings_path = root.path().join("settings.json");
            let start = || {
                let (engine, _handle) = make_fake_engine();
                Session::start_with_cache(
                    engine,
                    SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
                    Some(SettingsStore::open_at(settings_path.clone())),
                    Some(root.path().join("cache")),
                )
            };
            let level = |session: &Session| match session.query(&Query::Karaoke {}) {
                QueryResult::Karaoke { karaoke } => karaoke.vocal_level,
                other => panic!("unexpected reply {other:?}"),
            };
            let set = |session: &Session, level: u8| {
                session.dispatch(&Command::Karaoke {
                    action: KaraokeAction::SetVocalLevel { level },
                })
            };
            let session = start();
            assert_eq!(level(&session), 0);
            assert!(matches!(
                set(&session, 120),
                DispatchResult::Rejected {
                    reason: RejectReason::InvalidArgument,
                    ..
                }
            ));
            assert!(!settings_path.exists(), "a rejected level writes nothing");
            assert_eq!(set(&session, 35), DispatchResult::Applied {});
            assert_eq!(set(&session, 35), DispatchResult::NoOp {});
            let saved: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&settings_path).unwrap()).unwrap();
            assert_eq!(saved["lyrics"]["karaoke_vocal_level"], 35);
            drop(session);
            let session = start();
            assert_eq!(
                level(&session),
                35,
                "the level comes back from settings.json"
            );
        }

        #[test]
        fn open_in_karaoke_plays_the_cached_result_and_history_shows_the_badge() {
            use crate::history::{HistoryQuery, HistoryQueryResult};
            use crate::protocol::{KaraokeMode, KaraokeState};
            use okp_core::karaoke::{INSTRUMENTAL_ARTIFACT, KaraokeCache, cache_key};
            let root = TestDir::new();
            let media = root.path().join("song.mp3");
            fs::write(&media, b"audio").unwrap();
            let cache_dir = root.path().join("cache");
            let cache = KaraokeCache::new(&cache_dir);
            let key = cache_key(&media).unwrap();
            let staging = cache.stage(&key).unwrap();
            fs::write(staging.join(INSTRUMENTAL_ARTIFACT), b"stem").unwrap();
            cache.commit(&key, &staging, Some(5)).unwrap();
            let source = MediaSource {
                kind: SourceKind::Local,
                location: media.to_string_lossy().into_owned(),
                path_bytes: None,
            };
            let mut store = crate::history::HistoryStore::in_memory();
            store.record_source_opened(
                &source.to_item(),
                Some(6.0),
                false,
                okp_core::nfo_metadata::HistoryTitleUpdate::Preserve,
            );
            let (engine, fake) = make_fake_engine();
            let session = Session::start_with_cache(
                engine,
                SessionHistory::with_store(store),
                None,
                Some(cache_dir),
            );
            let karaoke = |session: &Session| match session.query(&Query::Karaoke {}) {
                QueryResult::Karaoke { karaoke } => karaoke,
                other => panic!("unexpected reply {other:?}"),
            };

            // Private Session reads the cache: Open in Karaoke never needs the service.
            let _ = session.dispatch(&Command::History {
                action: HistoryAction::SetPrivate { enabled: true },
            });
            assert!(matches!(
                session.dispatch(&Command::Karaoke {
                    action: KaraokeAction::Open {
                        source: source.clone(),
                        resume_from: None,
                    },
                }),
                DispatchResult::Accepted { .. }
            ));
            assert!(matches!(
                fake.forwarded().last(),
                Some(Command::Open { source: opened, .. }) if *opened == source
            ));
            assert_eq!(karaoke(&session).state, KaraokeState::Unavailable);
            fake.publish_for_loads(
                |obs| {
                    obs.playback.duration = Some(6.0);
                    obs.audio_metadata = Some(okp_mpv::AudioMetadata {
                        title: Some("Song".to_owned()),
                        artist: None,
                        album: None,
                    });
                },
                vec![(
                    MpvEvent::FileLoaded {
                        video_dimensions: None,
                    },
                    Some(1),
                )],
            );
            assert!(wait_for(|| karaoke(&session).state == KaraokeState::Ready));
            assert_eq!(karaoke(&session).mode, KaraokeMode::Instrumental);
            let _ = session.dispatch(&Command::History {
                action: HistoryAction::SetPrivate { enabled: false },
            });

            // A history row of the same file shows the badge once the background check ran.
            let badge = |session: &Session| match session.query(&Query::History {
                query: HistoryQuery::PageWindow {
                    search: String::new(),
                    utc_offset_seconds: 0,
                    limit: 10,
                },
            }) {
                QueryResult::History {
                    result: HistoryQueryResult::Page { sections, .. },
                } => sections
                    .iter()
                    .flat_map(|section| section.entries.iter())
                    .find(|entry| entry.source == source)
                    .map(|entry| entry.karaoke),
                other => panic!("unexpected reply {other:?}"),
            };
            assert!(
                wait_for(|| badge(&session) == Some(Some(true))),
                "badge {:?} in {:?}",
                badge(&session),
                session.query(&Query::History {
                    query: HistoryQuery::PageWindow {
                        search: String::new(),
                        utc_offset_seconds: 0,
                        limit: 10,
                    },
                })
            );
            let file = fs::File::options().write(true).open(&media).unwrap();
            file.set_modified(std::time::SystemTime::now() + Duration::from_secs(60))
                .unwrap();
            drop(file);
            assert!(
                wait_for(|| badge(&session) == Some(None)),
                "a changed file loses the badge"
            );
        }

        #[test]
        fn karaoke_service_settings_persist_and_the_connection_test_reaches_the_service() {
            use crate::protocol::{KaraokeConnectionState, KaraokeTokenEdit};
            let root = TestDir::new();
            let settings_path = root.path().join("settings.json");
            let store = SettingsStore::open_at(settings_path.clone());
            let (base, _hits, stop, server) = spawn_media_server(vec![(
                "/me",
                br#"{"subject":"lan","state":"trusted_lan","is_admin":true}"#.to_vec(),
            )]);
            let (engine, _handle) = make_fake_engine();
            let session = Session::start_with_cache(
                engine,
                SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
                Some(store),
                Some(root.path().join("cache")),
            );
            let service = |session: &Session| match session.query(&Query::KaraokeService {}) {
                QueryResult::KaraokeService { karaoke_service } => karaoke_service,
                other => panic!("unexpected reply {other:?}"),
            };

            assert!(matches!(
                session.dispatch(&Command::Karaoke {
                    action: KaraokeAction::SaveService {
                        service_url: "not a url".to_owned(),
                        token: KaraokeTokenEdit::Keep {},
                    },
                }),
                DispatchResult::Rejected {
                    reason: RejectReason::InvalidArgument,
                    ..
                }
            ));
            assert!(!settings_path.exists(), "a rejected URL writes nothing");
            assert_eq!(
                service(&session).connection,
                KaraokeConnectionState::NotSetUp
            );

            assert_eq!(
                session.dispatch(&Command::Karaoke {
                    action: KaraokeAction::SaveService {
                        service_url: format!("{base}/"),
                        token: KaraokeTokenEdit::Set {
                            token: "lan-token-0123456789".to_owned(),
                        },
                    },
                }),
                DispatchResult::Applied {}
            );
            let saved: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&settings_path).unwrap()).unwrap();
            assert_eq!(saved["lyrics"]["karaoke_service_url"], base.as_str());
            assert_eq!(
                saved["lyrics"]["karaoke_service_token"],
                "lan-token-0123456789"
            );
            let view = service(&session);
            assert_eq!(view.service_url.as_deref(), Some(base.as_str()));
            assert_eq!(view.token_hint.as_deref(), Some("••••6789"));
            assert_eq!(view.connection, KaraokeConnectionState::Untested);

            assert_eq!(
                session.dispatch(&Command::Karaoke {
                    action: KaraokeAction::TestConnection {},
                }),
                DispatchResult::Applied {}
            );
            let deadline = Instant::now() + WAIT_LIMIT;
            let view = loop {
                let view = service(&session);
                if view.connection != KaraokeConnectionState::Testing || Instant::now() > deadline {
                    break view;
                }
                thread::sleep(Duration::from_millis(20));
            };
            assert_eq!(view.connection, KaraokeConnectionState::Connected);
            assert_eq!(view.message, "Connected · Trusted network");
            stop.store(true, std::sync::atomic::Ordering::Release);
            server.join().unwrap();
        }

        /// A `yt-dlp` stand-in: the probe answers a VOD (or live / playlist when the URL
        /// says so) and a download writes a valid 1.0s WAV (16044 bytes). Every download is logged.
        #[cfg(unix)]
        fn fake_yt_dlp(dir: &Path) -> (PathBuf, PathBuf) {
            let sample_rate: u32 = 8000;
            let channels: u16 = 1;
            let bits_per_sample: u16 = 16;
            let byte_rate = sample_rate * u32::from(channels) * u32::from(bits_per_sample / 8);
            let block_align = channels * (bits_per_sample / 8);
            let data_size = byte_rate;
            let riff_size = 36 + data_size;
            let mut wav = Vec::with_capacity((44 + data_size) as usize);
            wav.extend_from_slice(b"RIFF");
            wav.extend_from_slice(&riff_size.to_le_bytes());
            wav.extend_from_slice(b"WAVE");
            wav.extend_from_slice(b"fmt ");
            wav.extend_from_slice(&16u32.to_le_bytes());
            wav.extend_from_slice(&1u16.to_le_bytes());
            wav.extend_from_slice(&channels.to_le_bytes());
            wav.extend_from_slice(&sample_rate.to_le_bytes());
            wav.extend_from_slice(&byte_rate.to_le_bytes());
            wav.extend_from_slice(&block_align.to_le_bytes());
            wav.extend_from_slice(&bits_per_sample.to_le_bytes());
            wav.extend_from_slice(b"data");
            wav.extend_from_slice(&data_size.to_le_bytes());
            wav.resize((44 + data_size) as usize, 0);
            let wav_path = dir.join("fixture.wav");
            fs::write(&wav_path, &wav).unwrap();

            let executable = dir.join("fake-yt-dlp");
            let log = dir.join("fake-yt-dlp.log");
            let script = format!(
                r#"#!/usr/bin/env bash
set -eu
url="${{@: -1}}"
vid="vod"
case "$url" in
  *v=*) vid="${{url##*v=}}"; vid="${{vid%%&*}}" ;;
esac
paths=""
for ((i=1; i<=$#; i++)); do
  if [[ "${{!i}}" == "--dump-single-json" ]]; then
    if [[ "$url" == *"playlist"* ]]; then echo '{{"_type":"playlist","entries":[{{"id":"1"}}]}}'; exit 0; fi
    if [[ "$url" == *"live"* ]]; then echo '{{"id":"live","is_live":true,"live_status":"is_live"}}'; exit 0; fi
    echo '{{"id":"'"$vid"'","title":"Fixture VOD","duration":1.0,"availability":"public","is_live":false,"url":"http://127.0.0.1:9/stream.mp4"}}'
    exit 0
  fi
  if [[ "${{!i}}" == "--paths" ]]; then next=$((i+1)); paths="${{!next}}"; fi
done
[[ -n "$paths" ]] || exit 1
echo "$url" >> '{log}'
out="$paths/media.wav"
cp '{wav}' "$out"
printf 'OKP-PROGRESS\t16044\t16044\t16044\n'
printf 'OKP-OUTPUT\t"%s"\n' "$out"
printf 'OKP-META\t%s\t1.0\tNA\tnone\tpcm_s16le\tNA\tpublic\tfalse\tnot_live\tnone\n' "$vid"
"#,
                log = log.display(),
                wav = wav_path.display(),
            );
            okp_test_fixtures::write_executable(&executable, script);
            (executable, log)
        }

        #[cfg(unix)]
        fn downloads(log: &Path) -> Vec<String> {
            fs::read_to_string(log)
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect()
        }

        #[cfg(unix)]
        fn use_yt_dlp(session: &Session, executable: Option<&Path>) {
            let command = match executable {
                Some(path) => Command::ConfigureUrlResolver {
                    mode: okp_core::url_resolver::UrlResolverMode::Executable,
                    executable: Some(path.to_string_lossy().into_owned()),
                    timeout_ms: Some(UNHURRIED_RESOLVE_MS),
                },
                None => Command::ConfigureUrlResolver {
                    mode: okp_core::url_resolver::UrlResolverMode::Missing,
                    executable: None,
                    timeout_ms: None,
                },
            };
            assert_eq!(session.dispatch(&command), DispatchResult::Applied {});
        }

        fn play_loaded(handle: &FakeState, request_id: i64) {
            handle.publish_for_loads(
                |obs| {
                    obs.playback.duration = Some(12.0);
                    obs.playback.paused = false;
                },
                vec![(
                    MpvEvent::FileLoaded {
                        video_dimensions: None,
                    },
                    Some(request_id),
                )],
            );
        }

        /// Two online items in a row (#1239): `yt-dlp` resolves both for playback,
        /// but the replay cache's separate metadata probe exits with an error.
        /// Playback and Next carry on, neither item becomes a saved replay, and the
        /// status names the cause without a URL, title or the tool's output.
        #[cfg(unix)]
        #[test]
        fn playback_and_next_continue_when_the_replay_probe_fails_for_consecutive_items() {
            use crate::protocol::PlaylistAction;

            let root = TestDir::new();
            let cache_dir = root.path().join("cache");
            let settings_path = root.path().join("settings.json");
            let store = SettingsStore::open_at(settings_path);
            let log = root.path().join("runs.log");
            let executable = root.path().join("fake-yt-dlp");
            let script = format!(
                r#"#!/usr/bin/env bash
set -eu
url="${{@: -1}}"
case " $* " in
  *" --flat-playlist "*)
    echo "probe $url" >> '{log}'
    echo 'ERROR: Private Fixture Title https://private.example.test/?sig=secret' >&2
    exit 1 ;;
  *" --paths "*)
    echo "download $url" >> '{log}'
    exit 1 ;;
  *" --dump-single-json "*)
    echo "resolve $url" >> '{log}'
    id="${{url##*v=}}"
    printf '{{"title":"Private Fixture Title","url":"http://127.0.0.1:9/%s.mp4","duration":12}}' "$id"
    exit 0 ;;
esac
exit 2
"#,
                log = log.display()
            );
            okp_test_fixtures::write_executable(&executable, script);
            let runs = || -> Vec<String> {
                fs::read_to_string(&log)
                    .unwrap_or_default()
                    .lines()
                    .map(str::to_owned)
                    .collect()
            };

            let (engine, handle) = make_fake_engine();
            let session = Session::start_with_cache(
                engine,
                SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
                Some(store),
                Some(cache_dir),
            );
            use_yt_dlp(&session, Some(&executable));

            let first = "https://www.youtube.com/watch?v=fixture0001";
            let second = "https://www.youtube.com/watch?v=fixture0002";
            let url_source = |location: &str| MediaSource {
                kind: SourceKind::Url,
                location: location.to_owned(),
                path_bytes: None,
            };
            assert!(matches!(
                session.dispatch(&Command::Playlist {
                    action: PlaylistAction::Open {
                        sources: vec![url_source(first), url_source(second)],
                        subtitles: Vec::new(),
                    },
                }),
                DispatchResult::Accepted { .. } | DispatchResult::Applied {}
            ));

            let failed_label = "Replay not saved: yt-dlp could not read this video's details";
            for (index, page) in [first, second].into_iter().enumerate() {
                // Playback resolves the page and plays it.
                assert!(
                    wait_for(|| lock(&handle.resolved_opens).len() > index),
                    "{page} never reached the engine; runs: {:?}",
                    runs()
                );
                let load = handle.loads.load(Ordering::SeqCst);
                play_loaded(&handle, load);
                assert!(wait_for(|| {
                    let snapshot = session.snapshot();
                    snapshot.status == Status::Playing
                        && snapshot.source.as_ref().map(|s| s.location.as_str()) == Some(page)
                }));

                // The background probe fails, at every public access step.
                assert!(
                    wait_for(|| replay_query(&session).status_label == failed_label),
                    "status for {page}: {:?}; runs: {:?}",
                    replay_query(&session).status_label,
                    runs()
                );
                let view = replay_query(&session);
                assert_eq!(view.status, ReplayCacheStatusKind::Error);
                assert_eq!(view.entry_count, 0, "a failed probe is never saved");
                assert_eq!(view.staged_bytes, 0);
                assert!(!view.downloading);
                assert_ne!(
                    view.active_source_state,
                    ReplayCacheSourceState::CachedReady
                );
                let shown = format!(
                    "{} {} {}",
                    view.status_label,
                    view.active_source_label,
                    view.last_notice.clone().unwrap_or_default()
                );
                for leak in [
                    "youtube",
                    "fixture",
                    "Private",
                    "secret",
                    "exit status",
                    "ERROR",
                ] {
                    assert!(!shown.contains(leak), "{leak:?} leaked into {shown:?}");
                }
                // Still playing the item after the probe failed.
                let snapshot = session.snapshot();
                assert_eq!(snapshot.status, Status::Playing);
                assert_eq!(
                    snapshot.source.as_ref().map(|s| s.location.as_str()),
                    Some(page)
                );

                if index == 0 {
                    assert!(matches!(
                        session.dispatch(&Command::Playlist {
                            action: PlaylistAction::Next {},
                        }),
                        DispatchResult::Accepted { .. } | DispatchResult::Applied {}
                    ));
                }
            }

            let runs = runs();
            let probes = runs.iter().filter(|run| run.starts_with("probe ")).count();
            assert_eq!(probes, 4, "two public steps per item: {runs:?}");
            assert!(
                !runs.iter().any(|run| run.starts_with("download ")),
                "nothing downloads after a failed probe: {runs:?}"
            );
            assert!(runs.iter().any(|run| run == &format!("resolve {first}")));
            assert!(runs.iter().any(|run| run == &format!("resolve {second}")));
        }

        /// The check that prepares a fresh copy for playback runs on a thread of its own and
        /// holds the file a little longer than the film stays open (#1538).
        #[cfg(unix)]
        #[test]
        fn clear_right_after_close_does_not_keep_a_copy_whose_check_winds_down() {
            let root = TestDir::new();
            let (yt_dlp, _) = fake_yt_dlp(root.path());
            let (engine, handle) = make_fake_engine();
            let session = Session::start_with_cache(
                engine,
                SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
                Some(SettingsStore::open_at(root.path().join("settings.json"))),
                Some(root.path().join("cache")),
            );
            use_yt_dlp(&session, Some(&yt_dlp));
            let url = "http://127.0.0.1:9/clip-a.mp4";
            assert!(matches!(
                session.dispatch(&open_url_cmd(url)),
                DispatchResult::Accepted { .. }
            ));
            play_loaded(&handle, 1);
            assert!(wait_for(|| replay_query(&session).entry_count == 1));
            let check = lock(&session.shared.state)
                .replay_cache
                .pin_candidate_for_handoff(url, None)
                .expect("the copy is there to check");
            let clear = Command::ReplayCache {
                action: ReplayCacheAction::Clear {},
            };

            let _ = session.dispatch(&Command::Close {});
            assert_eq!(session.dispatch(&clear), DispatchResult::Applied {});

            assert_eq!(replay_query(&session).entry_count, 0, "Clear kept the copy");
            let copy = check.path.clone();
            drop(check);
            assert!(!copy.exists(), "the file outlived the last reader");
        }

        #[cfg(unix)]
        #[test]
        fn direct_url_replay_saves_through_yt_dlp_hits_without_refetch_evicts_and_falls_back() {
            let root = TestDir::new();
            let cache_dir = root.path().join("cache");
            let settings_path = root.path().join("settings.json");
            let store = SettingsStore::open_at(settings_path.clone());
            let (yt_dlp, log) = fake_yt_dlp(root.path());

            let (engine, handle) = make_fake_engine();
            let session = Session::start_with_cache(
                engine,
                SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
                Some(store),
                Some(cache_dir.clone()),
            );
            use_yt_dlp(&session, Some(&yt_dlp));
            assert_eq!(
                replay_query(&session).status_label,
                "Ready for eligible public videos"
            );

            // Configure a tight 24000-byte limit: holds 1 clip (16044 B), evicts on 2nd.
            assert_eq!(
                session.dispatch(&Command::ReplayCache {
                    action: ReplayCacheAction::SetLimit { max_bytes: 24_000 },
                }),
                DispatchResult::Applied {}
            );
            let url_a = "http://127.0.0.1:9/clip-a.mp4".to_owned();
            let url_b = "http://127.0.0.1:9/clip-b.mp4".to_owned();

            assert!(matches!(
                session.dispatch(&open_url_cmd(&url_a)),
                DispatchResult::Accepted { .. }
            ));
            play_loaded(&handle, 1);
            assert!(wait_for(|| {
                let v = replay_query(&session);
                v.status == ReplayCacheStatusKind::Ready && v.entry_count == 1
            }));
            let ready_view = replay_query(&session);
            assert_eq!(ready_view.used_bytes, 16_044);
            assert_eq!(
                ready_view.active_source_state,
                ReplayCacheSourceState::CachedReady
            );
            assert_eq!(downloads(&log), vec![url_a.clone()]);

            // Opening clip-a again through Open URL (not History) plays the saved
            // copy too: any open of a page saved before starts from disk.
            let _ = session.dispatch(&Command::Close {});
            let forwarded_before_plain = lock(&handle.forwarded).len();
            assert!(matches!(
                session.dispatch(&open_url_cmd(&url_a)),
                DispatchResult::Accepted { .. }
            ));
            let mut opened_plain = None;
            assert!(wait_for(|| {
                opened_plain = forwarded_open_after(&handle, forwarded_before_plain);
                opened_plain.is_some()
            }));
            let opened_plain = opened_plain.expect("a plain reopen reaches the engine");
            assert_eq!(opened_plain.kind, SourceKind::Local);
            let plain_view = replay_query(&session);
            assert_eq!(
                plain_view.active_source_state,
                ReplayCacheSourceState::PlayingCached
            );
            assert_eq!(plain_view.pinned_count, 1);
            play_loaded(&handle, 2);
            assert!(wait_for(|| session.snapshot().status == Status::Playing));
            thread::sleep(Duration::from_millis(80));
            assert_eq!(downloads(&log).len(), 1);
            assert_eq!(replay_query(&session).entry_count, 1);

            // Close and reopen clip-a from History: must hit local cache without a new
            // download, while keeping the canonical URL as the logical source.
            let _ = session.dispatch(&Command::Close {});
            let forwarded_before = lock(&handle.forwarded).len();
            assert!(matches!(
                session.dispatch(&history_open_url_cmd(&url_a)),
                DispatchResult::Accepted { .. }
            ));
            let mut opened_local = None;
            assert!(wait_for(|| {
                opened_local = forwarded_open_after(&handle, forwarded_before);
                opened_local.is_some()
            }));
            let opened_local =
                opened_local.expect("cached replay open should reach engine as local file");
            assert_eq!(opened_local.kind, SourceKind::Local);
            let canonical_cache =
                fs::canonicalize(&cache_dir).unwrap_or_else(|_| cache_dir.clone());
            let canonical_opened = fs::canonicalize(&opened_local.location)
                .unwrap_or_else(|_| Path::new(&opened_local.location).to_path_buf());
            assert!(canonical_opened.starts_with(&canonical_cache));
            assert_eq!(
                session.snapshot().source,
                Some(MediaSource {
                    kind: SourceKind::Url,
                    location: url_a.clone(),
                    path_bytes: None
                })
            );
            let hit_view = replay_query(&session);
            assert_eq!(
                hit_view.active_source_state,
                ReplayCacheSourceState::PlayingCached
            );
            assert_eq!(hit_view.pinned_count, 1);
            assert_eq!(downloads(&log).len(), 1);

            // Clear while pinned retains the active cached replay and never deletes unowned files.
            let unowned = cache_dir.join("replay-cache/files/user-note.txt");
            fs::write(&unowned, b"keep").unwrap();
            assert_eq!(
                session.dispatch(&Command::ReplayCache {
                    action: ReplayCacheAction::Clear {},
                }),
                DispatchResult::Applied {}
            );
            assert_eq!(replay_query(&session).entry_count, 1);
            assert!(unowned.exists());

            // Release pin by opening clip-b; clip-b downloads and evicts clip-a under 24000 B cap.
            assert!(matches!(
                session.dispatch(&open_url_cmd(&url_b)),
                DispatchResult::Accepted { .. }
            ));
            play_loaded(&handle, 4);
            assert!(wait_for(|| {
                let v = replay_query(&session);
                v.active_source_state == ReplayCacheSourceState::CachedReady && v.entry_count == 1
            }));
            assert_eq!(replay_query(&session).used_bytes, 16_044);

            // Reopening evicted clip-a from History falls back to streaming URL.
            let forwarded_before_miss = lock(&handle.forwarded).len();
            assert!(matches!(
                session.dispatch(&history_open_url_cmd(&url_a)),
                DispatchResult::Accepted { .. }
            ));
            let opened_miss = forwarded_open_after(&handle, forwarded_before_miss)
                .expect("cache miss should stream original URL");
            assert_eq!(opened_miss.kind, SourceKind::Url);
            assert_eq!(opened_miss.location, url_a);

            // Lowering limit to 512 B immediately evicts clip-b when unpinned.
            assert_eq!(
                session.dispatch(&Command::ReplayCache {
                    action: ReplayCacheAction::SetLimit { max_bytes: 512 },
                }),
                DispatchResult::Applied {}
            );
            assert_eq!(replay_query(&session).entry_count, 0);
            assert_eq!(replay_query(&session).used_bytes, 0);
            assert!(unowned.exists());
        }

        /// As on Linux: without `yt-dlp` nothing is saved, whatever the URL, and the status
        /// says why from the start; installing it makes the cache ready.
        #[cfg(unix)]
        #[test]
        fn without_yt_dlp_no_url_is_cached_and_the_status_says_so() {
            let root = TestDir::new();
            let cache_dir = root.path().join("cache");
            let (yt_dlp, log) = fake_yt_dlp(root.path());
            let (engine, handle) = make_fake_engine();
            let session = Session::start_with_cache(
                engine,
                SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
                None,
                Some(cache_dir.clone()),
            );
            use_yt_dlp(&session, None);
            let idle = replay_query(&session);
            assert_eq!(idle.status, ReplayCacheStatusKind::ToolUnavailable);
            assert_eq!(idle.status_label, "yt-dlp is not installed");

            let url = "http://127.0.0.1:9/direct.mp4";
            assert!(matches!(
                session.dispatch(&open_url_cmd(url)),
                DispatchResult::Accepted { .. }
            ));
            play_loaded(&handle, 1);
            assert!(wait_for(|| session.snapshot().status == Status::Playing));
            thread::sleep(Duration::from_millis(80));
            let view = replay_query(&session);
            assert_eq!(view.status_label, "yt-dlp is not installed");
            assert_eq!(
                view.active_source_state,
                ReplayCacheSourceState::StreamingMiss
            );
            assert_eq!(view.entry_count, 0);
            assert!(downloads(&log).is_empty());
            assert!(!cache_dir.join("replay-cache").exists());

            use_yt_dlp(&session, Some(&yt_dlp));
            assert_eq!(
                replay_query(&session).status_label,
                "Ready for eligible public videos"
            );
        }

        #[cfg(unix)]
        #[test]
        fn private_session_never_creates_or_writes_replay_cache() {
            let root = TestDir::new();
            let cache_dir = root.path().join("cache");
            let replay_dir = cache_dir.join("replay-cache");
            let (yt_dlp, log) = fake_yt_dlp(root.path());

            let (engine, handle) = make_fake_engine();
            let session = Session::start_with_cache(
                engine,
                SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
                None,
                Some(cache_dir),
            );
            use_yt_dlp(&session, Some(&yt_dlp));

            assert_eq!(
                session.dispatch(&Command::History {
                    action: HistoryAction::SetPrivate { enabled: true },
                }),
                DispatchResult::History {
                    result: HistoryActionResult::Done {},
                }
            );
            let url = "http://127.0.0.1:9/private.mp4";
            assert!(matches!(
                session.dispatch(&history_open_url_cmd(url)),
                DispatchResult::Accepted { .. }
            ));
            play_loaded(&handle, 1);
            assert!(wait_for(|| session.snapshot().status == Status::Playing));
            thread::sleep(Duration::from_millis(80));

            let view = replay_query(&session);
            assert!(view.private_session);
            assert_eq!(view.status, ReplayCacheStatusKind::Private);
            assert_eq!(
                view.active_source_state,
                ReplayCacheSourceState::ExcludedPrivate
            );
            assert_eq!(view.entry_count, 0);
            assert!(downloads(&log).is_empty());
            assert!(
                !replay_dir.exists(),
                "Private Session must never create or write the replay cache directory"
            );
        }

        #[test]
        fn cached_replay_engine_error_invalidates_and_falls_back_to_streaming() {
            let root = TestDir::new();
            let cache_dir = root.path().join("cache");
            let url = "http://127.0.0.1:9/corrupt.mp4";
            let cache = okp_core::replay_cache::ReplayCache::open(
                cache_dir.join("replay-cache"),
                1024 * 1024,
            )
            .unwrap();
            let staging = cache
                .begin_download(url, okp_core::media_download::DownloadJobId(1))
                .unwrap();
            let staged_file = staging
                .download_target()
                .staging_directory
                .join("media.mp4");
            fs::write(&staged_file, b"corrupt-bytes").unwrap();
            let cached_path = cache
                .complete_download(
                    staging,
                    okp_core::media_download::DownloadedMedia::new(staged_file, 13).unwrap(),
                    1,
                )
                .unwrap()
                .path;
            drop(cache);

            let (engine, handle) = make_fake_engine();
            let session = Session::start_with_cache(
                engine,
                SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
                None,
                Some(cache_dir),
            );

            assert!(matches!(
                session.dispatch(&history_open_url_cmd(url)),
                DispatchResult::Accepted { .. }
            ));
            assert!(wait_for(|| {
                replay_query(&session).active_source_state == ReplayCacheSourceState::PlayingCached
            }));

            // Simulate libmpv rejecting the corrupted local replay file asynchronously.
            handle.publish_for_loads(
                |_| {},
                vec![(
                    MpvEvent::EndFile {
                        reason: EndFileReason::Error(-13),
                        diagnostic_messages: vec!["Failed to recognize file format".to_owned()],
                        path: Some(cached_path.to_string_lossy().into_owned()),
                        last_duration: None,
                    },
                    Some(1),
                )],
            );

            assert!(wait_for(|| {
                lock(&handle.forwarded).iter().any(|(cmd, _)| {
                    matches!(
                        cmd,
                        Command::Open {
                            source: MediaSource {
                                kind: SourceKind::Url,
                                location, path_bytes: None },
                            ..
                        } if location == url
                    )
                })
            }));
            assert!(!cached_path.exists());
            assert_eq!(replay_query(&session).entry_count, 0);
        }

        #[cfg(unix)]
        #[test]
        fn an_active_youtube_replay_yields_once_when_playback_runs_short() {
            for buffering in [false, true] {
                let root = TestDir::new();
                let tool = root.path().join("mock-download");
                let started = root.path().join("mock-download.started");
                okp_test_fixtures::write_executable(
                    &tool,
                    r#"#!/bin/sh
case " $* " in
    *" --dump-single-json "*)
        echo '{"id":"okvod12345","title":"Test","duration":20.0,"availability":"public","url":"http://127.0.0.1:9/stream.mp4","is_live":false}'
        ;;
    *" --paths "*)
        echo started >> "$0.started"
        exec sleep 600
        ;;
    *) exit 1 ;;
esac
"#,
                );
                let (engine, handle) = make_fake_engine();
                let session = Session::start_with_cache(
                    engine,
                    SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
                    None,
                    Some(root.path().join("cache")),
                );
                use_yt_dlp(&session, Some(&tool));
                let url = "https://www.youtube.com/watch?v=okvod12345";
                assert!(matches!(
                    session.dispatch(&open_url_cmd(url)),
                    DispatchResult::Accepted { .. }
                ));
                assert!(wait_for(|| !lock(&handle.resolved_opens).is_empty()));
                handle.publish(
                    |obs| {
                        obs.playback.duration = Some(20.0);
                        obs.playback.cache_duration = Some(12.0);
                    },
                    vec![],
                );
                play_loaded(&handle, 1);
                // `>>` creates the marker before `echo` writes it; wait for the
                // write itself so the yield below cannot kill the mock between
                // the two and leave an empty marker.
                assert!(wait_for(|| {
                    fs::read_to_string(&started).is_ok_and(|text| text == "started\n")
                }));
                assert_eq!(
                    replay_query(&session).status,
                    ReplayCacheStatusKind::Downloading
                );
                // Both a real cache pause and an impending underrun must free
                // the network without pausing or reopening the foreground video.
                handle.publish(
                    |obs| {
                        obs.playback.time_pos = Some(4.0);
                        obs.playback.cache_duration = (!buffering).then_some(0.5);
                        obs.buffering = buffering;
                    },
                    vec![],
                );
                assert!(wait_for(|| {
                    replay_query(&session).status == ReplayCacheStatusKind::Idle
                }));
                handle.publish(
                    |obs| {
                        obs.playback.cache_duration = Some(8.0);
                        obs.buffering = false;
                    },
                    vec![],
                );
                assert_eq!(replay_query(&session).status, ReplayCacheStatusKind::Idle);
                assert_eq!(replay_query(&session).entry_count, 0);
                assert_eq!(fs::read_to_string(started).unwrap(), "started\n");
                assert_eq!(session.snapshot().status, Status::Playing);
                assert_eq!(lock(&handle.resolved_opens).len(), 1);
                assert!(
                    !handle.forwarded().iter().any(|cmd| matches!(
                        cmd,
                        Command::SetPaused { .. } | Command::TogglePause {}
                    ))
                );
            }
        }

        #[test]
        fn yt_dlp_replay_cache_downloads_vod_and_rejects_live_and_playlist() {
            #[cfg(unix)]
            {
                let root = TestDir::new();
                let cache_dir = root.path().join("cache");
                let fake_yt_dlp = root.path().join("fake-yt-dlp");
                let script = r#"#!/usr/bin/env bash
set -eu
url="${@: -1}"
dump=0
paths=""
for ((i=1; i<=$#; i++)); do
  arg="${!i}"
  if [[ "$arg" == "--dump-single-json" ]]; then dump=1; fi
  if [[ "$arg" == "--paths" ]]; then
    next=$((i+1))
    paths="${!next}"
  fi
done
if [[ "$dump" == "1" ]]; then
  if [[ "$url" == *"playlist"* ]]; then
    echo '{"_type":"playlist","entries":[{"id":"1"}]}'
    exit 0
  fi
  if [[ "$url" == *"live"* ]]; then
    echo '{"id":"live","title":"Fixture Live","url":"http://127.0.0.1:9/live.m3u8","is_live":true,"live_status":"is_live"}'
    exit 0
  fi
  echo '{"id":"okvod12345","title":"Fixture VOD","duration":1.0,"availability":"public","url":"http://127.0.0.1:9/stream.mp4","is_live":false}'
  exit 0
fi
if [[ -n "$paths" ]]; then
  out="$paths/media.wav"
  printf 'RIFF\xa4\x3e\x00\x00WAVEfmt \x10\x00\x00\x00\x01\x00\x01\x00\x40\x1f\x00\x00\x80\x3e\x00\x00\x02\x00\x10\x00data\x80\x3e\x00\x00' > "$out"
  head -c 16000 /dev/zero >> "$out"
  printf 'OKP-PROGRESS\t16044\t16044\t16044\n'
  printf 'OKP-OUTPUT\t"%s"\n' "$out"
  exit 0
fi
exit 1
"#;
                okp_test_fixtures::write_executable(&fake_yt_dlp, script);

                let (engine, handle) = make_fake_engine();
                let session = Session::start_with_cache(
                    engine,
                    SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
                    None,
                    Some(cache_dir),
                );
                assert_eq!(
                    session.dispatch(&Command::ConfigureUrlResolver {
                        mode: okp_core::url_resolver::UrlResolverMode::Executable,
                        executable: Some(fake_yt_dlp.to_string_lossy().into_owned()),
                        timeout_ms: Some(UNHURRIED_RESOLVE_MS),
                    }),
                    DispatchResult::Applied {}
                );

                // 1. Eligible YouTube VOD caches via fake yt-dlp and hits locally on reopen.
                let vod_url = "https://www.youtube.com/watch?v=okvod12345";
                assert!(matches!(
                    session.dispatch(&open_url_cmd(vod_url)),
                    DispatchResult::Accepted { .. }
                ));
                assert!(wait_for(|| !lock(&handle.resolved_opens).is_empty()));
                handle.publish_for_loads(
                    |obs| {
                        obs.playback.duration = Some(60.0);
                        obs.playback.paused = false;
                        obs.playback.cache_duration = Some(0.25);
                        obs.buffering = true;
                    },
                    vec![(
                        MpvEvent::FileLoaded {
                            video_dimensions: None,
                        },
                        Some(1),
                    )],
                );
                // The background copy must not race the first packets or a seek.
                assert!(wait_for(|| session.snapshot().status == Status::Playing));
                assert_eq!(replay_query(&session).status, ReplayCacheStatusKind::Idle);
                handle.publish(|obs| obs.buffering = false, vec![]);
                assert_eq!(replay_query(&session).status, ReplayCacheStatusKind::Idle);
                handle.publish(
                    |obs| {
                        obs.playback.cache_duration = Some(12.0);
                        obs.waiting_for_playback = true;
                    },
                    vec![],
                );
                assert_eq!(replay_query(&session).status, ReplayCacheStatusKind::Idle);
                handle.publish(|obs| obs.waiting_for_playback = false, vec![]);
                assert!(wait_for(|| {
                    let v = replay_query(&session);
                    v.status == ReplayCacheStatusKind::Ready && v.entry_count == 1
                }));

                // 2. Live YouTube stream is never cached.
                let live_url = "https://www.youtube.com/watch?v=oklive1234";
                let _ = session.dispatch(&Command::Close {});
                assert!(matches!(
                    session.dispatch(&open_url_cmd(live_url)),
                    DispatchResult::Accepted { .. }
                ));
                assert!(wait_for(|| lock(&handle.resolved_opens).len() >= 2));
                handle.publish_for_loads(
                    |obs| {
                        obs.playback.duration = None;
                        obs.playback.paused = false;
                    },
                    vec![(
                        MpvEvent::FileLoaded {
                            video_dimensions: None,
                        },
                        Some(2),
                    )],
                );
                thread::sleep(Duration::from_millis(60));
                assert_eq!(replay_query(&session).entry_count, 1);
            }
        }

        #[test]
        fn premature_eof_during_cached_replay_falls_back_to_stream() {
            let root = TestDir::new();
            let cache_dir = root.path().join("cache");
            let url = "http://127.0.0.1:9/premature.mp4";
            let cache = okp_core::replay_cache::ReplayCache::open(
                cache_dir.join("replay-cache"),
                1024 * 1024,
            )
            .unwrap();
            let staging = cache
                .begin_download(url, okp_core::media_download::DownloadJobId(1))
                .unwrap();
            let staged_file = staging
                .download_target()
                .staging_directory
                .join("media.mp4");
            fs::write(&staged_file, b"short-cached-vod").unwrap();
            let cached_path = cache
                .complete_download(
                    staging,
                    okp_core::media_download::DownloadedMedia::new(staged_file, 16).unwrap(),
                    1,
                )
                .unwrap()
                .path;
            drop(cache);

            let (engine, handle) = make_fake_engine();
            let session = Session::start_with_cache(
                engine,
                SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
                None,
                Some(cache_dir),
            );

            assert!(matches!(
                session.dispatch(&history_open_url_cmd(url)),
                DispatchResult::Accepted { .. }
            ));
            assert!(wait_for(|| {
                replay_query(&session).active_source_state == ReplayCacheSourceState::PlayingCached
            }));

            handle.publish_for_loads(
                |obs| {
                    obs.playback.duration = Some(120.0);
                    obs.playback.time_pos = Some(25.0);
                    obs.playback.paused = false;
                },
                vec![(
                    MpvEvent::FileLoaded {
                        video_dimensions: None,
                    },
                    Some(1),
                )],
            );
            assert!(wait_for(|| {
                let snap = session.snapshot();
                snap.status == Status::Playing && snap.time_pos == Some(25.0)
            }));

            handle.publish_for_loads(
                |_| {},
                vec![(
                    MpvEvent::EndFile {
                        reason: EndFileReason::Eof,
                        diagnostic_messages: Vec::new(),
                        path: Some(cached_path.to_string_lossy().into_owned()),
                        last_duration: Some(120.0),
                    },
                    Some(1),
                )],
            );

            assert!(wait_for(|| {
                lock(&handle.forwarded).iter().any(|(cmd, _)| {
                    matches!(
                        cmd,
                        Command::Open {
                            source: MediaSource {
                                kind: SourceKind::Url,
                                location,
                                path_bytes: None,
                            },
                            resume_from: Some(pos),
                            ..
                        } if location == url && (*pos - 25.0).abs() < 1e-6
                    )
                })
            }));
            assert!(!lock(&session.shared.state).stream_recovery_used);
        }

        /// A session that reopened `url` while its copy downloads (#1130): the audio is
        /// whole, ten of the twenty seconds of video are on disk, and the engine plays
        /// them. Returns the growing video and its whole bytes.
        #[cfg(unix)]
        fn partial_replay_session(
            root: &TestDir,
            url: &str,
        ) -> (Session, Arc<FakeState>, PathBuf, Vec<u8>, usize) {
            partial_replay_session_of(root, url, 4)
        }

        /// The same with a video of this many five-second fragments.
        #[cfg(unix)]
        fn partial_replay_session_of(
            root: &TestDir,
            url: &str,
            fragments: u16,
        ) -> (Session, Arc<FakeState>, PathBuf, Vec<u8>, usize) {
            let duration = 5.0 * f64::from(fragments);
            let (engine, handle) = make_fake_engine();
            handle.supports_partial_replay.store(true, Ordering::SeqCst);
            let session = Session::start_with_cache(
                engine,
                SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
                None,
                Some(root.path().join("cache")),
            );
            let (video, first_fragment) =
                crate::replay_cache::partial_fixtures::fragmented_video_of(fragments);
            let (growing, audio) = {
                let mut state = lock(&session.shared.state);
                let selector = state.url_resolver.replay_format_for(url);
                let directory = state.replay_cache.begin_test_download(
                    url,
                    selector.as_deref(),
                    Some(duration),
                );
                (
                    directory.join("media.f401.mp4.part"),
                    directory.join("media.f251.webm"),
                )
            };
            fs::write(&audio, b"finished audio").unwrap();
            fs::write(&growing, &video[..first_fragment + 2500]).unwrap();

            assert!(matches!(
                session.dispatch(&open_url_cmd(url)),
                DispatchResult::Accepted { .. }
            ));
            assert_eq!(
                lock(&handle.partial_loads).clone(),
                vec![(growing.clone(), audio, None, Some(10.0))],
                "the downloaded part plays from disk, up to where it reaches"
            );
            assert!(
                !handle
                    .forwarded()
                    .iter()
                    .any(|command| matches!(command, Command::Open { .. })),
                "nothing was asked of the network"
            );
            handle.publish_for_loads(
                |obs| {
                    obs.playback.duration = Some(duration);
                    obs.playback.time_pos = Some(1.0);
                    obs.playback.paused = false;
                },
                vec![(
                    MpvEvent::FileLoaded {
                        video_dimensions: None,
                    },
                    Some(1),
                )],
            );
            assert!(wait_for(|| {
                let snapshot = session.snapshot();
                snapshot.status == Status::Playing && snapshot.time_pos == Some(1.0)
            }));
            (session, handle, growing, video, first_fragment)
        }

        /// The network open of `url` the engine received, with its start position.
        #[cfg(unix)]
        fn network_open_at(handle: &FakeState, url: &str) -> Option<f64> {
            handle.forwarded().iter().find_map(|command| match command {
                Command::Open {
                    source:
                        MediaSource {
                            kind: SourceKind::Url,
                            location,
                            ..
                        },
                    resume_from,
                    ..
                } if location == url => Some(resume_from.unwrap_or(0.0)),
                _ => None,
            })
        }

        /// The engine reports the end of the partial copy at its boundary, ten seconds.
        #[cfg(unix)]
        fn reach_the_boundary(session: &Session, handle: &FakeState, growing: &Path) {
            handle.publish(|obs| obs.playback.time_pos = Some(10.0), vec![]);
            assert!(wait_for(|| session.snapshot().time_pos == Some(10.0)));
            handle.publish_for_loads(
                |_| {},
                vec![(
                    MpvEvent::EndFile {
                        reason: EndFileReason::Eof,
                        diagnostic_messages: Vec::new(),
                        path: Some(growing.to_string_lossy().into_owned()),
                        last_duration: Some(20.0),
                    },
                    Some(1),
                )],
            );
        }

        #[cfg(unix)]
        #[test]
        fn a_partial_copy_continues_from_the_network_where_it_ends() {
            let root = TestDir::new();
            let url = "http://127.0.0.1:9/long.mp4";
            let (session, handle, growing, video, first_fragment) =
                partial_replay_session(&root, url);

            // Five more seconds arrived: too little to open the copy again.
            fs::write(&growing, &video[..first_fragment + 3999]).unwrap();
            reach_the_boundary(&session, &handle, &growing);
            assert!(wait_for(|| network_open_at(&handle, url).is_some()));
            let continued = network_open_at(&handle, url).unwrap();
            assert!(
                (continued - 10.0).abs() < 1e-6,
                "the network continues at the same place: {continued}"
            );
            assert_eq!(lock(&handle.partial_loads).len(), 1);

            // The download was neither stopped nor refused: its copy is still offered.
            assert!(growing.exists());
            let state = lock(&session.shared.state);
            assert!(state.partial_replay.is_none());
            let selector = state.url_resolver.replay_format_for(url);
            assert!(
                state
                    .replay_cache
                    .open_partial_replay(url, selector.as_deref(), 0.0)
                    .is_some()
            );
        }

        #[cfg(unix)]
        #[test]
        fn a_partial_copy_continues_from_disk_with_what_its_download_added() {
            let root = TestDir::new();
            let url = "http://127.0.0.1:9/long.mp4";
            let (session, handle, growing, video, _) = partial_replay_session(&root, url);

            // The rest of the video arrived while the first ten seconds played, and the
            // downloader gave the finished file its name.
            let finished = growing.with_file_name("media.f401.mp4");
            fs::write(&growing, &video).unwrap();
            fs::rename(&growing, &finished).unwrap();
            reach_the_boundary(&session, &handle, &growing);
            assert!(wait_for(|| lock(&handle.partial_loads).len() == 2));
            let (video_path, _, start, end) = lock(&handle.partial_loads)[1].clone();
            assert_eq!(video_path, finished);
            assert_eq!(start, Some(10.0), "at the same place");
            assert_eq!(end, None, "the whole video is on disk: no boundary is left");
            assert_eq!(network_open_at(&handle, url), None);
        }

        #[cfg(unix)]
        #[test]
        fn a_partial_copy_the_engine_fails_to_load_opens_from_the_network_where_it_was_asked_to() {
            let root = TestDir::new();
            let url = "http://127.0.0.1:9/long.mp4";
            let (engine, handle) = make_fake_engine();
            handle.supports_partial_replay.store(true, Ordering::SeqCst);
            let session = Session::start_with_cache(
                engine,
                SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
                None,
                Some(root.path().join("cache")),
            );
            let (video, first_fragment) = crate::replay_cache::partial_fixtures::fragmented_video();
            let growing = {
                let mut state = lock(&session.shared.state);
                let selector = state.url_resolver.replay_format_for(url);
                let directory =
                    state
                        .replay_cache
                        .begin_test_download(url, selector.as_deref(), Some(20.0));
                fs::write(directory.join("media.f251.webm"), b"finished audio").unwrap();
                directory.join("media.f401.mp4.part")
            };
            fs::write(&growing, &video[..first_fragment + 3999]).unwrap();
            let mut open = open_url_cmd(url);
            if let Command::Open { resume_from, .. } = &mut open {
                *resume_from = Some(4.0);
            }
            assert!(matches!(
                session.dispatch(&open),
                DispatchResult::Accepted { .. }
            ));
            assert_eq!(lock(&handle.partial_loads).len(), 1);

            // The growing file ended inside a fragment header just then: the engine
            // does not recognise such a file.
            handle.publish_for_loads(
                |_| {},
                vec![(
                    MpvEvent::EndFile {
                        reason: EndFileReason::Error(-17),
                        diagnostic_messages: Vec::new(),
                        path: Some(growing.to_string_lossy().into_owned()),
                        last_duration: None,
                    },
                    Some(1),
                )],
            );
            assert!(wait_for(|| network_open_at(&handle, url).is_some()));
            let continued = network_open_at(&handle, url).unwrap();
            assert!((continued - 4.0).abs() < 1e-6, "{continued}");
            // Not the same copy again, though it would still be offered.
            assert_eq!(lock(&handle.partial_loads).len(), 1);
            assert!(growing.exists(), "the download goes on");
        }

        /// The network opens of `url` the engine received.
        #[cfg(unix)]
        fn network_opens(handle: &FakeState, url: &str) -> usize {
            handle
                .forwarded()
                .iter()
                .filter(|command| {
                    matches!(command, Command::Open { source, .. } if source.location == url)
                })
                .count()
        }

        #[cfg(unix)]
        fn seek_to(session: &Session, seconds: f64, mode: SeekMode, precision: SeekPrecision) {
            assert!(matches!(
                session.dispatch(&Command::Seek {
                    seconds,
                    mode,
                    precision,
                }),
                DispatchResult::Accepted { .. }
            ));
        }

        /// The engine's seeks so far.
        #[cfg(unix)]
        fn engine_seeks(handle: &FakeState) -> Vec<f64> {
            handle
                .forwarded()
                .iter()
                .filter_map(|command| match command {
                    Command::Seek { seconds, .. } => Some(*seconds),
                    _ => None,
                })
                .collect()
        }

        #[cfg(unix)]
        #[test]
        fn dragging_the_seek_bar_past_a_partial_copy_opens_the_page_where_it_is_released() {
            let root = TestDir::new();
            let url = "http://127.0.0.1:9/long.mp4";
            let (session, handle, _growing, _, _) = partial_replay_session(&root, url);

            // The drag: a live seek at every move of the thumb, across the boundary.
            for (step, seconds) in [6.0, 9.0, 12.0, 17.0].into_iter().enumerate() {
                seek_to(
                    &session,
                    seconds,
                    SeekMode::Absolute,
                    SeekPrecision::Keyframe,
                );
                handle.publish(
                    |obs| obs.playback.time_pos = Some(1.5 + step as f64),
                    vec![],
                );
                assert!(wait_for(
                    || session.snapshot().time_pos == Some(1.5 + step as f64)
                ));
            }
            assert_eq!(network_open_at(&handle, url), None);
            assert_eq!(
                engine_seeks(&handle),
                vec![6.0],
                "the engine is not sent past the end set for it"
            );

            // The release settles the place.
            seek_to(&session, 18.0, SeekMode::Absolute, SeekPrecision::Exact);
            handle.publish(|_| {}, vec![]);
            assert!(wait_for(|| network_open_at(&handle, url).is_some()));
            let continued = network_open_at(&handle, url).unwrap();
            assert!((continued - 18.0).abs() < 1e-6, "{continued}");
            assert_eq!(engine_seeks(&handle), vec![6.0]);
        }

        #[cfg(unix)]
        #[test]
        fn the_newest_seek_past_a_partial_copy_counts_and_a_seek_back_takes_the_open_back() {
            let root = TestDir::new();
            let url = "http://127.0.0.1:9/long.mp4";
            let (session, handle, _growing, _, _) = partial_replay_session(&root, url);
            // Decided without the event thread in between: the state is asked directly.
            let exits: Vec<Option<(f64, bool)>> = {
                let mut state = lock(&session.shared.state);
                [14.0, 17.0, 5.0]
                    .into_iter()
                    .map(|seconds| {
                        let reply = state.forward(
                            &*session.shared.engine,
                            &Command::Seek {
                                seconds,
                                mode: SeekMode::Absolute,
                                precision: SeekPrecision::Exact,
                            },
                        );
                        assert!(
                            matches!(reply, DispatchResult::Accepted { .. }),
                            "{reply:?}"
                        );
                        state
                            .pending_partial_exit
                            .as_ref()
                            .map(|exit| (exit.at, exit.from_seek))
                    })
                    .collect()
            };
            // The newest place counts, and a seek back onto the disk takes it back.
            assert_eq!(exits, vec![Some((14.0, true)), Some((17.0, true)), None]);
            assert_eq!(engine_seeks(&handle), vec![5.0]);
            assert_eq!(network_open_at(&handle, url), None);
        }

        #[cfg(unix)]
        #[test]
        fn repeated_steps_forward_leave_a_partial_copy_where_they_add_up_to() {
            let root = TestDir::new();
            let url = "http://127.0.0.1:9/long.mp4";
            let (session, handle, _growing, _, _) = partial_replay_session(&root, url);
            // Four presses of five seconds from 0:01 before the engine reports any of
            // them: 0:06 is on disk, 0:11 and what follows is not.
            let exits: Vec<Option<f64>> = {
                let mut state = lock(&session.shared.state);
                (0..4)
                    .map(|_| {
                        let reply = state.forward(
                            &*session.shared.engine,
                            &Command::Seek {
                                seconds: 5.0,
                                mode: SeekMode::Relative,
                                precision: SeekPrecision::Exact,
                            },
                        );
                        assert!(
                            matches!(reply, DispatchResult::Accepted { .. }),
                            "{reply:?}"
                        );
                        state.pending_partial_exit.as_ref().map(|exit| exit.at)
                    })
                    .collect()
            };
            assert_eq!(exits, vec![None, Some(11.0), Some(16.0), Some(20.0)]);
            handle.publish(|_| {}, vec![]);
            assert!(wait_for(|| network_open_at(&handle, url).is_some()));
            let continued = network_open_at(&handle, url).unwrap();
            assert!((continued - 20.0).abs() < 1e-6, "{continued}");
            assert_eq!(engine_seeks(&handle), vec![5.0]);
        }

        #[cfg(unix)]
        #[test]
        fn the_end_of_a_partial_copy_during_a_drag_opens_the_page_where_the_drag_points() {
            let root = TestDir::new();
            let url = "http://127.0.0.1:9/long.mp4";
            let (session, handle, growing, _, _) = partial_replay_session(&root, url);
            seek_to(&session, 17.0, SeekMode::Absolute, SeekPrecision::Keyframe);
            // The thumb is held, and the copy plays on to its end meanwhile.
            handle.publish(|obs| obs.playback.time_pos = Some(2.0), vec![]);
            assert!(wait_for(|| session.snapshot().time_pos == Some(2.0)));
            handle.publish_for_loads(
                |_| {},
                vec![(
                    MpvEvent::EndFile {
                        reason: EndFileReason::Eof,
                        diagnostic_messages: Vec::new(),
                        path: Some(growing.to_string_lossy().into_owned()),
                        last_duration: Some(20.0),
                    },
                    Some(1),
                )],
            );
            assert!(wait_for(|| network_open_at(&handle, url).is_some()));
            let continued = network_open_at(&handle, url).unwrap();
            assert!((continued - 17.0).abs() < 1e-6, "{continued}");
        }

        #[cfg(unix)]
        #[test]
        fn the_place_of_a_drag_that_was_dropped_long_ago_is_not_where_playback_goes() {
            let root = TestDir::new();
            let url = "http://127.0.0.1:9/long.mp4";
            let (session, handle, growing, _, _) = partial_replay_session(&root, url);
            seek_to(&session, 17.0, SeekMode::Absolute, SeekPrecision::Keyframe);
            handle.publish(|obs| obs.playback.time_pos = Some(2.0), vec![]);
            assert!(wait_for(|| session.snapshot().time_pos == Some(2.0)));
            {
                // The drag ended without a release, some time ago.
                let mut state = lock(&session.shared.state);
                let target = state.partial_seek_target.as_mut().expect("the held place");
                target.asked = Instant::now()
                    .checked_sub(PARTIAL_SEEK_TARGET_HOLD + Duration::from_secs(1))
                    .expect("a clock that has run for half a minute");
            }
            handle.publish_for_loads(
                |_| {},
                vec![(
                    MpvEvent::EndFile {
                        reason: EndFileReason::Eof,
                        diagnostic_messages: Vec::new(),
                        path: Some(growing.to_string_lossy().into_owned()),
                        last_duration: Some(20.0),
                    },
                    Some(1),
                )],
            );
            assert!(wait_for(|| network_open_at(&handle, url).is_some()));
            let continued = network_open_at(&handle, url).unwrap();
            assert!((continued - 2.0).abs() < 1e-6, "{continued}");
        }

        #[cfg(unix)]
        #[test]
        fn a_seek_that_settles_a_place_while_the_page_reopens_moves_the_open_there() {
            let root = TestDir::new();
            let url = "http://127.0.0.1:9/long.mp4";
            let (session, handle, _growing, _, _) = partial_replay_session(&root, url);
            seek_to(&session, 14.0, SeekMode::Absolute, SeekPrecision::Exact);
            handle.publish(|_| {}, vec![]);
            assert!(wait_for(|| network_opens(&handle, url) == 1));
            // The release of a drag arrives while the page is still opening.
            seek_to(&session, 18.0, SeekMode::Absolute, SeekPrecision::Exact);
            assert!(wait_for(|| network_opens(&handle, url) == 2));
            let starts: Vec<Option<f64>> = handle
                .forwarded()
                .iter()
                .filter_map(|command| match command {
                    Command::Open { resume_from, .. } => Some(*resume_from),
                    _ => None,
                })
                .collect();
            assert_eq!(starts, vec![Some(14.0), Some(18.0)]);
        }

        #[cfg(unix)]
        #[test]
        fn a_download_the_viewer_cancelled_is_not_started_again_at_the_end_of_the_copy() {
            let root = TestDir::new();
            let url = "http://127.0.0.1:9/long.mp4";
            let (session, handle, growing, _, _) = partial_replay_session(&root, url);
            let _ = session.dispatch(&Command::ReplayCache {
                action: ReplayCacheAction::CancelDownload {},
            });
            lock(&session.shared.state)
                .replay_cache
                .finish_test_cancel();
            reach_the_boundary(&session, &handle, &growing);
            assert!(wait_for(|| network_open_at(&handle, url).is_some()));
            {
                let state = lock(&session.shared.state);
                assert_eq!(state.replay_cache.armed_url(), None);
                assert!(state.replay_cache.viewer_cancel_holds());
            }
            // The viewer opens the page again: that is a new viewing.
            assert!(matches!(
                session.dispatch(&open_url_cmd(url)),
                DispatchResult::Accepted { .. }
            ));
            let state = lock(&session.shared.state);
            assert!(!state.replay_cache.viewer_cancel_holds());
        }

        #[cfg(unix)]
        #[test]
        fn the_place_a_seek_asked_for_is_kept_when_the_player_closes_while_the_page_reopens() {
            let root = TestDir::new();
            let url = "http://127.0.0.1:9/long.mp4";
            let (session, handle, _growing, _, _) = partial_replay_session(&root, url);
            seek_to(&session, 14.0, SeekMode::Absolute, SeekPrecision::Exact);
            handle.publish(|_| {}, vec![]);
            assert!(wait_for(|| network_opens(&handle, url) == 1));
            let _ = session.dispatch(&Command::Close {});
            let state = lock(&session.shared.state);
            let saved = state
                .history
                .saved_position(&PlaylistItem::Url(url.to_owned()));
            assert_eq!(saved, Some(14.0));
        }

        #[cfg(unix)]
        #[test]
        fn a_video_hidden_from_history_stays_hidden_when_its_partial_copy_continues() {
            let root = TestDir::new();
            let url = "http://127.0.0.1:9/long.mp4";
            let (session, handle, growing, _, _) = partial_replay_session(&root, url);
            let item = PlaylistItem::Url(url.to_owned());
            let _ = session.dispatch(&Command::History {
                action: HistoryAction::SetHistoryHidden {
                    source: MediaSource {
                        kind: SourceKind::Url,
                        location: url.to_owned(),
                        path_bytes: None,
                    },
                    hidden: true,
                },
            });
            assert_eq!(
                lock(&session.shared.state)
                    .history
                    .hidden_from_history(&item),
                Some(true)
            );
            reach_the_boundary(&session, &handle, &growing);
            assert!(wait_for(|| network_open_at(&handle, url).is_some()));
            handle.publish_for_loads(
                |obs| obs.playback.time_pos = Some(10.5),
                vec![(
                    MpvEvent::FileLoaded {
                        video_dimensions: None,
                    },
                    Some(2),
                )],
            );
            assert!(wait_for(|| {
                let snapshot = session.snapshot();
                snapshot.status == Status::Playing && snapshot.time_pos == Some(10.5)
            }));
            assert_eq!(
                lock(&session.shared.state)
                    .history
                    .hidden_from_history(&item),
                Some(true)
            );
            // The viewer opening it again is what brings it back.
            assert!(matches!(
                session.dispatch(&open_url_cmd(url)),
                DispatchResult::Accepted { .. }
            ));
            handle.publish_for_loads(
                |_| {},
                vec![(
                    MpvEvent::FileLoaded {
                        video_dimensions: None,
                    },
                    Some(3),
                )],
            );
            assert!(wait_for(|| {
                lock(&session.shared.state)
                    .history
                    .hidden_from_history(&item)
                    == Some(false)
            }));
        }

        #[cfg(unix)]
        #[test]
        fn a_clip_is_cut_from_the_finished_copy_once_the_download_is_done() {
            let root = TestDir::new();
            let url = "http://127.0.0.1:9/long.mp4";
            let (session, _handle, _growing, _, _) = partial_replay_session(&root, url);
            let finished = lock(&session.shared.state)
                .replay_cache
                .complete_test_download(b"the finished copy");
            let snapshot = session.snapshot();
            let source = lock(&session.shared.state).clip_export_source(&snapshot);
            assert_eq!(source.local_path, Some(finished));
            assert_eq!(source.refusal, None);
        }

        #[cfg(unix)]
        #[test]
        fn a_second_reopen_before_the_first_has_loaded_keeps_what_the_viewer_chose() {
            let root = TestDir::new();
            let url = "http://127.0.0.1:9/long.mp4";
            let (session, handle, _growing, _, _) = partial_replay_session(&root, url);
            let _ = session.dispatch(&Command::SetPaused { paused: true });
            handle.publish(|obs| obs.playback.paused = true, vec![]);
            assert!(wait_for(|| session.snapshot().status == Status::Paused));

            seek_to(&session, 14.0, SeekMode::Absolute, SeekPrecision::Exact);
            handle.publish(|_| {}, vec![]);
            assert!(wait_for(|| network_opens(&handle, url) == 1));
            {
                let mut state = lock(&session.shared.state);
                let kept = state.pending_rollback_restore.as_ref().expect("kept state");
                assert!(kept.paused);
                // The stream is refused before it loads, and the page is opened again.
                state.pending_stream_retry = Some(url.to_owned());
            }
            handle.publish(|_| {}, vec![]);
            assert!(wait_for(|| network_opens(&handle, url) == 2));
            let state = lock(&session.shared.state);
            let kept = state.pending_rollback_restore.as_ref().expect("kept state");
            assert!(kept.paused, "the pause survives the second reopen");
            assert!((kept.position - 14.0).abs() < 1e-6, "{}", kept.position);
        }

        #[cfg(unix)]
        #[test]
        fn a_partial_copy_whose_audio_does_not_open_continues_from_the_network() {
            let root = TestDir::new();
            let url = "http://127.0.0.1:9/long.mp4";
            let (session, handle, growing, _, _) = partial_replay_session(&root, url);
            let failed = |file: &Path| {
                handle.publish_for_loads(
                    |_| {},
                    vec![(
                        MpvEvent::ExternalFileFailed {
                            path: Some(growing.to_string_lossy().into_owned()),
                            diagnostic_messages: vec![format!(
                                "cplayer: Can not open external file {}.",
                                file.display()
                            )],
                        },
                        Some(1),
                    )],
                );
            };
            // A subtitle file that does not open is no reason to leave the copy.
            failed(&growing.with_file_name("media.en.srt"));
            handle.publish(|obs| obs.playback.time_pos = Some(2.0), vec![]);
            assert!(wait_for(|| session.snapshot().time_pos == Some(2.0)));
            assert_eq!(network_open_at(&handle, url), None);

            failed(&growing.with_file_name("media.f251.webm"));
            assert!(wait_for(|| network_open_at(&handle, url).is_some()));
            let continued = network_open_at(&handle, url).unwrap();
            assert!((continued - 2.0).abs() < 1e-6, "{continued}");
            assert_eq!(
                lock(&handle.partial_loads).len(),
                1,
                "not the same copy again"
            );
        }

        #[cfg(unix)]
        #[test]
        fn a_seek_inside_a_partial_copy_does_not_stop_its_download() {
            let root = TestDir::new();
            let url = "http://127.0.0.1:9/long.mp4";
            let (session, handle, _growing, _, _) = partial_replay_session(&root, url);
            seek_to(&session, 6.0, SeekMode::Absolute, SeekPrecision::Exact);
            handle.publish(|obs| obs.playback.time_pos = Some(6.0), vec![]);
            assert!(wait_for(|| session.snapshot().time_pos == Some(6.0)));
            let state = lock(&session.shared.state);
            assert_eq!(state.replay_cache.test_download_yielded(), Some(false));
        }

        #[cfg(unix)]
        #[test]
        fn the_window_keeps_its_size_when_a_partial_copy_continues() {
            let root = TestDir::new();
            let url = "http://127.0.0.1:9/long.mp4";
            let (session, handle, growing, _, _) = partial_replay_session(&root, url);
            let video = || {
                Some(VideoDimensions {
                    width: 1920,
                    height: 1080,
                })
            };
            handle.publish(|obs| obs.video = video(), vec![]);
            assert!(wait_for(|| session.snapshot().video.is_some()));
            assert!(
                initial_fit(&session).is_some(),
                "the first fit of this video"
            );
            assert_eq!(initial_fit(&session), None, "taken once");

            reach_the_boundary(&session, &handle, &growing);
            assert!(wait_for(|| network_open_at(&handle, url).is_some()));
            handle.publish_for_loads(
                |obs| obs.video = video(),
                vec![(
                    MpvEvent::FileLoaded {
                        video_dimensions: None,
                    },
                    Some(2),
                )],
            );
            assert!(wait_for(|| {
                let snapshot = session.snapshot();
                snapshot.status == Status::Playing && snapshot.video.is_some()
            }));
            assert_eq!(initial_fit(&session), None, "the same video goes on");
        }

        #[cfg(unix)]
        #[test]
        fn a_partial_copy_is_continued_from_disk_only_for_a_long_stretch() {
            let root = TestDir::new();
            let url = "http://127.0.0.1:9/long.mp4";
            // Forty seconds of video, ten on disk at the open.
            let (session, handle, growing, video, first_fragment) =
                partial_replay_session_of(&root, url, 8);
            // Fifteen more arrive: enough for a first open, too little to reload for.
            fs::write(&growing, &video[..first_fragment + 5000]).unwrap();
            reach_the_boundary(&session, &handle, &growing);
            assert!(wait_for(|| network_open_at(&handle, url).is_some()));
            let continued = network_open_at(&handle, url).unwrap();
            assert!((continued - 10.0).abs() < 1e-6, "{continued}");
            assert_eq!(lock(&handle.partial_loads).len(), 1);
            // Any other open of the page still takes those fifteen seconds from disk.
            let state = lock(&session.shared.state);
            let selector = state.url_resolver.replay_format_for(url);
            assert!(
                state
                    .replay_cache
                    .open_partial_replay(url, selector.as_deref(), 10.0)
                    .is_some()
            );
        }

        #[cfg(unix)]
        #[test]
        fn a_clip_is_refused_in_plain_words_while_a_partial_copy_plays() {
            let root = TestDir::new();
            let url = "http://127.0.0.1:9/long.mp4";
            let (session, _handle, _growing, _, _) = partial_replay_session(&root, url);
            let snapshot = session.snapshot();
            let source = lock(&session.shared.state).clip_export_source(&snapshot);
            assert_eq!(source.local_path, None);
            assert!(source.stream.is_none(), "the page is not a stream to cut");
            assert_eq!(source.refusal, Some(PARTIAL_COPY_CLIP_REFUSAL));
        }

        #[cfg(unix)]
        #[test]
        fn the_audio_of_a_partial_copy_is_not_named_after_the_cache_file() {
            let root = TestDir::new();
            let url = "http://127.0.0.1:9/long.mp4";
            let (session, handle, growing, _, _) = partial_replay_session(&root, url);
            let audio = growing.with_file_name("media.f251.webm");
            let track = |id, title: &str, file: Option<&Path>| okp_mpv::Track {
                id,
                kind: okp_mpv::TrackKind::Audio,
                selected: id == 1,
                external: file.is_some(),
                external_filename: file.map(|file| file.to_string_lossy().into_owned()),
                default: false,
                forced: false,
                hearing_impaired: false,
                visual_impaired: false,
                title: Some(title.to_owned()),
                lang: None,
                codec: Some("opus".to_owned()),
                audio_channels: None,
            };
            handle.publish(
                |obs| {
                    obs.tracks = vec![
                        track(1, "media.f251.webm", Some(&audio)),
                        track(2, "Commentary", None),
                    ];
                },
                vec![],
            );
            assert!(wait_for(|| session.snapshot().tracks.len() == 2));
            let titles: Vec<Option<String>> = session
                .snapshot()
                .tracks
                .into_iter()
                .map(|track| track.title)
                .collect();
            assert_eq!(titles, vec![None, Some("Commentary".to_owned())]);
        }

        #[cfg(unix)]
        #[test]
        fn a_seek_past_a_partial_copy_continues_from_the_network_at_the_place_asked_for() {
            let root = TestDir::new();
            let url = "http://127.0.0.1:9/long.mp4";
            let (session, handle, growing, _, _) = partial_replay_session(&root, url);
            let seek = |seconds: f64, mode: SeekMode| {
                assert!(matches!(
                    session.dispatch(&Command::Seek {
                        seconds,
                        mode,
                        precision: SeekPrecision::Exact,
                    }),
                    DispatchResult::Accepted { .. }
                ));
                handle.publish(|_| {}, vec![]);
            };

            // Inside the ten seconds on disk the engine seeks its own files.
            seek(6.0, SeekMode::Absolute);
            handle.publish(|obs| obs.playback.time_pos = Some(6.0), vec![]);
            assert!(wait_for(|| session.snapshot().time_pos == Some(6.0)));
            assert_eq!(network_open_at(&handle, url), None);

            // Six seconds plus eight is past them: the network, at fourteen.
            seek(8.0, SeekMode::Relative);
            assert!(wait_for(|| network_open_at(&handle, url).is_some()));
            let continued = network_open_at(&handle, url).unwrap();
            assert!((continued - 14.0).abs() < 1e-6, "{continued}");
            assert!(growing.exists(), "the download goes on");
        }

        /// #1477: a premature YouTube EOF reopens the same page with a fresh
        /// stream. That reopen resets mpv's reset-on-next-file options and the
        /// session's A-B state, but it is not a user action: the loop the user
        /// set, and the external subtitle they added, must come back once the
        /// reopened stream loads.
        #[test]
        fn fresh_stream_reopen_keeps_user_ab_loop() {
            let root = TestDir::new();
            let cache_dir = root.path().join("cache");
            let url = "http://127.0.0.1:9/reopen-abloop.mp4";
            let (engine, handle) = make_fake_engine();
            let session = Session::start_with_cache(
                engine,
                SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
                None,
                Some(cache_dir),
            );
            assert!(matches!(
                session.dispatch(&open_url_cmd(url)),
                DispatchResult::Accepted { .. }
            ));
            play_loaded(&handle, 1);
            assert!(wait_for(|| session.snapshot().status == Status::Playing));
            let srt = "/media/reopen-abloop.srt";
            handle.publish(
                |obs| {
                    obs.playback.time_pos = Some(4.0);
                    obs.tracks = vec![okp_mpv::Track {
                        id: 1,
                        kind: okp_mpv::TrackKind::Subtitle,
                        selected: true,
                        external: true,
                        external_filename: Some(srt.to_owned()),
                        default: false,
                        forced: false,
                        hearing_impaired: false,
                        visual_impaired: false,
                        title: None,
                        lang: None,
                        codec: Some("subrip".to_owned()),
                        audio_channels: None,
                    }];
                },
                vec![],
            );
            assert!(wait_for(|| session.snapshot().time_pos == Some(4.0)));
            let _ = session.dispatch(&Command::SeekDetails {
                action: SeekDetailsAction::ToggleAbLoop {},
            });
            let point_a = |session: &Session| match session.query(&Query::SeekDetails {}) {
                QueryResult::SeekDetails { view } => view.ab_loop.a,
                other => panic!("expected SeekDetails, got {other:?}"),
            };
            assert_eq!(point_a(&session), Some(4.0));

            // The stream ends early: libmpv has already dropped the file's
            // tracks and per-file options when the session reopens the page.
            handle.publish(
                |obs| {
                    obs.tracks.clear();
                    obs.playback.time_pos = None;
                    obs.playback.duration = None;
                    obs.ab_loop = okp_mpv::AbLoopState::default();
                },
                vec![],
            );
            {
                let mut state = lock(&session.shared.state);
                state.reopen_with_fresh_stream_at(
                    &*session.shared.engine,
                    url.to_owned(),
                    Some(6.0),
                    true,
                );
            }
            // The new file starts with reset-on-next-file's cleared endpoints
            // and without the external subtitle the user added.
            handle.publish_for_loads(
                |obs| {
                    obs.ab_loop = okp_mpv::AbLoopState::default();
                    obs.tracks.clear();
                    obs.playback.time_pos = Some(6.0);
                    obs.playback.duration = Some(12.0);
                    obs.playback.paused = false;
                },
                vec![(
                    MpvEvent::FileLoaded {
                        video_dimensions: None,
                    },
                    Some(2),
                )],
            );
            assert!(
                wait_for(|| lock(&handle.observation).ab_loop.a == Some(4.0)),
                "reopened stream must get the user's A point written back"
            );
            for _ in 0..3 {
                lock(&session.shared.state).refresh(&*session.shared.engine, Instant::now());
            }
            assert_eq!(
                point_a(&session),
                Some(4.0),
                "A-B loop point A must survive a fresh-stream reopen"
            );
            assert!(
                handle.forwarded().iter().any(|command| matches!(
                    command,
                    Command::AddSubtitle { path } if path == srt
                )),
                "the user's external subtitle must be added back after a fresh-stream reopen"
            );
        }

        /// #1648: the page is loaded once more by itself in a private session, where History does
        /// not say any more that it has tracks of its own.
        #[test]
        fn a_page_that_opens_again_by_itself_gets_no_track_that_was_picked_in_another() {
            let root = TestDir::new();
            let [first, second] =
                ["first", "second"].map(|name| format!("http://127.0.0.1:9/{name}.mp4"));
            let mut store = crate::history::HistoryStore::in_memory();
            let own = okp_core::history::Preferences {
                audio_enabled: Some(true),
                audio_track_id: Some(1),
                ..Default::default()
            };
            store.record_source_preferences(&PlaylistItem::Url(second.clone()), own, false);
            let (engine, handle) = make_fake_engine();
            let session = Session::start_with_cache(
                engine,
                SessionHistory::with_store(store),
                None,
                Some(root.path().join("cache")),
            );
            let audio = |id| okp_mpv::Track {
                id,
                kind: okp_mpv::TrackKind::Audio,
                selected: id == 1,
                external: false,
                external_filename: None,
                default: id == 1,
                forced: false,
                hearing_impaired: false,
                visual_impaired: false,
                title: None,
                lang: None,
                codec: None,
                audio_channels: None,
            };
            let loads = |number| {
                handle.publish_for_loads(
                    |obs| {
                        obs.tracks = vec![audio(1), audio(2)];
                        obs.playback.duration = Some(12.0);
                        obs.playback.time_pos = Some(1.0);
                    },
                    vec![(
                        MpvEvent::FileLoaded {
                            video_dimensions: None,
                        },
                        Some(number),
                    )],
                );
                lock(&session.shared.state).refresh(&*session.shared.engine, Instant::now());
            };
            let second_track = Command::SelectTrack {
                kind: TrackKind::Audio,
                id: Some(2),
            };
            let picks = || {
                let forwarded = handle.forwarded();
                forwarded
                    .iter()
                    .filter(|command| **command == second_track)
                    .count()
            };
            let url = |location: &str| MediaSource {
                kind: SourceKind::Url,
                location: location.to_owned(),
                path_bytes: None,
            };
            let _ = session.dispatch(&Command::Playlist {
                action: crate::protocol::PlaylistAction::Open {
                    sources: vec![url(&first), url(&second)],
                    subtitles: vec![],
                },
            });
            loads(1);
            let _ = session.dispatch(&second_track);
            assert_eq!(picks(), 1);
            let _ = session.dispatch(&Command::Playlist {
                action: crate::protocol::PlaylistAction::Next {},
            });
            loads(2);
            let open = session.snapshot().source.map(|source| source.location);
            assert_eq!(open.as_ref(), Some(&second));
            assert_eq!(picks(), 1, "it has its own");

            let _ = session.dispatch(&Command::History {
                action: HistoryAction::SetPrivate { enabled: true },
            });
            lock(&session.shared.state).reopen_with_fresh_stream_at(
                &*session.shared.engine,
                second,
                Some(6.0),
                true,
            );
            loads(3);
            assert_eq!(picks(), 1, "it is the same page");
        }

        #[test]
        fn rollback_local_handoff_preserves_stream_recovery_budget() {
            let root = TestDir::new();
            let cache_dir = root.path().join("cache");
            let url = "http://127.0.0.1:9/budgetkeep1.mp4";
            let (engine, handle) = make_fake_engine();
            let session = Session::start_with_cache(
                engine,
                SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
                None,
                Some(cache_dir),
            );
            assert!(matches!(
                session.dispatch(&open_url_cmd(url)),
                DispatchResult::Accepted { .. }
            ));
            play_loaded(&handle, 1);
            assert!(wait_for(|| session.snapshot().status == Status::Playing));

            {
                let mut state = lock(&session.shared.state);
                assert!(!state.stream_recovery_used);
                state.reopen_with_fresh_stream_at(
                    &*session.shared.engine,
                    url.to_owned(),
                    Some(12.0),
                    false,
                );
                assert!(
                    !state.stream_recovery_used,
                    "handoff rollback must preserve the #1333 stream recovery budget"
                );
                state.reopen_with_fresh_stream_at(
                    &*session.shared.engine,
                    url.to_owned(),
                    Some(15.0),
                    true,
                );
                assert!(
                    state.stream_recovery_used,
                    "genuine stream recovery must consume the #1333 budget"
                );
                // A subsequent rollback must never restore a previously consumed budget.
                state.reopen_with_fresh_stream_at(
                    &*session.shared.engine,
                    url.to_owned(),
                    Some(18.0),
                    false,
                );
                assert!(state.stream_recovery_used);
            }
            assert!(lock(&handle.forwarded).len() >= 4);
        }

        #[cfg(unix)]
        #[test]
        fn policy_isolation_taints_generation_and_overrides_playing_cached_view() {
            let root = TestDir::new();
            let cache_dir = root.path().join("cache");
            let (yt_dlp, _log) = fake_yt_dlp(root.path());
            let url = "https://www.youtube.com/watch?v=v3policyiso1";
            let (engine, handle) = make_fake_engine();
            let session = Session::start_with_cache(
                engine,
                SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
                None,
                Some(cache_dir),
            );
            use_yt_dlp(&session, Some(&yt_dlp));
            assert!(matches!(
                session.dispatch(&open_url_cmd(url)),
                DispatchResult::Accepted { .. }
            ));
            assert!(wait_for(|| !lock(&handle.resolved_opens).is_empty()));
            play_loaded(&handle, 1);
            assert!(wait_for(|| session.snapshot().status == Status::Playing));

            {
                let mut state = lock(&session.shared.state);
                state.replay_engine_path = Some(root.path().join("cached.mp4"));
                assert_eq!(
                    state.replay_cache_view().active_source_state,
                    ReplayCacheSourceState::PlayingCached
                );
            }

            assert!(matches!(
                session.dispatch(&Command::History {
                    action: HistoryAction::SetPrivate { enabled: true },
                }),
                DispatchResult::History { .. }
            ));
            assert_eq!(
                replay_query(&session).active_source_state,
                ReplayCacheSourceState::ExcludedPrivate
            );

            assert!(matches!(
                session.dispatch(&Command::History {
                    action: HistoryAction::SetPrivate { enabled: false },
                }),
                DispatchResult::History { .. }
            ));
            {
                let state = lock(&session.shared.state);
                assert!(state.is_policy_tainted_current());
                assert!(state.is_replay_policy_isolated(Some(url)));
            }
        }

        #[test]
        fn mid_switching_queued_seek_and_controls_reply_truthfully_on_commit_and_rollback() {
            let audio_track = okp_mpv::Track {
                id: 1,
                kind: okp_mpv::TrackKind::Audio,
                selected: true,
                external: false,
                external_filename: None,
                default: true,
                forced: false,
                hearing_impaired: false,
                visual_impaired: false,
                title: Some("English".to_owned()),
                lang: Some("eng".to_owned()),
                codec: Some("aac".to_owned()),
                audio_channels: None,
            };

            // Sub-case 1: Commit replays queued SetPaused / SetSpeed / Seek (Absolute + Relative)
            // with exact request_ids, and emits truthful CommandFailed on engine errors.
            {
                let root = TestDir::new();
                let cache_dir = root.path().join("cache");
                let url = "http://127.0.0.1:9/switchcommit.mp4";
                let cache = okp_core::replay_cache::ReplayCache::open(
                    cache_dir.join("replay-cache"),
                    1024 * 1024,
                )
                .unwrap();
                let staging = cache
                    .begin_download(url, okp_core::media_download::DownloadJobId(1))
                    .unwrap();
                let staged_file = staging
                    .download_target()
                    .staging_directory
                    .join("media.mp4");
                fs::write(&staged_file, b"cached-commit-vod").unwrap();
                let cached_path = cache
                    .complete_download(
                        staging,
                        okp_core::media_download::DownloadedMedia::new(staged_file, 17).unwrap(),
                        1,
                    )
                    .unwrap()
                    .path;
                drop(cache);

                let (engine, handle) = make_fake_engine();
                let session = Session::start_with_cache(
                    engine,
                    SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
                    None,
                    Some(cache_dir),
                );
                {
                    let mut state = lock(&session.shared.state);
                    let res = state.forward_load_with_options(
                        &*session.shared.engine,
                        &open_url_cmd(url),
                        HistoryOpenIntent::Automatic,
                        None,
                        ForwardLoadOptions {
                            paused: false,
                            bypass_replay_cache: true,
                            disarm_replay_cache: false,
                            ..ForwardLoadOptions::default()
                        },
                        None,
                    );
                    assert!(matches!(res, DispatchResult::Accepted { .. }));
                }
                handle.publish_for_loads(
                    |obs| {
                        obs.playback.duration = Some(120.0);
                        obs.playback.time_pos = Some(20.0);
                        obs.playback.paused = false;
                        obs.video = Some(okp_mpv::VideoDimensions {
                            width: 1920,
                            height: 1080,
                        });
                        obs.tracks = vec![audio_track.clone()];
                    },
                    vec![(
                        MpvEvent::FileLoaded {
                            video_dimensions: None,
                        },
                        Some(1),
                    )],
                );
                assert!(wait_for(|| session.snapshot().status == Status::Playing));
                let _ = session.drain_events();

                {
                    let mut state = lock(&session.shared.state);
                    let candidate = state
                        .replay_cache
                        .pin_candidate_for_handoff(url, None)
                        .expect("pin cached commit candidate");
                    let rev = candidate.file_revision;
                    let ver = candidate.version();
                    let obs = lock(&handle.observation).clone();
                    let mut preserved =
                        state.snapshot_current_playback_state(&*session.shared.engine, &obs, url);
                    preserved.active_has_audio = false;
                    preserved.active_has_video = false;
                    preserved.audio_intent = None;
                    preserved.subtitle_intent = SelectedTrackIntent::Off;
                    preserved.secondary_subtitle_intent = SelectedTrackIntent::Off;
                    state.load = Some(2);
                    state.pending_local_handoff = Some(PendingLocalHandoff {
                        url: url.to_owned(),
                        format_selector: None,
                        source_generation: state.source_generation,
                        candidate,
                        local_path: cached_path.clone(),
                        expected_revision: rev,
                        candidate_version: ver,
                        expected_duration_secs: Some(120.0),
                        expected_video_codec: None,
                        expected_container_fps: None,
                        req: LocalHandoffLoad {
                            local_path: cached_path,
                            start_seconds: 20.0,
                            paused: false,
                            speed: 1.0,
                            title: None,
                            chapters_ffmetadata: None,
                            audio_off: false,
                            subtitle_off: true,
                        },
                        started_at: Instant::now(),
                        preserved,
                        staging_structural_verified: true,
                        phase: PendingLocalHandoffPhase::Switching {
                            previous_load: Some(1),
                            target_entry: Some(2),
                            pending_seeks: Vec::new(),
                            pending_actions: Vec::new(),
                        },
                    });
                }

                let forwarded_before = lock(&handle.forwarded).len();
                let pause_req = match session.dispatch(&Command::SetPaused { paused: true }) {
                    DispatchResult::Accepted { request_id } => request_id,
                    other => panic!("expected queued pause accepted, got {other:?}"),
                };
                let speed_req = match session.dispatch(&Command::SetSpeed { speed: 1.5 }) {
                    DispatchResult::Accepted { request_id } => request_id,
                    other => panic!("expected queued speed accepted, got {other:?}"),
                };
                let seek1_req = match session.dispatch(&Command::Seek {
                    seconds: 42.0,
                    mode: SeekMode::Absolute,
                    precision: SeekPrecision::Exact,
                }) {
                    DispatchResult::Accepted { request_id } => request_id,
                    other => panic!("expected queued seek1 accepted, got {other:?}"),
                };
                let seek2_req = match session.dispatch(&Command::Seek {
                    seconds: 6.0,
                    mode: SeekMode::Relative,
                    precision: SeekPrecision::Exact,
                }) {
                    DispatchResult::Accepted { request_id } => request_id,
                    other => panic!("expected queued seek2 accepted, got {other:?}"),
                };
                assert_eq!(
                    lock(&handle.forwarded).len(),
                    forwarded_before,
                    "controls and seeks during Switching must defer instead of hitting stale entry"
                );

                handle.publish_for_loads(
                    |obs| {
                        obs.playback.duration = Some(120.0);
                        obs.playback.time_pos = Some(20.0);
                        obs.playback.paused = false;
                        obs.video = Some(okp_mpv::VideoDimensions {
                            width: 1920,
                            height: 1080,
                        });
                        obs.tracks = vec![audio_track.clone()];
                    },
                    vec![(
                        MpvEvent::FileLoaded {
                            video_dimensions: None,
                        },
                        Some(2),
                    )],
                );
                assert!(wait_for(|| {
                    replay_query(&session).active_source_state
                        == ReplayCacheSourceState::PlayingCached
                }));
                let replayed = lock(&handle.forwarded)[forwarded_before..].to_vec();
                assert!(replayed.iter().any(|(cmd, id)| {
                    matches!(cmd, Command::SetPaused { paused: true }) && *id == pause_req
                }));
                assert!(replayed.iter().any(|(cmd, id)| {
                    matches!(cmd, Command::SetSpeed { speed } if (*speed - 1.5).abs() < 1e-6)
                        && *id == speed_req
                }));
                assert!(replayed.iter().any(|(cmd, id)| {
                    matches!(cmd, Command::Seek { seconds, mode: SeekMode::Absolute, .. } if (*seconds - 42.0).abs() < 1e-6)
                        && *id == seek1_req
                }));
                assert!(replayed.iter().any(|(cmd, id)| {
                    matches!(cmd, Command::Seek { seconds, mode: SeekMode::Absolute, .. } if (*seconds - 48.0).abs() < 1e-6)
                        && *id == seek2_req
                }));

                // Engine failure on a queued seek request_id emits truthful Event::Error.
                handle.publish(
                    |_| {},
                    vec![MpvEvent::CommandReply {
                        request_id: seek2_req,
                        error: -1,
                    }],
                );
                assert!(wait_for(|| {
                    session.drain_events().iter().any(|ev| {
                        matches!(
                            ev,
                            Event::Error {
                                kind: ErrorKind::CommandFailed,
                                request_id: Some(id),
                                ..
                            } if *id == seek2_req
                        )
                    })
                }));
            }

            // Sub-case 2: Rollback recovers to online stream at accumulated seek position and
            // replays queued actions/seeks cleanly with exact request_ids and error reporting.
            {
                let root = TestDir::new();
                let cache_dir = root.path().join("cache");
                let url = "http://127.0.0.1:9/switchrollback.mp4";
                let cache = okp_core::replay_cache::ReplayCache::open(
                    cache_dir.join("replay-cache"),
                    1024 * 1024,
                )
                .unwrap();
                let staging = cache
                    .begin_download(url, okp_core::media_download::DownloadJobId(2))
                    .unwrap();
                let staged_file = staging
                    .download_target()
                    .staging_directory
                    .join("media.mp4");
                fs::write(&staged_file, b"cached-rollback-vod").unwrap();
                let cached_path = cache
                    .complete_download(
                        staging,
                        okp_core::media_download::DownloadedMedia::new(staged_file, 19).unwrap(),
                        1,
                    )
                    .unwrap()
                    .path;
                drop(cache);

                let (engine, handle) = make_fake_engine();
                let session = Session::start_with_cache(
                    engine,
                    SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
                    None,
                    Some(cache_dir),
                );
                {
                    let mut state = lock(&session.shared.state);
                    let res = state.forward_load_with_options(
                        &*session.shared.engine,
                        &open_url_cmd(url),
                        HistoryOpenIntent::Automatic,
                        None,
                        ForwardLoadOptions {
                            paused: false,
                            bypass_replay_cache: true,
                            disarm_replay_cache: false,
                            ..ForwardLoadOptions::default()
                        },
                        None,
                    );
                    assert!(matches!(res, DispatchResult::Accepted { .. }));
                }
                handle.publish_for_loads(
                    |obs| {
                        obs.playback.duration = Some(120.0);
                        obs.playback.time_pos = Some(30.0);
                        obs.playback.paused = false;
                        obs.video = Some(okp_mpv::VideoDimensions {
                            width: 1920,
                            height: 1080,
                        });
                        obs.tracks = vec![audio_track.clone()];
                    },
                    vec![(
                        MpvEvent::FileLoaded {
                            video_dimensions: None,
                        },
                        Some(1),
                    )],
                );
                assert!(wait_for(|| session.snapshot().status == Status::Playing));
                let _ = session.drain_events();

                {
                    let mut state = lock(&session.shared.state);
                    let candidate = state
                        .replay_cache
                        .pin_candidate_for_handoff(url, None)
                        .expect("pin rollback candidate");
                    let rev = candidate.file_revision;
                    let ver = candidate.version();
                    let obs = lock(&handle.observation).clone();
                    let mut preserved =
                        state.snapshot_current_playback_state(&*session.shared.engine, &obs, url);
                    preserved.position = 30.0;
                    preserved.active_has_audio = false;
                    preserved.active_has_video = false;
                    preserved.audio_intent = None;
                    preserved.subtitle_intent = SelectedTrackIntent::Off;
                    preserved.secondary_subtitle_intent = SelectedTrackIntent::Off;
                    state.load = Some(2);
                    state.pending_local_handoff = Some(PendingLocalHandoff {
                        url: url.to_owned(),
                        format_selector: None,
                        source_generation: state.source_generation,
                        candidate,
                        local_path: cached_path.clone(),
                        expected_revision: rev,
                        candidate_version: ver,
                        expected_duration_secs: Some(120.0),
                        expected_video_codec: None,
                        expected_container_fps: None,
                        req: LocalHandoffLoad {
                            local_path: cached_path.clone(),
                            start_seconds: 30.0,
                            paused: false,
                            speed: 1.0,
                            title: None,
                            chapters_ffmetadata: None,
                            audio_off: false,
                            subtitle_off: true,
                        },
                        started_at: Instant::now(),
                        preserved,
                        staging_structural_verified: true,
                        phase: PendingLocalHandoffPhase::Switching {
                            previous_load: Some(1),
                            target_entry: Some(2),
                            pending_seeks: Vec::new(),
                            pending_actions: Vec::new(),
                        },
                    });
                }

                let forwarded_before = lock(&handle.forwarded).len();
                let rel_seek_req = match session.dispatch(&Command::Seek {
                    seconds: 5.0,
                    mode: SeekMode::Relative,
                    precision: SeekPrecision::Exact,
                }) {
                    DispatchResult::Accepted { request_id } => request_id,
                    other => panic!("expected queued relative seek accepted, got {other:?}"),
                };
                assert_eq!(lock(&handle.forwarded).len(), forwarded_before);

                handle.publish_for_loads(
                    |_| {},
                    vec![(
                        MpvEvent::EndFile {
                            reason: EndFileReason::Error(-1),
                            diagnostic_messages: vec!["corrupt local target".to_owned()],
                            path: None,
                            last_duration: Some(120.0),
                        },
                        Some(2),
                    )],
                );
                assert!(wait_for(|| {
                    lock(&handle.forwarded)[forwarded_before..]
                        .iter()
                        .any(|(cmd, _)| {
                            matches!(
                                cmd,
                                Command::Open {
                                    source: MediaSource {
                                        kind: SourceKind::Url,
                                        location,
                                        path_bytes: None,
                                    },
                                    resume_from: Some(pos),
                                    ..
                                } if location == url && (*pos - 35.0).abs() < 1e-6
                            )
                        })
                }));
                assert_ne!(
                    replay_query(&session).active_source_state,
                    ReplayCacheSourceState::PlayingCached
                );

                // This engine gives no ids for its loads, and those of its events only grow: 2 has failed.
                let recovery_entry = 3;
                handle.publish_for_loads(
                    |obs| {
                        obs.playback.duration = Some(120.0);
                        obs.playback.time_pos = Some(35.0);
                        obs.playback.paused = false;
                        obs.video = Some(okp_mpv::VideoDimensions {
                            width: 1920,
                            height: 1080,
                        });
                        obs.tracks = vec![audio_track];
                    },
                    vec![(
                        MpvEvent::FileLoaded {
                            video_dimensions: None,
                        },
                        Some(recovery_entry),
                    )],
                );
                assert!(wait_for(|| {
                    lock(&handle.forwarded).iter().any(|(cmd, id)| {
                        matches!(
                            cmd,
                            Command::Seek {
                                seconds,
                                mode: SeekMode::Absolute,
                                ..
                            } if (*seconds - 35.0).abs() < 1e-6
                        ) && *id == rel_seek_req
                    })
                }));

                // Engine failure on the queued seek request_id emits truthful Event::Error.
                handle.publish(
                    |_| {},
                    vec![MpvEvent::CommandReply {
                        request_id: rel_seek_req,
                        error: -1,
                    }],
                );
                assert!(wait_for(|| {
                    session.drain_events().iter().any(|ev| {
                        matches!(
                            ev,
                            Event::Error {
                                kind: ErrorKind::CommandFailed,
                                request_id: Some(id),
                                ..
                            } if *id == rel_seek_req
                        )
                    })
                }));
            }
        }

        #[test]
        fn pre_commit_last_step_staging_failure_keeps_active_entry_without_reopen() {
            let root = TestDir::new();
            let cache_dir = root.path().join("cache");
            let url = "http://127.0.0.1:9/stagefail.mp4";
            let cache = okp_core::replay_cache::ReplayCache::open(
                cache_dir.join("replay-cache"),
                1024 * 1024,
            )
            .unwrap();
            let staging = cache
                .begin_download(url, okp_core::media_download::DownloadJobId(1))
                .unwrap();
            let staged_file = staging
                .download_target()
                .staging_directory
                .join("media.mp4");
            fs::write(&staged_file, b"cached-stage-fail-vod").unwrap();
            let cached_path = cache
                .complete_download(
                    staging,
                    okp_core::media_download::DownloadedMedia::new(staged_file, 21).unwrap(),
                    1,
                )
                .unwrap()
                .path;
            drop(cache);

            let (engine, handle) = make_fake_engine();
            handle.supports_local_handoff.store(true, Ordering::SeqCst);
            let audio_track = okp_mpv::Track {
                id: 1,
                kind: okp_mpv::TrackKind::Audio,
                selected: true,
                external: false,
                external_filename: None,
                default: true,
                forced: false,
                hearing_impaired: false,
                visual_impaired: false,
                title: None,
                lang: None,
                codec: Some("aac".to_owned()),
                audio_channels: None,
            };
            *lock(&handle.staged_snapshot) = Some(crate::engine::StagedHandoffSnapshot {
                entry_loaded: true,
                playback_restarted: true,
                ended: None,
                duration: Some(120.0),
                video_height: Some(1080),
                video_codec: None,
                container_fps: None,
                tracks: vec![audio_track.clone()],
            });
            *lock(&handle.staged_selection_poll) = Some(StagedSelectionPoll::Pending);

            let session = Session::start_with_cache(
                engine,
                SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
                None,
                Some(cache_dir),
            );
            {
                let mut state = lock(&session.shared.state);
                let res = state.forward_load_with_options(
                    &*session.shared.engine,
                    &open_url_cmd(url),
                    HistoryOpenIntent::Automatic,
                    None,
                    ForwardLoadOptions {
                        paused: false,
                        bypass_replay_cache: true,
                        disarm_replay_cache: false,
                        ..ForwardLoadOptions::default()
                    },
                    None,
                );
                assert!(matches!(res, DispatchResult::Accepted { .. }));
            }
            handle.publish_for_loads(
                |obs| {
                    obs.playback.duration = Some(120.0);
                    obs.playback.time_pos = Some(20.0);
                    obs.playback.paused = false;
                    obs.video = Some(okp_mpv::VideoDimensions {
                        width: 1920,
                        height: 1080,
                    });
                    obs.tracks = vec![audio_track];
                },
                vec![(
                    MpvEvent::FileLoaded {
                        video_dimensions: None,
                    },
                    Some(1),
                )],
            );
            assert!(wait_for(|| session.snapshot().status == Status::Playing));

            let (cand_part1, cand_part2) = {
                let mut state = lock(&session.shared.state);
                let c1 = state
                    .replay_cache
                    .pin_candidate_for_handoff(url, None)
                    .expect("pin part 1 staging candidate");
                let c2 = state
                    .replay_cache
                    .pin_candidate_for_handoff(url, None)
                    .expect("pin part 2 staging candidate");
                (c1, c2)
            };

            let seed_staging = |candidate: okp_core::replay_cache::PinnedReplayCandidate,
                                started_at: Instant| {
                let mut state = lock(&session.shared.state);
                state.local_handoff_attempted = false;
                let rev = candidate.file_revision;
                let ver = candidate.version();
                let obs = lock(&handle.observation).clone();
                let preserved =
                    state.snapshot_current_playback_state(&*session.shared.engine, &obs, url);
                state.pending_local_handoff = Some(PendingLocalHandoff {
                    url: url.to_owned(),
                    format_selector: None,
                    source_generation: state.source_generation,
                    candidate,
                    local_path: cached_path.clone(),
                    expected_revision: rev,
                    candidate_version: ver,
                    expected_duration_secs: Some(120.0),
                    expected_video_codec: None,
                    expected_container_fps: None,
                    req: LocalHandoffLoad {
                        local_path: cached_path.clone(),
                        start_seconds: 20.0,
                        paused: false,
                        speed: 1.0,
                        title: None,
                        chapters_ffmetadata: None,
                        audio_off: false,
                        subtitle_off: false,
                    },
                    started_at,
                    preserved,
                    staging_structural_verified: false,
                    phase: PendingLocalHandoffPhase::Staging,
                });
            };

            let forwarded_before = lock(&handle.forwarded).len();
            let resolved_before = lock(&handle.resolved_opens).len();
            let stopped_before = handle.stopped_for_resolution.load(Ordering::SeqCst);
            let aborted_before = handle.staged_aborted.load(Ordering::SeqCst);

            // Part 1: Pending keeps PendingLocalHandoff intact while Waiting, then Failed aborts
            // cleanly without touching the live online stream and quarantines the failed candidate.
            seed_staging(cand_part1, Instant::now());
            let _ = replay_query(&session);
            {
                let state = lock(&session.shared.state);
                assert!(
                    state.is_handoff_staging(),
                    "Pending staged selection must preserve PendingLocalHandoff across polls"
                );
                assert!(
                    state
                        .pending_local_handoff
                        .as_ref()
                        .is_some_and(|h| h.staging_structural_verified)
                );
            }
            assert_eq!(handle.staged_aborted.load(Ordering::SeqCst), aborted_before);
            assert!(lock(&handle.staged_commits).is_empty());

            *lock(&handle.staged_selection_poll) = Some(StagedSelectionPoll::Failed(
                "staged target is missing audio tracks".to_owned(),
            ));
            assert!(wait_for(|| {
                let _ = replay_query(&session);
                !lock(&session.shared.state).is_handoff_staging()
            }));
            assert_eq!(
                handle.staged_aborted.load(Ordering::SeqCst),
                aborted_before + 1
            );
            assert!(lock(&handle.staged_commits).is_empty());
            assert_eq!(lock(&handle.forwarded).len(), forwarded_before);
            assert_eq!(lock(&handle.resolved_opens).len(), resolved_before);
            assert_eq!(
                handle.stopped_for_resolution.load(Ordering::SeqCst),
                stopped_before
            );
            assert_eq!(session.snapshot().status, Status::Playing);
            assert_ne!(
                replay_query(&session).active_source_state,
                ReplayCacheSourceState::PlayingCached
            );
            assert!(
                lock(&session.shared.state)
                    .replay_cache
                    .pin_candidate_for_handoff(url, None)
                    .is_none(),
                "staged selection failure must quarantine failed candidate"
            );

            // Part 2: 5s staging timeout aborts cleanly without cutover or online reopen.
            *lock(&handle.staged_selection_poll) = Some(StagedSelectionPoll::Pending);
            seed_staging(cand_part2, Instant::now() - Duration::from_secs(6));
            let _ = replay_query(&session);
            assert!(!lock(&session.shared.state).is_handoff_staging());
            assert_eq!(
                handle.staged_aborted.load(Ordering::SeqCst),
                aborted_before + 2
            );
            assert!(lock(&handle.staged_commits).is_empty());
            assert_eq!(lock(&handle.forwarded).len(), forwarded_before);
            assert_eq!(lock(&handle.resolved_opens).len(), resolved_before);
            assert_eq!(
                handle.stopped_for_resolution.load(Ordering::SeqCst),
                stopped_before
            );
            assert_eq!(session.snapshot().status, Status::Playing);
        }

        #[test]
        fn initial_load_seeking_transition_does_not_set_last_seek_completed_at() {
            let root = TestDir::new();
            let cache_dir = root.path().join("cache");
            let url = "http://127.0.0.1:9/initloadseek.mp4";
            let (engine, handle) = make_fake_engine();
            let session = Session::start_with_cache(
                engine,
                SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
                None,
                Some(cache_dir),
            );
            {
                let mut state = lock(&session.shared.state);
                let res = state.forward_load_with_options(
                    &*session.shared.engine,
                    &open_url_cmd(url),
                    HistoryOpenIntent::Automatic,
                    None,
                    ForwardLoadOptions {
                        paused: false,
                        bypass_replay_cache: true,
                        disarm_replay_cache: false,
                        ..ForwardLoadOptions::default()
                    },
                    None,
                );
                assert!(matches!(res, DispatchResult::Accepted { .. }));
            }
            handle.publish_for_loads(
                |obs| {
                    obs.playback.duration = Some(120.0);
                    obs.playback.time_pos = Some(0.0);
                    obs.playback.paused = false;
                    obs.seeking = true;
                },
                vec![(
                    MpvEvent::FileLoaded {
                        video_dimensions: None,
                    },
                    Some(1),
                )],
            );
            assert!(wait_for(|| {
                let status = session.snapshot().status;
                status == Status::Playing && lock(&session.shared.state).observed_seeking
            }));
            handle.publish(
                |obs| {
                    obs.seeking = false;
                },
                vec![],
            );
            assert!(wait_for(|| !lock(&session.shared.state).observed_seeking));
            {
                let state = lock(&session.shared.state);
                assert!(state.effective_last_seek_at().is_none());
                assert!(state.last_seek_completed_at.is_none());
            }

            assert!(matches!(
                session.dispatch(&Command::Seek {
                    seconds: 10.0,
                    mode: SeekMode::Absolute,
                    precision: SeekPrecision::Exact,
                }),
                DispatchResult::Accepted { .. } | DispatchResult::Applied {}
            ));
            assert!(lock(&session.shared.state).last_seek_at.is_some());
            handle.publish(
                |obs| {
                    obs.seeking = true;
                    obs.playback.time_pos = Some(10.0);
                },
                vec![],
            );
            assert!(wait_for(|| lock(&session.shared.state).observed_seeking));
            handle.publish(
                |obs| {
                    obs.seeking = false;
                },
                vec![],
            );
            assert!(wait_for(|| {
                lock(&session.shared.state).last_seek_completed_at.is_some()
            }));
        }

        #[test]
        fn ab_loop_restore_survives_stale_pre_reset_match_and_delayed_reset_clear() {
            let root = TestDir::new();
            let cache_dir = root.path().join("cache");
            let url = "http://127.0.0.1:9/abloop.mp4";
            let (engine, handle) = make_fake_engine();
            let session = Session::start_with_cache(
                engine,
                SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
                None,
                Some(cache_dir),
            );
            {
                let mut state = lock(&session.shared.state);
                let res = state.forward_load_with_options(
                    &*session.shared.engine,
                    &open_url_cmd(url),
                    HistoryOpenIntent::Automatic,
                    None,
                    ForwardLoadOptions {
                        paused: false,
                        bypass_replay_cache: true,
                        disarm_replay_cache: true,
                        ..ForwardLoadOptions::default()
                    },
                    None,
                );
                assert!(matches!(res, DispatchResult::Accepted { .. }));
            }
            let expected = AbLoopPoints::new(Some(2.123_456_7), Some(4.987_654_3));
            handle.publish_for_loads(
                |obs| {
                    obs.playback.duration = Some(120.0);
                    obs.playback.time_pos = Some(6.0);
                    obs.playback.paused = false;
                    // Stale pre-reset A-B loop from the previous file still sitting in the pump.
                    obs.ab_loop = okp_mpv::AbLoopState {
                        a: expected.a,
                        b: expected.b,
                    };
                },
                vec![(
                    MpvEvent::FileLoaded {
                        video_dimensions: None,
                    },
                    Some(1),
                )],
            );
            assert!(wait_for(|| session.snapshot().status == Status::Playing));

            // Simulate post-rollback A-B loop restore armed on FileLoaded while
            // the stale pre-reset (A, B) observation is reconciled first, followed
            // by delayed reset-on-next-file (None, None), half-written (A', None),
            // and final 6-decimal-rounded (A', B').
            {
                let mut state = lock(&session.shared.state);
                state.ab_loop = expected;
                state.observed_ab_loop = AbLoopPoints::default();
                state.pending_ab_loop = None;
                state.pending_ab_loop_restore =
                    Some((expected, Instant::now() + Duration::from_secs(2)));
                state.refresh(&*session.shared.engine, Instant::now());
                assert_eq!(state.ab_loop, expected);
            }
            handle.publish(
                |obs| {
                    obs.ab_loop = okp_mpv::AbLoopState {
                        a: None,
                        b: expected.b,
                    };
                },
                vec![],
            );
            {
                let mut state = lock(&session.shared.state);
                state.refresh(&*session.shared.engine, Instant::now());
                assert_eq!(
                    state.ab_loop, expected,
                    "intermediate half-cleared (None, B) from reset-on-next-file must not drop point A"
                );
            }
            handle.publish(
                |obs| {
                    obs.ab_loop = okp_mpv::AbLoopState { a: None, b: None };
                },
                vec![],
            );
            {
                let mut state = lock(&session.shared.state);
                state.refresh(&*session.shared.engine, Instant::now());
                assert_eq!(
                    state.ab_loop, expected,
                    "delayed reset-on-next-file clear must not wipe restored A-B loop"
                );
            }
            handle.publish(
                |obs| {
                    obs.ab_loop = okp_mpv::AbLoopState {
                        a: Some(2.123_457),
                        b: None,
                    };
                },
                vec![],
            );
            {
                let mut state = lock(&session.shared.state);
                state.refresh(&*session.shared.engine, Instant::now());
                assert_eq!(
                    state.ab_loop, expected,
                    "intermediate half-written ab-loop-a must not drop point B"
                );
            }
            handle.publish(
                |obs| {
                    obs.ab_loop = okp_mpv::AbLoopState {
                        a: Some(2.123_457),
                        b: Some(4.987_654),
                    };
                },
                vec![],
            );
            {
                let mut state = lock(&session.shared.state);
                state.refresh(&*session.shared.engine, Instant::now());
                assert!(state.ab_loop.a.is_some() && state.ab_loop.b.is_some());
            }
            // Explicit user ClearAbLoop still clears immediately during the grace window.
            assert!(matches!(
                session.dispatch(&Command::SeekDetails {
                    action: SeekDetailsAction::ClearAbLoop {},
                }),
                DispatchResult::SeekDetails { .. }
            ));
            {
                let state = lock(&session.shared.state);
                assert!(!state.ab_loop.is_active());
                assert!(state.pending_ab_loop_restore.is_none());
            }
        }

        #[test]
        fn cached_replay_teardown_report_before_end_file_keeps_ab_loop_and_audio_delay() {
            let root = TestDir::new();
            let cache_dir = root.path().join("cache");
            let url = "http://127.0.0.1:9/abloop-teardown.mp4";
            let (engine, handle) = make_fake_engine();
            let session = Session::start_with_cache(
                engine,
                SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
                None,
                Some(cache_dir),
            );
            {
                let mut state = lock(&session.shared.state);
                let res = state.forward_load_with_options(
                    &*session.shared.engine,
                    &open_url_cmd(url),
                    HistoryOpenIntent::Automatic,
                    None,
                    ForwardLoadOptions {
                        paused: false,
                        bypass_replay_cache: true,
                        disarm_replay_cache: true,
                        ..ForwardLoadOptions::default()
                    },
                    None,
                );
                assert!(matches!(res, DispatchResult::Accepted { .. }));
            }
            let expected = AbLoopPoints::new(Some(4.5), Some(6.0));
            handle.publish_for_loads(
                |obs| {
                    obs.playback.duration = Some(30.0);
                    obs.playback.time_pos = Some(7.0);
                    obs.playback.paused = false;
                    obs.audio_delay = 0.08;
                    obs.ab_loop = okp_mpv::AbLoopState {
                        a: expected.a,
                        b: expected.b,
                    };
                },
                vec![(
                    MpvEvent::FileLoaded {
                        video_dimensions: None,
                    },
                    Some(1),
                )],
            );
            assert!(wait_for(|| session.snapshot().status == Status::Playing));

            // Committed cached replay with a settled [A, B] loop: every refresh
            // re-snapshots the state a post-commit fallback carries over.
            {
                let mut state = lock(&session.shared.state);
                state.replay_engine_path = Some(root.path().join("cached.mp4"));
                state.ab_loop = expected;
                state.observed_ab_loop = expected;
                state.pending_ab_loop = None;
                state.pending_ab_loop_restore = None;
                state.refresh(&*session.shared.engine, Instant::now());
                let cached = state.cached_playback_state.as_ref().expect("cached state");
                assert_eq!(cached.ab_loop, expected);
                assert!((cached.audio_delay - 0.08).abs() < 1e-9);
            }

            // libmpv ends the cached file: it unloads the demuxer and restores
            // reset-on-next-file (A-B endpoints, audio-delay) before queuing
            // END_FILE, so the pump publishes that report without the event.
            handle.publish(
                |obs| {
                    obs.playback.duration = None;
                    obs.playback.time_pos = None;
                    obs.audio_delay = 0.0;
                    obs.ab_loop = okp_mpv::AbLoopState::default();
                },
                vec![],
            );
            {
                let mut state = lock(&session.shared.state);
                for _ in 0..2 {
                    state.refresh(&*session.shared.engine, Instant::now());
                }
                assert_eq!(
                    state.ab_loop, expected,
                    "teardown reset-on-next-file clear must not drop the A-B loop"
                );
                let cached = state.cached_playback_state.as_ref().expect("cached state");
                assert_eq!(
                    cached.ab_loop, expected,
                    "post-commit fallback state must keep A-B loop across the teardown report"
                );
                assert!(
                    (cached.audio_delay - 0.08).abs() < 1e-9,
                    "post-commit fallback state must keep audio delay across the teardown report: {}",
                    cached.audio_delay
                );
            }

            // A clear reported while the file is still loaded is still adopted.
            handle.publish(
                |obs| {
                    obs.playback.duration = Some(30.0);
                    obs.playback.time_pos = Some(7.5);
                },
                vec![],
            );
            {
                let mut state = lock(&session.shared.state);
                state.refresh(&*session.shared.engine, Instant::now());
                assert!(!state.ab_loop.is_active());
            }
        }

        #[test]
        fn restore_after_handoff_loaded_reapplies_ab_loop_despite_stale_matching_observation() {
            let root = TestDir::new();
            let cache_dir = root.path().join("cache");
            let url = "http://127.0.0.1:9/abloop-handoff.mp4";
            let cache = okp_core::replay_cache::ReplayCache::open(
                cache_dir.join("replay-cache"),
                1024 * 1024,
            )
            .expect("open replay cache");
            let staging = cache
                .begin_download(url, okp_core::media_download::DownloadJobId(1))
                .expect("staging");
            let media_path = staging
                .download_target()
                .staging_directory
                .join("media.mp4");
            fs::write(&media_path, b"dummy").expect("write staged file");
            let cached_path = cache
                .complete_download(
                    staging,
                    okp_core::media_download::DownloadedMedia::new(media_path, 5).expect("media"),
                    1,
                )
                .expect("commit")
                .path;
            drop(cache);

            let (engine, handle) = make_fake_engine();
            let session = Session::start_with_cache(
                engine,
                SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
                None,
                Some(cache_dir),
            );
            let candidate = lock(&session.shared.state)
                .replay_cache
                .pin_candidate_for_handoff(url, None)
                .expect("pin candidate");
            let preserved_ab = AbLoopPoints::new(Some(1.25), None);
            let stale_obs = {
                let mut obs = lock(&handle.observation).clone();
                obs.playback.duration = Some(30.0);
                obs.playback.time_pos = Some(3.0);
                obs.playback.paused = true;
                obs.playback.speed = Some(1.0);
                obs.ab_loop = okp_mpv::AbLoopState {
                    a: preserved_ab.a,
                    b: preserved_ab.b,
                };
                obs
            };
            // Simulate libmpv's `reset-on-next-file` already having cleared the
            // live engine's A-B loop to `(None, None)` while the pump's
            // `stale_obs` snapshot on `FileLoaded` still reports `(Some(1.25), None)`.
            lock(&handle.observation).ab_loop = okp_mpv::AbLoopState::default();

            let rev = candidate.file_revision;
            let ver = candidate.version();
            let mut preserved = {
                let mut state = lock(&session.shared.state);
                state.ab_loop = preserved_ab;
                state.snapshot_current_playback_state(&*session.shared.engine, &stale_obs, url)
            };
            preserved.active_has_audio = false;
            preserved.active_has_video = false;
            preserved.audio_intent = None;
            preserved.subtitle_intent = SelectedTrackIntent::Off;
            preserved.secondary_subtitle_intent = SelectedTrackIntent::Off;
            let handoff = PendingLocalHandoff {
                url: url.to_owned(),
                format_selector: None,
                source_generation: 1,
                candidate,
                local_path: cached_path.clone(),
                expected_revision: rev,
                candidate_version: ver,
                expected_duration_secs: Some(30.0),
                expected_video_codec: None,
                expected_container_fps: None,
                req: LocalHandoffLoad {
                    local_path: cached_path,
                    start_seconds: 3.0,
                    paused: true,
                    speed: 1.0,
                    title: None,
                    chapters_ffmetadata: None,
                    audio_off: false,
                    subtitle_off: false,
                },
                started_at: Instant::now(),
                preserved,
                staging_structural_verified: true,
                phase: PendingLocalHandoffPhase::Switching {
                    previous_load: Some(1),
                    target_entry: Some(2),
                    pending_seeks: Vec::new(),
                    pending_actions: Vec::new(),
                },
            };

            let mut tracks = TrackState::default();
            let mut pending_speed = None;
            let mut video_transform = VideoTransform::default();
            let res = local_handoff::restore_after_handoff_loaded(
                &*session.shared.engine,
                &handoff,
                &stale_obs,
                None,
                &mut tracks,
                &mut pending_speed,
                &mut video_transform,
            );
            assert!(
                res.is_ok(),
                "restore_after_handoff_loaded failed: {:?}",
                res.err()
            );
            assert_eq!(
                lock(&handle.observation).ab_loop,
                okp_mpv::AbLoopState {
                    a: preserved_ab.a,
                    b: preserved_ab.b,
                },
                "restore_after_handoff_loaded must unconditionally re-apply preserved A-B loop even when stale FileLoaded observation matches"
            );
        }
    }
}
