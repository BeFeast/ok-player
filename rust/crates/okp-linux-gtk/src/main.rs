use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::io::Read;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use gtk::cairo;
use gtk::gdk;
use gtk::glib;
use gtk::pango;
use gtk::prelude::*;
use okp_core::apt_policy::package_source_from_policy;
use okp_core::apt_sources;
use okp_core::candidate_channel::{
    self, CandidateAppImage, CandidateAppImageCheck, CandidateFeed, CandidateInstallLane,
    CandidateUpdate, CandidateUpdateRoute,
};
use okp_core::canvas_layers::{self, CanvasCue, CanvasInputs, CanvasLayers, CanvasOwner};
use okp_core::companion_window::{self as companion_window_core, CompanionWindowKind};
use okp_core::gapless::{GaplessPlaybackCapability, PlaylistTransitionPath};
use okp_core::hwdec_policy::{self, HwdecGuard, HwdecPlan, PlaybackSample};
use okp_core::key_layout::{KeyPress, ShortcutMatch, US_A_KEYCODE, us_key_for_layout};
use okp_core::key_press::{HeldKey, KeyPressLatch};
use okp_core::last_choice::{Choice, LastChoice};
use okp_core::linux_renderer::LinuxRendererMode;
use okp_core::package_version;
use okp_core::player_commands::{
    self, PlayerCommandContext, PlayerCommandGroup, PlayerCommandId, PlayerCommandMenuEntry,
    PlayerCommandMenuPage, PlayerCommandSurface, ResolvedPlayerCommand,
};
use okp_core::playlist::{Playlist, PlaylistItem, QueueInsertMode, RepeatMode};
use okp_core::settings::{AppearanceTheme, HistoryRetention, UpdateChannel};
use okp_core::settings_navigation::{SETTINGS_RAIL_ORDER, SettingsPage, search_settings};
use okp_core::shortcuts::{
    self, ShortcutAction, ShortcutBinding, ShortcutChord, ShortcutModifiers, ShortcutSlot,
};
use okp_core::update_lifecycle::{
    CarriedOffer, InstallEvidence, InstallKind, PackageOwnership, PackageSourceEvidence,
    ReportedVersion, RepositorySetup, UpdateAction, UpdateCapability, UpdateLifecycle,
    UpdatePresentation, UpdateState, UpdateTransitionError, detect_install_kind,
};
use okp_core::update_selection::{self, DebFeed, DebUpdate};
use okp_core::url_resolver::OpenUrlPlan;
use okp_core::video_geometry::{VideoGeometry, VideoGeometryAction};
use okp_core::{
    AppIdentity, aspect_resize, chapter_math, fullscreen_toggle, launch_args, lrc, m3u,
    media_formats, network_media, ok_player_uri, online_subtitles, progress_report,
    resize_authority, scribe_subtitles, seek_readout, subtitle_delay, subtitle_import,
    subtitle_search, time_code, timeline_buffer, video_click, volume, window_fit, youtube_open,
};
use okp_mpv::{
    AbLoopState, Chapter, EndFileReason, InfoRow, InfoSection, InfoTrack, MediaInfo, Mpv, MpvEvent,
    NativeWaylandDisplay, PlaybackState, Track, TrackKind, VideoDimensions,
    current_render_target_size, resolve_render_target_size,
};
#[cfg(test)]
use okp_session::advanced_settings::linux_startup_options as parse_raw_mpv_config;
use okp_session::chapters::{
    BookmarkRow, ChapterDetector, ChapterRow, ChaptersInput, ChaptersView, DetectOutcome,
    DetectionRow, IntervalMarkerRow,
};
use okp_session::lyrics::{
    LyricsAction, LyricsLineView, LyricsLookupState, LyricsLookupView, LyricsSourceKind,
    LyricsState, LyricsView, SessionLyrics, project_local as project_local_lyrics,
};
use okp_session::media_info::{MediaInfoInput, MediaInfoSheet, SheetSection, TrackGroup, TrackRow};
use okp_session::open_paths::{Folders, LocalOpenPlan, OpenFormats, plan_local};
use okp_session::playlist::{
    Background, OpenOutcome, Opening, PlannedOpen, QueueOutcome, SessionPlaylist,
};
use okp_session::protocol::{AudioMetadata, Chapter as SessionChapter, MediaSource, SourceKind};
use okp_session::screenshots::{ScreenshotEvent, SessionScreenshots};
use okp_session::seek_details::{SeekPreviewView, SessionPreviewWorker};
use okp_session::url_resolve::SessionUrlResolver;
use okp_session::video::{
    self, DecoderPolicy, PictureAdjustment, VideoEngineEdit, VideoSettingsEdit, VideoSignal,
};
use velopack::{
    UpdateCheck, UpdateInfo, UpdateManager, UpdateOptions, VelopackApp, VelopackAsset,
    VelopackAssetFeed,
    bundle::Manifest,
    sources::{HttpSource, UpdateSource},
};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

mod about;
mod appimage_install;
mod av1_choice;
mod branding;
mod chrome_icons;
mod clip_export;
mod compact_mode;
mod companion_window;
mod controls;
mod css;
mod desktop_theme;
mod dialogs;
mod disk_facts;
mod feedback;
mod file_choices;
mod file_reveal;
mod geometry_diagnostics;
mod held_buttons;
mod history;
mod history_actions;
mod history_view;
mod home_rail;
mod home_view;
mod integration;
mod jellyfin_view;
mod jellyfin_viewing;
mod jump_ahead;
mod karaoke;
mod keyboard;
mod link_dispatch;
mod load_steps;
mod local_art;
mod lyrics;
mod media_info;
mod mimeapps;
mod mpris;
mod mpv_bridge;
mod mpv_conf_edit;
mod music_lane;
mod music_scene;
mod music_view;
mod native_video;
mod nfo_title;
mod now_playing;
mod osc_bar;
mod palette;
mod panels;
mod picture_cover;
mod playback;
mod playlist_ops;
mod presentation;
mod queue_resume;
mod remote_control;
mod replay_cache;
mod save_video;
mod scribe_send;
mod settings;
mod settings_pages;
mod settings_switch;
mod settings_window;
mod shell_css;
mod signed_appimage;
mod skip_intro;
mod thumbnails;
mod toast_text;
mod top_bar;
mod track_popovers;
mod up_next_view;
mod updates;
mod vaapi_probe;
mod video_redraw;
mod video_still;
mod window;
mod window_frame;
mod wrap_row;
mod xray;
mod youtube_captions;
mod youtube_signin;
mod youtube_view;
pub(crate) use about::*;
pub(crate) use branding::*;
pub(crate) use chrome_icons::*;
pub(crate) use clip_export::*;
pub(crate) use compact_mode::*;
pub(crate) use companion_window::*;
pub(crate) use controls::*;
pub(crate) use css::*;
pub(crate) use dialogs::*;
pub(crate) use file_reveal::*;
pub(crate) use geometry_diagnostics::*;
pub(crate) use history_actions::*;
pub(crate) use history_view::*;
pub(crate) use integration::*;
pub(crate) use keyboard::*;
pub(crate) use link_dispatch::*;
pub(crate) use lyrics::*;
pub(crate) use media_info::*;
pub(crate) use mpris::*;
pub(crate) use mpv_bridge::*;
pub(crate) use mpv_conf_edit::*;
pub(crate) use native_video::*;
pub(crate) use nfo_title::*;
pub(crate) use panels::*;
pub(crate) use playback::*;
pub(crate) use playlist_ops::*;
pub(crate) use presentation::*;
pub(crate) use replay_cache::*;
pub(crate) use save_video::*;
pub(crate) use scribe_send::*;
pub(crate) use settings_pages::*;
pub(crate) use settings_switch::*;
pub(crate) use settings_window::*;
pub(crate) use toast_text::*;
pub(crate) use track_popovers::*;
pub(crate) use up_next_view::*;
pub(crate) use updates::*;
pub(crate) use window::*;

const SPEED_PRESETS: [f64; 6] = [0.5, 0.75, 1.0, 1.25, 1.5, 2.0];
const APP_BUILD_VERSION: &str = env!("OKP_BUILD_VERSION");
/// The application's D-Bus/GTK identity. One constant, because a restart has
/// to ask the bus about the same name the application registers.
const APP_APPLICATION_ID: &str = "com.befeast.okplayer";
const APP_BUILD_SHA: &str = env!("OKP_BUILD_SHA");
const APP_PACKAGE_KIND: &str = env!("OKP_PACKAGE_KIND");
const LINUX_DESKTOP_ID: &str = "com.befeast.okplayer.desktop";
const LINUX_ICON_NAME: &str = "com.befeast.okplayer";
const MPRIS_BUS_NAME: &str = "org.mpris.MediaPlayer2.okplayer";
const MPRIS_OBJECT_PATH: &str = "/org/mpris/MediaPlayer2";
const MPRIS_TRACK_PATH: &str = "/org/mpris/MediaPlayer2/Track/0";
const MPRIS_TRACKLIST_NO_TRACK_PATH: &str = "/org/mpris/MediaPlayer2/TrackList/NoTrack";
const MPRIS_TRACKLIST_CONTEXT_LIMIT: usize = 21;
const MPRIS_SEEKED_DELTA_US: i64 = 750_000;
const MPRIS_ART_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp"];
const MPRIS_FOLDER_ART_STEMS: &[&str] =
    &["cover", "folder", "front", "poster", "album", "albumart"];
const MPRIS_EMBEDDED_ART_TIMEOUT: Duration = Duration::from_secs(8);
// Both Linux update lanes discover through a static feed on GitHub Pages
// (issue #162, symmetric to the Windows feed in #131) so a churn of releases on
// the other track can never bury the newest Linux release out of a discovery
// window. The Velopack AppImage lane reads releases.linux.json under this base
// (HttpSource appends the channel file name); the .deb lane reads deb.linux.json
// directly. Overridable for local testing via OKP_LINUX_UPDATE_FEED_URL and
// OKP_LINUX_DEB_FEED_URL.
const LINUX_UPDATE_FEED_BASE_URL: &str = "https://befeast.github.io/ok-player/updates/linux";
const LINUX_DEB_FEED_URL: &str = "https://befeast.github.io/ok-player/updates/linux/deb.linux.json";
// The rolling Linux candidate channel (issue #339). Only an explicitly enrolled
// QA install (Settings.updates.channel == Candidate, or OKP_LINUX_UPDATE_CHANNEL=
// candidate) fetches this; a default install never touches it, so the public
// feed above and its user behavior are untouched. Unlike deb.linux.json it is
// served from a single mutable "rolling" surface — one candidate at a time, no
// new GitHub Release per build. Overridable for local testing via
// OKP_LINUX_CANDIDATE_FEED_URL.
const LINUX_CANDIDATE_FEED_URL: &str =
    "https://github.com/BeFeast/ok-player/releases/download/linux-candidate/candidate.linux.json";
// The signed APT repository published beside the feeds (issues #687, #689). A
// `.deb` install is updated by apt out of this repository, so the Updates page
// points at it instead of at a file the app downloaded.
const APT_REPOSITORY_URL: &str = "https://befeast.github.io/ok-player/apt";
const SETTINGS_REFERENCE_WIDTH: i32 = 760;
const SETTINGS_TITLEBAR_HEIGHT: i32 = 42;
const SETTINGS_RAIL_WIDTH: i32 = 192;
#[cfg(test)]
const SETTINGS_CONTENT_WIDTH: i32 = SETTINGS_REFERENCE_WIDTH - SETTINGS_RAIL_WIDTH;
// The one bottom band both Settings columns end with (issue #711). The rail's About entry
// and a page footer are built from these four numbers, so their rules land on a single
// baseline and a page added later inherits the grid instead of re-deriving a margin.
// Vertical order, bottom of the rule downwards: rule, gap, row slot, inset.
const SETTINGS_NAV_ROW_HEIGHT: i32 = 36;
const SETTINGS_FOOTER_RULE_GAP: i32 = 10;
const SETTINGS_FOOTER_ROW_SLOT: i32 = 36;
const SETTINGS_FOOTER_BOTTOM_INSET: i32 = 12;
// Clearance kept above the rule when the column's content reaches it.
const SETTINGS_FOOTER_CONTENT_GAP: i32 = 8;
// The rail's rule stops short of the frame to match the rounded ends of the nav rows.
const SETTINGS_RAIL_RULE_INSET: i32 = 9;
// Change detector for the Settings geometry record; only a changed sample prints.
const SETTINGS_GEOMETRY_SAMPLE_INTERVAL: Duration = Duration::from_millis(100);
const CAPTIONLESS_DRAG_HEIGHT: i32 = SETTINGS_TITLEBAR_HEIGHT;
const LINUX_KEY_MEDIA_MIME_TYPES: &[&str] = &[
    "video/mp4",
    "video/x-matroska",
    "video/quicktime",
    "video/webm",
    "video/x-msvideo",
    "audio/mpeg",
    "audio/flac",
    "audio/mp4",
    "audio/x-wav",
    "audio/ogg",
];
// The ok-player:// link scheme (PRD §13.4, #845). The MIME type is what a desktop entry
// advertises to claim the scheme; the display form is what diagnostics show.
const LINUX_URI_SCHEME_MIME: &str = "x-scheme-handler/ok-player";
const LINUX_RESERVED_URI_SCHEME: &str = "ok-player://";
const AUDIO_DEVICE_AUTO: &str = "auto";
const AUDIO_DEVICE_RESTORE_MAX_ATTEMPTS: u8 = 50;
const OSC_CLEARANCE_DIP: f64 = 88.0;
const OSC_SUBTITLE_LIFT_PERCENT: f64 = 16.0;
const LINUX_GAPLESS_CAPABILITY: GaplessPlaybackCapability =
    GaplessPlaybackCapability::for_transition_path(
        PlaylistTransitionPath::ShellManagedAfterEndFile,
    );

static MPRIS_APP_ICON_ART_URL: OnceLock<Option<String>> = OnceLock::new();

/// The session screenshot coordinator, polled on the shell's own tick (no wake-up needed).
struct ShellScreenshots(SessionScreenshots);

impl Default for ShellScreenshots {
    fn default() -> Self {
        Self(SessionScreenshots::new(Arc::new(|| {}), None))
    }
}

impl Deref for ShellScreenshots {
    type Target = SessionScreenshots;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for ShellScreenshots {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

/// The session URL resolver for Open URL presentation and off-thread page resolution.
struct ShellUrlResolver(SessionUrlResolver);

impl Default for ShellUrlResolver {
    fn default() -> Self {
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.set_settings_recovery(true);
        Self(resolver)
    }
}

impl ShellUrlResolver {
    /// Keep the player's own `yt-dlp` and Deno under `$XDG_DATA_HOME/ok-player`
    /// (#1230): the AppImage bundles neither, and without them a host with no
    /// system `yt-dlp` cannot open YouTube. `OKP_MANAGED_TOOLS=off` keeps
    /// discovery on `PATH` only; `OKP_MANAGED_TOOLS_SOURCE` installs from a
    /// local release folder.
    fn enable_managed_tools(&mut self) {
        self.enable_managed_tools_with(
            &okp_core::managed_tools::ManagedToolsSetting::from_env(),
            integration::user_data_home(),
        );
    }

    fn enable_managed_tools_with(
        &mut self,
        setting: &okp_core::managed_tools::ManagedToolsSetting,
        data_home: Option<PathBuf>,
    ) {
        let (Some(source), Some(data_home)) = (setting.release_source(), data_home) else {
            return;
        };
        self.0.set_data_dir(Some(data_home.join("ok-player")));
        self.0.set_cache_dir(Some(thumbnails::cache_base()));
        self.0.set_release_source(source);
        self.0.configure_access(false, true);
    }
}

impl Deref for ShellUrlResolver {
    type Target = SessionUrlResolver;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for ShellUrlResolver {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

#[derive(Default)]
struct PlayerState {
    /// Those that show the delay of the subtitle that is on.
    delay_labels: Vec<glib::WeakRef<gtk::Label>>,
    youtube: std::rc::Weak<youtube_view::YoutubeView>,
    library: std::rc::Weak<jellyfin_view::LibrarySurface>,
    mpv: Option<Mpv>,
    renderer_mode: LinuxRendererMode,
    /// Watches the running engine for the hardware-decode stall of issue #675.
    /// `None` until an engine has been configured; rebuilt with every engine so
    /// it always carries that engine's `hwdec` provenance.
    hwdec_guard: Option<HwdecGuard>,
    current_file: Option<PathBuf>,
    current_url: Option<String>,
    /// Physical local target used for a cached URL replay. Logical identity stays in
    /// `current_url`; this path exists only for engine-event matching and pin lifetime.
    replay_engine_path: Option<PathBuf>,
    replay_cache_pin: Option<okp_core::replay_cache::ReplayCachePin>,
    replay_cache: replay_cache::ReplayCacheRuntime,
    current_nfo_title: okp_core::nfo_metadata::NfoTitleState,
    nfo_title_jobs: NfoTitleJobs,
    /// What the toast says if the chooser or drop open being read (#1031) finds nothing
    /// playable.
    open_nothing_message: &'static str,
    /// What a read said at the end of a film: the next [`playlist_ops::poll_playlist`] shows it.
    kept_notice: Option<&'static str>,
    /// A double click took its Play back: see [`playback::take_play_back`].
    play_taken_back: Option<playback::PlayTakenBack>,
    /// The viewer pressed Play on this `source_generation` before it finished loading.
    played_while_loading: Option<u64>,
    source_generation: u64,
    /// libmpv `playlist_entry_id` of the current open source, used to reject
    /// stale asynchronous lifecycle events (`EndFile`, `DecoderWarning`, ...)
    /// even when libmpv has already cleared `path` (#769).
    current_engine_entry: Option<i64>,
    initial_window_fit: window_fit::InitialFitState,
    /// The idle geometry the running playback session took the window from, so
    /// leaving playback can give it back instead of leaving the idle surface in
    /// a shape chosen for media that is no longer on screen (#716).
    pre_playback_geometry: window_fit::PrePlaybackGeometry,
    current_video_dimensions: Option<VideoDimensions>,
    seek_generation: u64,
    /// Up Next: the session playlist, which also lists a local file's folder (#870) and reads
    /// a chooser or drop open's folders (#1031) off the UI thread (#895).
    playlist: SessionPlaylist,
    /// The window's wakeup also follows clicks after the active lane replaces the playlist.
    playlist_disk_waker: Option<okp_session::playlist::Notify>,
    /// A film of a server that repeats in its open stream.
    round: okp_session::repeat_round::RepeatRound,
    /// The page of this source generation has ended while it repeats, and begins again or not.
    page_end: Option<(u64, okp_session::repeat_round::PageEnd)>,
    /// Hands Up Next over from one start to the next (#993).
    queue_resume: okp_session::queue_handoff::ShellQueueResume,
    play_on: Option<queue_resume::PlayOnLaunch>,
    play_on_page: Option<u64>,
    /// The queue that waited when a private session began, as it was.
    put_away: Option<queue_resume::PutAway>,
    /// Page URLs an `ok-player:` link queued: each arms the replay cache when Up Next reaches
    /// it, as it would have had the link opened it. Direct media URLs never enter (#849).
    replay_on_reach: HashSet<String>,
    /// Executes `ok-player:` links: the launch queue they share with every other launch and
    /// the window they present. `None` until the window is built.
    link_dispatch: Option<LinkDispatch>,
    /// Deadline source for the currently in-flight asynchronous launch.
    launch_deadline: Option<glib::SourceId>,
    /// What the viewer chose last: see `playlist_ops::choose`. A link or a launch has the number
    /// of the moment it arrived. Automatic advances do not count.
    last_choice: LastChoice,
    /// How often the private session was switched. A link that arrived before the last time is
    /// dropped, also one that only adds to Up Next.
    private_switches: u64,
    /// Counts the opens that replace what plays, wherever they came from. The engine poll
    /// brings the player forward over the browse pages when it changes.
    player_open_serial: u64,
    /// The number of what was chosen earlier and opens only now, while it does: that is no choice of
    /// this moment.
    carries_out: Option<Choice>,
    /// The waiting title that the viewer asked for last: see `queue_resume::title_on_its_way`.
    title_asked: Option<queue_resume::Chosen>,
    /// Set while something is loaded that a private session chose before it ended: see
    /// `open_from_private`.
    opening_from_private: bool,
    /// How the media that is parked came to be open: its return is no open of its own.
    parked_opened_as: Option<okp_session::history::OpenedAs>,
    /// The row that was open in the parked queue is gone from it. The one in its place has not
    /// been in front yet.
    parked_row_is_new: bool,
    /// Whether the viewer had removed that one from History by then.
    parked_row_was_out: bool,
    /// What the viewer chose for the open file, and what of it goes on along the queue.
    choices: file_choices::ViewerChoices,
    /// Whether the open YouTube video can play in AV1, and does.
    av1: av1_choice::Av1Choice,
    /// Whether YouTube videos play in AV1 by themselves. None: ask the graphics card.
    av1_by_itself: Option<bool>,
    /// The videos whose AV1 did not open, until the player closes.
    av1_refused: HashSet<String>,
    /// The same for the queue that is parked.
    parked_choices: file_choices::ViewerChoices,
    /// The subtitle files beside the open film on its server.
    server_subtitles: okp_core::jellyfin::SubtitleLoader,
    /// The same for the film that is parked.
    parked_subtitles: Option<file_choices::ParkedSubtitles>,
    server_film: file_choices::ServerFilm,
    /// Which way the engine lays the subtitle lines out.
    text_direction: Option<okp_session::text_direction::TextDirection>,
    /// The file whose pictures may stay on the disk: see `keep_pictures_with_history`.
    kept_pictures: Option<PathBuf>,
    pending_subtitles: Vec<playlist_ops::DeferredSubtitle>,
    pending_subtitles_overruled: bool,
    subtitle_commands: std::collections::VecDeque<playlist_ops::PendingSubtitleCommand>,
    m3u_opening: playlist_ops::M3uOpening,
    pending_resume: Option<PendingResume>,
    pending_launch_tracks: Option<PendingLaunchTracks>,
    next_launch_directives: Option<LaunchDirectives>,
    pending_preferences: Option<(PlaylistItem, history::PlaybackPreferences)>,
    thumbnail_request_key: Option<String>,
    chapter_thumbnail_request: u64,
    /// Chapter pictures for the current open, with cache paths reported by the disk worker.
    chapter_thumbnails: HashMap<usize, (Option<PathBuf>, gdk::Texture)>,
    /// The pictures of local files for the media panel of the desktop.
    local_art: local_art::LocalArt,
    storyboard: Option<okp_core::youtube_storyboard::Storyboard>,
    storyboard_frames: HashMap<i64, Vec<u8>>,
    storyboard_fetch_started: bool,
    storyboard_window: Option<(f64, f64)>,
    storyboard_cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// Whole-timeline storyboard plan of the current YouTube stream, for the
    /// seek hover preview (#1441). In memory only; reset with the source.
    storyboard_timeline: Option<Arc<okp_core::youtube_storyboard_timeline::StoryboardTimeline>>,
    chapters_snapshot: Vec<Chapter>,
    private_session: bool,
    /// The server for paired phones and its settings row.
    remote: remote_control::RemoteControl,
    progress_reporter: progress_report::ProgressReporter,
    scribe_subtitles: scribe_subtitles::ScribeSubtitleState,
    history: history::HistoryStore,
    /// Files on their way to the Trash whose volume has not answered yet. Each receiver is
    /// disconnected once History has the answer.
    /// The player that closes takes the receivers and leaves the files.
    trashing: HashMap<PathBuf, Option<mpsc::Receiver<()>>>,
    karaoke: karaoke::ShellKaraoke,
    save_video: SaveVideoSession,
    settings: settings::SettingsStore,
    // Saved and clipboard screenshots: okp-session's coordinator owns staging, freshness,
    // encoding and publication; this shell only sends `screenshot-raw` and presents.
    screenshots: ShellScreenshots,
    /// Export Clip: okp-session's clip export coordinator owns the job; this shell presents it.
    clip_export: ClipExportRuntime,
    scribe_send: ScribeSendRuntime,
    url_resolver: ShellUrlResolver,
    resolved_playback: okp_session::url_resolve::ResolvedPlayback,
    /// Resolved stream identity for matching engine events. History keeps the page URL.
    resolved_engine_url: Option<String>,
    resolved_url_title: Option<String>,
    direct_web_title: Option<String>,
    resolved_youtube: Option<okp_core::youtube_access::YoutubeVideo>,
    resolved_web_page: Option<okp_core::web_page::WebPage>,
    url_posters: Option<okp_session::url_poster::SessionUrlPosters>,
    /// What the desktop's media controls show beside the title.
    now_playing: now_playing::NowPlaying,
    /// The source generation whose own picture the engine shows: only then may a frame of
    /// it become a History poster.
    presented_generation: Option<u64>,
    feedback_window: glib::WeakRef<gtk::Window>,
    /// The video frame a feedback screenshot is waiting for.
    feedback_frame: Option<feedback::PendingFrame>,
    linux_update: LinuxUpdateSession,
    signed_appimage: Option<Rc<signed_appimage::AppImageUpdates>>,
    linux_update_views: Vec<LinuxUpdateView>,
    /// About's copy of the update status. Refreshed from the same projection
    /// as the Updates page, because a cached About page that kept its first
    /// snapshot is exactly how the two surfaces come to disagree (#660).
    about_update_labels: Vec<glib::WeakRef<gtk::Label>>,
    pending_audio_device_restore: Option<PendingAudioDeviceRestore>,
    render_target_size: Option<okp_mpv::RenderTargetSize>,
    native_video_plane: Option<Arc<NativeVideoPlane>>,
    native_render_loop: Option<NativeRenderLoop>,
    /// Lies over the video until the open source has a picture of its own.
    picture_cover: Option<picture_cover::PictureCover>,
    /// Demand-driven redraw of the GtkGLArea / software video area (#1277).
    video_redraw: Option<video_redraw::VideoRedrawSignal>,
    presentation_recorder: Option<Arc<PresentationRecorder>>,
    presentation_exercise: Option<okp_core::presentation_evidence::PresentationExercise>,
    video_transform: VideoGeometry,
    ab_loop: AbLoopState,
    /// Last transient navigation projection, so rapid fine seeks / frame steps
    /// accumulate their readouts instead of re-projecting the same stale
    /// snapshot before mpv's pump republishes `time_pos`.
    pending_nav: Option<seek_readout::PendingNav>,
    /// The transport-surface state for the loaded source — the shared model the
    /// loading, buffering, and error surfaces read from. Pure core (see
    /// [`okp_core::network_media`]); the shell only transitions and renders it.
    media_load_state: network_media::MediaLoadState,
    network_wait: okp_core::network_wait::NetworkWait,
    /// What the canvas says while playback waits for the network.
    buffering_line: Option<String>,
    /// Successful URL load for this source generation, retained across error/stop.
    url_history_load_confirmed: bool,
    /// Portable mute/restore memory shared by the OSC button and keyboard path.
    volume_state: volume::VolumeState,
    /// Latest optimistic UI/shortcut projection awaiting the matching mpv observation.
    /// This prevents the poll loop from rebasing rapid nudges on an older snapshot.
    pending_volume: Option<f64>,
    /// Latest optimistic playback speed awaiting the matching mpv observation so rapid
    /// `Shift+>` / `Shift+<` presses step cleanly instead of rebasing on stale reports.
    pending_speed: Option<f64>,
    /// What the last engine startup made of the saved mpv.conf, for the editor
    /// status line. `None` when every line was applied (#770).
    mpv_conf_startup_problem: Option<String>,
    /// The toast for skipped mpv.conf lines, shown once by the poll loop.
    pending_mpv_conf_notice: Option<String>,
    /// The source most recently handed to the engine, kept so the failure surface's
    /// Retry action can replay the same source. Cleared on close.
    retry_load_source: Option<network_media::LoadFailureSource>,
    /// The short, copyable reason for the most recent load failure — surfaced
    /// through the in-canvas card's Copy details action instead of raw logs.
    last_load_diagnostic: Option<okp_core::playback_failure::PlaybackFailureDiagnostic>,
    settings_page_switcher: Option<Rc<dyn Fn(SettingsPage)>>,
    mpv_conf_edit: Option<Rc<MpvConfEdit>>,
    /// When to write settings that a slider or the wheel changes step by step, and whether to
    /// tell the viewer when that fails.
    settings_due: Option<(Instant, bool)>,
    /// The saved shortcuts that the list in Settings was made from.
    shortcuts_shown: String,
    /// They have a line that this player does not know, so that list shows the defaults.
    shortcuts_unknown: bool,
    appearance_refresh: Option<Rc<dyn Fn(okp_core::settings::ResolvedAppearance)>>,
    /// Intended fullscreen state for the double-click contract. The window's own
    /// `is_fullscreen` lags the Wayland compositor, so every toggle path decides
    /// from this eagerly-flipped intent and reconciles it with the `fullscreened`
    /// notify. See [`fullscreen_toggle`].
    fullscreen_toggle: fullscreen_toggle::FullscreenToggle,
    companion_windows: CompanionWindows,
    /// The Video and Music lanes: which one the engine plays and the parked other one.
    lanes: music_lane::Lanes,
    /// Set while a lane change loads its item, so that open is not taken for an outside one.
    lane_opening: bool,
    /// Set while a step within Up Next loads its row, which is no outside open either.
    queue_step: bool,
    /// Where a lane change starts its local file, handed to libmpv with the load itself so the
    /// position never depends on a poll seeing the new file's duration.
    lane_start: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PendingResume {
    source_generation: u64,
    target: launch_args::ResumeTarget,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingLaunchTracks {
    source_generation: u64,
    subtitle: Option<launch_args::TrackSelection>,
    audio: Option<launch_args::TrackSelection>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct LaunchDirectives {
    resume_seconds: Option<f64>,
    subtitle: Option<launch_args::TrackSelection>,
    audio: Option<launch_args::TrackSelection>,
}

impl LaunchDirectives {
    fn has_tracks(self) -> bool {
        self.subtitle.is_some() || self.audio.is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingAudioDeviceRestore {
    name: String,
    attempts: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct MprisEmbeddedArtCacheKey {
    path: PathBuf,
    len: u64,
    modified_ns: u128,
}

impl PendingAudioDeviceRestore {
    fn new(name: String) -> Self {
        Self { name, attempts: 0 }
    }
}

#[derive(Clone, Default)]
struct LaunchArgs {
    /// The command line named something, even if nothing in it could be opened. Such a start
    /// never brings back the queue of the last one.
    explicit: bool,
    play_on: Option<String>,
    items: Vec<PlaylistItem>,
    playlists: Vec<PathBuf>,
    subtitles: Vec<PathBuf>,
    directives: LaunchDirectives,
}

impl LaunchArgs {
    fn has_payload(&self) -> bool {
        !self.items.is_empty() || !self.playlists.is_empty() || !self.subtitles.is_empty()
    }

    fn has_media_payload(&self) -> bool {
        !self.items.is_empty() || !self.playlists.is_empty()
    }
}

#[derive(Clone)]
struct AppRuntime {
    window: gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    launch_delivery: LaunchDeliveryGate,
    closing: Rc<keyboard::WindowClose>,
}

/// One launch waiting in the ordered delivery queue. The cold-start command line, every command
/// line a later process forwards, MPRIS `OpenUri` and links typed into Open URL share the queue,
/// so each reaches the player in arrival order and only once the window is mapped and the engine
/// is ready.
///
/// Another kind of launch request becomes another variant with an arm in `apply_launch_request`.
/// A kind applied before its arm returns reports [`LaunchApply::Applied`], as `Args` does. A kind
/// that finishes later (work off the UI thread, as a link's filesystem check is) reports
/// [`LaunchApply::Pending`]; its completion applies the request only while
/// `LaunchDelivery::is_in_flight` still holds for its ticket, then calls `finish_launch_request`
/// with that ticket, or `LaunchDelivery::requeue` when the player went away meanwhile. A
/// completion that never arrives is given up on after `launch_args::LAUNCH_APPLY_DEADLINE`, and
/// the next request is released.
enum LaunchRequest {
    Args(LaunchArgs),
    /// MPRIS `OpenUri` with a local file or a media URL: opened exactly as before, in turn.
    Open(PlaylistItem),
    /// An `ok-player:` link (#849).
    Link(LinkLaunch),
    /// `Args` or `Open` that arrived in a private session. When its turn comes after it, what it
    /// opens is still private.
    Private(Box<LaunchRequest>),
    /// Any of these but a link, which has a number of its own, and its place among the choices.
    Arrived(Choice, Box<LaunchRequest>),
}

/// How applying a released launch request went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LaunchApply {
    /// Applied before the handler returned: the next request may follow at once.
    Applied,
    /// Still being applied off the UI thread; its completion reports the ticket.
    Pending,
}

type LaunchDeliveryGate = Rc<RefCell<launch_args::LaunchDelivery<LaunchRequest>>>;
type ReleasedLaunchRequest = launch_args::ReleasedLaunch<LaunchRequest>;

#[derive(Clone)]
struct MprisController {
    snapshot: Arc<Mutex<MprisSnapshot>>,
    commands: mpsc::Sender<MprisCommand>,
    signals: mpsc::Sender<MprisSignal>,
}

#[derive(Clone, Debug, PartialEq)]
struct MprisSnapshot {
    has_media: bool,
    paused: bool,
    position_us: i64,
    duration_us: Option<i64>,
    volume: f64,
    rate: f64,
    repeat_mode: RepeatMode,
    shuffle: bool,
    can_go_next: bool,
    can_go_previous: bool,
    /// The shell's source generation: changes only when another source loads,
    /// unlike `track_id`, which follows the item's Up Next index (#1242).
    source_generation: u64,
    track_id: OwnedObjectPath,
    title: String,
    artist: Option<String>,
    album: Option<String>,
    uri: Option<String>,
    art_url: Option<String>,
    tracklist: Vec<MprisTrack>,
    current_track_id: Option<OwnedObjectPath>,
}

#[derive(Clone, Debug, PartialEq)]
struct MprisTrack {
    id: OwnedObjectPath,
    title: String,
    uri: Option<String>,
    duration_us: Option<i64>,
    art_url: Option<String>,
}

impl Default for MprisSnapshot {
    fn default() -> Self {
        Self {
            has_media: false,
            paused: true,
            position_us: 0,
            duration_us: None,
            volume: 1.0,
            rate: 1.0,
            repeat_mode: RepeatMode::Off,
            shuffle: false,
            can_go_next: false,
            can_go_previous: false,
            source_generation: 0,
            track_id: mpris_track_id(),
            title: "OK Player".to_owned(),
            artist: None,
            album: None,
            uri: None,
            art_url: None,
            tracklist: Vec::new(),
            current_track_id: None,
        }
    }
}

impl MprisSnapshot {
    fn playback_status(&self) -> &'static str {
        if !self.has_media {
            "Stopped"
        } else if self.paused {
            "Paused"
        } else {
            "Playing"
        }
    }

    fn tracklist_track_ids(&self) -> Vec<OwnedObjectPath> {
        self.tracklist
            .iter()
            .map(|track| track.id.clone())
            .collect()
    }
}

#[derive(Clone, Debug)]
enum MprisCommand {
    Raise,
    Quit,
    Play,
    Pause,
    PlayPause,
    Stop,
    Previous,
    Next,
    SeekBy(i64),
    SetPosition(i64),
    SetVolume(f64),
    SetRate(f64),
    SetLoopStatus(String),
    SetShuffle(bool),
    GoToTrack(String),
    OpenUri(String),
}

#[derive(Clone, Debug)]
enum MprisSignal {
    PlayerPropertiesInvalidated(Vec<&'static str>),
    TrackListPropertiesInvalidated(Vec<&'static str>),
    TrackListReplaced {
        tracks: Vec<OwnedObjectPath>,
        current_track: OwnedObjectPath,
    },
    Seeked(i64),
}

#[derive(Clone)]
struct MprisRoot {
    commands: mpsc::Sender<MprisCommand>,
}

impl MprisRoot {
    fn send(&self, command: MprisCommand) -> zbus::fdo::Result<()> {
        self.commands
            .send(command)
            .map_err(|_| zbus::fdo::Error::Failed("OK Player command channel is closed".to_owned()))
    }
}

#[zbus::interface(name = "org.mpris.MediaPlayer2")]
impl MprisRoot {
    fn raise(&self) -> zbus::fdo::Result<()> {
        self.send(MprisCommand::Raise)
    }

    fn quit(&self) -> zbus::fdo::Result<()> {
        self.send(MprisCommand::Quit)
    }

    #[zbus(property)]
    fn can_quit(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn fullscreen(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn can_set_fullscreen(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn can_raise(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn has_track_list(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn identity(&self) -> &str {
        "OK Player"
    }

    #[zbus(property)]
    fn desktop_entry(&self) -> &str {
        "com.befeast.okplayer"
    }

    #[zbus(property)]
    fn supported_uri_schemes(&self) -> Vec<String> {
        ["file", "http", "https"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    #[zbus(property)]
    fn supported_mime_types(&self) -> Vec<String> {
        LINUX_KEY_MEDIA_MIME_TYPES
            .iter()
            .map(|mime| (*mime).to_owned())
            .collect()
    }
}

#[derive(Clone)]
struct MprisPlayer {
    snapshot: Arc<Mutex<MprisSnapshot>>,
    commands: mpsc::Sender<MprisCommand>,
}

impl MprisPlayer {
    fn send(&self, command: MprisCommand) -> zbus::fdo::Result<()> {
        self.commands
            .send(command)
            .map_err(|_| zbus::fdo::Error::Failed("OK Player command channel is closed".to_owned()))
    }

    fn snapshot(&self) -> MprisSnapshot {
        self.snapshot
            .lock()
            .map(|snapshot| snapshot.clone())
            .unwrap_or_default()
    }
}

#[derive(Clone)]
struct MprisTrackList {
    snapshot: Arc<Mutex<MprisSnapshot>>,
    commands: mpsc::Sender<MprisCommand>,
}

impl MprisTrackList {
    fn send(&self, command: MprisCommand) -> zbus::fdo::Result<()> {
        self.commands
            .send(command)
            .map_err(|_| zbus::fdo::Error::Failed("OK Player command channel is closed".to_owned()))
    }

    fn snapshot(&self) -> MprisSnapshot {
        self.snapshot
            .lock()
            .map(|snapshot| snapshot.clone())
            .unwrap_or_default()
    }
}

#[zbus::interface(name = "org.mpris.MediaPlayer2.TrackList")]
impl MprisTrackList {
    fn get_tracks_metadata(
        &self,
        track_ids: Vec<OwnedObjectPath>,
    ) -> Vec<HashMap<String, OwnedValue>> {
        let snapshot = self.snapshot();
        track_ids
            .into_iter()
            .filter_map(|track_id| {
                snapshot
                    .tracklist
                    .iter()
                    .find(|track| track.id == track_id)
                    .map(mpris_track_metadata)
            })
            .collect()
    }

    fn add_track(
        &self,
        _uri: &str,
        _after_track: OwnedObjectPath,
        _set_as_current: bool,
    ) -> zbus::fdo::Result<()> {
        Err(zbus::fdo::Error::NotSupported(
            "OK Player exposes a read-only MPRIS track list".to_owned(),
        ))
    }

    fn remove_track(&self, _track_id: OwnedObjectPath) -> zbus::fdo::Result<()> {
        Err(zbus::fdo::Error::NotSupported(
            "OK Player exposes a read-only MPRIS track list".to_owned(),
        ))
    }

    fn go_to(&self, track_id: OwnedObjectPath) -> zbus::fdo::Result<()> {
        self.send(MprisCommand::GoToTrack(track_id.to_string()))
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn tracks(&self) -> Vec<OwnedObjectPath> {
        self.snapshot()
            .tracklist
            .iter()
            .map(|track| track.id.clone())
            .collect()
    }

    #[zbus(property)]
    fn can_edit_tracks(&self) -> bool {
        false
    }
}

#[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
impl MprisPlayer {
    fn next(&self) -> zbus::fdo::Result<()> {
        self.send(MprisCommand::Next)
    }

    fn previous(&self) -> zbus::fdo::Result<()> {
        self.send(MprisCommand::Previous)
    }

    fn pause(&self) -> zbus::fdo::Result<()> {
        self.send(MprisCommand::Pause)
    }

    fn play_pause(&self) -> zbus::fdo::Result<()> {
        self.send(MprisCommand::PlayPause)
    }

    fn stop(&self) -> zbus::fdo::Result<()> {
        self.send(MprisCommand::Stop)
    }

    fn play(&self) -> zbus::fdo::Result<()> {
        self.send(MprisCommand::Play)
    }

    fn seek(&self, offset: i64) -> zbus::fdo::Result<()> {
        self.send(MprisCommand::SeekBy(offset))
    }

    fn set_position(&self, _track_id: OwnedObjectPath, position: i64) -> zbus::fdo::Result<()> {
        self.send(MprisCommand::SetPosition(position))
    }

    fn open_uri(&self, uri: &str) -> zbus::fdo::Result<()> {
        self.send(MprisCommand::OpenUri(uri.to_owned()))
    }

    #[zbus(property)]
    fn playback_status(&self) -> String {
        self.snapshot().playback_status().to_owned()
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn loop_status(&self) -> &str {
        mpris_loop_status(self.snapshot().repeat_mode)
    }

    #[zbus(property)]
    fn set_loop_status(&self, status: &str) -> zbus::fdo::Result<()> {
        if mpris_repeat_mode(status).is_none() {
            return Err(zbus::fdo::Error::InvalidArgs(format!(
                "Unsupported LoopStatus: {status}"
            )));
        }
        self.send(MprisCommand::SetLoopStatus(status.to_owned()))
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn rate(&self) -> f64 {
        self.snapshot().rate
    }

    #[zbus(property)]
    fn set_rate(&self, rate: f64) -> zbus::fdo::Result<()> {
        if !rate.is_finite() {
            return Err(zbus::fdo::Error::InvalidArgs(
                "Rate must be finite".to_owned(),
            ));
        }
        self.send(MprisCommand::SetRate(rate))
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn shuffle(&self) -> bool {
        self.snapshot().shuffle
    }

    #[zbus(property)]
    fn set_shuffle(&self, shuffle: bool) -> zbus::fdo::Result<()> {
        self.send(MprisCommand::SetShuffle(shuffle))
    }

    #[zbus(property)]
    fn metadata(&self) -> HashMap<String, OwnedValue> {
        mpris_metadata(&self.snapshot())
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn volume(&self) -> f64 {
        self.snapshot().volume
    }

    #[zbus(property)]
    fn set_volume(&self, volume: f64) -> zbus::fdo::Result<()> {
        if !volume.is_finite() {
            return Err(zbus::fdo::Error::InvalidArgs(
                "Volume must be finite".to_owned(),
            ));
        }
        self.send(MprisCommand::SetVolume(volume))
    }

    #[zbus(property)]
    fn position(&self) -> i64 {
        self.snapshot().position_us
    }

    #[zbus(property)]
    fn minimum_rate(&self) -> f64 {
        0.25
    }

    #[zbus(property)]
    fn maximum_rate(&self) -> f64 {
        4.0
    }

    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        self.snapshot().can_go_next
    }

    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        self.snapshot().can_go_previous
    }

    #[zbus(property)]
    fn can_play(&self) -> bool {
        self.snapshot().has_media
    }

    #[zbus(property)]
    fn can_pause(&self) -> bool {
        self.snapshot().has_media
    }

    #[zbus(property)]
    fn can_seek(&self) -> bool {
        self.snapshot().duration_us.is_some()
    }

    #[zbus(property)]
    fn can_control(&self) -> bool {
        true
    }
}

struct Controls {
    subtitle_button: gtk::MenuButton,
    audio_button: gtk::MenuButton,
    speed_button: gtk::MenuButton,
    previous_button: gtk::Button,
    play_button: gtk::Button,
    next_button: gtk::Button,
    chapters_button: gtk::Button,
    up_next_button: gtk::Button,
    media_info_box: gtk::Box,
    media_thumb_overlay: gtk::Overlay,
    media_thumb_picture: gtk::Picture,
    media_title_label: gtk::Label,
    media_meta_label: gtk::Label,
    panel_divider: gtk::Box,
    osc_bar: crate::osc_bar::OscBar,
    screenshot_button: gtk::Button,
    media_info_button: gtk::Button,
    fullscreen_button: gtk::Button,
    more_button: gtk::MenuButton,
    // Mirrors the controls the adaptive OscBar folded at the current width for
    // its layout contract and regression coverage. The command registry, not
    // this width-dependent set, owns the `…` menu contents.
    overflow_collapsed: Rc<RefCell<Vec<okp_core::osc_overflow::OscControlId>>>,
    timeline: gtk::Overlay,
    seek: gtk::Scale,
    timeline_rail: TimelineRail,
    elapsed_label: gtk::Label,
    duration_label: gtk::Label,
    trailing_time_mode: Rc<Cell<time_code::TrailingTimeMode>>,
    volume: VolumeControl,
    // Shared toast surface, kept so the side panel's own row handlers (add/remove a
    // bookmark) can report their outcome without threading a toast through every call.
    status_toast: Rc<StatusToast>,
    up_next_revealer: gtk::Revealer,
    side_panel_fade_revealer: gtk::Revealer,
    chapters_tab: gtk::Button,
    up_next_tab: gtk::Button,
    // The Chapters page (chapters, interval markers, bookmarks): a short list box.
    up_next_list: gtk::ListBox,
    // The Up Next page: a virtualized list view over the queue (#1035).
    up_next: UpNextList,
    // Shows one of the two pages above.
    side_panel_stack: gtk::Stack,
    side_panel_user_visible: Rc<Cell<bool>>,
    side_panel_pinned: Rc<Cell<bool>>,
    side_panel_mode: Rc<Cell<SidePanelMode>>,
    side_panel_manual_mode: Rc<Cell<bool>>,
    side_panel_snapshot: Rc<RefCell<SidePanelSnapshot>>,
    side_panel_actions: Rc<RefCell<Vec<SidePanelAction>>>,
    // The current media's Detect chapters state. Its rules (per-item reset, honest
    // no-engine outcome) live in okp-session; the shell only holds it.
    chapter_detection: Rc<RefCell<ChapterDetector>>,
    // The last projected Chapters view and the inputs it was projected from.
    chapters_view_cache: RefCell<Option<(ChaptersViewKey, ChaptersView)>>,
    jump_ahead: jump_ahead::JumpAheadControl,
    // When set, the live poll leaves the side panel alone so the visual smoke
    // hook (`OKP_OPEN_SIDE_PANEL_ON_STARTUP`) can render fixture rows that would
    // otherwise be cleared the moment the poll sees there is no loaded media.
    // The poll clears it as soon as real media loads, so a session that merely
    // inherited the env var falls back to live data instead of fixtures.
    side_panel_preview_frozen: Rc<Cell<bool>>,
    // The seek-bar hover tooltip (thumbnail + timecode + chapter). Kept so the visual
    // smoke hook (`OKP_OPEN_SEEK_PREVIEW_ON_STARTUP`) can pop it with fixture data to
    // screenshot the timecode-only fallback without loaded media or a thumbnail source.
    seek_hover_preview: Rc<SeekHoverPreview>,
    thumbnail_sender: mpsc::Sender<thumbnails::ThumbnailEvent>,
    thumbnail_events: RefCell<mpsc::Receiver<thumbnails::ThumbnailEvent>>,
}

#[derive(Clone)]
struct PlayerWindowChrome {
    revealer: gtk::Revealer,
    auto_hide_widgets: Vec<gtk::Widget>,
    persistent_widgets: Vec<gtk::Widget>,
    bar: gtk::Box,
    drag_zone: gtk::Box,
    /// The pin and the window buttons the desktop leaves to the application.
    controls: gtk::Box,
    /// Leaves the video for the browse pages while it keeps playing.
    browse_button: gtk::Button,
    /// Toggles the X-Ray (In Focus) cast/scene panel during Jellyfin playback.
    xray_button: gtk::Button,
    /// Sends the playing YouTube video to Scribe and tells how far its transcript is.
    scribe_button: gtk::Button,
    /// Opens the Feedback dialog during playback.
    feedback_button: gtk::Button,
    title_box: gtk::Box,
    title_label: gtk::Label,
    detail_label: gtk::Label,
    minimize_button: gtk::Button,
    maximize_button: gtk::Button,
    close_button: gtk::Button,
    always_on_top: Rc<Cell<bool>>,
}

#[derive(Clone)]
struct PlayerWindowBounds {
    monitor: Option<gdk::Monitor>,
    size: window_fit::WindowSize,
}

struct StatePollContext {
    updating_seek: Rc<Cell<bool>>,
    chrome: Rc<ChromeVisibility>,
    compact_mode: CompactMode,
    window_chrome: PlayerWindowChrome,
    root_surface: gtk::Overlay,
    subtitle_position_snapshot: Rc<Cell<Option<i64>>>,
    empty_surface: EmptySurface,
    lyrics_surface: LyricsSurface,
    media_state_overlay: MediaStateOverlay,
    skip_intro: Rc<skip_intro::SkipIntro>,
    window_bounds: Rc<RefCell<Option<PlayerWindowBounds>>>,
    mpris_snapshot: Arc<Mutex<MprisSnapshot>>,
    mpris_signals: mpsc::Sender<MprisSignal>,
}

/// The payload the self-applying lane acts on, kept beside the shared
/// lifecycle. Only a [`UpdateCapability::SelfApply`] install ever holds one:
/// on every system-managed lane the app downloads and installs nothing.
#[derive(Clone)]
struct SelfApplyPayload {
    manager: UpdateManager,
    target: VelopackTarget,
}

#[derive(Clone)]
enum VelopackTarget {
    /// A discovered release that still has to be downloaded.
    Info(Box<UpdateInfo>),
    /// A payload already downloaded and verified, waiting to be applied.
    Asset(Box<VelopackAsset>),
}

impl VelopackTarget {
    fn asset(&self) -> &VelopackAsset {
        match self {
            Self::Info(info) => &info.TargetFullRelease,
            Self::Asset(asset) => asset,
        }
    }
}

/// What a completed check found. The shell reports the finding; the shared
/// lifecycle decides what it means for this install kind.
enum LinuxUpdateCheckOutcome {
    UpToDate,
    /// A newer version exists. `payload` is present only on the self-applying
    /// lane, where the app is the one that fetches it.
    Available {
        version: String,
        payload: Option<SelfApplyPayload>,
    },
    /// A newer version whose payload is already downloaded and verified from an
    /// earlier session.
    Staged {
        version: String,
        payload: SelfApplyPayload,
    },
    Failed(String),
}

/// The update lifecycle of this install plus the payload that belongs to it.
///
/// The lifecycle is `okp_core`'s: this shell gathers evidence, reports what
/// happened, and renders [`UpdateLifecycle::describe`]. It decides nothing
/// about install kinds, capabilities or wording of its own.
struct LinuxUpdateSession {
    lifecycle: UpdateLifecycle,
    payload: Option<SelfApplyPayload>,
}

impl Default for LinuxUpdateSession {
    /// Until the install-kind probe resolves, the session is the one thing that
    /// is true of every process before it knows how it was installed: nothing
    /// is known to update it. The probe replaces this within a second of
    /// startup (see [`adopt_detected_install_kind`]).
    fn default() -> Self {
        Self::for_install_kind(InstallKind::DevBuild)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LinuxUpdateViewKind {
    Persistent,
    Settings,
}

#[derive(Clone)]
struct LinuxUpdateView {
    kind: LinuxUpdateViewKind,
    root: glib::WeakRef<gtk::Widget>,
    title: glib::WeakRef<gtk::Label>,
    status: glib::WeakRef<gtk::Label>,
    primary: glib::WeakRef<gtk::Button>,
    skip: glib::WeakRef<gtk::Button>,
    /// Opens the desktop's own software surface. Offered only where a system
    /// tool owns the payload, and disabled when this desktop has none.
    /// The commands that give a `.deb` install an update path, shown only when
    /// it has none (#725). Selectable, so a user can copy them by hand as well
    /// as with the button.
    setup: glib::WeakRef<gtk::Label>,
    check: Option<glib::WeakRef<gtk::Button>>,
}

/// What applying a staged payload did. The self-applying lane hands the
/// payload to the Velopack updater, which waits for this process to exit
/// before it swaps the install — so a successful hand-off means "installed,
/// restart to switch", never "you are now on the new version" (#660).
enum LinuxUpdateApplyResult {
    RestartRequired,
}

/// A worker step that gave up, and whether it left a verified payload behind.
///
/// The one-call lane reports one error for a download and an apply, but the
/// two recover differently: a payload that never arrived has to be fetched
/// again, while one that failed to apply is still on disk. Retrying the wrong
/// half is how a dropped connection becomes an apply of a package that is not
/// there.
struct UpdateStepFailure {
    reason: String,
    staged: bool,
}

/// The box an empty Home leaves for a Jellyfin lead, and the session it plays in.
type JellyfinLeadHost = (gtk::Box, Rc<RefCell<PlayerState>>, Rc<StatusToast>);

#[derive(Clone)]
struct EmptySurface {
    revealer: gtk::Revealer,
    canvas: gtk::Box,
    is_dark: Rc<Cell<bool>>,
    /// The browse top bar: tabs, the now-playing chip, the command field and the menu.
    top_bar: Rc<top_bar::TopBar>,
    stack: gtk::Stack,
    youtube: Rc<youtube_view::YoutubeView>,
    welcome_host: gtk::Box,
    /// Home as it is built, unless it is the start page: it takes new content in place.
    home_page: Rc<RefCell<Option<Rc<home_view::HomePage>>>>,
    history_host: gtk::Box,
    /// OK Player III Library: Jellyfin sign-in, libraries and Direct Play.
    library: Rc<jellyfin_view::LibrarySurface>,
    /// Music and Now Playing, with the Music bar shown under them.
    music: Rc<music_view::MusicSurface>,
    /// The playing source the Home lead was last built for, so it rebuilds when that changes.
    lead_active: Rc<RefCell<Option<String>>>,
    /// The album track the poll last saw loaded: a new one makes Home stale.
    lead_music: Rc<RefCell<Option<String>>>,
    /// Whether Home and History were last built as one column, so a resize across either
    /// width rebuilds them.
    layout_class: Rc<Cell<Option<(bool, bool)>>>,
    /// Cached Jellyfin movies rail for Home.
    #[allow(clippy::type_complexity)]
    home_movies: Rc<
        RefCell<(
            Vec<jellyfin_view::HomeMovieItem>,
            std::collections::HashMap<String, gdk::Texture>,
        )>,
    >,
    home_movies_host: Rc<RefCell<Option<gtk::Box>>>,
    /// What stands in that host now, so that new content changes it in place.
    home_rail: Rc<RefCell<Option<Rc<home_rail::HomeRails>>>>,
    /// Where an empty Home puts a Jellyfin film to continue, on its backdrop, with what the
    /// lead's button needs to play it.
    home_jellyfin_lead_host: Rc<RefCell<Option<JellyfinLeadHost>>>,
    /// The Music lane is loaded: the surface owns the window instead of the video.
    music_owns: Rc<Cell<bool>>,
    /// An album is loaded or parked.
    music_present: Rc<Cell<bool>>,
    /// A song parked a film: the now-playing chip brings the film back.
    return_swaps_lanes: Rc<Cell<bool>>,
    /// The film a song parked, by title and position.
    parked_video: Rc<RefCell<Option<(String, f64)>>>,
    /// What the now-playing chip stands for, so a click on it goes to the right place.
    chip_kind: Rc<Cell<ChipKind>>,
    browsing_overlay: Rc<Cell<bool>>,
    has_active_media: Rc<Cell<bool>>,
    page: Rc<Cell<IdlePage>>,
    private_session: Rc<Cell<bool>>,
    /// Whether Home and History are scrolled away from their top: the bar draws its hairline.
    welcome_scrolled: Rc<Cell<bool>>,
    history_scrolled: Rc<Cell<bool>>,
    model: Rc<RefCell<Option<okp_core::recents_shelf::WelcomeShelf>>>,
    history_model: Rc<RefCell<Option<HistorySurfaceModel>>>,
    /// What the disk told of the media in Home, History and the search.
    facts: Rc<disk_facts::DiskFacts>,
    /// Shows a newer list on the History page as it is, with its filter, search and scroll.
    history_update: Rc<RefCell<Option<HistoryUpdate>>>,
    /// Builds the next rows of a page that is prepared ahead; true once it has them all.
    history_fill: Rc<RefCell<Option<HistoryFill>>>,
    /// The History page is being built ahead of its first visit, without rows.
    preparing: Rc<Cell<bool>>,
    is_preview_substrate: Rc<Cell<bool>>,
    /// Shown across the whole window while a file is dragged over it.
    drop_target: gtk::Box,
    /// Something Welcome and History show has changed since they were built.
    stale: Rc<Cell<bool>>,
    /// What else they were built from; see [`EmptySurface::refresh_when_stale`].
    inputs: Rc<Cell<Option<IdleInputs>>>,
}

/// What the now-playing chip in the top bar stands for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ChipKind {
    /// A film the browse pages cover.
    #[default]
    Video,
    /// An album playing while another page is shown.
    Music,
    /// A film a song parked.
    ParkedVideo,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum IdlePage {
    #[default]
    Welcome,
    Youtube,
    History,
    Music,
    NowPlaying,
    Library,
}

#[derive(Clone, Debug, PartialEq)]
struct HistorySurfaceModel {
    items: Vec<okp_session::history::HistoryPageRow>,
    private_session: bool,
    retention: HistoryRetention,
    read_failed: bool,
    cleared: bool,
    no_match: bool,
}

/// Takes the rows a built History page now lists.
type HistoryUpdate = Rc<dyn Fn(Vec<okp_session::history::HistoryPageRow>)>;

type HistoryFill = Rc<dyn Fn(usize) -> bool>;

impl EmptySurface {
    fn widget(&self) -> &gtk::Revealer {
        &self.revealer
    }

    fn set_has_media(&self, has_media: bool) {
        self.has_active_media.set(has_media);
        if !has_media {
            self.browsing_overlay.set(false);
        }
        if self.is_preview_substrate.get() {
            self.revealer.set_reveal_child(true);
            self.revealer.set_can_target(false);
            return;
        }
        if has_media && self.music_owns.get() {
            self.browsing_overlay.set(true);
        }
        let browsing = has_media && self.browsing_overlay.get();
        let show_surface = !has_media || browsing;
        self.revealer.set_reveal_child(show_surface);
        self.revealer.set_can_target(show_surface);
        if show_surface {
            self.revealer.remove_css_class("has-media");
        } else {
            self.revealer.add_css_class("has-media");
        }
    }

    fn is_browsing_overlay(&self) -> bool {
        self.has_active_media.get() && self.browsing_overlay.get()
    }

    /// The viewer left Home or is typing in the search: a film that nobody asked for just now does
    /// not cover that.
    fn is_in_use(&self) -> bool {
        self.page.get() != IdlePage::Welcome || self.top_bar.command.is_active()
    }

    /// Which surface owns the window, for the layers drawn over the canvas. An album's own
    /// pages show its state; every other browse page belongs to nothing that is playing.
    fn canvas_owner(&self, compact: bool) -> CanvasOwner {
        if self.is_browsing_overlay() {
            if self.music_owns.get()
                && matches!(self.page.get(), IdlePage::Music | IdlePage::NowPlaying)
            {
                CanvasOwner::MusicPage
            } else {
                CanvasOwner::BrowsePage
            }
        } else if compact {
            CanvasOwner::MiniPlayer
        } else {
            CanvasOwner::Player
        }
    }

    /// The browse page a video returns to: the one it was opened from. Now Playing is a
    /// music page; without an album it would be an empty stage, so Home stands in.
    fn browse_return_page(&self) -> IdlePage {
        match self.page.get() {
            IdlePage::NowPlaying | IdlePage::Music if !self.music_present.get() => {
                IdlePage::Welcome
            }
            page => page,
        }
    }

    fn open_browse(
        &self,
        page: IdlePage,
        parent: &gtk::ApplicationWindow,
        state: Rc<RefCell<PlayerState>>,
        status_toast: Rc<StatusToast>,
    ) {
        self.browsing_overlay.set(true);
        self.mark_stale();
        // Coming to Home: other content is shown from its top.
        self.refresh_pages(parent, &state, Rc::clone(&status_toast), false);
        match page {
            IdlePage::Welcome => self.show_welcome(),
            IdlePage::History => self.show_history(parent, state, status_toast),
            IdlePage::Music => self.show_music(),
            IdlePage::NowPlaying => self.show_now_playing(),
            IdlePage::Library => self.show_library(),
            IdlePage::Youtube => self.show_youtube(),
        }
        self.revealer.remove_css_class("has-media");
        self.revealer.set_reveal_child(true);
        self.revealer.set_can_target(true);
    }

    fn close_browse(&self) {
        if !self.browsing_overlay.replace(false) {
            return;
        }
        if self.has_active_media.get() {
            self.revealer.set_reveal_child(false);
            self.revealer.set_can_target(false);
            self.revealer.add_css_class("has-media");
        }
    }

    fn apply_theme_classes(&self, is_dark: bool) {
        self.is_dark.set(is_dark);
        if is_dark {
            self.canvas.add_css_class("is-dark");
            self.canvas.remove_css_class("is-light");
        } else {
            self.canvas.add_css_class("is-light");
            self.canvas.remove_css_class("is-dark");
        }
        self.sync_shell_chrome();
        self.canvas.queue_draw();
    }

    fn set_preview_substrate(&self, bright: bool) {
        self.is_preview_substrate.set(true);
        self.stack.set_visible(false);
        self.top_bar.bar.set_visible(false);
        self.revealer.add_css_class("is-preview-substrate");
        self.canvas.add_css_class("is-preview-substrate");
        if bright {
            self.revealer.add_css_class("is-preview-bright");
            self.canvas.add_css_class("is-preview-bright");
        }
        self.revealer.set_reveal_child(true);
        self.revealer.set_can_target(false);
    }

    fn clear_preview_substrate(&self) {
        if !self.is_preview_substrate.replace(false) {
            return;
        }
        self.revealer.remove_css_class("is-preview-bright");
        self.revealer.remove_css_class("is-preview-substrate");
        self.canvas.remove_css_class("is-preview-bright");
        self.canvas.remove_css_class("is-preview-substrate");
        self.stack.set_visible(true);
        self.top_bar.bar.set_visible(true);
        self.sync_shell_chrome();
    }

    /// A file is over the window: the whole window says it can be dropped.
    fn set_drop_active(&self, active: bool) {
        self.drop_target.set_visible(active);
    }
}

/// Canonical in-canvas playback state surface. The shared core owns the load
/// state; this widget only projects paused, loading, buffering, and failed presentations.
#[derive(Clone)]
struct MediaStateOverlay {
    revealer: gtk::Revealer,
    stack: gtk::Stack,
    loading: gtk::Box,
    spinner: gtk::Spinner,
    loading_label: gtk::Label,
    retry_button: gtk::Button,
    youtube_settings_button: gtk::Button,
    error_icon: gtk::Image,
    error_title: gtk::Label,
    error_body: gtk::Label,
    error_details: gtk::Label,
    details_expander: gtk::Expander,
    /// A load shows its spinner only after [`LOADING_REVEAL_DELAY`]: a local file that
    /// opens at once never flashes one.
    loading_reveal: Rc<RefCell<Option<glib::SourceId>>>,
}

/// How long a load runs before its spinner appears.
const LOADING_REVEAL_DELAY: Duration = Duration::from_millis(150);

/// What "Technical details" shows and copies for the failed load: the source and the
/// short reason the core kept. Raw engine logs are never part of it.
fn failure_details(state: &PlayerState) -> String {
    let reason = state
        .last_load_diagnostic
        .as_ref()
        .map(|diagnostic| diagnostic.detail.as_str())
        .unwrap_or("");
    state
        .retry_load_source
        .as_ref()
        .map(|source| network_media::failure_detail(source, reason))
        .unwrap_or_else(|| {
            if reason.trim().is_empty() {
                "OK Player could not open the media.".to_owned()
            } else {
                format!("OK Player could not open the media.\nReason: {reason}")
            }
        })
}

impl MediaStateOverlay {
    fn new(
        parent: &gtk::ApplicationWindow,
        state: Rc<RefCell<PlayerState>>,
        status_toast: Rc<StatusToast>,
    ) -> Self {
        let paused = gtk::Label::new(Some("PAUSED"));
        paused.add_css_class("okp-paused-cue");
        paused.set_halign(gtk::Align::Center);
        paused.set_valign(gtk::Align::Center);

        let spinner = gtk::Spinner::new();
        spinner.add_css_class("okp-loading-ring");
        let loading_label = gtk::Label::new(Some("Loading"));
        loading_label.add_css_class("okp-loading-label");
        loading_label.set_wrap(true);
        loading_label.set_max_width_chars(46);
        loading_label.set_justify(gtk::Justification::Center);
        let loading = gtk::Box::new(gtk::Orientation::Vertical, 10);
        loading.add_css_class("okp-loading-state");
        loading.set_halign(gtk::Align::Center);
        loading.set_valign(gtk::Align::Center);
        loading.append(&spinner);
        loading.append(&loading_label);

        // A calm card: what happened in words, one accented way forward, the rest neutral,
        // and the technical reason folded away with a copy button.
        let error_icon = gtk::Image::from_icon_name("okp-dialog-error-symbolic");
        error_icon.add_css_class("okp-error-icon");
        error_icon.set_pixel_size(40);
        let error_title = gtk::Label::new(Some("Playback failed"));
        error_title.add_css_class("okp-error-title");
        error_title.set_wrap(true);
        error_title.set_justify(gtk::Justification::Center);
        let error_body = gtk::Label::new(Some(
            "OK Player could not open this source. You can retry or choose another.",
        ));
        error_body.add_css_class("okp-error-body");
        error_body.set_wrap(true);
        // About 480 pixels wide at most; narrower windows wrap it.
        error_body.set_width_chars(34);
        error_body.set_max_width_chars(52);
        error_body.set_justify(gtk::Justification::Center);

        let retry_button = gtk::Button::with_label("Retry");
        retry_button.add_css_class("okp-error-primary");
        let retry_state = Rc::clone(&state);
        retry_button.connect_clicked(move |_| {
            retry_failed_media(&retry_state);
        });

        let open_button = gtk::Button::with_label("Open another…");
        open_button.add_css_class("okp-error-secondary");
        let open_parent = parent.clone();
        let open_state = Rc::clone(&state);
        let open_toast = Rc::clone(&status_toast);
        open_button.connect_clicked(move |_| {
            if open_state
                .borrow()
                .retry_load_source
                .as_ref()
                .is_some_and(network_media::LoadFailureSource::is_url)
            {
                open_url_dialog(&open_parent, Rc::clone(&open_state));
            } else {
                open_media_dialog(&open_parent, Rc::clone(&open_state), Rc::clone(&open_toast));
            }
        });

        let youtube_settings_button = gtk::Button::with_label("YouTube settings…");
        youtube_settings_button.add_css_class("okp-error-secondary");
        youtube_settings_button.set_visible(false);
        let yt_settings_parent = parent.clone();
        let yt_settings_state = Rc::clone(&state);
        let yt_settings_toast = Rc::clone(&status_toast);
        youtube_settings_button.connect_clicked(move |_| {
            open_settings_window_at_page(
                &yt_settings_parent,
                Rc::clone(&yt_settings_state),
                Rc::clone(&yt_settings_toast),
                Some(SettingsPage::Integration),
            );
        });

        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        actions.add_css_class("okp-error-actions");
        actions.set_halign(gtk::Align::Center);
        actions.append(&retry_button);
        actions.append(&youtube_settings_button);
        actions.append(&open_button);

        let error_details = gtk::Label::new(None);
        error_details.add_css_class("okp-error-details");
        error_details.set_xalign(0.0);
        error_details.set_hexpand(true);
        error_details.set_wrap(true);
        error_details.set_wrap_mode(pango::WrapMode::WordChar);
        error_details.set_selectable(true);
        error_details.set_width_chars(30);
        error_details.set_max_width_chars(52);
        let copy_button = gtk::Button::from_icon_name("okp-edit-copy-symbolic");
        copy_button.add_css_class("okp-error-copy");
        copy_button.set_has_frame(false);
        copy_button.set_valign(gtk::Align::Start);
        copy_button.set_tooltip_text(Some("Copy details"));
        copy_button.update_property(&[gtk::accessible::Property::Label("Copy details")]);
        let copy_state = Rc::clone(&state);
        let copy_toast = Rc::clone(&status_toast);
        copy_button.connect_clicked(move |_| {
            let detail = failure_details(&copy_state.borrow());
            if let Some(display) = gdk::Display::default() {
                display.clipboard().set_text(&detail);
                copy_toast.show("Copied details");
            }
        });
        let details_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        details_box.add_css_class("okp-error-details-box");
        details_box.append(&error_details);
        details_box.append(&copy_button);
        let details_expander = gtk::Expander::new(Some("Technical details"));
        details_expander.add_css_class("okp-error-expander");
        details_expander.set_child(Some(&details_box));

        let error = gtk::Box::new(gtk::Orientation::Vertical, 8);
        error.add_css_class("okp-error-card");
        error.set_halign(gtk::Align::Center);
        error.set_valign(gtk::Align::Center);
        // The page gutter: a narrow window keeps 16 pixels of canvas either side.
        error.set_margin_start(16);
        error.set_margin_end(16);
        error.append(&error_icon);
        error.append(&error_title);
        error.append(&error_body);
        error.append(&actions);
        error.append(&details_expander);

        let stack = gtk::Stack::new();
        stack.set_halign(gtk::Align::Center);
        stack.set_valign(gtk::Align::Center);
        stack.add_named(&paused, Some("paused"));
        stack.add_named(&loading, Some("loading"));
        stack.add_named(&error, Some("error"));

        let revealer = gtk::Revealer::new();
        revealer.add_css_class("okp-media-state-overlay");
        revealer.set_halign(gtk::Align::Fill);
        revealer.set_valign(gtk::Align::Fill);
        revealer.set_transition_duration(if playback_animations_enabled() {
            120
        } else {
            0
        });
        revealer.set_transition_type(gtk::RevealerTransitionType::Crossfade);
        revealer.set_can_target(false);
        revealer.set_sensitive(false);
        revealer.set_reveal_child(false);
        revealer.set_child(Some(&stack));

        Self {
            revealer,
            stack,
            loading,
            spinner,
            loading_label,
            retry_button,
            youtube_settings_button,
            error_icon,
            error_title,
            error_body,
            error_details,
            details_expander,
            loading_reveal: Rc::new(RefCell::new(None)),
        }
    }

    fn widget(&self) -> &gtk::Revealer {
        &self.revealer
    }

    fn update(
        &self,
        layers: CanvasLayers,
        can_retry: bool,
        loading_text: Option<&str>,
        failure: Option<&okp_core::playback_failure::PlaybackFailureDiagnostic>,
        details: Option<&str>,
        waits: bool,
    ) {
        let state = layers.cue.map(|cue| match cue {
            CanvasCue::Failed => "error",
            CanvasCue::Loading | CanvasCue::Buffering => "loading",
            CanvasCue::Paused => "paused",
        });

        if layers.cue != Some(CanvasCue::Loading)
            && let Some(pending) = self.loading_reveal.borrow_mut().take()
        {
            pending.remove();
        }
        if let Some(state) = state {
            let was = self.stack.visible_child_name();
            self.stack.set_visible_child_name(state);
            let is_error = state == "error";
            // Shrunk to the card, the overlay leaves the page around it usable.
            let align = if layers.cue_blocks_canvas {
                gtk::Align::Fill
            } else {
                gtk::Align::Center
            };
            self.revealer.set_halign(align);
            self.revealer.set_valign(align);
            self.revealer.set_sensitive(is_error);
            self.revealer.set_can_target(is_error);
            if layers.cue == Some(CanvasCue::Loading) && !self.revealer.reveals_child() {
                // Reveal after the delay unless the load is over by then.
                if self.loading_reveal.borrow().is_none() {
                    let revealer = self.revealer.clone();
                    let stack = self.stack.clone();
                    let pending = Rc::clone(&self.loading_reveal);
                    let source = glib::timeout_add_local_once(LOADING_REVEAL_DELAY, move || {
                        pending.borrow_mut().take();
                        if stack.visible_child_name().as_deref() == Some("loading") {
                            revealer.set_reveal_child(true);
                        }
                    });
                    *self.loading_reveal.borrow_mut() = Some(source);
                }
            } else {
                self.revealer.set_reveal_child(true);
            }
            if is_error && was.as_deref() != Some("error") {
                self.details_expander.set_expanded(false);
            }
            if let Some(details) = details {
                self.error_details.set_text(details);
            }
            self.retry_button.set_sensitive(can_retry);
            // Nothing failed: the video of the last start waits for Play.
            self.retry_button
                .set_label(if waits { "Play" } else { "Retry" });
            self.error_icon.set_visible(!waits);
            self.details_expander.set_visible(!waits);
            self.youtube_settings_button
                .set_visible(failure.is_some_and(|f| {
                    f.kind == okp_core::playback_failure::PlaybackFailureKind::SignInRequired
                }));
            if let Some(failure) = failure {
                self.error_title.set_text(&failure.title);
                self.error_body.set_text(&failure.message);
            }
            if state == "loading" {
                // A wait in the middle of a film has a picture behind it: the ring of the load
                // goes on in the capsule of the paused cue.
                if layers.cue == Some(CanvasCue::Buffering) {
                    self.loading.add_css_class("okp-paused-cue");
                    self.loading_label.remove_css_class("okp-loading-label");
                } else {
                    self.loading.remove_css_class("okp-paused-cue");
                    self.loading_label.add_css_class("okp-loading-label");
                }
                self.loading_label
                    .set_text(loading_text.unwrap_or("Loading"));
                self.spinner.start();
            } else {
                self.spinner.stop();
            }
        } else {
            self.spinner.stop();
            self.revealer.set_sensitive(false);
            self.revealer.set_can_target(false);
            self.revealer.set_reveal_child(false);
        }
    }
}

const POINTER_BUTTONS: gdk::ModifierType = gdk::ModifierType::BUTTON1_MASK
    .union(gdk::ModifierType::BUTTON2_MASK)
    .union(gdk::ModifierType::BUTTON3_MASK);

struct ChromeVisibility {
    revealer: gtk::Revealer,
    linked_revealers: Rc<RefCell<Vec<gtk::Revealer>>>,
    linked_motion_widgets: Rc<RefCell<Vec<gtk::Widget>>>,
    linked_persistent_widgets: Rc<RefCell<Vec<gtk::Widget>>>,
    cursor_widgets: Rc<RefCell<Vec<gtk::Widget>>>,
    hide_source: Rc<RefCell<Option<glib::SourceId>>>,
    pin_count: Rc<Cell<u32>>,
    auto_hide_enabled: Rc<Cell<bool>>,
    has_media: Rc<Cell<bool>>,
    surface_suppressed: Rc<Cell<bool>>,
    is_revealed: Rc<Cell<bool>>,
    osc_visibility: Rc<Cell<okp_core::osc_visibility::OscVisibility>>,
}

impl ChromeVisibility {
    fn new() -> Self {
        let revealer = gtk::Revealer::new();
        revealer.add_css_class("okp-chrome-revealer");
        revealer.set_halign(gtk::Align::Fill);
        revealer.set_valign(gtk::Align::End);
        revealer.set_transition_duration(0);
        revealer.set_transition_type(gtk::RevealerTransitionType::None);
        revealer.set_reveal_child(true);
        revealer.set_can_target(false);
        revealer.set_sensitive(false);
        revealer.set_visible(false);

        Self {
            revealer,
            linked_revealers: Rc::new(RefCell::new(Vec::new())),
            linked_motion_widgets: Rc::new(RefCell::new(Vec::new())),
            linked_persistent_widgets: Rc::new(RefCell::new(Vec::new())),
            cursor_widgets: Rc::new(RefCell::new(Vec::new())),
            hide_source: Rc::new(RefCell::new(None)),
            pin_count: Rc::new(Cell::new(0)),
            auto_hide_enabled: Rc::new(Cell::new(false)),
            has_media: Rc::new(Cell::new(false)),
            surface_suppressed: Rc::new(Cell::new(false)),
            is_revealed: Rc::new(Cell::new(true)),
            osc_visibility: Rc::new(Cell::new(okp_core::osc_visibility::OscVisibility::HIDDEN)),
        }
    }

    fn widget(&self) -> &gtk::Revealer {
        &self.revealer
    }

    fn set_child(&self, child: &impl IsA<gtk::Widget>) {
        self.revealer.set_child(Some(child));
    }

    fn add_linked_revealer(&self, revealer: &gtk::Revealer) {
        Self::set_revealer_state(revealer, self.is_revealed.get());
        self.linked_revealers.borrow_mut().push(revealer.clone());
    }

    fn add_linked_motion_widget(&self, widget: &impl IsA<gtk::Widget>) {
        let widget = widget.clone().upcast::<gtk::Widget>();
        Self::set_motion_widget_state(&widget, self.is_revealed.get());
        self.linked_motion_widgets.borrow_mut().push(widget);
    }

    fn add_persistent_widget(&self, widget: &impl IsA<gtk::Widget>) {
        let widget = widget.clone().upcast::<gtk::Widget>();
        Self::set_persistent_widget_state(&widget, self.is_revealed.get());
        self.linked_persistent_widgets.borrow_mut().push(widget);
    }

    fn add_cursor_widget(&self, widget: &impl IsA<gtk::Widget>) {
        self.cursor_widgets
            .borrow_mut()
            .push(widget.clone().upcast::<gtk::Widget>());
    }

    fn is_revealed(&self) -> bool {
        self.is_revealed.get()
    }

    fn set_has_media(&self, has_media: bool) {
        if self.has_media.replace(has_media) != has_media {
            self.sync_osc_visibility();
        }
    }

    fn set_surface_suppressed(&self, suppressed: bool) {
        if self.surface_suppressed.replace(suppressed) != suppressed {
            self.sync_osc_visibility();
        }
    }

    fn sync_osc_visibility(&self) {
        Self::apply_osc_visibility(
            &self.revealer,
            self.has_media.get(),
            self.surface_suppressed.get(),
            self.is_revealed.get(),
            &self.osc_visibility,
        );
    }

    fn apply_osc_visibility(
        revealer: &gtk::Revealer,
        has_media: bool,
        surface_suppressed: bool,
        revealed: bool,
        previous: &Cell<okp_core::osc_visibility::OscVisibility>,
    ) {
        let next = okp_core::osc_visibility::project(has_media, surface_suppressed, revealed);
        let old = previous.replace(next);
        if old.visible != next.visible {
            revealer.set_visible(next.visible);
        }
        if old.focusable != next.focusable {
            revealer.set_sensitive(next.focusable);
        }
        if old.hit_testable != next.hit_testable {
            revealer.set_can_target(next.hit_testable);
        }
    }

    fn set_auto_hide_enabled(&self, enabled: bool) {
        let was_enabled = self.auto_hide_enabled.replace(enabled);
        if enabled && self.pin_count.get() == 0 {
            if !was_enabled || (self.is_revealed.get() && self.hide_source.borrow().is_none()) {
                self.schedule_hide();
            }
        } else {
            self.show_persistently();
        }
    }

    fn show_for_activity(&self) {
        self.show_now();
        if self.auto_hide_enabled.get() && self.pin_count.get() == 0 {
            self.schedule_hide();
        }
    }

    fn pin(&self) {
        self.pin_count.set(self.pin_count.get().saturating_add(1));
        self.show_persistently();
    }

    fn unpin(&self) {
        self.pin_count.set(self.pin_count.get().saturating_sub(1));
        if self.auto_hide_enabled.get() && self.pin_count.get() == 0 {
            self.schedule_hide();
        }
    }

    fn show_persistently(&self) {
        self.cancel_hide();
        self.show_now();
    }

    fn show_now(&self) {
        if !self.is_revealed.replace(true) {
            Self::report_revealed(true);
        }
        self.set_all_revealed(true);
    }

    /// Trace each auto-hide edge at the moment the shell commits it.
    ///
    /// A harness cannot read this off the screen: under a software GL stack the
    /// first fade can hold the main thread in shader compilation for seconds, so
    /// a screenshot taken after a fixed delay still shows the last painted frame
    /// with the OSC up (#1197). The line is printed before any of that work.
    fn report_revealed(revealed: bool) {
        if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
            eprintln!("interaction: chrome revealed={revealed}");
        }
    }

    fn set_all_revealed(&self, revealed: bool) {
        self.sync_osc_visibility();
        Self::set_motion_widget_class(&self.revealer, revealed);
        for widget in self.linked_motion_widgets.borrow().iter() {
            Self::set_motion_widget_state(widget, revealed);
        }
        for widget in self.linked_persistent_widgets.borrow().iter() {
            Self::set_persistent_widget_state(widget, revealed);
        }
        for revealer in self.linked_revealers.borrow().iter() {
            Self::set_revealer_state(revealer, revealed);
        }
        for widget in self.cursor_widgets.borrow().iter() {
            Self::set_cursor_revealed(widget, revealed);
        }
    }

    fn set_cursor_revealed(widget: &impl IsA<gtk::Widget>, revealed: bool) {
        widget.set_cursor_from_name(if revealed { None } else { Some("none") });
    }

    fn set_motion_widget_state(widget: &impl IsA<gtk::Widget>, revealed: bool) {
        widget.set_can_target(revealed);
        widget.set_sensitive(revealed);
        Self::set_motion_widget_class(widget, revealed);
    }

    fn set_motion_widget_class(widget: &impl IsA<gtk::Widget>, revealed: bool) {
        if revealed {
            widget.remove_css_class("is-hidden");
        } else {
            widget.add_css_class("is-hidden");
        }
    }

    fn set_persistent_widget_state(widget: &impl IsA<gtk::Widget>, chrome_revealed: bool) {
        if chrome_revealed {
            widget.remove_css_class("is-isolated");
        } else {
            widget.add_css_class("is-isolated");
        }
    }

    fn set_revealer_state(revealer: &gtk::Revealer, revealed: bool) {
        let reveal = revealed && revealer.is_sensitive();
        revealer.set_can_target(reveal);
        revealer.set_reveal_child(reveal);
    }

    fn schedule_hide(&self) {
        if !self.is_revealed.get() {
            return;
        }
        self.cancel_hide();

        let revealer = self.revealer.clone();
        let linked_revealers = Rc::clone(&self.linked_revealers);
        let linked_motion_widgets = Rc::clone(&self.linked_motion_widgets);
        let linked_persistent_widgets = Rc::clone(&self.linked_persistent_widgets);
        let cursor_widgets = Rc::clone(&self.cursor_widgets);
        let hide_source = Rc::clone(&self.hide_source);
        let pin_count = Rc::clone(&self.pin_count);
        let auto_hide_enabled = Rc::clone(&self.auto_hide_enabled);
        let has_media = Rc::clone(&self.has_media);
        let surface_suppressed = Rc::clone(&self.surface_suppressed);
        let is_revealed = Rc::clone(&self.is_revealed);
        let osc_visibility = Rc::clone(&self.osc_visibility);
        let source_id = glib::timeout_add_local(Duration::from_millis(2500), move || {
            // A press held still sends no motion; hiding now would break the drag.
            if Self::pointer_button_held(&revealer) {
                return glib::ControlFlow::Continue;
            }
            hide_source.borrow_mut().take();
            if auto_hide_enabled.get() && pin_count.get() == 0 {
                if is_revealed.replace(false) {
                    Self::report_revealed(false);
                }
                Self::apply_osc_visibility(
                    &revealer,
                    has_media.get(),
                    surface_suppressed.get(),
                    false,
                    &osc_visibility,
                );
                Self::set_motion_widget_class(&revealer, false);
                for widget in linked_motion_widgets.borrow().iter() {
                    Self::set_motion_widget_state(widget, false);
                }
                for widget in linked_persistent_widgets.borrow().iter() {
                    Self::set_persistent_widget_state(widget, false);
                }
                for revealer in linked_revealers.borrow().iter() {
                    Self::set_revealer_state(revealer, false);
                }
                for widget in cursor_widgets.borrow().iter() {
                    Self::set_cursor_revealed(widget, false);
                }
            }
            glib::ControlFlow::Break
        });
        self.hide_source.borrow_mut().replace(source_id);
    }

    fn pointer_button_held(widget: &impl IsA<gtk::Widget>) -> bool {
        pointer_over_window(widget).is_some_and(|(_, _, state)| state.intersects(POINTER_BUTTONS))
    }

    fn cancel_hide(&self) {
        if let Some(source_id) = self.hide_source.borrow_mut().take() {
            source_id.remove();
        }
    }
}

/// Where the pointer is in the widget's window and what it holds, while it is over that window.
fn pointer_over_window(widget: &impl IsA<gtk::Widget>) -> Option<(f64, f64, gdk::ModifierType)> {
    let pointer = widget.display().default_seat()?.pointer()?;
    let surface = widget.native()?.surface()?;
    surface.device_position(&pointer)
}

/// How long a toast stays up. A confirmation only has to be noticed; a notice
/// and an interactive toast have to be read or acted on.
const TOAST_DWELL: Duration = Duration::from_millis(1700);
const NOTICE_TOAST_DWELL: Duration = Duration::from_millis(5000);
const INTERACTIVE_TOAST_DWELL: Duration = Duration::from_millis(5000);
/// How often an interactive toast looks whether the viewer is at it.
const TOAST_HOLD_CHECK: Duration = Duration::from_millis(100);

type ToastAction = Box<dyn Fn()>;

struct StatusToast {
    revealer: gtk::Revealer,
    thumbnail: gtk::Image,
    label: gtk::Label,
    path_button: gtk::Button,
    path_label: gtk::Label,
    /// One thing to do about what the toast tells, as Undo.
    action: gtk::Button,
    on_action: Rc<RefCell<Option<ToastAction>>>,
    reveal_path: Rc<RefCell<Option<PathBuf>>>,
    reveal_jobs: Rc<FileRevealJobs>,
    hide_source: Rc<RefCell<Option<glib::SourceId>>>,
    /// The viewer moved the keyboard focus to the path.
    reached_by_key: Rc<Cell<bool>>,
}

impl StatusToast {
    fn new() -> Self {
        Self::with_reveal_jobs(FileRevealJobs::default())
    }

    /// `reveal_jobs` carries the launcher the saved-path button reveals through; the player uses
    /// the desktop session, tests a private bus.
    fn with_reveal_jobs(reveal_jobs: FileRevealJobs) -> Self {
        let thumbnail = gtk::Image::new();
        thumbnail.add_css_class("okp-status-toast-thumbnail");
        thumbnail.set_size_request(64, 36);
        thumbnail.set_pixel_size(64);
        thumbnail.set_halign(gtk::Align::Start);
        thumbnail.set_valign(gtk::Align::Center);
        thumbnail.set_visible(false);

        let label = gtk::Label::new(None);
        label.set_ellipsize(pango::EllipsizeMode::Middle);
        label.set_max_width_chars(TOAST_MESSAGE_MAX_CHARS as i32);
        label.set_xalign(0.0);

        let path_label = gtk::Label::new(None);
        path_label.set_ellipsize(pango::EllipsizeMode::Middle);
        path_label.set_max_width_chars(52);
        path_label.set_width_chars(1);
        path_label.set_xalign(0.0);
        path_label.set_hexpand(true);

        let path_button = gtk::Button::new();
        path_button.add_css_class("okp-status-toast-path");
        path_button.set_has_frame(false);
        path_button.set_hexpand(true);
        path_button.set_halign(gtk::Align::Fill);
        path_button.set_visible(false);
        path_button.set_child(Some(&path_label));

        let message = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        message.set_hexpand(true);
        message.append(&label);
        message.append(&path_button);

        // Without the focus: GTK gives it to a toast when the button that had it goes away, and
        // then Enter would undo what was just done.
        let action = gtk::Button::new();
        action.add_css_class("okp-status-toast-path");
        action.set_has_frame(false);
        action.set_focusable(false);
        action.set_visible(false);
        message.append(&action);
        let on_action = Rc::new(RefCell::new(None::<ToastAction>));
        let pressed = Rc::clone(&on_action);
        action.connect_clicked(move |action| {
            action.set_visible(false);
            let run = pressed.borrow_mut().take();
            if let Some(run) = run {
                run();
            }
        });

        let content = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        content.add_css_class("okp-status-toast");
        content.append(&thumbnail);
        content.append(&message);

        let revealer = gtk::Revealer::new();
        revealer.set_halign(gtk::Align::Center);
        revealer.set_valign(gtk::Align::Start);
        revealer.set_margin_top(64);
        revealer.set_margin_start(12);
        revealer.set_margin_end(12);
        revealer.set_transition_duration(if playback_animations_enabled() {
            150
        } else {
            0
        });
        revealer.set_transition_type(gtk::RevealerTransitionType::Crossfade);
        revealer.set_reveal_child(false);
        revealer.set_can_target(false);
        revealer.set_sensitive(false);
        revealer.set_child(Some(&content));

        let reveal_path = Rc::new(RefCell::new(None::<PathBuf>));
        let reveal_jobs = Rc::new(reveal_jobs);
        let clicked_path = Rc::clone(&reveal_path);
        let clicked_jobs = Rc::clone(&reveal_jobs);
        path_button.connect_clicked(move |button| {
            let Some(path) = clicked_path.borrow().clone() else {
                return;
            };
            button.set_sensitive(false);
            if !clicked_jobs.request(path, FileRevealPurpose::Screenshot) {
                // Earlier reveals are still waiting on the desktop; starting another would only
                // add a worker. The click stays available once one of them returns.
                button.set_sensitive(true);
            }
        });

        // The thumbnail is the same target as the path: a click on it reveals the saved file.
        // A clipboard-only toast hides the path button, so its thumbnail stays inert.
        let thumbnail_click = gtk::GestureClick::new();
        let thumbnail_target = path_button.clone();
        thumbnail_click.connect_released(move |_, _, _, _| {
            if thumbnail_target.is_visible() && thumbnail_target.is_sensitive() {
                thumbnail_target.emit_clicked();
            }
        });
        thumbnail.add_controller(thumbnail_click);

        // GTK also moves the focus here by itself when the control that had it goes away, as
        // the button that leaves the mini player does. Only the keyboard makes the focus
        // visible, and GTK hides its ring again after a few seconds.
        let reached_by_key = Rc::new(Cell::new(false));
        let reached = Rc::clone(&reached_by_key);
        path_button.connect_state_flags_changed(move |button, _| {
            let state = button.state_flags();
            reached.set(
                state.contains(gtk::StateFlags::FOCUSED)
                    && (reached.get() || state.contains(gtk::StateFlags::FOCUS_VISIBLE)),
            );
        });

        Self {
            revealer,
            thumbnail,
            label,
            path_button,
            path_label,
            action,
            on_action,
            reveal_path,
            reveal_jobs,
            hide_source: Rc::new(RefCell::new(None)),
            reached_by_key,
        }
    }

    fn widget(&self) -> &gtk::Revealer {
        &self.revealer
    }

    fn show(&self, message: &str) {
        self.thumbnail.set_visible(false);
        self.thumbnail.set_paintable(None::<&gdk::Paintable>);
        self.show_message(message);
    }

    /// A message with a button that stays as long as a saved path does.
    fn show_with_action(&self, message: &str, name: &str, run: impl Fn() + 'static) {
        self.show(message);
        self.action.set_label(name);
        self.action.set_visible(true);
        self.on_action.replace(Some(Box::new(run)));
        self.reveal(true);
    }

    /// A diagnostic the user did not ask for and has to read, rather than a
    /// confirmation of something they just did. It gets the dwell of an
    /// interactive toast without becoming a click target.
    fn show_notice(&self, message: &str) {
        self.thumbnail.set_visible(false);
        self.thumbnail.set_paintable(None::<&gdk::Paintable>);
        self.show_message_for(message, NOTICE_TOAST_DWELL);
    }

    fn show_screenshot(&self, message: &str, path: &Path) {
        self.set_screenshot_thumbnail(path);
        self.show_message(message);
    }

    fn show_saved_screenshot(&self, path: &Path) {
        self.set_screenshot_thumbnail(path);
        // A newer toast owns the surface from here: reveals started for the previous one must
        // no longer be able to replace it once they finish.
        self.reveal_jobs.invalidate();
        let display_path = toast_display_path(path);
        self.forget_action();
        self.label.set_text("Saved to");
        self.path_label.set_text(&display_path);
        self.path_button.set_tooltip_text(Some(&display_path));
        self.path_button
            .update_property(&[gtk::accessible::Property::Label(&format!(
                "Reveal screenshot in file manager: {display_path}"
            ))]);
        self.path_button.set_sensitive(true);
        self.path_button.set_visible(true);
        self.reveal_path.borrow_mut().replace(path.to_owned());
        self.reveal(true);
    }

    fn set_screenshot_thumbnail(&self, path: &Path) {
        if let Ok(texture) = gdk::Texture::from_filename(path) {
            self.thumbnail.set_paintable(Some(&texture));
            self.thumbnail.set_visible(true);
        } else {
            self.thumbnail.set_visible(false);
            self.thumbnail.set_paintable(None::<&gdk::Paintable>);
        }
    }

    fn show_message(&self, message: &str) {
        self.show_message_for(message, TOAST_DWELL);
    }

    /// The single place plain toast text replaces whatever the toast was showing.
    ///
    /// Every replacement orphans the reveals the previous toast owned, so the invalidation lives
    /// here rather than at each caller.
    fn show_message_for(&self, message: &str, dwell: Duration) {
        self.forget_action();
        self.reveal_jobs.invalidate();
        self.reveal_path.borrow_mut().take();
        self.path_button.set_visible(false);
        self.path_button.set_sensitive(true);
        self.label.set_text(&bounded_toast_message(message));
        self.reveal_for(false, dwell);
    }

    fn forget_action(&self) {
        self.action.set_visible(false);
        self.on_action.borrow_mut().take();
    }

    fn reveal(&self, interactive: bool) {
        self.reveal_for(
            interactive,
            if interactive {
                INTERACTIVE_TOAST_DWELL
            } else {
                TOAST_DWELL
            },
        );
    }

    fn reveal_for(&self, interactive: bool, dwell: Duration) {
        self.revealer.set_sensitive(interactive);
        self.revealer.set_can_target(interactive);
        self.revealer.set_reveal_child(true);

        if let Some(source_id) = self.hide_source.borrow_mut().take() {
            source_id.remove();
        }

        let revealer = self.revealer.clone();
        let path_button = self.path_button.clone();
        let action = self.action.clone();
        let on_action = Rc::clone(&self.on_action);
        let reveal_path = Rc::clone(&self.reveal_path);
        let reveal_jobs = Rc::clone(&self.reveal_jobs);
        let hide_source = Rc::clone(&self.hide_source);
        let reached_by_key = Rc::clone(&self.reached_by_key);
        let pointer_at_show = Self::pointer_position(&self.revealer);
        let mut leaves_at = Instant::now() + dwell;
        let check = if interactive { TOAST_HOLD_CHECK } else { dwell };
        let source_id = glib::timeout_add_local(check, move || {
            // The reveal the user started from this toast can take longer than the dwell (the
            // portal deadline alone is longer). Hiding now would make the click look like it did
            // nothing and then open a folder from nowhere, so the toast stays until the result
            // replaces it (#658). Every reveal is bounded by its own deadlines.
            if reveal_jobs.is_awaiting() {
                return glib::ControlFlow::Continue;
            }
            if interactive {
                let now = Instant::now();
                if reached_by_key.get() || Self::is_under_pointer(&revealer, pointer_at_show) {
                    leaves_at = leaves_at.max(now + TOAST_DWELL);
                }
                if now < leaves_at {
                    return glib::ControlFlow::Continue;
                }
            }
            revealer.set_reveal_child(false);
            revealer.set_can_target(false);
            revealer.set_sensitive(false);
            path_button.set_visible(false);
            action.set_visible(false);
            on_action.borrow_mut().take();
            reveal_path.borrow_mut().take();
            hide_source.borrow_mut().take();
            glib::ControlFlow::Break
        });
        self.hide_source.borrow_mut().replace(source_id);
    }

    /// Whether the pointer came to the toast. One that rests where the toast appeared must not
    /// keep it over the film.
    fn is_under_pointer(revealer: &gtk::Revealer, pointer_at_show: Option<(f64, f64)>) -> bool {
        revealer.state_flags().contains(gtk::StateFlags::PRELIGHT)
            && Self::pointer_position(revealer) != pointer_at_show
    }

    fn pointer_position(revealer: &gtk::Revealer) -> Option<(f64, f64)> {
        pointer_over_window(revealer).map(|(x, y, _)| (x, y))
    }

    fn request_file_reveal(&self, path: PathBuf) {
        self.path_button.set_sensitive(false);
        if !self
            .reveal_jobs
            .request(path, FileRevealPurpose::MediaLocation)
        {
            self.path_button.set_sensitive(true);
            self.show("Still opening a file location");
        }
    }

    fn drain_file_reveal_jobs(&self) {
        for job in self.reveal_jobs.drain() {
            self.path_button.set_sensitive(true);
            match job.result {
                Ok(
                    FileRevealOutcome::ExactFile
                    | FileRevealOutcome::PortalDirectory
                    | FileRevealOutcome::ContainingFolder,
                ) => {
                    self.show("Opened file location");
                }
                Err(FileRevealError::MissingFile) => {
                    self.show(match job.purpose() {
                        FileRevealPurpose::Screenshot => "Screenshot no longer exists",
                        FileRevealPurpose::MediaLocation => "File no longer exists",
                    });
                }
                Err(FileRevealError::MissingParent | FileRevealError::LaunchFailed) => {
                    self.show("Couldn't open file location");
                }
            }
        }
    }
}

/// One seek hover frame, in memory: a frame of the file, or a YouTube storyboard cell (#1441).
#[derive(Clone, Debug, PartialEq)]
struct HoverFrame(glib::Bytes);

fn file_hover_frame() -> impl Fn(&Path, f64) -> Option<HoverFrame> + Send + 'static {
    let decode = thumbnails::hover_decoder();
    move |path, time| decode(path, time).map(|jpeg| HoverFrame(glib::Bytes::from_owned(jpeg)))
}

/// Decode a storyboard cell for the hover worker. The result never touches the
/// disk, so a Private Session hover leaves nothing behind.
fn storyboard_hover_frame(
    cells: &okp_session::storyboard_hover::StoryboardCells,
    timeline: &okp_core::youtube_storyboard_timeline::StoryboardTimeline,
    time: f64,
) -> Option<HoverFrame> {
    cells
        .decode(timeline, time)
        .map(|jpeg| HoverFrame(glib::Bytes::from_owned(jpeg)))
}

struct SeekHoverPreview {
    worker: SessionPreviewWorker<HoverFrame>,
    root: gtk::Fixed,
    content: gtk::Box,
    thumbnail: gtk::Picture,
    thumbnail_snapshot: RefCell<Option<HoverFrame>>,
    thumbnail_request_key: RefCell<Option<String>>,
    anchor: Cell<Option<(f64, f64)>>,
    time_label: gtk::Label,
    chapter_label: gtk::Label,
}

impl SeekHoverPreview {
    fn new() -> Self {
        let thumbnail = gtk::Picture::new();
        thumbnail.add_css_class("okp-seek-preview-thumb");
        thumbnail.set_size_request(144, 81);
        thumbnail.set_can_shrink(true);
        thumbnail.set_visible(false);

        let time_label = gtk::Label::new(Some("00:00"));
        time_label.add_css_class("okp-seek-preview-time");

        let chapter_label = gtk::Label::new(None);
        chapter_label.add_css_class("okp-seek-preview-chapter");
        chapter_label.set_ellipsize(pango::EllipsizeMode::End);
        chapter_label.set_max_width_chars(32);

        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.add_css_class("okp-seek-preview");
        content.set_can_target(false);
        content.set_visible(false);
        content.append(&thumbnail);
        content.append(&time_label);
        content.append(&chapter_label);

        let root = gtk::Fixed::new();
        root.set_hexpand(true);
        root.set_vexpand(true);
        root.set_halign(gtk::Align::Fill);
        root.set_valign(gtk::Align::Fill);
        root.set_can_target(false);
        root.put(&content, 0.0, 0.0);

        Self {
            worker: {
                let cells = okp_session::storyboard_hover::StoryboardCells::new();
                SessionPreviewWorker::with_hover_decoders(
                    Arc::new(|| {}),
                    file_hover_frame(),
                    move |timeline, time| storyboard_hover_frame(&cells, timeline, time),
                    okp_core::seek_preview::DEFAULT_CACHE_CAPACITY,
                )
            },
            root,
            content,
            thumbnail,
            thumbnail_snapshot: RefCell::new(None),
            thumbnail_request_key: RefCell::new(None),
            anchor: Cell::new(None),
            time_label,
            chapter_label,
        }
    }

    fn widget(&self) -> &gtk::Fixed {
        &self.root
    }

    fn show(
        &self,
        seek: &gtk::Scale,
        x: f64,
        time_label: &str,
        chapter_title: Option<&str>,
        thumbnail_key: Option<String>,
    ) {
        let width = seek.width().max(1);
        let x = x.clamp(0.0, f64::from(width));
        let key_changed = *self.thumbnail_request_key.borrow() != thumbnail_key;
        if key_changed {
            self.thumbnail.set_visible(false);
            self.thumbnail_snapshot.borrow_mut().take();
            if let Some(frame) = thumbnail_key
                .as_deref()
                .and_then(|key| self.worker.frame(key))
            {
                self.set_thumbnail(frame);
            }
            self.thumbnail_request_key.replace(thumbnail_key);
        }

        self.time_label.set_text(time_label);
        self.chapter_label
            .set_text(chapter_title.unwrap_or_default());
        self.chapter_label.set_visible(chapter_title.is_some());

        let Some(bounds) = seek.compute_bounds(&self.root) else {
            self.hide();
            return;
        };
        self.content.set_visible(true);
        self.anchor
            .set(Some((f64::from(bounds.x()) + x, f64::from(bounds.y()))));
        self.position_at_anchor();
    }

    fn set_thumbnail(&self, frame: HoverFrame) {
        let mut snapshot = self.thumbnail_snapshot.borrow_mut();
        if snapshot.as_ref() != Some(&frame) {
            match gdk::Texture::from_bytes(&frame.0) {
                Ok(texture) => self.thumbnail.set_paintable(Some(&texture)),
                Err(_) => {
                    snapshot.take();
                    self.thumbnail.set_visible(false);
                    return;
                }
            }
            *snapshot = Some(frame);
        }
        self.thumbnail.set_visible(true);
    }

    /// Follow the current hover source: the playing file, else the YouTube
    /// storyboard plan, else nothing (timecode and chapter only).
    fn sync_frames(&self, source: Option<okp_core::seek_preview::PreviewSource>) {
        if self.worker.set_hover_source(source).1 {
            self.thumbnail_snapshot.borrow_mut().take();
            self.hide();
        }
        for (key, _) in self.worker.drain_ready() {
            if self.thumbnail_request_key.borrow().as_deref() == Some(&key)
                && let Some(frame) = self.worker.frame(&key)
            {
                self.set_thumbnail(frame);
                self.position_at_anchor();
                if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
                    eprintln!("interaction: seek-thumbnail=shown");
                }
            }
        }
    }

    fn hide(&self) {
        self.worker.clear_hover();
        self.thumbnail_request_key.borrow_mut().take();
        self.thumbnail.set_visible(false);
        self.anchor.set(None);
        self.content.set_visible(false);
    }

    fn position_at_anchor(&self) {
        let Some((anchor_x, anchor_y)) = self.anchor.get() else {
            return;
        };
        let (_, width, _, _) = self.content.measure(gtk::Orientation::Horizontal, -1);
        let (_, height, _, _) = self.content.measure(gtk::Orientation::Vertical, width);
        let width = width.max(1);
        let height = height.max(1);
        let root_width = self.root.width().max(width + 28);
        let left = (anchor_x - f64::from(width) / 2.0)
            .clamp(14.0, f64::from((root_width - width - 14).max(14)));
        let top = (anchor_y - f64::from(height) - 10.0).max(8.0);
        self.root.move_(&self.content, left, top);
    }
}

impl Drop for SeekHoverPreview {
    fn drop(&mut self) {
        self.worker.shutdown_detached();
    }
}

#[derive(Clone, Default, PartialEq)]
struct SidePanelSnapshot {
    has_media: bool,
    current_file: Option<PathBuf>,
    current_url: Option<String>,
    current_title: Option<String>,
    playlist: Vec<PlaylistItem>,
    titled_queue: Option<okp_session::queue::QueueView>,
    queue_current: Option<usize>,
    queue_next: Option<usize>,
    // Embedded chapters as mpv reports them, for the thumbnail cache warm-up.
    chapters: Vec<Chapter>,
    // Known media duration, the length timeline marks are clamped to.
    duration: Option<f64>,
    // The Chapters panel as okp-session projects it. It carries the resolved current
    // chapter rather than the raw position, so the panel only re-renders when the
    // playhead crosses a chapter boundary, not on every poll tick.
    chapters_view: ChaptersView,
    ab_loop: AbLoopState,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct TimelineMark {
    time: f64,
    kind: TimelineMarkKind,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum TimelineMarkKind {
    Chapter,
    Interval,
    Bookmark,
    AbStart,
    AbEnd,
    AbLoop,
}

#[derive(Clone, Copy)]
enum SidePanelAction {
    None,
    Chapter(f64),
    Playlist(usize),
    AddBookmark,
    AddFiles,
    DetectChapters,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SidePanelMode {
    Chapters,
    UpNext,
}

#[cfg(test)]
const SIDE_PANEL_WIDTH: i32 = okp_core::shell_layout::SIDE_PANEL_MIN_WIDTH;
const SIDE_PANEL_TOP_INSET: i32 = 44;
const SIDE_PANEL_BOTTOM_INSET: i32 = 114;
const SIDE_PANEL_TRANSITION_MS: u32 = 250;

fn main() -> glib::ExitCode {
    // Before anything else: after a package manager replaces the file this
    // process was started from, the path can no longer be resolved from
    // `/proc/self/exe` (#707).
    record_startup_install();
    // `--install-appimage`: install the running AppImage without opening a window (#1332).
    if env::args_os()
        .skip(1)
        .eq([std::ffi::OsString::from("--install-appimage")])
    {
        return glib::ExitCode::from(
            u8::try_from(appimage_install::install_from_command_line()).unwrap_or(1),
        );
    }
    await_replaced_instance_shutdown(APP_APPLICATION_ID);
    configure_linux_renderer_environment();
    // `VelopackApp::build` collects `std::env::args()`, which panics on an argument that is
    // not valid UTF-8 (#1052). Velopack's hooks only run with the ASCII arguments Velopack
    // passes itself, so a launch with such an argument is the user's own open.
    if env::args_os().all(|arg| arg.to_str().is_some()) {
        VelopackApp::build().set_auto_apply_on_startup(false).run();
    }

    // The old instance can still own the bus name while its window is closed and
    // its workers finish. Keep the launching process (and its own arguments/cwd)
    // alive until it can open a fresh player or forward to another live one.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let result = run_player_application();
        if result != RETRY_CLOSING_PRIMARY {
            return result;
        }
        if Instant::now() >= deadline {
            eprintln!("Could not open the player: the previous instance is still closing");
            return glib::ExitCode::FAILURE;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

const RETRY_CLOSING_PRIMARY: glib::ExitCode = glib::ExitCode::new(75);

fn run_player_application() -> glib::ExitCode {
    let app = gtk::Application::builder()
        .application_id(APP_APPLICATION_ID)
        .flags(gtk::gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();

    let runtime = Rc::new(RefCell::new(None::<AppRuntime>));
    app.connect_command_line(move |app, command_line| {
        // Do not present the dying window or put a new request into its queue.
        // Presenting can even realize another engine before the scheduled quit.
        if let Some(runtime) = runtime.borrow().as_ref()
            && runtime.closing.started.get()
        {
            // A file launch supersedes the closed player's queue. Give the old process
            // its normal grace, then let the caller retry with its original arguments.
            // An updater's play-on permission is a request to restore the saved queue.
            if command_line.arguments().iter().skip(1).any(|arg| {
                !arg.as_encoded_bytes()
                    .starts_with(okp_core::play_on::ARGUMENT.as_bytes())
            }) {
                runtime.closing.explicit_open.set(true);
            }
            return RETRY_CLOSING_PRIMARY;
        }
        let args = command_line.arguments().into_iter().skip(1).collect();
        let cwd = command_line.cwd();
        let platform_data = command_line.platform_data();
        let startup_id = startup_id_from_platform_data(platform_data.as_ref());
        let launch = command_line_launch(args, cwd.as_deref(), startup_id);

        if let Some(runtime) = runtime.borrow().as_ref() {
            open_runtime_launch_args(runtime, launch);
        } else {
            runtime.replace(Some(build_window(app, launch)));
        }

        glib::ExitCode::SUCCESS
    });
    // Registration contacts the existing primary before forwarding any command.
    // It can disappear between those D-Bus calls while its shutdown completes.
    // Retrying here is safe: no launch has been delivered by this attempt yet.
    if let Err(error) = app.register(None::<&gtk::gio::Cancellable>) {
        if primary_has_gone(&error) {
            return RETRY_CLOSING_PRIMARY;
        }
        eprintln!("Could not register the player: {error}");
        return glib::ExitCode::FAILURE;
    }
    // run() unregisters the application, after which is_remote() is unavailable.
    let remote = app.is_remote();
    let result = run_with_os_args(&app);
    // The primary can also disconnect after registration, during forwarding.
    // Our command-line handler returns only success or retry, never failure.
    if remote && result == glib::ExitCode::FAILURE {
        RETRY_CLOSING_PRIMARY
    } else {
        result
    }
}

/// Whether a registration failed because the player that had the name is leaving. It takes
/// its object off the bus first and gives the name up after that, so for a moment the name
/// answers that there is no such object.
fn primary_has_gone(error: &glib::Error) -> bool {
    use gtk::gio::DBusError;
    [
        DBusError::NoReply,
        DBusError::ServiceUnknown,
        DBusError::NameHasNoOwner,
        DBusError::UnknownMethod,
        DBusError::UnknownObject,
        DBusError::UnknownInterface,
    ]
    .into_iter()
    .any(|gone| error.matches(gone))
}

/// Run `app` with the process's raw arguments. `ApplicationExtManual::run` collects
/// `std::env::args()`, which panics on an argument that is not valid UTF-8 before the
/// command-line handler, which keeps such paths, ever sees it (#1052).
fn run_with_os_args(app: &gtk::Application) -> glib::ExitCode {
    use glib::translate::ToGlibPtr;
    use std::os::unix::ffi::OsStrExt;

    // An argument never contains a NUL byte.
    let args: Vec<std::ffi::CString> = env::args_os()
        .map(|arg| std::ffi::CString::new(arg.as_bytes()).unwrap_or_default())
        .collect();
    let mut argv: Vec<*mut std::os::raw::c_char> = args
        .iter()
        .map(|arg| arg.as_ptr().cast_mut())
        .chain(std::iter::once(std::ptr::null_mut()))
        .collect();
    let application: &gtk::gio::Application = app.upcast_ref();
    // SAFETY: `argv` holds `args.len()` valid NUL-terminated strings plus a final null,
    // and `args` outlives the call; GLib only reads them (it may reorder the pointers).
    let code = unsafe {
        gtk::gio::ffi::g_application_run(
            application.to_glib_none().0,
            args.len() as i32,
            argv.as_mut_ptr(),
        )
    };
    glib::ExitCode::try_from(code).unwrap_or(glib::ExitCode::FAILURE)
}

#[derive(Clone, Copy)]
enum SubtitleAdjustment {
    Delay(f64),
    SetDelay(f64),
}

#[derive(Clone, Copy)]
enum SettingsNavIcon {
    Appearance,
    Playback,
    Subtitles,
    Video,
    Audio,
    Shortcuts,
    Integration,
    Updates,
    Advanced,
    About,
}

#[derive(Clone, Copy)]
enum WindowControlKind {
    Minimize,
    Maximize,
    Restore,
    Close,
}

#[derive(Clone)]
struct AboutSnapshot {
    version: String,
    package_version: String,
    channel: String,
    build: String,
    license: String,
    libmpv: String,
    ffmpeg: String,
    render_api: String,
    graphics: String,
    hwdec: String,
    os: String,
    gtk: String,
    cpu: String,
    install: String,
    /// What the shared lifecycle says about the running build, so About and the
    /// Updates page cannot disagree about which version is executing (#660).
    update_status: String,
    /// Honest build verdict for the diagnostics text: checked-and-equal,
    /// newer known, or not checked (#1421).
    build_status: String,
}

impl AboutSnapshot {
    /// Capture the fields that are available instantly (environment, GTK build,
    /// settings, and compile-time constants). Expensive metadata is loaded
    /// asynchronously so the Settings/About surface can map without blocking.
    fn capture_cheap(state: &Rc<RefCell<PlayerState>>) -> Self {
        let state = state.borrow();
        let hwdec = state.settings.hardware_decode_label().to_owned();
        let snapshot = Self {
            version: about_display_version(APP_BUILD_VERSION),
            package_version: APP_BUILD_VERSION.to_owned(),
            channel: about_display_channel(APP_BUILD_VERSION),
            build: APP_BUILD_SHA.to_owned(),
            license: "GPL-3.0-or-later".to_owned(),
            libmpv: "—".to_owned(),
            ffmpeg: "—".to_owned(),
            render_api: "libmpv render".to_owned(),
            graphics: "OpenGL · GTK GLArea".to_owned(),
            hwdec,
            os: "—".to_owned(),
            gtk: format!(
                "{}.{}.{}",
                gtk::major_version(),
                gtk::minor_version(),
                gtk::micro_version()
            ),
            cpu: env::consts::ARCH.to_owned(),
            install: "—".to_owned(),
            update_status: state.signed_appimage.as_ref().map_or_else(
                || state.linux_update.describe().about_message,
                |updates| updates.status(),
            ),
            build_status: if state.signed_appimage.is_some() {
                okp_core::update_lifecycle::VersionClaim::Unknown
            } else {
                state.linux_update.describe().claim
            }
            .build_status_label(),
        };
        if about::about_preview() {
            Self {
                version: "1.2.3".to_owned(),
                channel: "Preview".to_owned(),
                build: "0000000".to_owned(),
                gtk: "4.0.0".to_owned(),
                cpu: "x86_64".to_owned(),
                update_status: "Updates are disabled.".to_owned(),
                ..snapshot
            }
        } else {
            snapshot
        }
    }
}

/// The build this process is running, as this shell can report it.
///
/// Every Linux lane knows its full build string: it is compiled in, and the
/// package version never truncates it the way a Windows `Version` field does
/// (#694). So the running version is always [`ReportedVersion::complete`], and
/// [`UpdateState::RestartUnverified`] — the state for a restart whose outcome
/// the model cannot decide — is unreachable here. The shell still renders it
/// if it ever appears, rather than pattern-matching around it.
fn linux_running_version() -> ReportedVersion {
    ReportedVersion::complete(APP_BUILD_VERSION)
}

impl LinuxUpdateSession {
    /// A session for an install of `kind`, at the start of the shared
    /// lifecycle. An install a system tool owns outright — one that never
    /// discovers versions at all — starts by saying who updates it instead of
    /// offering a check.
    fn for_install_kind(kind: InstallKind) -> Self {
        let lifecycle = match UpdateLifecycle::managed_externally(kind, linux_running_version()) {
            Ok(lifecycle) => lifecycle,
            Err(_) => UpdateLifecycle::new(kind, linux_running_version()),
        };
        Self {
            lifecycle,
            payload: None,
        }
    }

    /// The session for a process that came up after a self-applied update.
    ///
    /// `pending` is the target recorded before the hand-off (see
    /// [`record_pending_restart`]). Core compares it against the version this
    /// process actually came up as, so a restart that silently came back on the
    /// old binary is reported as the failure it is instead of a success (#660).
    fn resumed(kind: InstallKind, pending: Option<String>) -> Self {
        let mut session = Self::for_install_kind(kind);
        if let Some(pending) = pending
            && let Ok(lifecycle) =
                UpdateLifecycle::resumed_after_restart(kind, linux_running_version(), pending)
        {
            session.lifecycle = lifecycle;
        }
        session
    }

    fn describe(&self) -> UpdatePresentation {
        self.lifecycle.describe()
    }

    fn install_kind(&self) -> InstallKind {
        self.lifecycle.install_kind()
    }

    /// Whether a download or an apply is in flight. Neither can be interrupted
    /// by a fresh check, and core refuses one from those states anyway.
    fn is_busy(&self) -> bool {
        matches!(
            self.lifecycle.state(),
            UpdateState::Downloading { .. } | UpdateState::Applying { .. }
        )
    }

    /// Whether the discovered offer is worth interrupting playback for. Derived
    /// from the shared state, never from what the surface happens to say.
    fn offer_surface_visible(&self) -> bool {
        match self.lifecycle.state() {
            UpdateState::Available { .. }
            | UpdateState::AvailableExternally { .. }
            // A published build this machine has no way to fetch is worth
            // interrupting for exactly once: it is the only place the user is
            // told why, and how to fix it (#725).
            | UpdateState::AvailableWithoutSource { .. }
            // Reachable in one command, which the user has to be told about
            // before they can take it (#726).
            | UpdateState::AvailableButSourceUnread { .. }
            | UpdateState::Downloading { .. }
            | UpdateState::ReadyToApply { .. }
            | UpdateState::Applying { .. }
            | UpdateState::RestartPending { .. }
            // A package manager moved the install on underneath this session
            // (#707): the player is running a build that is no longer the one
            // installed, which is worth saying over the video.
            | UpdateState::ReplacedOnDisk { .. }
            | UpdateState::Failed {
                target: Some(_), ..
            } => true,
            // A refresh keeps the offer it is refreshing on screen; a skipped
            // one was not on screen and does not appear because of a re-check.
            // The machine is current on the channel it subscribes to. That is
            // an up-to-date verdict, not an offer, and it never covers video.
            UpdateState::WithheldBySuite { .. } => false,
            UpdateState::Checking {
                carried: Some(carried),
            } => !matches!(carried, CarriedOffer::Skipped { .. }),
            // An unverifiable restart is settled by the check that follows it,
            // not by a banner over the video: the surface that can act on it is
            // the Updates page, whose own action is that check. On Linux the
            // state is unreachable anyway — see `linux_running_version`.
            UpdateState::RestartUnverified { .. }
            | UpdateState::Idle
            | UpdateState::Checking { carried: None }
            | UpdateState::UpToDate
            | UpdateState::Skipped { .. }
            | UpdateState::ManagedExternally { .. }
            | UpdateState::Running { .. }
            | UpdateState::Failed { target: None, .. } => false,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum IntegrationStatus {
    Good,
    Neutral,
    Warning,
    Bad,
}

impl IntegrationStatus {
    fn css_class(self) -> &'static str {
        match self {
            Self::Good => "is-good",
            Self::Neutral => "is-neutral",
            Self::Warning => "is-warning",
            Self::Bad => "is-bad",
        }
    }
}

#[derive(Clone, Debug)]
struct LinuxIntegrationSnapshot {
    desktop_entry_path: Option<PathBuf>,
    registered_key_mimes: usize,
    default_key_mimes: Option<usize>,
    uri_scheme: UriSchemeState,
    xdg_mime_available: bool,
    update_desktop_database_available: bool,
}

impl LinuxIntegrationSnapshot {
    /// Asks other programs, one after another: never on the window's thread.
    fn capture() -> Self {
        let desktop_entry_path = linux_desktop_entry_path();
        let desktop_entry = desktop_entry_path
            .as_ref()
            .and_then(|path| fs::read_to_string(path).ok());
        let registered_key_mimes = desktop_entry
            .as_deref()
            .map(count_registered_key_media_mimes)
            .unwrap_or_default();
        let xdg_mime = XdgMime::find();
        let default_key_mimes = xdg_mime.as_ref().and_then(|xdg_mime| {
            let count = count_default_key_media_mimes(xdg_mime);
            xdg_mime.unless_silent(count)
        });
        let uri_scheme = UriSchemeState::read(
            desktop_entry.as_deref(),
            mimeapps::user_config_home().as_deref(),
            xdg_mime.as_ref(),
        );

        Self {
            desktop_entry_path,
            registered_key_mimes,
            default_key_mimes,
            uri_scheme,
            xdg_mime_available: xdg_mime.is_some(),
            update_desktop_database_available: find_executable("update-desktop-database").is_some(),
        }
    }

    /// `xdg-mime` is installed, and did not answer in time.
    fn xdg_mime_is_silent(&self) -> bool {
        self.xdg_mime_available
            && (self.default_key_mimes.is_none() || self.uri_scheme.default.is_none())
    }
}

struct SettingsSubtitleSnapshot {
    has_media: bool,
    primary: String,
    secondary: String,
}

struct ShortcutEditorRow {
    action: ShortcutAction,
    default_chord: ShortcutChord,
    primary_chord: RefCell<ShortcutChord>,
    secondary_chord: RefCell<Option<ShortcutChord>>,
    container: gtk::Box,
    primary_chip: gtk::Button,
    primary_chip_label: gtk::Label,
    secondary_chip: gtk::Button,
    secondary_chip_label: gtk::Label,
    badge: gtk::Label,
    reset: gtk::Button,
}

/// Adapts the GDK keyval tables to the core shortcut model's key namespace: config tokens
/// beyond the portable set resolve exactly as the pre-extraction parser did
/// (`gdk::Key::from_name`, case-sensitive), and the canonical name comes back case-folded via
/// `to_lower()` so cased letter keysyms compare consistently with key events.
struct GdkKeyNames;

impl shortcuts::KeyNames for GdkKeyNames {
    fn canonicalize_extra(&self, token: &str) -> Option<String> {
        gdk::Key::from_name(token)
            .and_then(|key| key.to_lower().name())
            .map(Into::into)
    }
}

/// Up Next as `items` with `current` playing, for tests that start mid-playlist.
#[cfg(test)]
fn test_playlist(
    items: Vec<PlaylistItem>,
    current: Option<&PlaylistItem>,
    shuffle: bool,
) -> SessionPlaylist {
    Playlist::from_items(items, current, shuffle).into()
}

#[cfg(test)]
mod toast_hold_tests {
    use super::*;
    use crate::tests::{AppStylesheet, on_gtk_thread, settle_main_loop};

    /// A saved screenshot over a window that has another place for the focus.
    fn saved_screenshot() -> (gtk::Window, gtk::Button, StatusToast) {
        let window = gtk::Window::builder()
            .decorated(false)
            .default_width(640)
            .default_height(360)
            .build();
        let elsewhere = gtk::Button::with_label("Play");
        elsewhere.set_valign(gtk::Align::End);
        let toast = StatusToast::new();
        let root = gtk::Overlay::new();
        root.set_child(Some(&elsewhere));
        root.add_overlay(toast.widget());
        window.set_child(Some(&root));
        window.present();
        settle_main_loop(20);
        toast.show_saved_screenshot(Path::new("/pictures/frame.png"));
        settle_main_loop(20);
        (window, elsewhere, toast)
    }

    fn wait(time: Duration) {
        settle_main_loop(usize::try_from(time.as_millis() / 10).unwrap());
    }

    /// Longer than anything here takes, also on a busy computer.
    const LIMIT: Duration = Duration::from_secs(40);

    fn until(done: impl Fn() -> bool) -> bool {
        let since = Instant::now();
        while !done() {
            if since.elapsed() > LIMIT {
                return false;
            }
            settle_main_loop(1);
        }
        true
    }

    /// `held`: when the toast was held last, before what let it go.
    fn leaves_a_moment_later(toast: &StatusToast, held: Instant) {
        let left = until(|| !toast.revealer.reveals_child());
        assert!(left, "it stayed for good");
        let after = held.elapsed();
        assert!(
            after > TOAST_DWELL - 2 * TOAST_HOLD_CHECK,
            "it left at once, after {after:?}"
        );
    }

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn a_saved_screenshot_toast_stays_while_it_has_the_keyboard_focus() {
        on_gtk_thread(|| {
            let (window, elsewhere, toast) = saved_screenshot();
            assert!(toast.path_button.grab_focus());
            // As GTK does once the key that moved the focus is let go.
            window.set_focus_visible(true);
            wait(INTERACTIVE_TOAST_DWELL + Duration::from_secs(1));
            assert!(
                toast.revealer.reveals_child(),
                "the toast left under the keyboard focus"
            );
            let held = Instant::now();
            assert!(elsewhere.grab_focus());
            leaves_a_moment_later(&toast, held);
            window.destroy();
        });
    }

    /// Leaving the mini player hides the button the viewer pressed, which had the focus.
    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn a_focus_that_gtk_hands_to_the_toast_does_not_hold_it() {
        on_gtk_thread(|| {
            let (window, elsewhere, toast) = saved_screenshot();
            assert!(elsewhere.grab_focus());
            elsewhere.set_visible(false);
            settle_main_loop(20);
            assert!(
                toast.path_button.has_focus(),
                "nothing else takes the focus of a control that goes away"
            );
            wait(INTERACTIVE_TOAST_DWELL + Duration::from_secs(1));
            assert!(
                !toast.revealer.reveals_child(),
                "the toast stayed over the film for a focus nobody moved to it"
            );
            window.destroy();
        });
    }

    #[test]
    #[ignore = "needs an X display and xdotool; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn a_saved_screenshot_toast_stays_while_the_pointer_is_on_it() {
        fn xdotool(arguments: &[&str]) {
            let moved = Command::new("xdotool").args(arguments).status();
            assert!(moved.expect("xdotool runs").success());
            settle_main_loop(20);
        }

        on_gtk_thread(|| {
            let _css = AppStylesheet::install();
            let (window, _elsewhere, toast) = saved_screenshot();
            let bounds = toast.widget().compute_bounds(&window).expect("laid out");
            let (left, top) = window.surface_transform();
            let on_toast = (
                left + f64::from(bounds.x() + bounds.width() / 2.0),
                top + f64::from(bounds.y() + bounds.height() / 2.0),
            );
            let pointer = || StatusToast::pointer_position(&toast.revealer);
            // Without a window manager the window is in a corner or in the middle.
            for place in [["300", "200"], ["640", "500"]] {
                xdotool(&["mousemove", place[0], place[1]]);
                if pointer().is_some() {
                    break;
                }
            }
            let move_pointer_to = |(x, y): (f64, f64)| {
                let (from_x, from_y) = pointer().expect("the pointer is over the window");
                xdotool(&[
                    "mousemove_relative",
                    "--",
                    &format!("{:.0}", x - from_x),
                    &format!("{:.0}", y - from_y),
                ]);
            };
            let beside_toast = (on_toast.0, on_toast.1 + 150.0);

            let shown = || toast.revealer.reveals_child();
            let touched = || {
                let state = toast.revealer.state_flags();
                state.contains(gtk::StateFlags::PRELIGHT)
            };
            // The toast has gone by itself when the pointer took too long: show it again.
            let mut seen = Vec::new();
            loop {
                move_pointer_to(beside_toast);
                toast.show_saved_screenshot(Path::new("/pictures/frame.png"));
                let since = Instant::now();
                move_pointer_to(on_toast);
                until(|| touched() || !shown());
                if touched() && shown() {
                    break;
                }
                seen.push((since.elapsed(), pointer(), shown()));
                assert!(
                    seen.len() < 5,
                    "the pointer never came to the toast at {on_toast:?}: {seen:?}"
                );
            }
            wait(INTERACTIVE_TOAST_DWELL + Duration::from_secs(1));
            assert!(
                shown(),
                "the toast left under the pointer, which is at {:?}, on it: {}",
                pointer(),
                touched()
            );
            let held = Instant::now();
            move_pointer_to(beside_toast);
            leaves_a_moment_later(&toast, held);

            move_pointer_to(on_toast);
            let (x, y) = pointer().expect("the pointer is over the window");
            assert!(
                (x - on_toast.0).abs() < 2.0 && (y - on_toast.1).abs() < 2.0,
                "the pointer is at {x}, {y} and not at {on_toast:?}"
            );
            toast.show_saved_screenshot(Path::new("/pictures/next.png"));
            assert!(
                until(|| !shown()),
                "a pointer at rest kept the toast over the film"
            );
            window.destroy();
        });
    }
}

#[cfg(test)]
mod tests;
