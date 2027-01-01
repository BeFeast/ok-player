//! The JSON documents a shell exchanges with a [`crate::Session`].
//!
//! Every document is an envelope with a `schema_version`. Enums are externally
//! tagged with `snake_case` names, and every variant is a struct variant (an
//! empty one serialises as `{"close":{}}`), so the shape maps one-to-one onto
//! Swift's synthesised `Codable` for enums with labelled associated values.
//! Optional fields are written as `null` and may be omitted on input.
//!
//! The golden fixtures under `fixtures/` pin every shape; see `docs/` for the
//! threading and ownership rules of the C ABI that carries these documents.

use std::path::PathBuf;

use okp_core::app::AppIdentity;
use okp_core::osc_overflow::{OscLayout, OscSlot};
use okp_core::player as core;
use okp_core::playlist::PlaylistItem;
use okp_core::shortcuts::{ShortcutAction, ShortcutEdit};
use serde::{Deserialize, Serialize};

pub use crate::advanced_settings::AdvancedSettingsView;
pub use crate::answer::{DispatchResult, MediaSource, RejectReason, SourceKind};
pub use crate::audio_settings::{AudioDeviceRow, AudioSettingsAction, AudioSettingsView};
pub use crate::chapters::{
    BookmarkRow, ChapterRow, ChaptersAction, ChaptersActionResult, ChaptersView, DetectionRow,
    IntervalMarkerRow,
};
pub use crate::clip_export::{
    ClipExportAction, ClipExportActionResult, ClipExportJobState, ClipExportJobView, ClipExportView,
};
pub use crate::commands::{
    CommandGroup, CommandMenu, CommandSurface, CommandSurfaceEntry, RegistryCommand, ShortcutRow,
};
pub use crate::history::{
    HistoryAction, HistoryActionResult, HistoryBucket, HistoryEntry, HistoryEvent, HistoryQuery,
    HistoryQueryResult, HistoryRetention, HistoryRetentionOption, HistorySection, HistoryState,
};
pub use crate::integration::{LinkAction, LinkInspection, LinkOrigin};
pub use crate::karaoke::{
    KaraokeAction, KaraokeConnectionState, KaraokeMode, KaraokeServiceView, KaraokeState,
    KaraokeView,
};
pub use crate::lyrics::{
    LyricsAction, LyricsLineView, LyricsLookupState, LyricsLookupView, LyricsSourceKind,
    LyricsState, LyricsView,
};
pub use crate::open_paths::{OpenFormats, OpenPlan};
pub use crate::playlist::{
    LibraryChange, PlaylistAction, PlaylistEntry, PlaylistState, QueueMode, RepeatMode,
};
pub use crate::replay_cache::{
    ReplayCacheAction, ReplayCacheSourceState, ReplayCacheStatusKind, ReplayCacheView,
};
pub use crate::save_video::{
    SaveVideoAction, SaveVideoActionResult, SaveVideoEvent, SaveVideoPhase, SaveVideoView,
};
pub use crate::screenshots::{
    ScreenshotAction, ScreenshotActionResult, ScreenshotEvent, ScreenshotFormatOption,
    ScreenshotSettingsView,
};
pub use crate::seek_details::{
    AbLoopView, SeekDetailsAction, SeekDetailsActionResult, SeekDetailsView, SeekPreviewView,
};
pub use crate::settings::{
    AppearanceSelection, GaplessSettingView, PlaybackSettingsView, SettingsDestination,
    SettingsSearchHit, SettingsView,
};
pub use crate::status::{
    FailureAction, FailureActionView, FailureCard, FailureKind, StatusSurface, UrlOpenProgress,
    UrlOpenStep, UrlOpenView,
};
pub use crate::subtitles::{
    SecondaryTrackChoice, SubtitleAction, SubtitleActionResult, SubtitleCueContext,
    SubtitleCueMatchView, SubtitleCueStep, SubtitleLanguageChoice, SubtitleSearchCapabilityView,
    SubtitleSearchView, SubtitleServiceStatusView, SubtitleSettingsView, SubtitleStyleChoice,
};
pub use crate::tracks::{SubtitleValue, TrackChoice, TracksView};
pub use crate::transport::{OscSurface, OscView, SpeedChoice, TransportView, VolumeView};
pub use crate::video::VideoSettingsView;
pub use crate::window::{VideoClickIntent, WindowRect, WindowSize};
pub use crate::youtube_access::{YoutubeAccessAction, YoutubeAccessEvent};
pub use okp_core::clip_export::{ClipExportFormat, ClipExporterMode};
pub use okp_core::integration::{
    BrowserBridgeProbe, CompanionHandoffProbe, FileAssociationProbe, FileRevealProbe,
    IntegrationCapabilityId, IntegrationProbe, IntegrationStatusLevel, IntegrationStatusRow,
    IntegrationStatusView, MediaControlsProbe, UriSchemeProbe,
};
pub use okp_core::karaoke::{KaraokeAuthMode, KaraokeTokenEdit};
pub use okp_core::replay_cache::ReplayCacheLimitOption;
pub use okp_core::settings_store::{PictureAdjustment, VideoSettingsEdit};
pub use okp_core::url_resolver::{OpenUrlPlan, OpenUrlStateView, UrlResolverMode};
pub use okp_core::youtube_access::WebCookie;

/// Version of every envelope below. Bump on any change a shell built against
/// the previous version could not decode or would misread. A new command,
/// query or event, or a reply variant that answers only a new command, keeps
/// the version: shells skip events they do not know (`docs/session-abi.md`,
/// "Compatibility within a version").
pub const SCHEMA_VERSION: u32 = 1;

/// What the shell passes when it creates a session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionConfig {
    pub schema_version: u32,
    pub app: AppIdentity,
    /// Where the session keeps per-user data. Must be absolute.
    pub data_dir: PathBuf,
    /// Where the session keeps settings. Must be absolute.
    pub config_dir: PathBuf,
    /// Where the session keeps disposable caches. Must be absolute.
    pub cache_dir: PathBuf,
    /// libmpv `hwdec` value; `null` keeps the session default.
    #[serde(default)]
    pub hwdec: Option<String>,
    /// Extra libmpv options, applied in order after the session defaults.
    #[serde(default)]
    pub mpv_options: Vec<MpvOption>,
    /// The registry commands this shell carries out itself (dialogs, window
    /// and clipboard actions). A command neither the session nor the shell
    /// carries out is reported unavailable.
    #[serde(default)]
    pub shell_commands: Vec<String>,
}

/// One libmpv option.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MpvOption {
    pub name: String,
    pub value: String,
}

/// `{"schema_version":1,"command":{...}}`
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandEnvelope {
    pub schema_version: u32,
    pub command: Command,
}

/// An intent from the shell. Every command is validated by the core player
/// state machine before anything reaches the engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    /// Persist and apply one Video preference.
    VideoSettings {
        edit: VideoSettingsEdit,
    },
    SetMpvConfig {
        text: String,
    },
    EditShortcuts {
        edit: ShortcutEdit,
    },
    /// Load a source, replacing the current one.
    Open {
        source: MediaSource,
        /// Start playing here (seconds from the start; a negative value means
        /// the start).
        #[serde(default)]
        resume_from: Option<f64>,
        /// Audio track id to select once loaded, if the file has that track.
        #[serde(default)]
        audio_track: Option<i64>,
        /// Subtitle track id to select once loaded, if the file has that track.
        #[serde(default)]
        subtitle_track: Option<i64>,
    },
    /// Stop and unload the current media, discarding any pending relaunch.
    Close {},
    /// On a plain launch only, restore the queue with its current local file paused.
    RestoreQueue {},
    /// Before [`Command::RestoreQueue`]: the player comes back from an update, and the film was
    /// playing when the viewer agreed to it, at this time (`okp_core::play_on`). It goes on when it
    /// is back at its place in time; any other command first, and it stays paused.
    PlayOn {
        /// The value of the launch argument as it came, whole seconds since 1970.
        pressed: String,
    },
    /// An explicit launch or incoming open supersedes even a slow resume.
    DiscardQueueResume {},
    /// Capture the working queue and close media as one normal-quit command.
    CloseForQuit {
        /// What plays is only a part of the viewer's queue: an album plays beside it, or a
        /// server holds its next titles. It is not saved then, only what waits for Play.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        queue_incomplete: bool,
    },
    /// Cancel this URL open if it is still the one in progress.
    CancelUrlOpen {
        request_id: u64,
    },
    SetPaused {
        paused: bool,
    },
    TogglePause {},
    Seek {
        seconds: f64,
        mode: SeekMode,
        precision: SeekPrecision,
    },
    /// Output volume in percent.
    SetVolume {
        volume: f64,
    },
    SetMute {
        muted: bool,
    },
    /// Playback speed multiplier.
    SetSpeed {
        speed: f64,
    },
    /// Select a track by id; `null` (or no `id`) turns that kind off.
    SelectTrack {
        kind: TrackKind,
        #[serde(default)]
        id: Option<i64>,
    },
    SetSubtitleDelay {
        seconds: f64,
    },
    /// Run a command of the registry (`command_registry`) by its id.
    InvokeCommand {
        id: String,
    },
    /// A watch-history action; see [`HistoryAction`].
    History {
        action: HistoryAction,
    },
    /// Open, step through and edit the playlist; see [`PlaylistAction`].
    Playlist {
        action: PlaylistAction,
    },
    /// Change the volume by `delta` percent from the level asked for last, or
    /// the reported one, clamped to 0-130 %. Forwarded as a `set_volume`.
    NudgeVolume {
        delta: f64,
    },
    /// Mute as the core does: a level of 0 that remembers the last level above
    /// it, which the next toggle restores. Forwarded as a `set_volume`, or as
    /// `set_mute(false)` while libmpv's own mute flag is on.
    ToggleMute {},
    /// Load a subtitle file for the current media and select it.
    AddSubtitle {
        path: String,
    },
    /// Read these subtitles of the open YouTube video, one of the query `captions`, and select them
    /// once they are there. What was on stays until then.
    SelectCaption {
        language: String,
        automatic: bool,
    },
    /// Subtitle size as a factor (1 = 100 %), kept within 0.25-4.
    SetSubtitleScale {
        scale: f64,
    },
    /// Change the subtitle size by `delta` from the size asked for last, or the
    /// reported one. Forwarded as a `set_subtitle_scale`.
    NudgeSubtitleScale {
        delta: f64,
    },
    /// Save a supported app theme before the shell applies it.
    SetAppearanceTheme {
        theme: AppearanceSelection,
    },
    AudioSettings {
        action: AudioSettingsAction,
    },
    /// Persist and apply scoped playback settings defaults.
    SetPlaybackSettings {
        #[serde(default)]
        resume: Option<bool>,
        #[serde(default)]
        auto_advance: Option<bool>,
        #[serde(default)]
        repeat: Option<RepeatMode>,
        #[serde(default)]
        shuffle: Option<bool>,
        #[serde(default)]
        gapless: Option<bool>,
        #[serde(default)]
        default_volume: Option<f64>,
    },
    /// On-demand Level 1 LRCLIB lookup, cancel, or endpoint configuration.
    Lyrics {
        action: LyricsAction,
    },
    /// On-demand karaoke: start, cancel, playback mode, or service configuration.
    Karaoke {
        action: KaraokeAction,
    },
    /// Configure how `yt-dlp` is discovered/invoked for this session.
    ConfigureUrlResolver {
        mode: UrlResolverMode,
        #[serde(default)]
        executable: Option<String>,
        #[serde(default)]
        timeout_ms: Option<u64>,
    },
    /// Update the link in the open dialog, or clear it when the dialog is cancelled.
    PrefetchUrl {
        url: Option<String>,
    },
    /// Validate and execute an `ok-player://` link off the caller's thread.
    HandleLink {
        uri: String,
        origin: LinkOrigin,
    },
    /// Route a command-line / companion / browser handoff argv (either one
    /// `ok-player://` link or a media target with optional `--resume`/`--sub`/`--audio`).
    HandleLaunchArgs {
        args: Vec<String>,
        origin: LinkOrigin,
    },
    /// Enable or disable handling incoming `ok-player://` links in OK Player.
    SetUriSchemeHandling {
        enabled: bool,
    },
    /// Chapter selection/navigation and persistent bookmark management.
    Chapters {
        action: ChaptersAction,
    },
    /// Replay-cache settings, cancellation, and cleanup actions.
    ReplayCache {
        action: ReplayCacheAction,
    },
    /// Frame stepping, Go to Time, Copy current time, A–B loop, and seek preview hover cleanup.
    SeekDetails {
        action: SeekDetailsAction,
    },
    /// Clean/subtitled screenshots, clipboard frame copy, and screenshot settings.
    Screenshot {
        action: ScreenshotAction,
    },
    /// Shared interval clip/GIF export configuration, execution, cancellation, and dismissal.
    ClipExport {
        action: ClipExportAction,
    },
    /// Secondary subtitle selection, scoped subtitle settings, cue navigation, and reserved providers.
    Subtitles {
        action: SubtitleAction,
    },
    /// Asynchronous Save Video preparation, destination confirmation, and cancellation.
    SaveVideo {
        action: SaveVideoAction,
    },
    /// The shell's part of YouTube's bot-wall recovery (#1117): its
    /// capabilities, a minted PO token, or its own web view's cookies.
    YoutubeAccess {
        action: YoutubeAccessAction,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeekMode {
    Absolute,
    Relative,
}

/// `exact` decodes to the requested frame; `keyframe` lands on the nearest
/// keyframe and is faster for scrubbing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeekPrecision {
    Exact,
    Keyframe,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackKind {
    Audio,
    Subtitle,
}

/// `{"schema_version":1,"result":{...}}`, the answer to a dispatched command.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DispatchReply {
    pub schema_version: u32,
    pub result: DispatchResult,
}

/// `{"schema_version":1,"query":{...}}`
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueryEnvelope {
    pub schema_version: u32,
    pub query: Query,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Query {
    VideoSettings {},
    AdvancedSettings {},
    /// The full session state, as the event stream has reported it so far.
    Snapshot {},
    /// Tag metadata when the current loaded source is audio-only.
    AudioMetadata {},
    /// Local sidecar lyrics for the current audio track, projected at `at` or
    /// the current published playhead.
    Lyrics {
        #[serde(default)]
        at: Option<f64>,
    },
    /// Local sidecar, disk cache, and on-demand LRCLIB lyrics state for the
    /// current audio track, projected at `at` or the current published playhead.
    LyricsLookup {
        #[serde(default)]
        at: Option<f64>,
    },
    /// Opt in to the current and upcoming word highlights in Karaoke Stage.
    LyricsStage {
        #[serde(default)]
        at: Option<f64>,
    },
    /// Karaoke state for the current audio file.
    Karaoke {},
    /// Karaoke service settings and the last connection test (Settings -> Integration).
    KaraokeService {},
    /// The frame of a window fitted to a video on one screen
    /// ([`crate::window::fit_window`]). Reads no session state.
    WindowFit {
        /// Display size of the video in pixels, as the snapshot's `video`.
        video: WindowSize,
        /// Device pixels per logical unit on that screen.
        backing_scale: f64,
        /// The part of the screen windows may use, in logical units.
        visible_frame: WindowRect,
        /// The window's minimum size, if it has one.
        #[serde(default)]
        min_size: Option<WindowSize>,
        /// The room the window's own controls take outside the video area, if
        /// any: the frame grows by it so the video area keeps the video's aspect.
        #[serde(default)]
        chrome: Option<WindowSize>,
    },
    /// The fit the current source is owed: once per opened source, the frame of
    /// a window fitted to the first video size reported while it is loaded (as
    /// `window_fit` with that size); `null` before that size is known, after the
    /// fit was taken, and for a source without video. Answering takes the fit.
    InitialWindowFit {
        backing_scale: f64,
        visible_frame: WindowRect,
        #[serde(default)]
        min_size: Option<WindowSize>,
        #[serde(default)]
        chrome: Option<WindowSize>,
    },
    /// The default or resized Mini-Player size in logical points.
    CompactWindowSize {
        video: WindowSize,
        maximum: WindowSize,
        #[serde(default)]
        proposed: Option<WindowSize>,
        #[serde(default)]
        current: Option<WindowSize>,
    },
    /// Settle a dragged Mini-Player or recover the saved standard frame.
    CompactWindowPlacement {
        frame: WindowRect,
        visible_frame: WindowRect,
        snap: bool,
    },
    /// What a primary-button release with `press_count` clicks on the video
    /// means ([`crate::window::video_click_intent`]). Reads no session state.
    VideoClick {
        press_count: i32,
    },
    /// Every registry command, resolved against the current state. The shell
    /// passes the window state only it knows.
    CommandRegistry {
        #[serde(default)]
        fullscreen: bool,
        #[serde(default)]
        mini_player: bool,
    },
    /// Search the player commands or return a curated command page.
    CommandSurface {
        #[serde(default)]
        fullscreen: bool,
        page: CommandMenu,
        query: String,
    },
    /// The same command surface projected into a compact window.
    CompactCommandSurface {
        page: CommandMenu,
        query: String,
    },
    /// Every bindable action with its chords on this platform.
    ShortcutTable {},
    /// The actions whose key repeats while held; every other action runs once
    /// per physical press.
    RepeatingShortcuts {},
    /// A watch-history query; see [`HistoryQuery`].
    History {
        query: HistoryQuery,
    },
    /// The playlist as it is now.
    Playlist {},
    /// The Up Next panel, projected from the active playlist and media title.
    QueueView {},
    /// The Chapters & Bookmarks panel and OSC chapter arrows.
    Chapters {},
    /// The subtitles that YouTube has for the open video and that are no tracks yet.
    Captions {},
    /// Request the current page's previews while the Chapters pane is shown.
    ChapterFrames {},
    /// Scoped seek details: FPS/frame readout, Go to Time metadata, live fallback, and A–B loop.
    SeekDetails {},
    /// Hover preview projection (timecode, chapter, and scheduled thumbnail) at `fraction` (`0..=1`).
    SeekPreview {
        fraction: f64,
    },
    /// Scoped clip export eligibility, range validation, suggested filename, and active/recent job status.
    ClipExport {
        #[serde(default)]
        start_text: Option<String>,
        #[serde(default)]
        end_text: Option<String>,
        #[serde(default)]
        format: Option<ClipExportFormat>,
    },
    /// What the transport controls show for that state; with `at`, the time
    /// readout at that position instead of the playhead (a scrubber drag).
    Transport {
        #[serde(default)]
        at: Option<f64>,
    },
    /// Fit measured OSC slots in a pill. Sizes are whole logical units.
    OscLayout {
        width: u16,
        spacing: u16,
        padding: u16,
        slots: Vec<OscSlot>,
    },
    /// What covers the video: a loading or buffering indicator, a failure
    /// card, or nothing ([`StatusSurface`]).
    StatusSurface {},
    /// The file types an open panel offers ([`OpenFormats`]). Reads no
    /// session state.
    OpenFormats {},
    /// What opening these local paths does: an open panel's selection, a drop
    /// onto the window or the system's open events ([`crate::open_paths::plan`]).
    /// Reads the session status, never the filesystem.
    OpenPaths {
        paths: Vec<String>,
        /// Those of `paths` the shell knows are folders (from their file URLs).
        #[serde(default)]
        folders: Vec<String>,
    },
    /// Current Open URL dialog state (`yt-dlp` availability and user-facing hint).
    OpenUrlState {},
    /// Validate and classify user-supplied URL text without altering active media.
    PlanOpenUrl {
        text: String,
    },
    /// What the audio and subtitle menus show: the tracks with their labels,
    /// and the subtitle delay and size.
    Tracks {},
    /// The current app theme and the Settings navigation destinations.
    Settings {},
    /// The persisted playback settings and truthful gapless capability.
    PlaybackSettings {},
    AudioSettings {},
    /// The Media Information sheet of the current media (#993). `app_build` and
    /// `platform` head the Copy all text, e.g. `1.4.0 (abc1234)` and
    /// `macOS / libmpv`.
    MediaInformation {
        #[serde(default)]
        app_build: String,
        #[serde(default)]
        platform: String,
    },
    /// Opt into page details in the same sample as the diagnostics.
    MediaInformationWithPage {
        app_build: String,
        platform: String,
    },
    /// Match controls and section names in the Settings catalogue.
    SettingsSearch {
        text: String,
    },
    /// Versions and renderer of the engine serving this session.
    EngineDiagnostics {},
    /// Pre-validation inspection of a candidate URI so the shell can decide
    /// whether to raise its window without leaking target validity.
    InspectLink {
        uri: String,
    },
    /// Evaluate platform integration probes plus live session state into
    /// Settings → Integration status rows and sanitized Copy Diagnostics text.
    IntegrationStatus {
        probe: IntegrationProbe,
    },
    /// Current replay-cache status, active-source coverage, storage usage, and limits.
    ReplayCache {},
    /// Persisted screenshot format and save destination preferences.
    ScreenshotSettings {},
    /// Scoped subtitle settings, secondary track choices, search/cue capability, and provider status.
    SubtitleSettings {},
    /// Resolve the primary external subtitle for a local, in-memory scene search.
    SceneSelection {},
    /// Tracks and load identity for the shared server subtitle rules.
    JellyfinSubtitlePlayback {
        #[serde(default)]
        at_engine: bool,
    },
    /// The primary subtitle and the delay, asked of the engine itself: right after a command its
    /// reports are still from before it. Waits a moment at most. While an earlier question is not
    /// answered there is no answer at once.
    SubtitleNow {},
    /// Search the active external SRT, ASS or LRC subtitle track for matching cue text.
    SubtitleSearch {
        query: String,
        #[serde(default)]
        limit: Option<u32>,
    },
    /// Current Save Video phase, progress, and remembered saved path for the active online URL.
    SaveVideo {},
}

/// `{"schema_version":1,"result":{...}}`, the answer to a query.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueryReply {
    pub schema_version: u32,
    pub result: QueryResult,
}

/// What is on in the opening `source_generation`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubtitleNow {
    pub source_generation: u64,
    pub track_id: Option<i64>,
    /// Of a track in a file of its own.
    pub path: Option<String>,
    pub delay: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum QueryResult {
    VideoSettings {
        settings: VideoSettingsView,
    },
    AdvancedSettings {
        settings: AdvancedSettingsView,
    },
    Snapshot {
        snapshot: SessionSnapshot,
    },
    AudioMetadata {
        source: Option<MediaSource>,
        value: Option<AudioMetadata>,
    },
    Lyrics {
        lyrics: LyricsView,
    },
    LyricsLookup {
        lyrics: LyricsLookupView,
    },
    LyricsStage {
        lyrics: LyricsLookupView,
    },
    Karaoke {
        karaoke: KaraokeView,
    },
    KaraokeService {
        karaoke_service: KaraokeServiceView,
    },
    /// The answer to `window_fit`, `initial_window_fit` and
    /// `compact_window_placement`; `null` when there
    /// is nothing to fit.
    WindowFit {
        frame: Option<WindowRect>,
    },
    CompactWindowSize {
        size: Option<WindowSize>,
    },
    VideoClick {
        intent: VideoClickIntent,
    },
    CommandRegistry {
        commands: Vec<RegistryCommand>,
    },
    CommandSurface {
        surface: CommandSurface,
    },
    ShortcutTable {
        shortcuts: Vec<ShortcutRow>,
    },
    RepeatingShortcuts {
        actions: Vec<ShortcutAction>,
    },
    /// The answer to a `history` query.
    History {
        result: HistoryQueryResult,
    },
    Playlist {
        playlist: PlaylistState,
    },
    QueueView {
        view: crate::queue::QueueView,
    },
    Chapters {
        view: ChaptersView,
    },
    Captions {
        captions: Vec<crate::youtube_captions::CaptionOffer>,
    },
    /// A complete local replay for precise frames and/or small in-memory
    /// storyboard JPEGs. No signed URL, cookies or headers cross the ABI.
    ChapterFrames {
        replay_path: Option<String>,
        frames: Vec<okp_core::youtube_storyboard::ChapterFrame>,
    },
    SeekDetails {
        view: SeekDetailsView,
    },
    SeekPreview {
        preview: SeekPreviewView,
    },
    ClipExport {
        view: ClipExportView,
    },
    Transport {
        transport: TransportView,
    },
    OscLayout {
        layout: OscLayout,
    },
    StatusSurface {
        surface: StatusSurface,
    },
    OpenFormats {
        formats: OpenFormats,
    },
    OpenPaths {
        plan: OpenPlan,
    },
    OpenUrlState {
        state: OpenUrlStateView,
    },
    OpenUrlPlan {
        plan: OpenUrlPlan,
    },
    Tracks {
        tracks: TracksView,
    },
    Settings {
        settings: SettingsView,
    },
    PlaybackSettings {
        playback: PlaybackSettingsView,
    },
    AudioSettings {
        audio: AudioSettingsView,
    },
    MediaInformation {
        source_generation: u64,
        status: Status,
        information: Option<crate::media_info::MediaInfoSheet>,
    },
    MediaInformationWithPage {
        source_generation: u64,
        status: Status,
        information: Option<crate::media_info::MediaInfoSheet>,
    },
    SettingsSearch {
        hits: Vec<SettingsSearchHit>,
    },
    EngineDiagnostics {
        diagnostics: EngineDiagnostics,
    },
    LinkInspection {
        inspection: LinkInspection,
    },
    IntegrationStatus {
        status: IntegrationStatusView,
    },
    ReplayCache {
        replay_cache: ReplayCacheView,
    },
    ScreenshotSettings {
        settings: ScreenshotSettingsView,
    },
    SubtitleSettings {
        settings: SubtitleSettingsView,
    },
    SceneSelection {
        path: Option<String>,
        track_id: Option<i64>,
        source_generation: u64,
        /// The subtitle that is on, or Off, was picked by hand in an earlier entry of the queue.
        subtitle_carried: bool,
        /// The subtitle language, or Off, goes on from one opening to the next while this stays the
        /// same: along the rows of one queue, and never into or out of a private session.
        subtitle_run: u64,
    },
    JellyfinSubtitlePlayback {
        playback: Option<okp_core::jellyfin::SubtitlePlayback>,
    },
    SubtitleNow {
        /// None when the engine is busy, or something else has opened meanwhile.
        answer: Option<SubtitleNow>,
    },
    SubtitleSearch {
        search: SubtitleSearchView,
    },
    SaveVideo {
        state: SaveVideoView,
    },
    Rejected {
        reason: RejectReason,
        message: String,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineDiagnostics {
    pub mpv_version: Option<String>,
    pub ffmpeg_version: Option<String>,
    pub render_api: Option<RenderApi>,
    pub hardware_decode: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RenderApi {
    OpenGl,
}

/// `{"schema_version":1,"events":[...]}`, one drained batch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventBatch {
    pub schema_version: u32,
    pub events: Vec<Event>,
}

/// One entry of a drained batch. A batch holds at most one `snapshot_changed`,
/// first, carrying the latest value of every field that changed since the
/// previous batch; then at most one `playlist_changed` with the latest
/// playlist; `error`, `history` and `notice` events follow in the order they
/// happened; `shutdown` comes last.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Event {
    VideoSettingsChanged {},
    SnapshotChanged {
        changes: Vec<SnapshotChange>,
    },
    /// The playlist changed: its items, current item, play modes or scanning.
    PlaylistChanged {
        playlist: PlaylistState,
    },
    Error {
        kind: ErrorKind,
        message: String,
        /// The command this error answers, when it answers one.
        request_id: Option<u64>,
    },
    /// The engine has quit; the session accepts no further playback.
    Shutdown {},
    /// A watch-history event; see [`HistoryEvent`].
    History {
        event: HistoryEvent,
    },
    /// A one-line notice for the shell's toast: what a command changed, a
    /// resume, an Up Next edit ([`crate::status`]).
    Notice {
        text: String,
    },
    /// The film played to its end and begins again in the same open stream (#1760). The source
    /// and its generation stay, and `status` never says `ended`.
    FilmRepeated {},
    /// `source` played to its honest end (#1815). It comes before whatever follows, also when the
    /// queue opens the next item at once and `status` never says `ended`. Not for an item that
    /// failed, broke off, was left, or repeats in its open stream.
    FilmEnded {
        source: MediaSource,
        duration: Option<f64>,
    },
    /// The connection to the server broke in the middle of a film (#1762). An `error` says so too.
    /// `place` is where the film was last played: `time_pos` can have been the target of a seek
    /// that never arrived.
    FilmCutShort {
        place: f64,
    },
    /// Local lyrics for the active audio track changed (query `lyrics` again).
    LyricsChanged {},
    /// Karaoke state for the active file changed (query `karaoke` again).
    KaraokeChanged {},
    /// Replay-cache status, progress, or storage changed (query `replay_cache` again).
    ReplayCacheChanged {},
    /// An open Chapters pane can query for newly available preview frames.
    ChapterFramesChanged {},
    /// The subtitles that YouTube offers, or the state of one, changed (query `captions` again).
    CaptionsChanged {},
    /// Observed audio routing, processing, or file-local delay changed.
    AudioSettingsChanged {},
    /// A–B loop, source generation, or seek details changed (query `seek_details` again).
    SeekDetailsChanged {},
    /// A requested seek-preview thumbnail decoded for `source_generation` and is ready to copy.
    SeekPreviewReady {
        key: String,
        source_generation: u64,
    },
    /// Asynchronous screenshot lifecycle event (dispatched, saved, clipboard ready, canceled, failed, settings changed).
    Screenshot {
        event: ScreenshotEvent,
    },
    /// Clip export job state or progress changed (query `clip_export` again).
    ClipExportChanged {},
    /// Subtitle settings, secondary track, or style changed (query `subtitle_settings` again).
    SubtitlesChanged {},
    /// Asynchronous Save Video progress, destination retry, completion, cancellation, or failure.
    SaveVideo {
        event: SaveVideoEvent,
    },
    /// The session needs the shell's web view for YouTube's bot-wall recovery,
    /// or hands it rotated sign-in cookies to keep (#1117).
    YoutubeAccess {
        event: YoutubeAccessEvent,
    },
    /// A URL open entered a new phase. Query the status surface for its view.
    UrlOpenProgress {
        progress: UrlOpenProgress,
    },
    /// A title is ready to show in the status surface.
    UrlOpenPreviewChanged {},
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    LoadFailed,
    CommandFailed,
    Engine,
    /// The folders and playlist files of a playlist `open` held nothing
    /// playable. Whatever was loaded before goes on playing.
    NothingPlayable,
}

/// The full state a shell renders from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionSnapshot {
    pub status: Status,
    pub source: Option<MediaSource>,
    pub time_pos: Option<f64>,
    pub duration: Option<f64>,
    pub volume: Option<f64>,
    pub mute: bool,
    pub speed: Option<f64>,
    pub subtitle_delay: f64,
    pub tracks: Vec<Track>,
    pub chapters: Vec<Chapter>,
    /// Why playback ended; set while `status` is `ended`.
    pub end_reason: Option<EndReason>,
    /// A display title for the current media.
    pub title: Option<String>,
    /// Display size of the video after aspect correction; `null` without video.
    pub video: Option<VideoGeometry>,
    /// Playback is held while the network cache refills.
    pub buffering: bool,
    /// Seconds of media cached ahead of the playhead.
    pub cache_ahead: Option<f64>,
    /// `time_pos` is where the player is going, and it has not arrived: a server can still refuse
    /// it. Nobody may keep that as the place.
    pub seeking: bool,
    /// The engine has shown the first frame of this source, or begun its sound. Until then the
    /// surface of a shell can still hold the picture of the source before.
    pub presented: bool,
    /// That picture is of this same source: it was opened again right behind itself, as Repeat does,
    /// and Private Session was not switched since. A shell that shows it may go on until `presented`.
    pub picture_kept: bool,
}

impl Default for SessionSnapshot {
    fn default() -> Self {
        Self {
            status: Status::Idle,
            source: None,
            time_pos: None,
            duration: None,
            volume: None,
            mute: false,
            speed: None,
            subtitle_delay: 0.0,
            tracks: Vec::new(),
            chapters: Vec::new(),
            end_reason: None,
            title: None,
            video: None,
            buffering: false,
            cache_ahead: None,
            seeking: false,
            presented: false,
            picture_kept: false,
        }
    }
}

impl SessionSnapshot {
    /// Apply one change from a `snapshot_changed` event. Applying every drained
    /// change in order to the snapshot a query returned yields the session's
    /// state as of the last drain.
    pub fn apply(&mut self, change: &SnapshotChange) {
        match change {
            SnapshotChange::Status { value } => self.status = *value,
            SnapshotChange::Source { value } => self.source.clone_from(value),
            SnapshotChange::TimePos { value } => self.time_pos = *value,
            SnapshotChange::Duration { value } => self.duration = *value,
            SnapshotChange::Volume { value } => self.volume = *value,
            SnapshotChange::Mute { value } => self.mute = *value,
            SnapshotChange::Speed { value } => self.speed = *value,
            SnapshotChange::SubtitleDelay { value } => self.subtitle_delay = *value,
            SnapshotChange::Tracks { value } => self.tracks.clone_from(value),
            SnapshotChange::Chapters { value } => self.chapters.clone_from(value),
            SnapshotChange::EndReason { value } => self.end_reason = *value,
            SnapshotChange::Title { value } => self.title.clone_from(value),
            SnapshotChange::Video { value } => self.video.clone_from(value),
            SnapshotChange::Buffering { value } => self.buffering = *value,
            SnapshotChange::CacheAhead { value } => self.cache_ahead = *value,
            SnapshotChange::Seeking { value } => self.seeking = *value,
            SnapshotChange::Presented { value } => self.presented = *value,
            SnapshotChange::PictureKept { value } => self.picture_kept = *value,
        }
    }
}

/// One changed snapshot field and its new value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum SnapshotChange {
    Status { value: Status },
    Source { value: Option<MediaSource> },
    TimePos { value: Option<f64> },
    Duration { value: Option<f64> },
    Volume { value: Option<f64> },
    Mute { value: bool },
    Speed { value: Option<f64> },
    SubtitleDelay { value: f64 },
    Tracks { value: Vec<Track> },
    Chapters { value: Vec<Chapter> },
    EndReason { value: Option<EndReason> },
    Title { value: Option<String> },
    Video { value: Option<VideoGeometry> },
    Buffering { value: bool },
    CacheAhead { value: Option<f64> },
    Seeking { value: bool },
    Presented { value: bool },
    PictureKept { value: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Idle,
    Opening,
    Playing,
    Paused,
    Ended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndReason {
    Eof,
    Stopped,
    Quit,
    Error,
    Redirect,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Track {
    pub id: i64,
    pub kind: TrackKind,
    pub selected: bool,
    pub external: bool,
    pub default: bool,
    /// Only what is foreign in the film: by its flag, or by its title.
    pub forced: bool,
    /// By its flag, or by its title.
    pub hearing_impaired: bool,
    pub title: Option<String>,
    pub lang: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Chapter {
    pub index: i64,
    /// Start of the chapter (seconds).
    pub time: f64,
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioMetadata {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoGeometry {
    pub width: i32,
    pub height: i32,
    /// `width / height`.
    pub display_aspect: f64,
}

impl MediaSource {
    pub(crate) fn from_item(item: &PlaylistItem) -> Self {
        match item {
            PlaylistItem::Local(path) => Self::local(path),
            PlaylistItem::Url(url) => Self::url(url.clone()),
        }
    }

    pub(crate) fn to_item(&self) -> PlaylistItem {
        match self.local_path() {
            Some(path) => PlaylistItem::Local(path),
            None => PlaylistItem::Url(self.location.clone()),
        }
    }
}

/// Where the session sends a command.
pub(crate) enum Route<'a> {
    /// The core command `PlayerMachine` validates before the engine sees it.
    Player(core::PlayerCommand),
    /// A history action, which the session carries out itself.
    History(&'a HistoryAction),
    /// `invoke_command`, which names a registry command instead of carrying
    /// one; the session resolves it before routing.
    Registry,
    /// A playlist command: the session's playlist decides it and plays an item
    /// with an `open`, so the command itself is never forwarded.
    Playlist(&'a PlaylistAction),
    Lyrics(&'a LyricsAction),
    Karaoke(&'a KaraokeAction),
    Chapters(&'a ChaptersAction),
    Caption {
        language: &'a str,
        automatic: bool,
    },
    SeekDetails(&'a SeekDetailsAction),
    Screenshot(&'a ScreenshotAction),
    ClipExport(&'a ClipExportAction),
    Subtitles(&'a SubtitleAction),
    SaveVideo(&'a SaveVideoAction),
    YoutubeAccess(&'a YoutubeAccessAction),
    Settings,
    UrlResolver,
    Integration,
    ReplayCache,
}

impl Command {
    /// Where this command goes: a player command becomes the core command the
    /// state machine validates.
    pub(crate) fn route(&self) -> Route<'_> {
        Route::Player(match self {
            Self::Open {
                source,
                resume_from,
                audio_track,
                subtitle_track,
            } => core::PlayerCommand::Open(core::OpenRequest {
                source: source.to_item(),
                resume_from: resume_from.map(media_position),
                initial_audio: *audio_track,
                initial_subtitle: *subtitle_track,
            }),
            Self::Close {} => core::PlayerCommand::Close,
            Self::SetPaused { paused } => core::PlayerCommand::SetPaused(*paused),
            Self::TogglePause {} => core::PlayerCommand::TogglePause,
            Self::Seek { seconds, mode, .. } => core::PlayerCommand::Seek(core::SeekRequest {
                mode: match mode {
                    SeekMode::Absolute => core::SeekMode::Absolute,
                    SeekMode::Relative => core::SeekMode::Relative,
                },
                seconds: seek_seconds(*seconds, *mode),
            }),
            Self::SetVolume { volume } => core::PlayerCommand::SetVolume(*volume),
            // The session turns a nudge into a `set_volume` before validation
            // (`transport::VolumeTarget`); validated on its own, it is a level.
            Self::NudgeVolume { delta } => core::PlayerCommand::SetVolume(*delta),
            // Resolved by the session as well; on its own it is the mute level.
            Self::ToggleMute {} => core::PlayerCommand::SetVolume(okp_core::volume::MIN_VOLUME),
            Self::SetMute { muted } => core::PlayerCommand::SetMute(*muted),
            Self::SetSpeed { speed } => core::PlayerCommand::SetSpeed(*speed),
            Self::SelectTrack { kind, id } => core::PlayerCommand::SelectTrack {
                kind: match kind {
                    TrackKind::Audio => core::TrackKind::Audio,
                    TrackKind::Subtitle => core::TrackKind::Subtitle,
                },
                id: *id,
            },
            Self::SetSubtitleDelay { seconds } => core::PlayerCommand::SetSubtitleDelay(*seconds),
            // `sub-add … select` selects the track it adds, so the core validates
            // an added subtitle file as a subtitle selection: it needs loaded media.
            Self::AddSubtitle { .. } => core::PlayerCommand::SelectTrack {
                kind: core::TrackKind::Subtitle,
                id: None,
            },
            // The size is subtitle presentation like the delay, and the core gates
            // it the same way: loaded media and a finite value. A nudge is turned
            // into a size by the session first (`tracks::TrackState`).
            Self::SetSubtitleScale { scale } => core::PlayerCommand::SetSubtitleDelay(*scale),
            Self::NudgeSubtitleScale { delta } => core::PlayerCommand::SetSubtitleDelay(*delta),
            Self::History { action } => return Route::History(action),
            Self::InvokeCommand { .. } => return Route::Registry,
            Self::Playlist { action } => return Route::Playlist(action),
            Self::Lyrics { action } => return Route::Lyrics(action),
            Self::Karaoke { action } => return Route::Karaoke(action),
            Self::Chapters { action } => return Route::Chapters(action),
            Self::SelectCaption {
                language,
                automatic,
            } => {
                return Route::Caption {
                    language,
                    automatic: *automatic,
                };
            }
            Self::SeekDetails { action } => return Route::SeekDetails(action),
            Self::Screenshot { action } => return Route::Screenshot(action),
            Self::ClipExport { action } => return Route::ClipExport(action),
            Self::VideoSettings { .. } | Self::SetMpvConfig { .. } | Self::EditShortcuts { .. } => {
                return Route::Settings;
            }
            Self::Subtitles { action } => return Route::Subtitles(action),
            Self::SaveVideo { action } => return Route::SaveVideo(action),
            Self::YoutubeAccess { action } => return Route::YoutubeAccess(action),
            Self::SetAppearanceTheme { .. }
            | Self::SetPlaybackSettings { .. }
            | Self::AudioSettings { .. }
            | Self::SetUriSchemeHandling { .. } => {
                return Route::Settings;
            }
            Self::ConfigureUrlResolver { .. }
            | Self::PrefetchUrl { .. }
            | Self::CancelUrlOpen { .. } => {
                return Route::UrlResolver;
            }
            Self::HandleLink { .. }
            | Self::HandleLaunchArgs { .. }
            | Self::RestoreQueue {}
            | Self::PlayOn { .. }
            | Self::DiscardQueueResume {}
            | Self::CloseForQuit { .. } => return Route::Integration,
            Self::ReplayCache { .. } => return Route::ReplayCache,
        })
    }
}

/// A position in the media. libmpv counts a negative position from the end, so
/// one before the start is the start. Non-finite values pass through for the core
/// state machine to reject.
pub(crate) fn media_position(seconds: f64) -> f64 {
    if seconds.is_finite() && seconds <= 0.0 {
        0.0
    } else {
        seconds
    }
}

/// The seek amount libmpv is given: an absolute target is a media position.
pub(crate) fn seek_seconds(seconds: f64, mode: SeekMode) -> f64 {
    match mode {
        SeekMode::Absolute => media_position(seconds),
        SeekMode::Relative => seconds,
    }
}

impl From<core::PlaybackStatus> for Status {
    fn from(status: core::PlaybackStatus) -> Self {
        match status {
            core::PlaybackStatus::Idle => Self::Idle,
            core::PlaybackStatus::Opening => Self::Opening,
            core::PlaybackStatus::Playing => Self::Playing,
            core::PlaybackStatus::Paused => Self::Paused,
            core::PlaybackStatus::Ended => Self::Ended,
        }
    }
}

impl From<core::EndReason> for EndReason {
    fn from(reason: core::EndReason) -> Self {
        match reason {
            core::EndReason::Eof => Self::Eof,
            core::EndReason::Stopped => Self::Stopped,
            core::EndReason::Quit => Self::Quit,
            core::EndReason::Error => Self::Error,
            core::EndReason::Redirect => Self::Redirect,
        }
    }
}

impl From<core::PlayerErrorKind> for ErrorKind {
    fn from(kind: core::PlayerErrorKind) -> Self {
        match kind {
            core::PlayerErrorKind::LoadFailed => Self::LoadFailed,
            core::PlayerErrorKind::CommandFailed => Self::CommandFailed,
            core::PlayerErrorKind::Engine => Self::Engine,
        }
    }
}

impl From<&core::TrackInfo> for Track {
    fn from(track: &core::TrackInfo) -> Self {
        Self {
            id: track.id,
            kind: match track.kind {
                core::TrackKind::Audio => TrackKind::Audio,
                core::TrackKind::Subtitle => TrackKind::Subtitle,
            },
            selected: track.selected,
            external: track.external,
            default: track.default,
            forced: track.forced,
            hearing_impaired: track.hearing_impaired,
            title: track.title.clone(),
            lang: track.lang.clone(),
        }
    }
}

impl From<&core::ChapterInfo> for Chapter {
    fn from(chapter: &core::ChapterInfo) -> Self {
        Self {
            index: chapter.index,
            time: chapter.time,
            title: chapter.title.clone(),
        }
    }
}

impl From<core::RejectReason> for RejectReason {
    fn from(reason: core::RejectReason) -> Self {
        match reason {
            core::RejectReason::NoActiveMedia => Self::NoActiveMedia,
            core::RejectReason::NotFinite => Self::NotFinite,
        }
    }
}

impl RejectReason {
    /// A short human-readable explanation.
    #[must_use]
    pub fn describe(self) -> &'static str {
        match self {
            Self::NoActiveMedia => "the command needs loaded media",
            Self::NotFinite => "a number in the command is not finite",
            Self::Malformed => "the document is not a known command or query",
            Self::UnsupportedSchemaVersion => "unsupported schema_version",
            Self::InvalidArgument => "a null pointer or non-UTF-8 text was passed",
            Self::UnknownCommand => "not a registry command",
            Self::Unavailable => "the command is not available in this shell",
        }
    }
}

/// Only the version, read before the full document so that a newer shell gets
/// `unsupported_schema_version` rather than a confusing shape error.
#[derive(Deserialize)]
struct VersionProbe {
    schema_version: Option<u32>,
}

/// Parse an envelope after checking its `schema_version`.
pub(crate) fn parse_envelope<T: serde::de::DeserializeOwned>(
    text: &str,
) -> Result<T, (RejectReason, String)> {
    let probe: VersionProbe = serde_json::from_str(text)
        .map_err(|error| (RejectReason::Malformed, format!("invalid JSON: {error}")))?;
    match probe.schema_version {
        None => {
            return Err((
                RejectReason::Malformed,
                "the envelope has no schema_version".to_owned(),
            ));
        }
        Some(SCHEMA_VERSION) => {}
        Some(other) => {
            return Err((
                RejectReason::UnsupportedSchemaVersion,
                format!(
                    "schema_version {other} is not supported; this session speaks {SCHEMA_VERSION}"
                ),
            ));
        }
    }
    serde_json::from_str(text).map_err(|error| (RejectReason::Malformed, error.to_string()))
}

/// A dispatch reply refusing a command for `reason`, for a caller that cannot
/// reach a session (a C caller passing a null handle, for instance).
#[must_use]
pub fn dispatch_rejection_json(reason: RejectReason) -> String {
    to_json(&DispatchReply {
        schema_version: SCHEMA_VERSION,
        result: DispatchResult::Rejected {
            reason,
            message: reason.describe().to_owned(),
        },
    })
}

/// A query reply refusing a query for `reason`; see [`dispatch_rejection_json`].
#[must_use]
pub fn query_rejection_json(reason: RejectReason) -> String {
    to_json(&QueryReply {
        schema_version: SCHEMA_VERSION,
        result: QueryResult::Rejected {
            reason,
            message: reason.describe().to_owned(),
        },
    })
}

/// An event batch with no events.
#[must_use]
pub fn empty_event_batch_json() -> String {
    to_json(&EventBatch {
        schema_version: SCHEMA_VERSION,
        events: Vec::new(),
    })
}

/// Serialise an outbound document. Every outbound type is plain data, so this
/// cannot fail; a failure would be a bug in these definitions.
pub(crate) fn to_json<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value).expect("session documents always serialise")
}
