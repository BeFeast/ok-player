//! Cross-platform persistence schema for application settings (EPIC #134, B9).
//!
//! This is the shared "truth" both shells consume: the Linux GTK store and the WinUI
//! settings service read and write the same canonical document (a later C-ABI projection
//! may replace the managed schema mirror without changing the bytes).
//! This module owns the schema and migration. Shells resolve profile paths, and
//! the portable Rust settings store handles file I/O.
//!
//! The canonical form is snake_case, sectioned, and versioned ([`SETTINGS_VERSION`]).
//! It is a superset of both current on-disk dialects, so migration never drops a
//! platform's state:
//!
//! - **Linux alpha dialect** — the snake_case document the GTK shell shipped
//!   (`{ "version": 1, "playback": {…}, "audio": {…}, … }`). It is a structural
//!   subset of the canonical form, so it upgrades in place (the new sections and
//!   Windows-only fields default to absent).
//! - **Windows dialect** — the PascalCase, flat document `OkPlayer.Core.AppSettings`
//!   serializes with System.Text.Json (`{ "Theme": …, "DefaultVolume": …,
//!   "SchemaVersion": 1 }`). It is remapped field by field.
//!
//! See `docs/core-compatibility.md` for the full migration story and the field map.

use serde::{Deserialize, Serialize};

/// Version stamped into the canonical document. Bumped from the Linux alpha `1` to
/// mark the unified cross-platform schema; a loaded `1` document upgrades to this.
pub const SETTINGS_VERSION: u32 = 2;

const HWDEC_OFF: &str = "no";
const HWDEC_AUTO_SAFE: &str = "auto-safe";

/// The canonical settings document. Every field a shell does not yet understand is
/// carried through untouched on save, so the shared schema can grow without either
/// shell losing the other's state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    pub version: u32,
    #[serde(default)]
    pub playback: PlaybackSettings,
    #[serde(default)]
    pub audio: AudioSettings,
    #[serde(default)]
    pub video: VideoSettings,
    #[serde(default, skip_serializing_if = "SubtitleSettings::is_empty")]
    pub subtitles: SubtitleSettings,
    #[serde(default, skip_serializing_if = "AppearanceSettings::is_empty")]
    pub appearance: AppearanceSettings,
    #[serde(default)]
    pub updates: UpdateSettings,
    #[serde(default)]
    pub advanced: AdvancedSettings,
    #[serde(default, skip_serializing_if = "ScreenshotSettings::is_empty")]
    pub screenshots: ScreenshotSettings,
    #[serde(default, skip_serializing_if = "PrivacySettings::is_empty")]
    pub privacy: PrivacySettings,
    #[serde(default)]
    pub online_video: OnlineVideoSettings,
    #[serde(default, skip_serializing_if = "IntegrationSettings::is_empty")]
    pub integration: IntegrationSettings,
    #[serde(default, skip_serializing_if = "LyricsSettings::is_empty")]
    pub lyrics: LyricsSettings,
    #[serde(default, skip_serializing_if = "RemoteControlSettings::is_empty")]
    pub remote_control: RemoteControlSettings,
    #[serde(default, skip_serializing_if = "JellyfinSettings::is_empty")]
    pub jellyfin: JellyfinSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: SETTINGS_VERSION,
            playback: PlaybackSettings::default(),
            audio: AudioSettings::default(),
            video: VideoSettings::default(),
            subtitles: SubtitleSettings::default(),
            appearance: AppearanceSettings::default(),
            updates: UpdateSettings::default(),
            advanced: AdvancedSettings::default(),
            screenshots: ScreenshotSettings::default(),
            privacy: PrivacySettings::default(),
            online_video: OnlineVideoSettings::default(),
            integration: IntegrationSettings::default(),
            lyrics: LyricsSettings::default(),
            remote_control: RemoteControlSettings::default(),
            jellyfin: JellyfinSettings::default(),
        }
    }
}

impl Settings {
    /// Load a settings document from raw JSON, migrating whichever on-disk dialect it
    /// is. Returns `None` for input that matches no known dialect (an unrecognized or
    /// unreadable file) so the shell can fall back to defaults, exactly as both shells
    /// already treat a corrupt file.
    pub fn load(raw: &str) -> Option<Self> {
        let value: serde_json::Value = serde_json::from_str(raw).ok()?;
        let object = value.as_object()?;
        // A lowercase `version` key is the Linux alpha / canonical marker; the Windows
        // document has no such key (its counterpart is PascalCase `SchemaVersion`).
        let is_native = object.contains_key("version");
        let is_windows = object.contains_key("SchemaVersion");

        if is_native {
            let mut settings: Settings = serde_json::from_value(value).ok()?;
            // Reject a document newer than we understand rather than silently
            // downgrading it; a `0` version is a malformed stamp.
            if settings.version == 0 || settings.version > SETTINGS_VERSION {
                return None;
            }
            settings.version = SETTINGS_VERSION;
            Some(settings)
        } else if is_windows {
            let windows: WindowsSettings = serde_json::from_value(value).ok()?;
            Some(windows.into_canonical())
        } else {
            None
        }
    }
}

/// Playback preferences. The first five fields are the Linux alpha set, `gapless` is
/// the shared reserved preference, and the last three are Windows-only defaults.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PlaybackSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_advance: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shuffle: Option<bool>,
    /// User preference reserved for an engine-managed playlist path. Shells must
    /// capability-gate this value before applying or exposing it as enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gapless: Option<bool>,
    /// Windows `DefaultSpeed` — the speed a newly opened file starts at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_speed: Option<f64>,
    /// Windows `SkipStep` — seconds the arrow keys seek.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_step_seconds: Option<i64>,
    /// Windows `HideControlsWhenPaused`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hide_controls_when_paused: Option<bool>,
}

/// Audio preferences.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normalization: Option<bool>,
    /// Force multichannel sources through mpv's stereo channel layout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downmix_surround_to_stereo: Option<bool>,
    /// mpv output device id; absent means the platform default (`auto`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// Preferred track language for files without an explicit track choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_language: Option<String>,
}

/// Video preferences. `hwdec` holds the mpv option string (`no` / `auto-safe`); the
/// four adjustments are the shared global picture controls used by both desktop shells.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct VideoSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hwdec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brightness: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contrast: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saturation: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gamma: Option<f64>,
}

/// Default-subtitle presentation and selection policy shared by both desktop shells.
/// Shells additionally store per-file overrides in history; these values remain the defaults
/// for new media and own global position/style.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SubtitleSettings {
    /// Windows `SubtitleScale` — size multiplier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<f64>,
    /// Windows `SubtitlePosition` — `sub-pos` (100 = bottom, lower = higher).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<i64>,
    /// Windows `SubtitleStyle` — appearance preset key (see [`crate::subtitle_style`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
    /// Preferred subtitle language(s) passed to mpv `slang` (comma-separated ISO codes);
    /// absent means that only the last choice counts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_language: Option<String>,
    /// The language of the subtitles that the viewer chose last, or `off`
    /// (see [`crate::hand_picked_tracks::LastSubtitle`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_choice: Option<String>,
    /// Whether same-stem and tagged external sidecar subtitles load automatically.
    /// Absent means enabled (the default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_load_external: Option<bool>,
}

impl SubtitleSettings {
    fn is_empty(&self) -> bool {
        self.scale.is_none()
            && self.position.is_none()
            && self.style.is_none()
            && self.default_language.is_none()
            && self.last_choice.is_none()
            && self.auto_load_external.is_none()
    }
}

/// Appearance preferences shared by the desktop shells.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AppearanceSettings {
    /// Desktop theme — `Light` / `Dark` / `Auto`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    /// Windows `AccentSource` — `System` / `OkTeal`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accent_source: Option<String>,
    /// Opt-in OK Player appearance palette — `BeFeast` (default), `Riviera`,
    /// `AzureLight`, `Scope`, or `Auto`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub palette: Option<String>,
    /// Last chosen light palette used when `palette` is `Auto`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub light_palette: Option<String>,
    /// Last chosen dark palette used when `palette` is `Auto`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dark_palette: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppearancePalette {
    #[default]
    BeFeast,
    Riviera,
    AzureLight,
    Scope,
    /// Built from the colours of the active desktop theme.
    Desktop,
    Auto,
}

impl AppearancePalette {
    pub fn from_setting(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some(value) if value.eq_ignore_ascii_case("Riviera") => Self::Riviera,
            Some(value)
                if value.eq_ignore_ascii_case("AzureLight")
                    || value.eq_ignore_ascii_case("Azure Light")
                    || value.eq_ignore_ascii_case("azure_light")
                    || value.eq_ignore_ascii_case("azure") =>
            {
                Self::AzureLight
            }
            Some(value) if value.eq_ignore_ascii_case("Scope") => Self::Scope,
            Some(value) if value.eq_ignore_ascii_case("Desktop") => Self::Desktop,
            Some(value) if value.eq_ignore_ascii_case("Auto") => Self::Auto,
            _ => Self::BeFeast,
        }
    }

    pub const fn as_setting(self) -> &'static str {
        match self {
            Self::BeFeast => "BeFeast",
            Self::Riviera => "Riviera",
            Self::AzureLight => "AzureLight",
            Self::Scope => "Scope",
            Self::Desktop => "Desktop",
            Self::Auto => "Auto",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::BeFeast => "BeFeast",
            Self::Riviera => "Riviera",
            Self::AzureLight => "Azure Light",
            Self::Scope => "Scope",
            Self::Desktop => "Desktop",
            Self::Auto => "Auto",
        }
    }
}

/// Concrete palette resolved for rendering.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ResolvedPalette {
    BeFeastLight,
    #[default]
    BeFeastDark,
    Riviera,
    AzureLight,
    Scope,
    DesktopLight,
    DesktopDark,
}

impl ResolvedPalette {
    pub const fn is_dark(self) -> bool {
        matches!(self, Self::BeFeastDark | Self::Scope | Self::DesktopDark)
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::BeFeastLight | Self::BeFeastDark => "BeFeast",
            Self::Riviera => "Riviera",
            Self::AzureLight => "Azure Light",
            Self::Scope => "Scope",
            Self::DesktopLight | Self::DesktopDark => "Desktop",
        }
    }

    pub const fn accent_label(self) -> &'static str {
        match self {
            Self::BeFeastLight | Self::BeFeastDark => "BeFeast blue",
            Self::Riviera => "Riviera teal",
            Self::AzureLight => "Azure blue",
            Self::Scope => "Scope apricot",
            Self::DesktopLight | Self::DesktopDark => "From your desktop theme",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ResolvedAppearance {
    pub light_palette: ResolvedPalette,
    pub dark_palette: ResolvedPalette,
    pub active: ResolvedPalette,
}

impl ResolvedAppearance {
    pub const fn is_dark(self) -> bool {
        self.active.is_dark()
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppearanceTheme {
    Light,
    Dark,
    #[default]
    Auto,
}

impl AppearanceTheme {
    pub fn from_setting(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some(value) if value.eq_ignore_ascii_case("Light") => Self::Light,
            Some(value) if value.eq_ignore_ascii_case("Dark") => Self::Dark,
            _ => Self::Auto,
        }
    }

    pub const fn as_setting(self) -> &'static str {
        match self {
            Self::Light => "Light",
            Self::Dark => "Dark",
            Self::Auto => "Auto",
        }
    }
}

impl AppearanceSettings {
    fn is_empty(&self) -> bool {
        self.theme.is_none()
            && self.accent_source.is_none()
            && self.palette.is_none()
            && self.light_palette.is_none()
            && self.dark_palette.is_none()
    }
}

/// Which update channel an install discovers builds from. `Public` is the
/// default: it discovers the public beta/stable feed and its user behavior is
/// unchanged. `Candidate` is an *explicit* opt-in for QA installs that follow the
/// rolling Linux candidate channel (issue #339); a default install never selects
/// it, so the public feed stays byte-for-byte the fleet's only source.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UpdateChannel {
    #[default]
    Public,
    Candidate,
}

/// Update-check preference. Always serialized (matching both shells), default on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UpdateSettings {
    #[serde(default = "default_auto_check")]
    pub auto_check: bool,
    /// Discovery channel; absent in older files, which load as `Public` so no
    /// existing install is silently moved off the public feed.
    #[serde(default)]
    pub channel: UpdateChannel,
    /// Exact versions the user skipped, isolated by discovery channel. A skip
    /// suppresses only the matching version; a newer version is offered
    /// normally. Empty channel entries stay out of the human-readable JSON.
    #[serde(default, skip_serializing_if = "SkippedUpdateVersions::is_empty")]
    pub skipped_versions: SkippedUpdateVersions,
}

impl Default for UpdateSettings {
    fn default() -> Self {
        Self {
            auto_check: default_auto_check(),
            channel: UpdateChannel::default(),
            skipped_versions: SkippedUpdateVersions::default(),
        }
    }
}

/// Per-channel exact-version update suppression. Public and rolling candidate
/// installs never share a skip slot.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SkippedUpdateVersions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate: Option<String>,
}

impl SkippedUpdateVersions {
    pub fn version(&self, channel: UpdateChannel) -> Option<&str> {
        match channel {
            UpdateChannel::Public => self.public.as_deref(),
            UpdateChannel::Candidate => self.candidate.as_deref(),
        }
    }

    pub fn set(&mut self, channel: UpdateChannel, version: Option<String>) {
        match channel {
            UpdateChannel::Public => self.public = version,
            UpdateChannel::Candidate => self.candidate = version,
        }
    }

    pub fn is_skipped(&self, channel: UpdateChannel, version: &str) -> bool {
        self.version(channel) == Some(version)
    }

    fn is_empty(&self) -> bool {
        self.public.is_none() && self.candidate.is_none()
    }
}

/// Power-user escape hatches. `mpv_conf` is the raw mpv.conf text; on Windows this
/// lives in a separate `mpv.conf` file, so migrating Windows settings leaves it empty.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AdvancedSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mpv_conf: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keybindings: Option<String>,
}

/// Screenshot capture preferences shared by desktop shells. The directory is a
/// platform path string; each shell resolves and validates it before filesystem IO.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ScreenshotSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<ScreenshotFormat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory: Option<String>,
}

impl ScreenshotSettings {
    fn is_empty(&self) -> bool {
        self.format.is_none() && self.directory.is_none()
    }
}

/// Formats supported by mpv screenshot capture and the GTK clipboard loader.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScreenshotFormat {
    Jpeg,
    Webp,
    #[default]
    #[serde(other)]
    Png,
}

impl ScreenshotFormat {
    pub const ALL: [Self; 3] = [Self::Png, Self::Jpeg, Self::Webp];

    pub const fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::Webp => "WebP",
        }
    }
}

/// The supported watch-history retention windows. The persisted schema keeps the
/// cross-shell integer encoding (`0` = forever), while shells render these fixed
/// choices natively.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryRetention {
    #[default]
    Forever,
    #[serde(rename = "days_7")]
    Days7,
    #[serde(rename = "days_30")]
    Days30,
    #[serde(rename = "days_90")]
    Days90,
    #[serde(rename = "days_365")]
    Days365,
}

impl HistoryRetention {
    pub const ALL: [Self; 5] = [
        Self::Forever,
        Self::Days7,
        Self::Days30,
        Self::Days90,
        Self::Days365,
    ];

    pub const fn days(self) -> i64 {
        match self {
            Self::Forever => 0,
            Self::Days7 => 7,
            Self::Days30 => 30,
            Self::Days90 => 90,
            Self::Days365 => 365,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Forever => "Forever",
            Self::Days7 => "7 days",
            Self::Days30 => "30 days",
            Self::Days90 => "90 days",
            Self::Days365 => "365 days",
        }
    }

    /// Unknown or invalid stored values fall back to the non-destructive default:
    /// keep history forever.
    pub const fn from_days(days: Option<i64>) -> Self {
        match days {
            Some(7) => Self::Days7,
            Some(30) => Self::Days30,
            Some(90) => Self::Days90,
            Some(365) => Self::Days365,
            _ => Self::Forever,
        }
    }
}

/// Watch-history privacy preferences shared by both desktop shells.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrivacySettings {
    /// Prune history older than N days; 0 = keep forever.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_retention_days: Option<i64>,
}

impl PrivacySettings {
    fn is_empty(&self) -> bool {
        self.history_retention_days.is_none()
    }
}

/// Opt-in cookie source for YouTube bot-check / sign-in recovery on shells
/// without an embedded web view (e.g. Linux GTK, #1264). Defaults to `Off`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum YoutubeCookiesSource {
    /// Pass `--cookies-from-browser <browser>` to `yt-dlp`.
    Browser,
    /// Read YouTube/Google cookies from a user-selected Netscape `cookies.txt` file.
    File,
    /// Never read browser profiles or cookie files.
    #[default]
    #[serde(other)]
    Off,
}

/// Online-video preferences shared by desktop shells.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OnlineVideoSettings {
    /// Keep a complete local replay of eligible public on-demand videos.
    #[serde(default = "default_replay_cache_enabled")]
    pub replay_cache_enabled: bool,
    /// Optional byte budget override for completed cached replays; absent uses the 5 GiB default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay_cache_max_bytes: Option<u64>,
    /// Explicit opt-in cookie source for YouTube recovery; absent means `Off`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub youtube_cookies_source: Option<YoutubeCookiesSource>,
    /// Browser name (or `browser:profile`) used when `youtube_cookies_source` is `Browser`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub youtube_cookies_browser: Option<String>,
    /// Path to a Netscape `cookies.txt` file used when `youtube_cookies_source` is `File`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub youtube_cookies_file: Option<String>,
}

impl Default for OnlineVideoSettings {
    fn default() -> Self {
        Self {
            replay_cache_enabled: default_replay_cache_enabled(),
            replay_cache_max_bytes: None,
            youtube_cookies_source: None,
            youtube_cookies_browser: None,
            youtube_cookies_file: None,
        }
    }
}

const fn default_replay_cache_enabled() -> bool {
    true
}

/// Desktop-integration state a shell has to remember across runs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct IntegrationSettings {
    /// OK Player should become the default handler for `ok-player://` links again when the user
    /// turns link handling back on. Set when turning handling off removed OK Player as the
    /// scheme's default, or when the user chose Make Default while handling was off (#850).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore_uri_scheme_default: Option<bool>,
    /// Whether this shell accepts inbound `ok-player://` links. Absent means enabled (the
    /// default), keeping existing settings files byte-identical until explicitly toggled off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle_uri_scheme: Option<bool>,
}

impl IntegrationSettings {
    fn is_empty(&self) -> bool {
        self.restore_uri_scheme_default.is_none() && self.handle_uri_scheme.is_none()
    }
}

fn default_auto_check() -> bool {
    true
}

/// Deserialization shape for the Windows `AppSettings` document: flat, PascalCase, all
/// fields optional so a partial or older file still loads. Converted to the canonical
/// [`Settings`] by [`WindowsSettings::into_canonical`].
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct WindowsSettings {
    theme: Option<String>,
    accent_source: Option<String>,
    resume_playback: Option<bool>,
    hide_controls_when_paused: Option<bool>,
    default_speed: Option<f64>,
    skip_step: Option<i64>,
    hardware_decoding: Option<bool>,
    default_volume: Option<i64>,
    audio_normalization: Option<bool>,
    audio_device: Option<String>,
    subtitle_scale: Option<f64>,
    subtitle_position: Option<i64>,
    subtitle_style: Option<String>,
    history_retention_days: Option<i64>,
    auto_check_updates: Option<bool>,
}

impl WindowsSettings {
    fn into_canonical(self) -> Settings {
        Settings {
            version: SETTINGS_VERSION,
            playback: PlaybackSettings {
                volume: self.default_volume.map(|volume| volume as f64),
                resume: self.resume_playback,
                auto_advance: None,
                repeat: None,
                shuffle: None,
                gapless: None,
                default_speed: self.default_speed,
                skip_step_seconds: self.skip_step,
                hide_controls_when_paused: self.hide_controls_when_paused,
            },
            audio: AudioSettings {
                normalization: self.audio_normalization,
                downmix_surround_to_stereo: None,
                // Windows uses "" for "device not remembered"; the canonical form uses
                // absent, matching the Linux `auto` convention.
                device: self.audio_device.filter(|device| !device.is_empty()),
                preferred_language: None,
            },
            video: VideoSettings {
                hwdec: self.hardware_decoding.map(|on| hwdec_option(on).to_owned()),
                brightness: None,
                contrast: None,
                saturation: None,
                gamma: None,
            },
            subtitles: SubtitleSettings {
                scale: self.subtitle_scale,
                position: self.subtitle_position,
                style: self.subtitle_style,
                default_language: None,
                last_choice: None,
                auto_load_external: None,
            },
            appearance: AppearanceSettings {
                theme: self.theme,
                accent_source: self.accent_source,
                palette: None,
                light_palette: None,
                dark_palette: None,
            },
            updates: UpdateSettings {
                auto_check: self.auto_check_updates.unwrap_or_else(default_auto_check),
                // Windows has no candidate channel; migrated installs stay public.
                channel: UpdateChannel::Public,
                skipped_versions: SkippedUpdateVersions::default(),
            },
            advanced: AdvancedSettings::default(),
            screenshots: ScreenshotSettings::default(),
            privacy: PrivacySettings {
                history_retention_days: self.history_retention_days,
            },
            online_video: OnlineVideoSettings::default(),
            integration: IntegrationSettings::default(),
            lyrics: LyricsSettings::default(),
            remote_control: RemoteControlSettings::default(),
            jellyfin: JellyfinSettings::default(),
        }
    }
}

/// Optional lyrics lookup preferences. Absent by default so existing settings
/// files stay byte-identical until configured.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LyricsSettings {
    /// Custom LRCLIB base URL (defaults to `https://lrclib.net` when absent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lrclib_base_url: Option<String>,
    /// Base URL of the self-hosted karaoke (stem separation) service; blank or
    /// absent means karaoke is not set up. No default host ships in the app.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub karaoke_service_url: Option<String>,
    /// Optional bearer token for the karaoke service (not needed on a trusted LAN).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub karaoke_service_token: Option<String>,
    /// Vocal blend level in karaoke, percent (0 = pure instrumental, the default when absent).
    /// One global level, not per file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub karaoke_vocal_level: Option<u8>,
}

impl LyricsSettings {
    fn is_empty(&self) -> bool {
        self.lrclib_base_url.is_none()
            && self.karaoke_service_url.is_none()
            && self.karaoke_service_token.is_none()
            && self.karaoke_vocal_level.is_none()
    }
}

/// Control from a paired phone ([`crate::remote`]). Off until the user turns it on.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RemoteControlSettings {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub enabled: bool,
    /// The name phones show for this player; absent means the computer's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl RemoteControlSettings {
    fn is_empty(&self) -> bool {
        !self.enabled && self.name.is_none()
    }
}

/// What the viewer chose about the libraries of their Jellyfin server.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct JellyfinSettings {
    /// The libraries marked as adult, by id. They are shown only with "Show adult content".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub adult_libraries: Vec<String>,
    /// The library of music is shown as a shelf of covers instead of a list.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub music_as_collection: bool,
}

impl JellyfinSettings {
    fn is_empty(&self) -> bool {
        self.adult_libraries.is_empty() && !self.music_as_collection
    }
}

/// The mpv `hwdec` option string for a hardware-decoding toggle, the encoding both
/// shells persist (`auto-safe` on, `no` off).
fn hwdec_option(enabled: bool) -> &'static str {
    if enabled { HWDEC_AUTO_SAFE } else { HWDEC_OFF }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_stamps_the_current_version() {
        assert_eq!(Settings::default().version, SETTINGS_VERSION);
        assert!(Settings::default().updates.auto_check);
        // A default install is on the public channel; enrollment is explicit.
        assert_eq!(Settings::default().updates.channel, UpdateChannel::Public);
        assert!(Settings::default().online_video.replay_cache_enabled);
    }

    #[test]
    fn history_retention_accepts_only_the_shared_choices() {
        assert_eq!(HistoryRetention::from_days(None), HistoryRetention::Forever);
        assert_eq!(
            HistoryRetention::from_days(Some(0)),
            HistoryRetention::Forever
        );
        assert_eq!(
            HistoryRetention::from_days(Some(7)),
            HistoryRetention::Days7
        );
        assert_eq!(
            HistoryRetention::from_days(Some(30)),
            HistoryRetention::Days30
        );
        assert_eq!(
            HistoryRetention::from_days(Some(90)),
            HistoryRetention::Days90
        );
        assert_eq!(
            HistoryRetention::from_days(Some(365)),
            HistoryRetention::Days365
        );
        assert_eq!(
            HistoryRetention::from_days(Some(14)),
            HistoryRetention::Forever
        );
        assert_eq!(HistoryRetention::Days365.label(), "365 days");
        assert_eq!(
            serde_json::to_string(&HistoryRetention::ALL).unwrap(),
            r#"["forever","days_7","days_30","days_90","days_365"]"#
        );
        assert_eq!(
            serde_json::from_str::<Vec<HistoryRetention>>(
                r#"["forever","days_7","days_30","days_90","days_365"]"#
            )
            .unwrap(),
            HistoryRetention::ALL
        );
    }

    #[test]
    fn update_channel_absent_in_older_files_loads_as_public() {
        let updates: UpdateSettings =
            serde_json::from_str(r#"{"auto_check":true}"#).expect("older files omit channel");
        assert_eq!(updates.channel, UpdateChannel::Public);
        let enrolled: UpdateSettings =
            serde_json::from_str(r#"{"auto_check":true,"channel":"candidate"}"#)
                .expect("channel round-trips");
        assert_eq!(enrolled.channel, UpdateChannel::Candidate);
    }

    #[test]
    fn skipped_update_versions_round_trip_per_channel() {
        let mut settings = Settings::default();
        settings
            .updates
            .skipped_versions
            .set(UpdateChannel::Public, Some("0.11.0-beta.2".to_owned()));
        settings.updates.skipped_versions.set(
            UpdateChannel::Candidate,
            Some("0.11.0-beta.2.41".to_owned()),
        );

        let json = serde_json::to_string_pretty(&settings).expect("settings should serialize");
        let loaded = Settings::load(&json).expect("settings should reload");

        assert_eq!(
            loaded
                .updates
                .skipped_versions
                .version(UpdateChannel::Public),
            Some("0.11.0-beta.2")
        );
        assert_eq!(
            loaded
                .updates
                .skipped_versions
                .version(UpdateChannel::Candidate),
            Some("0.11.0-beta.2.41")
        );
    }

    #[test]
    fn uri_scheme_restore_flag_round_trips_and_is_omitted_by_default() {
        let default_json =
            serde_json::to_value(Settings::default()).expect("settings should serialize");
        assert!(
            default_json.get("integration").is_none(),
            "a default document carries no integration section: {default_json}"
        );
        assert_eq!(
            Settings::load(r#"{"version": 2}"#)
                .expect("older canonical settings should load")
                .integration
                .restore_uri_scheme_default,
            None
        );

        let mut settings = Settings::default();
        settings.integration.restore_uri_scheme_default = Some(true);
        let json = serde_json::to_string_pretty(&settings).expect("settings should serialize");
        let loaded = Settings::load(&json).expect("settings should reload");
        assert_eq!(loaded.integration.restore_uri_scheme_default, Some(true));
    }

    #[test]
    fn older_settings_without_skip_state_load_with_empty_channel_slots() {
        let settings = Settings::load(
            r#"{
                "version": 2,
                "updates": { "auto_check": true, "channel": "candidate" }
            }"#,
        )
        .expect("older canonical settings should load");

        assert!(
            settings
                .updates
                .skipped_versions
                .version(UpdateChannel::Public)
                .is_none()
        );
        assert!(
            settings
                .updates
                .skipped_versions
                .version(UpdateChannel::Candidate)
                .is_none()
        );
    }

    #[test]
    fn appearance_theme_parses_cross_shell_values() {
        assert_eq!(
            AppearanceTheme::from_setting(Some("Light")),
            AppearanceTheme::Light
        );
        assert_eq!(
            AppearanceTheme::from_setting(Some("dark")),
            AppearanceTheme::Dark
        );
        assert_eq!(
            AppearanceTheme::from_setting(Some("Auto")),
            AppearanceTheme::Auto
        );
        assert_eq!(
            AppearanceTheme::from_setting(Some("unknown")),
            AppearanceTheme::Auto
        );
        assert_eq!(AppearanceTheme::from_setting(None), AppearanceTheme::Auto);
        assert_eq!(AppearanceTheme::Light.as_setting(), "Light");
        assert_eq!(AppearanceTheme::Auto.as_setting(), "Auto");
    }

    #[test]
    fn load_rejects_unrecognized_input() {
        assert!(Settings::load("not json").is_none());
        assert!(Settings::load("[]").is_none());
        assert!(Settings::load("{}").is_none());
        assert!(Settings::load("42").is_none());
    }

    // ---- Linux alpha (snake_case) dialect ----

    #[test]
    fn migrates_linux_alpha_document_in_place() {
        // A representative Linux alpha settings.json (version 1, snake_case sections).
        let raw = r#"{
            "version": 1,
            "playback": { "volume": 80.0, "resume": false, "repeat": "all", "shuffle": true },
            "audio": { "normalization": true, "device": "pulse/device" },
            "video": { "hwdec": "auto-safe", "brightness": 12.0 },
            "updates": { "auto_check": false },
            "advanced": { "mpv_conf": "profile=gpu-hq\n", "keybindings": "play-pause=P\n" }
        }"#;

        let settings = Settings::load(raw).expect("linux alpha document should load");

        assert_eq!(settings.version, SETTINGS_VERSION);
        assert_eq!(settings.playback.volume, Some(80.0));
        assert_eq!(settings.playback.resume, Some(false));
        assert_eq!(settings.playback.repeat.as_deref(), Some("all"));
        assert_eq!(settings.playback.shuffle, Some(true));
        assert_eq!(settings.audio.normalization, Some(true));
        assert_eq!(settings.audio.device.as_deref(), Some("pulse/device"));
        assert_eq!(settings.video.hwdec.as_deref(), Some("auto-safe"));
        assert_eq!(settings.video.brightness, Some(12.0));
        assert!(!settings.updates.auto_check);
        assert_eq!(
            settings.advanced.mpv_conf.as_deref(),
            Some("profile=gpu-hq\n")
        );
        assert_eq!(
            settings.advanced.keybindings.as_deref(),
            Some("play-pause=P\n")
        );
        // Sections the alpha document never carried default to absent.
        assert!(settings.subtitles.is_empty());
        assert!(settings.appearance.is_empty());
        assert!(settings.screenshots.is_empty());
        assert!(settings.privacy.is_empty());
        assert!(settings.online_video.replay_cache_enabled);
    }

    /// The names in the files the viewers have. A setting under another name would be lost.
    #[test]
    fn every_setting_keeps_its_name_in_the_file() {
        let stored = serde_json::json!({
            "version": 2,
            "playback": {
                "volume": 55.0, "resume": false, "auto_advance": false, "repeat": "all",
                "shuffle": true, "gapless": true, "default_speed": 1.25,
                "skip_step_seconds": 15, "hide_controls_when_paused": false
            },
            "audio": {
                "normalization": true, "downmix_surround_to_stereo": true,
                "device": "pulse/device", "preferred_language": "eng"
            },
            "video": {
                "hwdec": "no", "brightness": 1.0, "contrast": 2.0, "saturation": 3.0,
                "gamma": 4.0
            },
            "subtitles": {
                "scale": 1.4, "position": 90, "style": "Contrast", "default_language": "ru",
                "auto_load_external": false
            },
            "appearance": {
                "theme": "Dark", "accent_source": "System", "palette": "Auto",
                "light_palette": "Riviera", "dark_palette": "Scope"
            },
            "updates": {
                "auto_check": false, "channel": "candidate",
                "skipped_versions": { "public": "0.11.0", "candidate": "0.11.0-beta.2.41" }
            },
            "advanced": { "mpv_conf": "profile=gpu-hq", "keybindings": "play-pause=P" },
            "screenshots": { "format": "webp", "directory": "/captures" },
            "privacy": { "history_retention_days": 30 },
            "online_video": {
                "replay_cache_enabled": false, "replay_cache_max_bytes": 2_147_483_648_u64,
                "youtube_cookies_source": "file", "youtube_cookies_browser": "firefox",
                "youtube_cookies_file": "/cookies.txt"
            },
            "integration": { "restore_uri_scheme_default": true, "handle_uri_scheme": false },
            "lyrics": {
                "lrclib_base_url": "https://lyrics.example",
                "karaoke_service_url": "https://karaoke.example",
                "karaoke_service_token": "token", "karaoke_vocal_level": 40
            },
            "remote_control": { "enabled": true, "name": "Living room" }
        });
        let settings = Settings::load(&stored.to_string()).expect("a stored document loads");
        assert_eq!(serde_json::to_value(settings).expect("serialize"), stored);
    }

    #[test]
    fn a_canonical_document_round_trips() {
        // Every field is named and none is at its default: a new field has to be added
        // here, and one that is not saved is found.
        let text = |value: &str| Some(value.to_owned());
        let settings = Settings {
            version: SETTINGS_VERSION,
            playback: PlaybackSettings {
                volume: Some(55.0),
                resume: Some(false),
                auto_advance: Some(false),
                repeat: text("all"),
                shuffle: Some(true),
                gapless: Some(true),
                default_speed: Some(1.25),
                skip_step_seconds: Some(15),
                hide_controls_when_paused: Some(false),
            },
            audio: AudioSettings {
                normalization: Some(true),
                downmix_surround_to_stereo: Some(true),
                device: text("pulse/device"),
                preferred_language: text("eng"),
            },
            video: VideoSettings {
                hwdec: text("no"),
                brightness: Some(1.0),
                contrast: Some(2.0),
                saturation: Some(3.0),
                gamma: Some(4.0),
            },
            subtitles: SubtitleSettings {
                scale: Some(1.4),
                position: Some(90),
                style: text("Contrast"),
                default_language: text("ru"),
                last_choice: text("he"),
                auto_load_external: Some(false),
            },
            appearance: AppearanceSettings {
                theme: text("Dark"),
                accent_source: text("System"),
                palette: text("Auto"),
                light_palette: text("Riviera"),
                dark_palette: text("Scope"),
            },
            updates: UpdateSettings {
                auto_check: false,
                channel: UpdateChannel::Candidate,
                skipped_versions: SkippedUpdateVersions {
                    public: text("0.11.0"),
                    candidate: text("0.11.0-beta.2.41"),
                },
            },
            advanced: AdvancedSettings {
                mpv_conf: text("profile=gpu-hq"),
                keybindings: text("play-pause=P"),
            },
            screenshots: ScreenshotSettings {
                format: Some(ScreenshotFormat::Webp),
                directory: text("/captures"),
            },
            privacy: PrivacySettings {
                history_retention_days: Some(30),
            },
            online_video: OnlineVideoSettings {
                replay_cache_enabled: false,
                replay_cache_max_bytes: Some(2 << 30),
                youtube_cookies_source: Some(YoutubeCookiesSource::File),
                youtube_cookies_browser: text("firefox"),
                youtube_cookies_file: text("/cookies.txt"),
            },
            integration: IntegrationSettings {
                restore_uri_scheme_default: Some(true),
                handle_uri_scheme: Some(false),
            },
            lyrics: LyricsSettings {
                lrclib_base_url: text("https://lyrics.example"),
                karaoke_service_url: text("https://karaoke.example"),
                karaoke_service_token: text("token"),
                karaoke_vocal_level: Some(40),
            },
            remote_control: RemoteControlSettings {
                enabled: true,
                name: text("Living room"),
            },
            jellyfin: JellyfinSettings {
                adult_libraries: vec!["00000000000000000000000000000906".to_owned()],
                music_as_collection: true,
            },
        };

        let json = serde_json::to_string(&settings).expect("serialize");
        let restored = Settings::load(&json).expect("canonical document should load");

        assert_eq!(restored, settings);
    }

    #[test]
    fn online_video_replay_cache_is_default_on_and_round_trips_an_explicit_disable() {
        let older =
            Settings::load(r#"{ "version": 2 }"#).expect("older canonical settings should load");
        assert!(older.online_video.replay_cache_enabled);

        let mut disabled = older;
        disabled.online_video.replay_cache_enabled = false;
        let json = serde_json::to_string(&disabled).expect("serialize online-video settings");
        let document: serde_json::Value =
            serde_json::from_str(&json).expect("serialized settings should be JSON");
        assert_eq!(
            document["online_video"]["replay_cache_enabled"],
            serde_json::Value::Bool(false)
        );
        assert_eq!(Settings::load(&json), Some(disabled));
    }

    #[test]
    fn gapless_preference_persists_in_the_canonical_playback_section() {
        let raw = r#"{
            "version": 2,
            "playback": { "gapless": true }
        }"#;

        let settings = Settings::load(raw).expect("gapless preference should load");
        assert_eq!(settings.playback.gapless, Some(true));

        let json = serde_json::to_string(&settings).expect("serialize");
        assert!(json.contains("\"gapless\":true"));
        assert_eq!(Settings::load(&json), Some(settings));
    }

    #[test]
    fn empty_windows_only_sections_are_omitted_from_a_linux_document() {
        // A Linux-shaped document never populates the Windows-only sections, so they
        // must not appear in the serialized output (keeps Linux files clean).
        let json = serde_json::to_string(&Settings::default()).expect("serialize");
        assert!(!json.contains("subtitles"));
        assert!(!json.contains("appearance"));
        assert!(!json.contains("screenshots"));
        assert!(!json.contains("privacy"));
    }

    #[test]
    fn subtitle_defaults_round_trip_in_the_canonical_document() {
        let raw = r#"{
            "version": 2,
            "subtitles": { "scale": 1.4, "position": 90, "style": "Contrast" }
        }"#;
        let settings = Settings::load(raw).expect("subtitle defaults should load");

        assert_eq!(settings.subtitles.scale, Some(1.4));
        assert_eq!(settings.subtitles.position, Some(90));
        assert_eq!(settings.subtitles.style.as_deref(), Some("Contrast"));

        let json = serde_json::to_string(&settings).expect("serialize");
        assert_eq!(Settings::load(&json), Some(settings));
    }

    #[test]
    fn screenshot_settings_round_trip_and_unknown_formats_fall_back_to_png() {
        let raw = r#"{
            "version": 2,
            "screenshots": { "format": "webp", "directory": "/captures" }
        }"#;
        let settings = Settings::load(raw).expect("screenshot settings should load");
        assert_eq!(settings.screenshots.format, Some(ScreenshotFormat::Webp));
        assert_eq!(settings.screenshots.directory.as_deref(), Some("/captures"));

        let unknown = Settings::load(r#"{ "version": 2, "screenshots": { "format": "tiff" } }"#)
            .expect("unknown screenshot formats should not corrupt all settings");
        assert_eq!(unknown.screenshots.format, Some(ScreenshotFormat::Png));
    }

    #[test]
    fn load_rejects_a_future_version() {
        let raw = r#"{ "version": 99, "playback": {} }"#;
        assert!(Settings::load(raw).is_none());
    }

    // ---- Windows (PascalCase) dialect ----

    #[test]
    fn migrates_windows_document_field_by_field() {
        // A representative Windows settings.json (PascalCase, flat, SchemaVersion 1).
        let raw = r#"{
            "Theme": "Light",
            "AccentSource": "System",
            "ResumePlayback": false,
            "HideControlsWhenPaused": false,
            "DefaultSpeed": 1.25,
            "SkipStep": 10,
            "HardwareDecoding": true,
            "DefaultVolume": 75,
            "AudioNormalization": true,
            "AudioDevice": "wasapi/headphones",
            "SubtitleScale": 1.4,
            "SubtitlePosition": 95,
            "SubtitleStyle": "Cinema",
            "HistoryRetentionDays": 30,
            "AutoCheckUpdates": false,
            "SchemaVersion": 1
        }"#;

        let settings = Settings::load(raw).expect("windows document should load");

        assert_eq!(settings.version, SETTINGS_VERSION);
        assert_eq!(settings.playback.volume, Some(75.0));
        assert_eq!(settings.playback.resume, Some(false));
        assert_eq!(settings.playback.default_speed, Some(1.25));
        assert_eq!(settings.playback.skip_step_seconds, Some(10));
        assert_eq!(settings.playback.hide_controls_when_paused, Some(false));
        assert_eq!(settings.audio.normalization, Some(true));
        assert_eq!(settings.audio.device.as_deref(), Some("wasapi/headphones"));
        // Windows stores a hardware-decoding bool; the canonical form is the mpv string.
        assert_eq!(settings.video.hwdec.as_deref(), Some("auto-safe"));
        assert_eq!(settings.subtitles.scale, Some(1.4));
        assert_eq!(settings.subtitles.position, Some(95));
        assert_eq!(settings.subtitles.style.as_deref(), Some("Cinema"));
        assert_eq!(settings.appearance.theme.as_deref(), Some("Light"));
        assert_eq!(settings.appearance.accent_source.as_deref(), Some("System"));
        assert!(!settings.updates.auto_check);
        assert_eq!(settings.privacy.history_retention_days, Some(30));
        // Windows keeps mpv.conf in a separate file, never in settings.json.
        assert_eq!(settings.advanced.mpv_conf, None);
    }

    #[test]
    fn windows_hardware_decoding_off_maps_to_the_mpv_off_string() {
        let raw = r#"{ "HardwareDecoding": false, "SchemaVersion": 1 }"#;
        let settings = Settings::load(raw).expect("windows document should load");
        assert_eq!(settings.video.hwdec.as_deref(), Some("no"));
    }

    #[test]
    fn windows_default_audio_device_becomes_absent() {
        // "" means "device not remembered" on Windows; canonicalize to absent.
        let raw = r#"{ "AudioDevice": "", "SchemaVersion": 1 }"#;
        let settings = Settings::load(raw).expect("windows document should load");
        assert_eq!(settings.audio.device, None);
    }

    #[test]
    fn a_minimal_windows_document_fills_defaults() {
        // Only the version marker: everything else falls back to canonical absence.
        let raw = r#"{ "SchemaVersion": 1 }"#;
        let settings = Settings::load(raw).expect("windows document should load");
        assert_eq!(settings.version, SETTINGS_VERSION);
        assert_eq!(settings.playback.volume, None);
        assert!(settings.updates.auto_check); // default-on when the key is absent
        assert!(settings.online_video.replay_cache_enabled);
    }

    #[test]
    fn youtube_cookies_settings_are_absent_by_default_and_round_trip() {
        let default = Settings::default();
        let default_json = serde_json::to_value(&default).unwrap();
        assert!(
            default_json["online_video"]
                .get("youtube_cookies_source")
                .is_none()
        );
        assert!(
            default_json["online_video"]
                .get("youtube_cookies_browser")
                .is_none()
        );
        assert!(
            default_json["online_video"]
                .get("youtube_cookies_file")
                .is_none()
        );

        let mut browser = Settings::default();
        browser.online_video.youtube_cookies_source = Some(YoutubeCookiesSource::Browser);
        browser.online_video.youtube_cookies_browser = Some("firefox".to_owned());
        let raw = serde_json::to_string(&browser).unwrap();
        let loaded = Settings::load(&raw).expect("browser cookies settings should load");
        assert_eq!(
            loaded.online_video.youtube_cookies_source,
            Some(YoutubeCookiesSource::Browser)
        );
        assert_eq!(
            loaded.online_video.youtube_cookies_browser.as_deref(),
            Some("firefox")
        );

        let mut file = Settings::default();
        file.online_video.youtube_cookies_source = Some(YoutubeCookiesSource::File);
        file.online_video.youtube_cookies_file = Some("/tmp/cookies.txt".to_owned());
        let raw = serde_json::to_string(&file).unwrap();
        let loaded = Settings::load(&raw).expect("file cookies settings should load");
        assert_eq!(
            loaded.online_video.youtube_cookies_source,
            Some(YoutubeCookiesSource::File)
        );
        assert_eq!(
            loaded.online_video.youtube_cookies_file.as_deref(),
            Some("/tmp/cookies.txt")
        );
    }
}
