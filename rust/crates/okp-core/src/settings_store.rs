//! Portable settings persistence. Each shell supplies its own profile path.

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use uuid::Uuid;

use crate::gapless::{GaplessPlaybackCapability, effective_gapless_enabled};
use crate::hand_picked_tracks::SubtitleWish;
use crate::hwdec_policy::{self, HwdecPlan};
use crate::settings::{
    AppearancePalette, AppearanceTheme, HistoryRetention, ResolvedAppearance, ResolvedPalette,
    SETTINGS_VERSION, ScreenshotFormat, Settings, SkippedUpdateVersions, UpdateChannel,
    YoutubeCookiesSource,
};
use crate::subtitle_style::{self, SubtitleStyle};
use crate::viewer_file::{self, FileProblem, Found};
use crate::youtube_access::{ExternalCookies, is_safe_browser_spec};

const DEFAULT_VOLUME: f64 = 100.0;
const MAX_VOLUME: f64 = 130.0;
const DEFAULT_RESUME: bool = true;
const DEFAULT_AUTO_ADVANCE: bool = true;
const DEFAULT_SHUFFLE: bool = false;
const DEFAULT_GAPLESS: bool = false;
const REPEAT_OFF: &str = "off";
const REPEAT_ONE: &str = "one";
const REPEAT_ALL: &str = "all";
const DEFAULT_AUDIO_NORMALIZATION: bool = false;
const DEFAULT_DOWNMIX_SURROUND_TO_STEREO: bool = false;
const DEFAULT_AUDIO_DEVICE: &str = "auto";
const HWDEC_OFF: &str = "no";
const HWDEC_AUTO_SAFE: &str = "auto-safe";
const DEFAULT_VIDEO_ADJUSTMENT: f64 = 0.0;
pub const MIN_VIDEO_ADJUSTMENT: f64 = -100.0;
pub const MAX_VIDEO_ADJUSTMENT: f64 = 100.0;

#[derive(Debug, Clone, Copy, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct VideoAdjustments {
    pub brightness: f64,
    pub contrast: f64,
    pub saturation: f64,
    pub gamma: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PictureAdjustment {
    Brightness,
    Contrast,
    Saturation,
    Gamma,
}

impl PictureAdjustment {
    pub const ALL: [Self; 4] = [
        Self::Brightness,
        Self::Contrast,
        Self::Saturation,
        Self::Gamma,
    ];

    pub const fn key(self) -> &'static str {
        match self {
            Self::Brightness => "brightness",
            Self::Contrast => "contrast",
            Self::Saturation => "saturation",
            Self::Gamma => "gamma",
        }
    }

    pub fn normalize(self, value: f64) -> Option<f64> {
        normalized_video_adjustment(Some(value))
    }

    pub fn value(self, adjustments: VideoAdjustments) -> f64 {
        match self {
            Self::Brightness => adjustments.brightness,
            Self::Contrast => adjustments.contrast,
            Self::Saturation => adjustments.saturation,
            Self::Gamma => adjustments.gamma,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum VideoSettingsEdit {
    SetHardwareDecode {
        enabled: bool,
    },
    SetPictureAdjustment {
        adjustment: PictureAdjustment,
        value: f64,
    },
}

/// Scoped edits to the Playback section of the shared settings document.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PlaybackSettingsPatch {
    pub resume: Option<bool>,
    pub auto_advance: Option<bool>,
    pub repeat: Option<crate::playlist::RepeatMode>,
    pub shuffle: Option<bool>,
    pub gapless: Option<bool>,
    pub volume: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioSettingsEdit {
    Device(String),
    Normalization(bool),
    Downmix(bool),
    Language(String),
}

/// A blank value uses the file's default track. ISO language tags can include a region.
pub fn audio_language(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() {
        return Some(String::new());
    }
    let mut parts = value.split('-');
    let language = parts.next()?;
    if !(2..=3).contains(&language.len())
        || !language.bytes().all(|byte| byte.is_ascii_alphabetic())
        || !parts.all(|part| {
            (2..=8).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
        || value.len() > 35
    {
        return None;
    }
    Some(value.to_ascii_lowercase())
}

/// Scoped edits to the Screenshots section of the shared settings document.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScreenshotSettingsPatch {
    pub format: Option<ScreenshotFormat>,
    /// `None` leaves the directory unchanged; `Some(None)` resets to default;
    /// `Some(Some(path))` sets an absolute custom directory.
    pub directory: Option<Option<PathBuf>>,
}

/// Scoped edits to the Subtitles section of the shared settings document.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SubtitleSettingsPatch {
    pub scale: Option<f64>,
    pub position: Option<i64>,
    pub style: Option<String>,
    /// `None` leaves the default language unchanged; `Some(None)` clears to Auto;
    /// `Some(Some(value))` stores normalized preferred language codes.
    pub default_language: Option<Option<String>>,
    /// What the viewer chose last, empty for nothing any more. Another language in the settings takes it away.
    pub last_choice: Option<String>,
    pub auto_load_external: Option<bool>,
}

/// Where a setting is in the document, such as `["playback", "volume"]`.
type SettingPath = Vec<String>;

#[derive(Debug)]
pub struct SettingsStore {
    path: PathBuf,
    data: Settings,
    dirty: bool,
    /// `data` as of the last look at the file. What differs since is the viewer's.
    seen: Value,
    /// What the viewer changed and the file does not have yet. A setting that was put back to
    /// its default is a choice too, so the names are kept and not only the difference.
    chosen: BTreeSet<SettingPath>,
    /// Why `open_at` took the defaults although the file is there.
    /// None again once the file was read, or written by this store.
    problem: Option<FileProblem>,
    /// The same, for as long as the viewer has to be told.
    untold: Option<FileProblem>,
    /// What the file had when it could be read at last. Forms were filled without it.
    late: Option<Settings>,
}

impl SettingsStore {
    /// The settings document at `path`. A missing file is a first start. One that cannot be read
    /// or understood gives the defaults, stays where it is, and [`Self::notice`] says so.
    pub fn open_at(path: PathBuf) -> Self {
        let (data, problem) = match read_document(&path) {
            Ok(Found::Known((data, _))) => (data, None),
            Ok(Found::Missing) => (Settings::default(), None),
            Ok(Found::Damaged) => (Settings::default(), Some(FileProblem::Damaged)),
            Ok(Found::Newer) => (Settings::default(), Some(FileProblem::Newer)),
            Err(_) => (Settings::default(), Some(FileProblem::Unread)),
        };
        Self {
            problem,
            untold: problem,
            ..Self::new(path, data)
        }
    }

    fn new(path: PathBuf, data: Settings) -> Self {
        Self {
            path,
            seen: serde_json::to_value(&data).unwrap_or_default(),
            data,
            dirty: false,
            chosen: BTreeSet::new(),
            problem: None,
            untold: None,
            late: None,
        }
    }

    /// Why the defaults hold although there is a settings file.
    pub fn problem(&self) -> Option<FileProblem> {
        self.problem
    }

    /// What the viewer has to be told about the settings file.
    pub fn notice(&self) -> Option<&'static str> {
        Some(match self.untold? {
            FileProblem::Unread => {
                "Your settings can't be read right now. They are kept; using defaults"
            }
            FileProblem::Damaged => "Your settings file is damaged. It is kept; using defaults",
            FileProblem::Newer => {
                "Your settings are from a newer OK Player. They are kept; using defaults"
            }
        })
    }

    /// [`Self::notice`], once.
    pub fn take_notice(&mut self) -> Option<&'static str> {
        let notice = self.notice();
        self.untold = None;
        notice
    }

    pub fn volume(&self) -> f64 {
        normalized_volume(self.data.playback.volume).unwrap_or(DEFAULT_VOLUME)
    }

    /// Whether the profile explicitly persisted a default volume.
    pub fn has_configured_volume(&self) -> bool {
        normalized_volume(self.data.playback.volume).is_some()
    }

    pub fn resume_enabled(&self) -> bool {
        self.data.playback.resume.unwrap_or(DEFAULT_RESUME)
    }

    pub fn auto_advance_enabled(&self) -> bool {
        self.data
            .playback
            .auto_advance
            .unwrap_or(DEFAULT_AUTO_ADVANCE)
    }

    pub fn shuffle_enabled(&self) -> bool {
        self.data.playback.shuffle.unwrap_or(DEFAULT_SHUFFLE)
    }

    pub fn repeat_mode(&self) -> &'static str {
        normalized_repeat(self.data.playback.repeat.as_deref())
    }

    pub fn gapless_enabled(&self, capability: GaplessPlaybackCapability) -> bool {
        effective_gapless_enabled(
            self.data.playback.gapless.unwrap_or(DEFAULT_GAPLESS),
            capability,
        )
    }

    pub fn audio_normalization_enabled(&self) -> bool {
        self.data
            .audio
            .normalization
            .unwrap_or(DEFAULT_AUDIO_NORMALIZATION)
    }

    pub fn downmix_surround_to_stereo_enabled(&self) -> bool {
        self.data
            .audio
            .downmix_surround_to_stereo
            .unwrap_or(DEFAULT_DOWNMIX_SURROUND_TO_STEREO)
    }

    pub fn audio_device(&self) -> &str {
        normalized_audio_device(self.data.audio.device.as_deref())
    }

    pub fn preferred_audio_language(&self) -> String {
        audio_language(
            self.data
                .audio
                .preferred_language
                .as_deref()
                .unwrap_or_default(),
        )
        .unwrap_or_default()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Configured custom LRCLIB base URL when present and valid.
    pub fn lrclib_base_url(&self) -> Option<String> {
        self.data
            .lyrics
            .lrclib_base_url
            .as_deref()
            .and_then(|raw| crate::lrclib::normalize_base_url(raw).ok())
    }

    /// Configured karaoke service base URL when present and valid.
    pub fn karaoke_service_url(&self) -> Option<String> {
        self.data
            .lyrics
            .karaoke_service_url
            .as_deref()
            .and_then(|raw| crate::karaoke::normalize_service_url(raw).ok().flatten())
    }

    /// Configured karaoke service bearer token, trimmed; `None` when blank.
    pub fn karaoke_service_token(&self) -> Option<String> {
        self.data
            .lyrics
            .karaoke_service_token
            .as_deref()
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .map(str::to_owned)
    }

    /// Karaoke vocal blend level in percent, clamped to 0..=100 (0 when absent).
    pub fn karaoke_vocal_level(&self) -> u8 {
        self.data
            .lyrics
            .karaoke_vocal_level
            .unwrap_or(0)
            .min(crate::karaoke::MAX_VOCAL_LEVEL)
    }

    /// 0 is the default and is not written down.
    pub fn set_karaoke_vocal_level(&mut self, level: u8) {
        let level = level.min(crate::karaoke::MAX_VOCAL_LEVEL);
        if self.karaoke_vocal_level() != level {
            self.data.lyrics.karaoke_vocal_level = (level > 0).then_some(level);
            self.dirty = true;
        }
    }

    pub fn auto_check_updates(&self) -> bool {
        self.data.updates.auto_check
    }

    /// The persisted update channel. `Public` for every default install;
    /// `Candidate` only when the operator has explicitly enrolled this QA
    /// install in the rolling candidate channel (issue #339).
    pub fn update_channel(&self) -> UpdateChannel {
        self.data.updates.channel
    }

    pub fn skipped_update_version(&self, channel: UpdateChannel) -> Option<&str> {
        self.data.updates.skipped_versions.version(channel)
    }

    pub fn skipped_update_versions(&self) -> &SkippedUpdateVersions {
        &self.data.updates.skipped_versions
    }

    pub fn appearance_theme(&self) -> AppearanceTheme {
        AppearanceTheme::from_setting(self.data.appearance.theme.as_deref())
    }

    pub fn appearance_palette(&self) -> AppearancePalette {
        AppearancePalette::from_setting(self.data.appearance.palette.as_deref())
    }

    pub fn appearance_light_palette(&self) -> ResolvedPalette {
        match AppearancePalette::from_setting(self.data.appearance.light_palette.as_deref()) {
            AppearancePalette::Riviera => ResolvedPalette::Riviera,
            AppearancePalette::AzureLight => ResolvedPalette::AzureLight,
            _ => ResolvedPalette::BeFeastLight,
        }
    }

    pub fn appearance_dark_palette(&self) -> ResolvedPalette {
        match AppearancePalette::from_setting(self.data.appearance.dark_palette.as_deref()) {
            AppearancePalette::Scope => ResolvedPalette::Scope,
            _ => ResolvedPalette::BeFeastDark,
        }
    }

    /// `desktop_dark` is whether the active desktop theme is dark, `None` when the
    /// desktop offers no theme to follow.
    pub fn resolve_appearance(
        &self,
        system_dark: bool,
        desktop_dark: Option<bool>,
    ) -> ResolvedAppearance {
        let palette = self.appearance_palette();
        let light_palette = self.appearance_light_palette();
        let dark_palette = self.appearance_dark_palette();
        match palette {
            AppearancePalette::BeFeast => {
                let dark = match self.appearance_theme() {
                    AppearanceTheme::Light => false,
                    AppearanceTheme::Dark => true,
                    AppearanceTheme::Auto => system_dark,
                };
                ResolvedAppearance {
                    light_palette: ResolvedPalette::BeFeastLight,
                    dark_palette: ResolvedPalette::BeFeastDark,
                    active: if dark {
                        ResolvedPalette::BeFeastDark
                    } else {
                        ResolvedPalette::BeFeastLight
                    },
                }
            }
            AppearancePalette::Riviera => ResolvedAppearance {
                light_palette: ResolvedPalette::Riviera,
                dark_palette,
                active: ResolvedPalette::Riviera,
            },
            AppearancePalette::AzureLight => ResolvedAppearance {
                light_palette: ResolvedPalette::AzureLight,
                dark_palette,
                active: ResolvedPalette::AzureLight,
            },
            AppearancePalette::Scope => ResolvedAppearance {
                light_palette,
                dark_palette: ResolvedPalette::Scope,
                active: ResolvedPalette::Scope,
            },
            AppearancePalette::Desktop => match desktop_dark {
                Some(true) => ResolvedAppearance {
                    light_palette,
                    dark_palette: ResolvedPalette::DesktopDark,
                    active: ResolvedPalette::DesktopDark,
                },
                Some(false) => ResolvedAppearance {
                    light_palette: ResolvedPalette::DesktopLight,
                    dark_palette,
                    active: ResolvedPalette::DesktopLight,
                },
                None => ResolvedAppearance {
                    light_palette,
                    dark_palette,
                    active: if system_dark {
                        dark_palette
                    } else {
                        light_palette
                    },
                },
            },
            AppearancePalette::Auto => ResolvedAppearance {
                light_palette,
                dark_palette,
                active: if system_dark {
                    dark_palette
                } else {
                    light_palette
                },
            },
        }
    }

    pub fn hardware_decode_enabled(&self) -> bool {
        normalized_hwdec(self.data.video.hwdec.as_deref()) == HWDEC_AUTO_SAFE
    }

    /// The mpv `hwdec` value for this install, and where it came from.
    ///
    /// `renderer_forced_hwdec` is the value renderer policy insists on, if any.
    /// `raw_mpv_options` are the escape-hatch options the shell is about to
    /// hand the engine; the override is read from those rather than from the
    /// config text so it cannot disagree with what mpv actually receives.
    pub fn hwdec_plan(
        &self,
        renderer_forced_hwdec: Option<&str>,
        raw_mpv_options: &[(String, String)],
    ) -> HwdecPlan {
        hwdec_policy::plan_hwdec(
            self.hardware_decode_enabled(),
            renderer_forced_hwdec,
            hwdec_policy::hwdec_from_options(raw_mpv_options),
        )
    }

    pub fn hardware_decode_label(&self) -> &'static str {
        if self.hardware_decode_enabled() {
            "on"
        } else {
            "off"
        }
    }

    pub fn video_adjustments(&self) -> VideoAdjustments {
        VideoAdjustments {
            brightness: self.brightness(),
            contrast: self.contrast(),
            saturation: self.saturation(),
            gamma: self.gamma(),
        }
    }

    pub fn subtitle_scale(&self) -> f64 {
        subtitle_style::normalized_scale(self.data.subtitles.scale)
    }

    pub fn subtitle_position(&self) -> i64 {
        subtitle_style::normalized_position(self.data.subtitles.position)
    }

    pub fn subtitle_style(&self) -> &'static SubtitleStyle {
        subtitle_style::from_key(self.data.subtitles.style.as_deref())
    }

    pub fn subtitle_default_language(&self) -> Option<String> {
        subtitle_style::normalize_language_preference(
            self.data.subtitles.default_language.as_deref(),
        )
    }

    /// The subtitles for a file that says nothing itself.
    pub fn subtitle_wish(&self) -> SubtitleWish {
        SubtitleWish::new(
            self.data.subtitles.last_choice.as_deref(),
            self.subtitle_default_language().as_deref(),
        )
    }

    pub fn subtitle_auto_load_external(&self) -> bool {
        self.data.subtitles.auto_load_external.unwrap_or(true)
    }

    pub fn brightness(&self) -> f64 {
        normalized_video_adjustment(self.data.video.brightness).unwrap_or(DEFAULT_VIDEO_ADJUSTMENT)
    }

    pub fn contrast(&self) -> f64 {
        normalized_video_adjustment(self.data.video.contrast).unwrap_or(DEFAULT_VIDEO_ADJUSTMENT)
    }

    pub fn saturation(&self) -> f64 {
        normalized_video_adjustment(self.data.video.saturation).unwrap_or(DEFAULT_VIDEO_ADJUSTMENT)
    }

    pub fn gamma(&self) -> f64 {
        normalized_video_adjustment(self.data.video.gamma).unwrap_or(DEFAULT_VIDEO_ADJUSTMENT)
    }

    pub fn raw_mpv_config(&self) -> &str {
        self.data.advanced.mpv_conf.as_deref().unwrap_or("")
    }

    /// Whether saving `text` would change the raw mpv config. Blank text is no config.
    pub fn changes_raw_mpv_config(&self, text: &str) -> bool {
        raw_mpv_config_setting(text) != raw_mpv_config_setting(self.raw_mpv_config())
    }

    pub fn raw_keybindings_config(&self) -> &str {
        self.data.advanced.keybindings.as_deref().unwrap_or("")
    }

    pub fn screenshot_format(&self) -> ScreenshotFormat {
        self.data.screenshots.format.unwrap_or_default()
    }

    pub fn screenshot_directory(&self) -> Option<PathBuf> {
        let directory = self.data.screenshots.directory.as_deref()?.trim();
        let path = PathBuf::from(directory);
        path.is_absolute().then_some(path)
    }

    /// How long history is kept. For ever while a choice could not be saved: nothing may be
    /// deleted for it.
    pub fn history_retention(&self) -> HistoryRetention {
        let unsaved = ["privacy", "history_retention_days"];
        if self.chosen.iter().any(|path| *path == unsaved) {
            return HistoryRetention::Forever;
        }
        self.chosen_history_retention()
    }

    /// What the viewer chose, saved or not. Only for showing the choice.
    pub fn chosen_history_retention(&self) -> HistoryRetention {
        HistoryRetention::from_days(self.data.privacy.history_retention_days)
    }

    /// Off while the viewer's choice is not known: nothing is stored for a default.
    pub fn replay_cache_enabled(&self) -> bool {
        self.data.online_video.replay_cache_enabled && self.knows("replay_cache_enabled")
    }

    /// Whether this setting of online video is the viewer's, or the default of a good file.
    fn knows(&self, name: &str) -> bool {
        self.problem.is_none()
            || self
                .chosen
                .iter()
                .any(|path| *path == ["online_video", name])
    }

    /// The largest limit while the viewer's own is not known: nothing is deleted for a default.
    pub fn replay_cache_max_bytes(&self) -> u64 {
        if !self.knows("replay_cache_max_bytes") {
            return crate::replay_cache::MAX_REPLAY_CACHE_CAPACITY_BYTES;
        }
        self.data
            .online_video
            .replay_cache_max_bytes
            .filter(|bytes| *bytes >= crate::replay_cache::MIN_REPLAY_CACHE_CAPACITY_BYTES)
            .map(|bytes| bytes.min(crate::replay_cache::MAX_REPLAY_CACHE_CAPACITY_BYTES))
            .unwrap_or(crate::replay_cache::DEFAULT_REPLAY_CACHE_CAPACITY_BYTES)
    }

    pub fn youtube_cookies_source(&self) -> YoutubeCookiesSource {
        self.data
            .online_video
            .youtube_cookies_source
            .unwrap_or_default()
    }

    pub fn youtube_cookies_browser(&self) -> Option<&str> {
        self.data
            .online_video
            .youtube_cookies_browser
            .as_deref()
            .map(str::trim)
            .filter(|spec| is_safe_browser_spec(spec))
    }

    pub fn youtube_cookies_file(&self) -> Option<PathBuf> {
        self.data
            .online_video
            .youtube_cookies_file
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    }

    /// The resolved external cookie supply for YouTube recovery, or `None` when
    /// disabled or incomplete.
    pub fn youtube_external_cookies(&self) -> Option<ExternalCookies> {
        match self.youtube_cookies_source() {
            YoutubeCookiesSource::Off => None,
            YoutubeCookiesSource::Browser => self
                .youtube_cookies_browser()
                .map(|browser| ExternalCookies::Browser(browser.to_owned())),
            YoutubeCookiesSource::File => self.youtube_cookies_file().map(ExternalCookies::File),
        }
    }

    /// Whether turning `ok-player://` link handling back on should make OK Player the scheme's
    /// default handler again (#850).
    pub fn restore_uri_scheme_default(&self) -> bool {
        self.data
            .integration
            .restore_uri_scheme_default
            .unwrap_or(false)
    }

    /// Whether inbound `ok-player://` links are enabled in this profile (defaults to true).
    pub fn uri_scheme_handling_enabled(&self) -> bool {
        self.data.integration.handle_uri_scheme.unwrap_or(true)
    }

    pub fn set_volume(&mut self, volume: f64) {
        let Some(volume) = normalized_volume(Some(volume)) else {
            return;
        };

        if !same_volume(self.data.playback.volume, volume) {
            self.data.playback.volume = Some(volume);
            self.dirty = true;
        }
    }

    pub fn set_resume_enabled(&mut self, enabled: bool) {
        if self.resume_enabled() != enabled {
            self.data.playback.resume = Some(enabled);
            self.dirty = true;
        }
    }

    pub fn set_auto_advance_enabled(&mut self, enabled: bool) {
        if self.auto_advance_enabled() != enabled {
            self.data.playback.auto_advance = Some(enabled);
            self.dirty = true;
        }
    }

    pub fn set_shuffle_enabled(&mut self, enabled: bool) {
        if self.shuffle_enabled() != enabled {
            self.data.playback.shuffle = Some(enabled);
            self.dirty = true;
        }
    }

    pub fn set_repeat_mode(&mut self, repeat: &str) {
        let repeat = normalized_repeat(Some(repeat));
        if self.repeat_mode() != repeat {
            self.data.playback.repeat = Some(repeat.to_owned());
            self.dirty = true;
        }
    }

    pub fn set_gapless_enabled(
        &mut self,
        capability: GaplessPlaybackCapability,
        enabled: bool,
    ) -> bool {
        if !capability.allows_enablement() {
            return false;
        }
        if self.gapless_enabled(capability) != enabled {
            self.data.playback.gapless = Some(enabled);
            self.dirty = true;
        }
        true
    }

    pub fn set_audio_normalization_enabled(&mut self, enabled: bool) {
        if self.audio_normalization_enabled() != enabled {
            self.data.audio.normalization = Some(enabled);
            self.dirty = true;
        }
    }

    pub fn set_downmix_surround_to_stereo_enabled(&mut self, enabled: bool) {
        if self.downmix_surround_to_stereo_enabled() != enabled {
            self.data.audio.downmix_surround_to_stereo = Some(enabled);
            self.dirty = true;
        }
    }

    pub fn set_audio_device(&mut self, device: &str) {
        let device = normalized_audio_device(Some(device));
        if self.audio_device() != device {
            self.data.audio.device = audio_device_setting(device);
            self.dirty = true;
        }
    }

    pub fn set_auto_check_updates(&mut self, enabled: bool) {
        if self.data.updates.auto_check != enabled {
            self.data.updates.auto_check = enabled;
            self.dirty = true;
        }
    }

    pub fn set_skipped_update_version(&mut self, channel: UpdateChannel, version: Option<String>) {
        if self.skipped_update_version(channel) != version.as_deref() {
            self.data.updates.skipped_versions.set(channel, version);
            self.dirty = true;
        }
    }

    pub fn set_appearance_theme(&mut self, theme: AppearanceTheme) {
        if self.appearance_theme() != theme {
            self.data.appearance.theme = Some(theme.as_setting().to_owned());
            self.dirty = true;
        }
    }

    pub fn set_appearance_palette(&mut self, palette: AppearancePalette) {
        let prev = self.appearance_palette();
        if prev != palette || self.data.appearance.palette.is_none() {
            self.data.appearance.palette = Some(palette.as_setting().to_owned());
            self.dirty = true;
        }
        match palette {
            AppearancePalette::BeFeast => {
                if self.data.appearance.light_palette.as_deref() != Some("BeFeast") {
                    self.data.appearance.light_palette = Some("BeFeast".to_owned());
                    self.dirty = true;
                }
                if self.data.appearance.dark_palette.as_deref() != Some("BeFeast") {
                    self.data.appearance.dark_palette = Some("BeFeast".to_owned());
                    self.dirty = true;
                }
            }
            AppearancePalette::Riviera => {
                if self.data.appearance.light_palette.as_deref() != Some("Riviera") {
                    self.data.appearance.light_palette = Some("Riviera".to_owned());
                    self.dirty = true;
                }
                if self.data.appearance.dark_palette.is_none()
                    || self.data.appearance.dark_palette.as_deref() == Some("BeFeast")
                {
                    self.data.appearance.dark_palette = Some("Scope".to_owned());
                    self.dirty = true;
                }
            }
            AppearancePalette::AzureLight => {
                if self.data.appearance.light_palette.as_deref() != Some("AzureLight") {
                    self.data.appearance.light_palette = Some("AzureLight".to_owned());
                    self.dirty = true;
                }
                if self.data.appearance.dark_palette.is_none()
                    || self.data.appearance.dark_palette.as_deref() == Some("BeFeast")
                {
                    self.data.appearance.dark_palette = Some("Scope".to_owned());
                    self.dirty = true;
                }
            }
            AppearancePalette::Scope => {
                if self.data.appearance.dark_palette.as_deref() != Some("Scope") {
                    self.data.appearance.dark_palette = Some("Scope".to_owned());
                    self.dirty = true;
                }
            }
            AppearancePalette::Desktop | AppearancePalette::Auto => {}
        }
    }

    pub fn set_hardware_decode_enabled(&mut self, enabled: bool) {
        let updated = if enabled { HWDEC_AUTO_SAFE } else { HWDEC_OFF };
        if normalized_hwdec(self.data.video.hwdec.as_deref()) != updated {
            self.data.video.hwdec = Some(updated.to_owned());
            self.dirty = true;
        }
    }

    pub fn set_picture_adjustment(&mut self, adjustment: PictureAdjustment, value: f64) {
        match adjustment {
            PictureAdjustment::Brightness => self.set_brightness(value),
            PictureAdjustment::Contrast => self.set_contrast(value),
            PictureAdjustment::Saturation => self.set_saturation(value),
            PictureAdjustment::Gamma => self.set_gamma(value),
        }
    }

    pub fn set_brightness(&mut self, value: f64) {
        if let Some(value) = normalized_video_adjustment(Some(value))
            && !same_video_adjustment(self.data.video.brightness, value)
        {
            self.data.video.brightness = video_adjustment_setting(value);
            self.dirty = true;
        }
    }

    pub fn set_contrast(&mut self, value: f64) {
        if let Some(value) = normalized_video_adjustment(Some(value))
            && !same_video_adjustment(self.data.video.contrast, value)
        {
            self.data.video.contrast = video_adjustment_setting(value);
            self.dirty = true;
        }
    }

    pub fn set_saturation(&mut self, value: f64) {
        if let Some(value) = normalized_video_adjustment(Some(value))
            && !same_video_adjustment(self.data.video.saturation, value)
        {
            self.data.video.saturation = video_adjustment_setting(value);
            self.dirty = true;
        }
    }

    pub fn set_gamma(&mut self, value: f64) {
        if let Some(value) = normalized_video_adjustment(Some(value))
            && !same_video_adjustment(self.data.video.gamma, value)
        {
            self.data.video.gamma = video_adjustment_setting(value);
            self.dirty = true;
        }
    }

    pub fn set_subtitle_scale(&mut self, value: f64) {
        let value = subtitle_style::normalized_scale(Some(value));
        if (self.subtitle_scale() - value).abs() >= 0.005 {
            self.data.subtitles.scale = Some(value);
            self.dirty = true;
        }
    }

    pub fn set_subtitle_position(&mut self, value: i64) {
        let value = subtitle_style::normalized_position(Some(value));
        if self.subtitle_position() != value {
            self.data.subtitles.position = Some(value);
            self.dirty = true;
        }
    }

    pub fn set_subtitle_style(&mut self, key: &str) {
        let style = subtitle_style::from_key(Some(key));
        if self.subtitle_style().key != style.key {
            self.data.subtitles.style = Some(style.key.to_owned());
            self.dirty = true;
        }
    }

    /// `None` is Auto: each file has its own choice.
    pub fn set_subtitle_default_language(&mut self, languages: Option<&str>) {
        let languages = subtitle_style::normalize_language_preference(languages);
        if self.subtitle_default_language() != languages {
            self.data.subtitles.default_language = languages;
            self.dirty = true;
        }
        // As in `edit_subtitles_at`: the language counts from now on.
        self.set_last_subtitle_choice("");
    }

    /// [`SubtitleSettingsPatch::last_choice`] as it is kept.
    pub fn last_subtitle_choice(&self) -> Option<&str> {
        self.data.subtitles.last_choice.as_deref()
    }

    /// The same for a store that saves itself. Empty for nothing any more.
    pub fn set_last_subtitle_choice(&mut self, last: &str) {
        let last = Some(last).filter(|last| !last.is_empty());
        if self.last_subtitle_choice() != last {
            self.data.subtitles.last_choice = last.map(str::to_owned);
            self.dirty = true;
        }
    }

    pub fn set_raw_mpv_config(&mut self, text: &str) {
        let updated = raw_mpv_config_setting(text);
        if self.data.advanced.mpv_conf != updated {
            self.data.advanced.mpv_conf = updated;
            self.dirty = true;
        }
    }

    pub fn set_raw_keybindings_config(&mut self, text: &str) {
        let updated = raw_mpv_config_setting(text);
        if self.data.advanced.keybindings != updated {
            self.data.advanced.keybindings = updated;
            self.dirty = true;
        }
    }

    pub fn set_screenshot_format(&mut self, format: ScreenshotFormat) {
        if self.screenshot_format() != format {
            self.data.screenshots.format = Some(format);
            self.dirty = true;
        }
    }

    pub fn set_screenshot_directory(&mut self, directory: Option<&Path>) -> bool {
        let updated = match directory {
            None => None,
            Some(directory) if directory.is_absolute() => {
                let Some(directory) = directory.to_str().map(str::trim) else {
                    return false;
                };
                if directory.is_empty() {
                    return false;
                }
                Some(directory.to_owned())
            }
            Some(_) => return false,
        };

        if self.data.screenshots.directory != updated {
            self.data.screenshots.directory = updated;
            self.dirty = true;
        }
        true
    }

    pub fn set_history_retention(&mut self, retention: HistoryRetention) {
        if self.chosen_history_retention() != retention {
            self.data.privacy.history_retention_days = Some(retention.days());
            self.dirty = true;
        }
    }

    pub fn set_replay_cache_enabled(&mut self, enabled: bool) {
        if self.replay_cache_enabled() != enabled {
            self.data.online_video.replay_cache_enabled = enabled;
            // It may be the default already, and is a choice now.
            self.chosen.insert(
                ["online_video", "replay_cache_enabled"]
                    .map(str::to_owned)
                    .into(),
            );
            self.dirty = true;
        }
    }

    pub fn set_youtube_cookies_source(&mut self, source: YoutubeCookiesSource) {
        if self.youtube_cookies_source() != source {
            // Keep `Off` absent so default settings files stay minimal.
            self.data.online_video.youtube_cookies_source =
                (source != YoutubeCookiesSource::Off).then_some(source);
            self.dirty = true;
        }
    }

    /// Choose where cookies come from, and save it. `preselected` is the browser a form shows
    /// before the viewer picks one. It is saved only when the file is known to name none.
    pub fn choose_youtube_cookies(
        &mut self,
        source: YoutubeCookiesSource,
        preselected: Option<&str>,
    ) -> io::Result<()> {
        self.set_youtube_cookies_source(source);
        let saved = self.save();
        if source != YoutubeCookiesSource::Browser || self.youtube_cookies_browser().is_some() {
            return saved;
        }
        self.set_youtube_cookies_browser(preselected.map(str::to_owned));
        if self.problem.is_some() {
            // It holds for now, and is not noted as a choice: the file may name another.
            self.seen = serde_json::to_value(&self.data).map_err(io::Error::other)?;
            return saved;
        }
        self.save()
    }

    pub fn set_youtube_cookies_browser(&mut self, browser: Option<String>) -> bool {
        let normalized = match browser {
            Some(value) => {
                let trimmed = value.trim().to_owned();
                if trimmed.is_empty() {
                    None
                } else if is_safe_browser_spec(&trimmed) {
                    Some(trimmed)
                } else {
                    return false;
                }
            }
            None => None,
        };
        if self.data.online_video.youtube_cookies_browser != normalized {
            self.data.online_video.youtube_cookies_browser = normalized;
            self.dirty = true;
        }
        true
    }

    pub fn set_youtube_cookies_file(&mut self, path: Option<PathBuf>) -> bool {
        let normalized = match path {
            Some(path) => {
                if !path.is_absolute() {
                    return false;
                }
                let text = path.to_string_lossy().trim().to_owned();
                if text.is_empty() { None } else { Some(text) }
            }
            None => None,
        };
        if self.data.online_video.youtube_cookies_file != normalized {
            self.data.online_video.youtube_cookies_file = normalized;
            self.dirty = true;
        }
        true
    }

    pub fn set_restore_uri_scheme_default(&mut self, restore: bool) {
        if self.restore_uri_scheme_default() != restore {
            // Absent rather than `false`, so a default document stays free of the section.
            self.data.integration.restore_uri_scheme_default = restore.then_some(true);
            self.dirty = true;
        }
    }

    pub fn remote_control_enabled(&self) -> bool {
        self.data.remote_control.enabled
    }

    /// The name the user gave this player for phones.
    pub fn remote_control_name(&self) -> Option<&str> {
        self.data
            .remote_control
            .name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
    }

    pub fn set_remote_control_enabled(&mut self, enabled: bool) {
        if self.remote_control_enabled() != enabled {
            self.data.remote_control.enabled = enabled;
            self.dirty = true;
        }
    }

    /// A blank name goes back to the computer's own.
    pub fn set_remote_control_name(&mut self, name: &str) {
        let name: String = name.chars().filter(|c| !c.is_control()).take(60).collect();
        let name = name.trim();
        if self.remote_control_name().unwrap_or_default() != name {
            self.data.remote_control.name = (!name.is_empty()).then(|| name.to_owned());
            self.dirty = true;
        }
    }

    /// The Jellyfin libraries that the viewer marked as adult. What is no library id is left
    /// out: the client refuses the whole policy for one.
    pub fn adult_libraries(&self) -> Vec<String> {
        let marked = self.data.jellyfin.adult_libraries.iter();
        marked
            .filter(|id| Uuid::parse_str(id).is_ok_and(|id| !id.is_nil()))
            .take(crate::jellyfin::MAX_PRIVATE_LIBRARIES)
            .cloned()
            .collect()
    }

    /// Whether the library of music is a shelf of covers, and not a list.
    pub fn music_as_collection(&self) -> bool {
        self.data.jellyfin.music_as_collection
    }

    pub fn set_music_as_collection(&mut self, collection: bool) {
        if self.data.jellyfin.music_as_collection != collection {
            self.data.jellyfin.music_as_collection = collection;
            self.dirty = true;
        }
    }

    /// Mark a library as adult, or take the mark away. False when it is no library id, or when
    /// there are too many marks.
    pub fn set_library_adult(&mut self, library: &str, adult: bool) -> bool {
        let Some(id) = Uuid::parse_str(library).ok().filter(|id| !id.is_nil()) else {
            return false;
        };
        let mut marked = self.adult_libraries();
        let is_it = |known: &String| Uuid::parse_str(known) == Ok(id);
        if marked.iter().any(is_it) == adult {
            return true;
        }
        if adult {
            if marked.len() >= crate::jellyfin::MAX_PRIVATE_LIBRARIES {
                return false;
            }
            marked.push(id.simple().to_string());
        } else {
            marked.retain(|known| !is_it(known));
        }
        self.data.jellyfin.adult_libraries = marked;
        self.dirty = true;
        true
    }

    pub fn save(&mut self) -> io::Result<()> {
        if self.dirty { self.refresh() } else { Ok(()) }
    }

    /// Read the file again and write down what the viewer changed since the last time. All else
    /// in it stays as it is and holds from now on. An error means that nothing was written: the
    /// changes hold until the player closes, and the next call tries again.
    pub fn refresh(&mut self) -> io::Result<()> {
        let ours = serde_json::to_value(&self.data).map_err(io::Error::other)?;
        note_changes(&self.seen, &ours, &mut Vec::new(), &mut self.chosen);
        self.seen = ours;
        let found = read_document(&self.path)?;
        if !matches!(found, Found::Newer) && self.untold != Some(FileProblem::Damaged) {
            self.untold = None;
        }
        let mut document = match found {
            Found::Newer => return Err(viewer_file::written_by_a_newer_player()),
            Found::Known((_, document)) => document,
            found @ (Found::Missing | Found::Damaged) => {
                if matches!(found, Found::Missing) {
                    self.problem = None;
                }
                // Nothing to join with. What this store has is all there is.
                if self.dirty || !self.chosen.is_empty() {
                    Self::write_document(&self.path, &self.data)?;
                    self.problem = None;
                    self.chosen.clear();
                    self.dirty = false;
                }
                return Ok(());
            }
        };
        if self.problem.take().is_some() {
            self.late = Some(known_settings(&document));
        }
        for path in &self.chosen {
            let value = value_at(&self.seen, path);
            // Nobody takes a skipped version back; the shell does when it could not be saved.
            if !(value.is_null() && path.iter().any(|name| name == "skipped_versions")) {
                put(&mut document, path, value);
            }
        }
        self.data = known_settings(&document);
        self.seen = serde_json::to_value(&self.data).map_err(io::Error::other)?;
        if !self.chosen.is_empty() {
            document["version"] = SETTINGS_VERSION.into();
            Self::write_document(&self.path, &document)?;
            self.chosen.clear();
        }
        self.dirty = false;
        Ok(())
    }

    /// Before a text that the viewer edited as a whole replaces the one in the file: whether the
    /// editor was filled with what is there now. It was not when the file could not be read then,
    /// and saving would lose what the viewer has not seen.
    pub fn still_has(&mut self, text: fn(&Self) -> &str, shown: &str) -> io::Result<bool> {
        self.refresh()?;
        Ok(text(self) == shown)
    }

    /// Take the result of one of the `edit_*_at` functions. Changes that could not be written
    /// until now join it; they are never of the setting that was just edited.
    pub fn adopt(&mut self, updated: Self) {
        let ours = serde_json::to_value(&self.data).unwrap_or_default();
        note_changes(&self.seen, &ours, &mut Vec::new(), &mut self.chosen);
        if !self.chosen.is_empty() {
            self.seen = ours;
            if let Err(error) = self.refresh() {
                eprintln!("Failed to save the earlier changes of settings: {error}");
            }
            return;
        }
        let late = match self.problem {
            Some(_) => Some(updated.data.clone()),
            None => self.late.take(),
        };
        *self = Self { late, ..updated };
    }

    /// Before an mpv.conf from a form replaces the saved one: an error when there is one that
    /// came too late for the form.
    pub fn ensure_mpv_config_seen(&mut self) -> io::Result<()> {
        self.ensure_seen(|late| late.advanced.mpv_conf.is_some())
    }

    /// [`Self::ensure_mpv_config_seen`] for the address and the token of the karaoke service.
    pub fn ensure_karaoke_service_seen(&mut self) -> io::Result<()> {
        self.ensure_seen(|late| {
            late.lyrics.karaoke_service_url.is_some() || late.lyrics.karaoke_service_token.is_some()
        })
    }

    fn ensure_seen(&mut self, had: fn(&Settings) -> bool) -> io::Result<()> {
        self.refresh()?;
        if self.late.as_ref().is_some_and(had) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the saved one could not be read at the start. Restart OK Player and try again",
            ));
        }
        Ok(())
    }

    /// The path for one of the `edit_*_at` functions. They refuse a damaged file, so one that was
    /// damaged when this store was opened is copied and written anew first. So is one that went
    /// away since, for they would begin with the defaults.
    pub fn path_for_edit(&mut self) -> PathBuf {
        match (self.problem, read_document(&self.path)) {
            // A first start, unless there are settings that the file had until now.
            (_, Ok(Found::Missing)) if self.data == Settings::default() => self.problem = None,
            (_, Ok(Found::Missing)) | (Some(FileProblem::Damaged), Ok(Found::Damaged)) => {
                match Self::write_document(&self.path, &self.data) {
                    Ok(()) => self.problem = None,
                    // The edit that follows is refused, and the viewer is told so.
                    Err(error) => eprintln!("Failed to write the settings anew: {error}"),
                }
            }
            _ => {}
        }
        self.path.clone()
    }

    /// The latest document for an edit of one section: the settings, and all of it as it is on
    /// disk, or null when there is none yet.
    fn read_for_edit(path: &Path) -> io::Result<(Settings, Value)> {
        match read_document(path)? {
            Found::Known(known) => Ok(known),
            Found::Missing => Ok((Settings::default(), Value::Null)),
            Found::Damaged => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unrecognized settings document",
            )),
            Found::Newer => Err(viewer_file::written_by_a_newer_player()),
        }
    }

    /// Apply one audio preference against the latest document, retaining unknown
    /// keys and every other section. Failed writes leave the caller's store intact.
    pub fn edit_audio_at(path: PathBuf, edit: AudioSettingsEdit) -> io::Result<Self> {
        let (data, mut raw) = Self::read_for_edit(&path)?;
        let mut store = Self::new(path, data);
        let (key, value) = match edit {
            AudioSettingsEdit::Device(device) => {
                store.set_audio_device(&device);
                ("device", serde_json::json!(store.data.audio.device))
            }
            AudioSettingsEdit::Normalization(enabled) => {
                store.set_audio_normalization_enabled(enabled);
                ("normalization", enabled.into())
            }
            AudioSettingsEdit::Downmix(enabled) => {
                store.set_downmix_surround_to_stereo_enabled(enabled);
                ("downmix_surround_to_stereo", enabled.into())
            }
            AudioSettingsEdit::Language(language) => {
                let language = audio_language(&language).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "invalid audio language code")
                })?;
                if language != store.preferred_audio_language() {
                    store.data.audio.preferred_language =
                        (!language.is_empty()).then_some(language);
                    store.dirty = true;
                }
                (
                    "preferred_language",
                    serde_json::json!(store.data.audio.preferred_language),
                )
            }
        };
        if store.dirty {
            if raw.get("version").is_some() {
                if !raw["audio"].is_object() {
                    raw["audio"] = serde_json::json!({});
                }
                if value.is_null() {
                    if let Some(audio) = raw["audio"].as_object_mut() {
                        audio.remove(key);
                    }
                } else {
                    raw["audio"][key] = value;
                }
                Self::write_document(&store.path, &raw)?;
            } else {
                Self::write_document(&store.path, &store.data)?;
            }
            store.dirty = false;
        }
        Ok(Self::new(store.path, store.data))
    }

    /// Edit only the on-disk theme and return a new, clean view of the profile.
    /// Other members of a canonical document are preserved, including fields
    /// from other shells. An existing store is untouched on error.
    pub fn edit_appearance_at(path: PathBuf, theme: AppearanceTheme) -> io::Result<(Self, bool)> {
        let (mut data, mut raw) = Self::read_for_edit(&path)?;
        let changed = AppearanceTheme::from_setting(data.appearance.theme.as_deref()) != theme;
        if changed {
            data.appearance.theme = Some(theme.as_setting().to_owned());
            if raw.get("version").is_some() {
                // Keep all other sections and members of the canonical document.
                raw["version"] = data.version.into();
                if !raw["appearance"].is_object() {
                    raw["appearance"] = serde_json::json!({});
                }
                raw["appearance"]["theme"] = theme.as_setting().into();
                Self::write_document(&path, &raw)?;
            } else {
                // A fresh profile or the legacy Windows dialect.
                Self::write_document(&path, &data)?;
            }
        }
        Ok((Self::new(path, data), changed))
    }

    /// Edit only the on-disk history retention and return a new, clean view of
    /// the profile. Other members of a canonical document are preserved,
    /// including fields from other shells. An existing store is untouched on error.
    pub fn edit_history_retention_at(
        path: PathBuf,
        retention: HistoryRetention,
    ) -> io::Result<(Self, bool)> {
        let (mut data, mut raw) = Self::read_for_edit(&path)?;
        let changed = HistoryRetention::from_days(data.privacy.history_retention_days) != retention;
        if changed {
            data.privacy.history_retention_days = Some(retention.days());
            if raw.get("version").is_some() {
                raw["version"] = data.version.into();
                if !raw["privacy"].is_object() {
                    raw["privacy"] = serde_json::json!({});
                }
                raw["privacy"]["history_retention_days"] = retention.days().into();
                Self::write_document(&path, &raw)?;
            } else {
                Self::write_document(&path, &data)?;
            }
        }
        Ok((Self::new(path, data), changed))
    }

    /// Write only the validated snippet, preserving sibling Advanced settings
    /// and fields from newer versions of the app.
    pub fn edit_raw_mpv_config_at(path: PathBuf, text: &str) -> io::Result<(Self, bool)> {
        Self::edit_advanced_text_at(path, "mpv_conf", |store| {
            store.set_raw_mpv_config(text);
            Ok(store.data.advanced.mpv_conf.as_deref())
        })
    }

    /// Edit only the keyboard bindings, using the latest saved text as input.
    pub fn edit_keybindings_at(
        path: PathBuf,
        edit: impl FnOnce(&str) -> io::Result<String>,
    ) -> io::Result<(Self, bool)> {
        Self::edit_advanced_text_at(path, "keybindings", |store| {
            let text = edit(store.raw_keybindings_config())?;
            store.set_raw_keybindings_config(&text);
            Ok(store.data.advanced.keybindings.as_deref())
        })
    }

    fn edit_advanced_text_at(
        path: PathBuf,
        key: &str,
        edit: impl FnOnce(&mut Self) -> io::Result<Option<&str>>,
    ) -> io::Result<(Self, bool)> {
        let (data, mut raw) = Self::read_for_edit(&path)?;
        let mut store = Self::new(path, data);
        let text = edit(&mut store)?.map(str::to_owned);
        let changed = store.dirty;
        if changed {
            if raw.get("version").is_some() {
                raw["version"] = store.data.version.into();
                if !raw["advanced"].is_object() {
                    raw["advanced"] = serde_json::json!({});
                }
                let advanced = raw["advanced"].as_object_mut().expect("advanced object");
                if let Some(text) = text {
                    advanced.insert(key.to_owned(), text.into());
                } else {
                    advanced.remove(key);
                }
                Self::write_document(&store.path, &raw)?;
            } else {
                Self::write_document(&store.path, &store.data)?;
            }
            store.dirty = false;
        }
        Ok((Self::new(store.path, store.data), changed))
    }

    /// Edit one video preference against the latest document. Keep the screenshot
    /// group, other video settings, and any fields from newer shells intact.
    pub fn edit_video_at(path: PathBuf, edit: VideoSettingsEdit) -> io::Result<(Self, bool)> {
        let (data, mut raw) = Self::read_for_edit(&path)?;
        let mut store = Self::new(path, data);
        let key = match edit {
            VideoSettingsEdit::SetHardwareDecode { enabled } => {
                store.set_hardware_decode_enabled(enabled);
                "hwdec"
            }
            VideoSettingsEdit::SetPictureAdjustment { adjustment, value } => {
                if !value.is_finite() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "picture adjustment must be finite",
                    ));
                }
                match adjustment {
                    PictureAdjustment::Brightness => store.set_brightness(value),
                    PictureAdjustment::Contrast => store.set_contrast(value),
                    PictureAdjustment::Saturation => store.set_saturation(value),
                    PictureAdjustment::Gamma => store.set_gamma(value),
                }
                adjustment.key()
            }
        };
        let changed = store.dirty;
        if changed {
            if raw.get("version").is_some() {
                raw["version"] = store.data.version.into();
                if !raw["video"].is_object() {
                    raw["video"] = serde_json::json!({});
                }
                let updated = serde_json::to_value(&store.data.video).map_err(io::Error::other)?;
                let video = raw["video"].as_object_mut().expect("video object");
                if let Some(value) = updated.get(key) {
                    video.insert(key.to_owned(), value.clone());
                } else {
                    video.remove(key);
                }
                Self::write_document(&store.path, &raw)?;
            } else {
                Self::write_document(&store.path, &store.data)?;
            }
            store.dirty = false;
        }
        Ok((Self::new(store.path, store.data), changed))
    }

    /// Edit only the on-disk playback preferences and return a new, clean view
    /// of the profile. Other members of a canonical document are preserved,
    /// including fields from other shells. An existing store is untouched on error.
    pub fn edit_playback_at(
        path: PathBuf,
        patch: PlaybackSettingsPatch,
        gapless_capability: GaplessPlaybackCapability,
    ) -> io::Result<(Self, bool)> {
        if patch.gapless.is_some() && !gapless_capability.allows_enablement() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "gapless playback is unavailable on the current transition path",
            ));
        }
        let volume = match patch.volume {
            Some(value) => Some(normalized_volume(Some(value)).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "volume must be finite")
            })?),
            None => None,
        };
        let (mut data, mut raw) = Self::read_for_edit(&path)?;
        let mut changed = false;
        let current = Self::new(path.clone(), data.clone());
        if let Some(resume) = patch.resume
            && current.resume_enabled() != resume
        {
            data.playback.resume = Some(resume);
            changed = true;
        }
        if let Some(auto_advance) = patch.auto_advance
            && current.auto_advance_enabled() != auto_advance
        {
            data.playback.auto_advance = Some(auto_advance);
            changed = true;
        }
        if let Some(repeat) = patch.repeat {
            let value = repeat.settings_value();
            if current.repeat_mode() != value {
                data.playback.repeat = Some(value.to_owned());
                changed = true;
            }
        }
        if let Some(shuffle) = patch.shuffle
            && current.shuffle_enabled() != shuffle
        {
            data.playback.shuffle = Some(shuffle);
            changed = true;
        }
        if let Some(gapless) = patch.gapless
            && current.gapless_enabled(gapless_capability) != gapless
        {
            data.playback.gapless = Some(gapless);
            changed = true;
        }
        if let Some(volume) = volume
            && !same_volume(data.playback.volume, volume)
        {
            data.playback.volume = Some(volume);
            changed = true;
        }

        if changed {
            if raw.get("version").is_some() {
                raw["version"] = data.version.into();
                if !raw["playback"].is_object() {
                    raw["playback"] = serde_json::json!({});
                }
                if let Some(resume) = patch.resume {
                    raw["playback"]["resume"] = resume.into();
                }
                if let Some(auto_advance) = patch.auto_advance {
                    raw["playback"]["auto_advance"] = auto_advance.into();
                }
                if let Some(repeat) = patch.repeat {
                    raw["playback"]["repeat"] = repeat.settings_value().into();
                }
                if let Some(shuffle) = patch.shuffle {
                    raw["playback"]["shuffle"] = shuffle.into();
                }
                if let Some(gapless) = patch.gapless {
                    raw["playback"]["gapless"] = gapless.into();
                }
                if let Some(volume) = volume {
                    raw["playback"]["volume"] = volume.into();
                }
                Self::write_document(&path, &raw)?;
            } else {
                Self::write_document(&path, &data)?;
            }
        }
        Ok((Self::new(path, data), changed))
    }

    /// Edit only `integration.handle_uri_scheme` on disk, preserving unrelated
    /// sections and fields of the canonical settings document.
    pub fn edit_uri_scheme_handling_at(path: PathBuf, enabled: bool) -> io::Result<(Self, bool)> {
        let (mut data, mut raw) = Self::read_for_edit(&path)?;
        let changed = data.integration.handle_uri_scheme.unwrap_or(true) != enabled;
        if changed {
            data.integration.handle_uri_scheme = Some(enabled);
            if raw.get("version").is_some() {
                raw["version"] = data.version.into();
                if !raw["integration"].is_object() {
                    raw["integration"] = serde_json::json!({});
                }
                raw["integration"]["handle_uri_scheme"] = enabled.into();
                Self::write_document(&path, &raw)?;
            } else {
                Self::write_document(&path, &data)?;
            }
        }
        Ok((Self::new(path, data), changed))
    }

    /// Edit only `remote_control` on disk, preserving unrelated sections and
    /// fields of the canonical settings document. A blank name goes back to the
    /// computer's own.
    pub fn edit_remote_control_at(
        path: PathBuf,
        enabled: Option<bool>,
        name: Option<&str>,
    ) -> io::Result<(Self, bool)> {
        let (data, mut raw) = Self::read_for_edit(&path)?;
        let mut store = Self::new(path, data);
        if let Some(enabled) = enabled {
            store.set_remote_control_enabled(enabled);
        }
        if let Some(name) = name {
            store.set_remote_control_name(name);
        }
        let changed = std::mem::take(&mut store.dirty);
        if changed {
            if let Some(document) = raw
                .as_object_mut()
                .filter(|document| document.contains_key("version"))
            {
                document.insert("version".to_owned(), store.data.version.into());
                let chosen = &store.data.remote_control;
                let mut section = document
                    .remove("remote_control")
                    .and_then(|section| match section {
                        serde_json::Value::Object(section) => Some(section),
                        _ => None,
                    })
                    .unwrap_or_default();
                // Absent rather than `false`, so a default document stays free of the section.
                section.remove("enabled");
                section.remove("name");
                if chosen.enabled {
                    section.insert("enabled".to_owned(), true.into());
                }
                if let Some(name) = &chosen.name {
                    section.insert("name".to_owned(), name.as_str().into());
                }
                if !section.is_empty() {
                    document.insert("remote_control".to_owned(), section.into());
                }
                Self::write_document(&store.path, &raw)?;
            } else {
                Self::write_document(&store.path, &store.data)?;
            }
        }
        Ok((Self::new(store.path, store.data), changed))
    }

    /// Edit `online_video.replay_cache_enabled` and/or `online_video.replay_cache_max_bytes`
    /// on disk, preserving unrelated sections and fields of the canonical settings document.
    pub fn edit_replay_cache_at(
        path: PathBuf,
        enabled: Option<bool>,
        max_bytes: Option<u64>,
    ) -> io::Result<(Self, bool)> {
        if let Some(limit) = max_bytes
            && !(crate::replay_cache::MIN_REPLAY_CACHE_CAPACITY_BYTES
                ..=crate::replay_cache::MAX_REPLAY_CACHE_CAPACITY_BYTES)
                .contains(&limit)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "replay cache limit is out of bounds",
            ));
        }
        let (mut data, mut raw) = Self::read_for_edit(&path)?;
        let current = Self::new(path.clone(), data.clone());
        let mut changed = false;
        if let Some(enabled) = enabled
            && current.replay_cache_enabled() != enabled
        {
            data.online_video.replay_cache_enabled = enabled;
            changed = true;
        }
        if let Some(limit) = max_bytes
            && current.replay_cache_max_bytes() != limit
        {
            data.online_video.replay_cache_max_bytes = Some(limit);
            changed = true;
        }
        if changed {
            if raw.get("version").is_some() {
                raw["version"] = data.version.into();
                if !raw["online_video"].is_object() {
                    raw["online_video"] = serde_json::json!({});
                }
                if let Some(enabled) = enabled {
                    raw["online_video"]["replay_cache_enabled"] = enabled.into();
                }
                if let Some(limit) = max_bytes {
                    raw["online_video"]["replay_cache_max_bytes"] = limit.into();
                }
                Self::write_document(&path, &raw)?;
            } else {
                Self::write_document(&path, &data)?;
            }
        }
        Ok((Self::new(path, data), changed))
    }

    /// Save the karaoke vocal blend level (percent; 0 removes the key, the default), preserving
    /// unrelated sections and unknown keys. A level above 100 is rejected before any write.
    pub fn edit_karaoke_vocal_level_at(path: PathBuf, level: u8) -> io::Result<(Self, bool)> {
        if level > crate::karaoke::MAX_VOCAL_LEVEL {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the vocal level is a percentage from 0 to 100",
            ));
        }
        let (mut data, mut raw) = Self::read_for_edit(&path)?;
        let next = (level > 0).then_some(level);
        let changed = data.lyrics.karaoke_vocal_level != next;
        data.lyrics.karaoke_vocal_level = next;
        if changed {
            if raw.get("version").is_some() {
                raw["version"] = data.version.into();
                if !raw["lyrics"].is_object() {
                    raw["lyrics"] = serde_json::json!({});
                }
                let lyrics = raw["lyrics"].as_object_mut().expect("lyrics is an object");
                match next {
                    Some(level) => {
                        lyrics.insert("karaoke_vocal_level".to_owned(), level.into());
                    }
                    None => {
                        lyrics.remove("karaoke_vocal_level");
                    }
                }
                if lyrics.is_empty() {
                    raw.as_object_mut()
                        .expect("settings document is an object")
                        .remove("lyrics");
                }
                Self::write_document(&path, &raw)?;
            } else {
                Self::write_document(&path, &data)?;
            }
        }
        Ok((Self::new(path, data), changed))
    }

    /// Save the karaoke service URL (normalized; blank removes it) and apply `token` to the
    /// stored bearer token, preserving unrelated sections and unknown keys. An invalid URL is
    /// rejected before anything is written.
    pub fn edit_karaoke_service_at(
        path: PathBuf,
        service_url: &str,
        token: &crate::karaoke::KaraokeTokenEdit,
    ) -> io::Result<(Self, bool)> {
        use crate::karaoke::KaraokeTokenEdit;
        let url = crate::karaoke::normalize_service_url(service_url)
            .map_err(|message| io::Error::new(io::ErrorKind::InvalidInput, message))?;
        let (mut data, mut raw) = Self::read_for_edit(&path)?;
        let next_token = match token {
            KaraokeTokenEdit::Keep {} => data.lyrics.karaoke_service_token.clone(),
            KaraokeTokenEdit::Clear {} => None,
            KaraokeTokenEdit::Set { token } => {
                Some(token.trim().to_owned()).filter(|token| !token.is_empty())
            }
        };
        let changed = data.lyrics.karaoke_service_url != url
            || data.lyrics.karaoke_service_token != next_token;
        data.lyrics.karaoke_service_url = url.clone();
        data.lyrics.karaoke_service_token = next_token.clone();
        if changed {
            if raw.get("version").is_some() {
                raw["version"] = data.version.into();
                if !raw["lyrics"].is_object() {
                    raw["lyrics"] = serde_json::json!({});
                }
                let lyrics = raw["lyrics"].as_object_mut().expect("lyrics is an object");
                for (key, value) in [
                    ("karaoke_service_url", url),
                    ("karaoke_service_token", next_token),
                ] {
                    match value {
                        Some(value) => {
                            lyrics.insert(key.to_owned(), value.into());
                        }
                        None => {
                            lyrics.remove(key);
                        }
                    }
                }
                if lyrics.is_empty() {
                    raw.as_object_mut()
                        .expect("settings document is an object")
                        .remove("lyrics");
                }
                Self::write_document(&path, &raw)?;
            } else {
                Self::write_document(&path, &data)?;
            }
        }
        Ok((Self::new(path, data), changed))
    }

    /// Edit `screenshots.format` and/or `screenshots.directory` on disk,
    /// preserving unrelated sections and fields of the canonical settings
    /// document. Rejects relative or empty directory paths before writing.
    pub fn edit_screenshots_at(
        path: PathBuf,
        patch: ScreenshotSettingsPatch,
    ) -> io::Result<(Self, bool)> {
        let normalized_dir: Option<Option<String>> = match patch.directory {
            None => None,
            Some(None) => Some(None),
            Some(Some(directory)) => {
                if !directory.is_absolute() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "screenshot folder must be an absolute path",
                    ));
                }
                let text = directory
                    .to_str()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "screenshot folder must be valid UTF-8",
                        )
                    })?;
                Some(Some(text.to_owned()))
            }
        };

        let (mut data, mut raw) = Self::read_for_edit(&path)?;

        let current = Self::new(path.clone(), data.clone());
        let mut changed = false;
        if let Some(format) = patch.format
            && current.screenshot_format() != format
        {
            data.screenshots.format = Some(format);
            changed = true;
        }
        if let Some(ref directory) = normalized_dir
            && data.screenshots.directory != *directory
        {
            data.screenshots.directory = directory.clone();
            changed = true;
        }

        if changed {
            if raw.get("version").is_some() {
                raw["version"] = data.version.into();
                if !raw["screenshots"].is_object() {
                    raw["screenshots"] = serde_json::json!({});
                }
                if let Some(format) = patch.format {
                    raw["screenshots"]["format"] =
                        serde_json::to_value(format).map_err(io::Error::other)?;
                }
                if let Some(directory) = normalized_dir {
                    match directory {
                        Some(path_text) => {
                            raw["screenshots"]["directory"] = path_text.into();
                        }
                        None => {
                            if let Some(object) = raw["screenshots"].as_object_mut() {
                                object.remove("directory");
                            }
                        }
                    }
                }
                Self::write_document(&path, &raw)?;
            } else {
                Self::write_document(&path, &data)?;
            }
        }

        Ok((Self::new(path, data), changed))
    }

    /// Edit only the on-disk subtitle defaults and return a new, clean view of
    /// the profile. Unrelated sections and fields of a canonical document are
    /// preserved. Rejects non-finite scale before writing.
    pub fn edit_subtitles_at(
        path: PathBuf,
        patch: SubtitleSettingsPatch,
    ) -> io::Result<(Self, bool)> {
        let normalized_scale = match patch.scale {
            Some(scale) if scale.is_finite() => Some(subtitle_style::normalized_scale(Some(scale))),
            Some(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "subtitle scale must be finite",
                ));
            }
            None => None,
        };
        let normalized_position = patch
            .position
            .map(|pos| subtitle_style::normalized_position(Some(pos)));
        let normalized_style = patch
            .style
            .as_deref()
            .map(|key| subtitle_style::from_key(Some(key)).key.to_owned());
        let normalized_language = patch
            .default_language
            .as_ref()
            .map(|choice| subtitle_style::normalize_language_preference(choice.as_deref()));

        let (mut data, mut raw) = Self::read_for_edit(&path)?;

        let current = Self::new(path.clone(), data.clone());
        let mut changed = false;
        if let Some(scale) = normalized_scale
            && current.subtitle_scale() != scale
        {
            data.subtitles.scale = Some(scale);
            changed = true;
        }
        if let Some(position) = normalized_position
            && current.subtitle_position() != position
        {
            data.subtitles.position = Some(position);
            changed = true;
        }
        if let Some(ref style) = normalized_style
            && current.subtitle_style().key != style
        {
            data.subtitles.style = Some(style.clone());
            changed = true;
        }
        if let Some(ref language) = normalized_language
            && current.subtitle_default_language() != *language
        {
            data.subtitles.default_language = language.clone();
            changed = true;
        }
        let last_choice = match (&patch.last_choice, &normalized_language) {
            (Some(last), _) => Some(last.clone()).filter(|last| !last.is_empty()),
            (None, Some(_)) => None,
            (None, None) => data.subtitles.last_choice.clone(),
        };
        if data.subtitles.last_choice != last_choice {
            data.subtitles.last_choice.clone_from(&last_choice);
            changed = true;
        }
        if let Some(auto_load) = patch.auto_load_external
            && current.subtitle_auto_load_external() != auto_load
        {
            data.subtitles.auto_load_external = Some(auto_load);
            changed = true;
        }

        if changed {
            if raw.get("version").is_some() {
                raw["version"] = data.version.into();
                if !raw["subtitles"].is_object() {
                    raw["subtitles"] = serde_json::json!({});
                }
                if let Some(scale) = normalized_scale {
                    raw["subtitles"]["scale"] = scale.into();
                }
                if let Some(position) = normalized_position {
                    raw["subtitles"]["position"] = position.into();
                }
                if let Some(style) = normalized_style {
                    raw["subtitles"]["style"] = style.into();
                }
                if let Some(language) = normalized_language {
                    match language {
                        Some(code) => raw["subtitles"]["default_language"] = code.into(),
                        None => {
                            if let Some(object) = raw["subtitles"].as_object_mut() {
                                object.remove("default_language");
                            }
                        }
                    }
                }
                match last_choice {
                    Some(last) => raw["subtitles"]["last_choice"] = last.into(),
                    None => {
                        if let Some(object) = raw["subtitles"].as_object_mut() {
                            object.remove("last_choice");
                        }
                    }
                }
                if let Some(auto_load) = patch.auto_load_external {
                    raw["subtitles"]["auto_load_external"] = auto_load.into();
                }
                Self::write_document(&path, &raw)?;
            } else {
                Self::write_document(&path, &data)?;
            }
        }

        Ok((Self::new(path, data), changed))
    }

    /// Replace the document in one step. One that cannot be read, or that a newer player wrote,
    /// stays; a damaged one is copied first.
    fn write_document(path: &Path, data: &impl serde::Serialize) -> io::Result<()> {
        match read_document(path)? {
            Found::Newer => return Err(viewer_file::written_by_a_newer_player()),
            Found::Damaged => viewer_file::keep_copy(path)?,
            Found::Missing | Found::Known(_) => {}
        }
        // The settings may be a link into a folder the viewer keeps elsewhere. The file there
        // is replaced and the link stays.
        let linked = path
            .is_symlink()
            .then(|| fs::canonicalize(path))
            .transpose()?;
        let path = linked.as_deref().unwrap_or(path);
        let parent = path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)?;
        let json = serde_json::to_vec_pretty(data).map_err(io::Error::other)?;
        let mut staging = tempfile::NamedTempFile::new_in(parent)?;
        staging.write_all(&json)?;
        // Without it a power cut can leave the new name on an empty file.
        staging.as_file().sync_all()?;
        let mut tries = 0;
        loop {
            match staging.persist(path) {
                Ok(_) => return Ok(()),
                Err(refusal)
                    if crate::queue_resume::refused_for_now(&refusal.error, &mut tries) =>
                {
                    staging = refusal.file;
                }
                Err(refusal) => return Err(refusal.error),
            }
        }
    }
}

/// The document at `path`: the settings this player knows, and all of it. A document of the old
/// Windows player comes back in the shape of today.
fn read_document(path: &Path) -> io::Result<Found<(Settings, Value)>> {
    viewer_file::read(path, |bytes| {
        let Ok(document @ Value::Object(_)) = serde_json::from_slice::<Value>(bytes) else {
            return Found::Damaged;
        };
        if let Some(version) = document.get("version") {
            return match version.as_u64() {
                None | Some(0) => Found::Damaged,
                Some(version) if version > SETTINGS_VERSION.into() => Found::Newer,
                Some(_) => Found::Known((known_settings(&document), document)),
            };
        }
        std::str::from_utf8(bytes)
            .ok()
            .and_then(Settings::load)
            .and_then(|data| Some((data.clone(), serde_json::to_value(data).ok()?)))
            .map_or(Found::Damaged, Found::Known)
    })
}

/// The settings of a document of this version or an older one. A member that makes no sense here,
/// such as a choice only a newer player has, gives its default and takes nothing else with it.
fn known_settings(document: &Value) -> Settings {
    let read = |document: Value| {
        let mut settings = serde_json::from_value::<Settings>(document).ok()?;
        settings.version = SETTINGS_VERSION;
        Some(settings)
    };
    read(document.clone()).unwrap_or_else(|| {
        let mut known = serde_json::json!({ "version": SETTINGS_VERSION });
        for (section, members) in document.as_object().into_iter().flatten() {
            for (key, value) in members.as_object().into_iter().flatten() {
                let mut with_it = known.clone();
                with_it[section.as_str()][key.as_str()] = value.clone();
                if read(with_it.clone()).is_some() {
                    known = with_it;
                }
            }
        }
        read(known).unwrap_or_default()
    })
}

/// Add the path of every setting that differs between two documents to `changed`.
fn note_changes(
    before: &Value,
    after: &Value,
    path: &mut SettingPath,
    changed: &mut BTreeSet<SettingPath>,
) {
    if before == after {
        return;
    }
    if !(before.is_object() || after.is_object()) {
        changed.insert(path.clone());
        return;
    }
    let none = Map::new();
    let (before, after) = (
        before.as_object().unwrap_or(&none),
        after.as_object().unwrap_or(&none),
    );
    let names: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    for name in names {
        path.push(name.clone());
        let side = |members: &Map<String, Value>| members.get(name).cloned().unwrap_or_default();
        note_changes(&side(before), &side(after), path, changed);
        path.pop();
    }
}

fn value_at(document: &Value, path: &[String]) -> Value {
    path.iter()
        .try_fold(document, |value, name| value.get(name))
        .cloned()
        .unwrap_or_default()
}

/// Set one setting of `document`, or remove it when `value` is null, and with it a section that
/// has nothing else.
fn put(document: &mut Value, path: &[String], value: Value) {
    let Some((name, rest)) = path.split_first() else {
        *document = value;
        return;
    };
    if !document.is_object() {
        if value.is_null() {
            return;
        }
        *document = Value::Object(Map::new());
    }
    let members = document.as_object_mut().expect("an object since above");
    if value.is_null() && !members.contains_key(name) {
        return;
    }
    let member = members.entry(name.clone()).or_insert(Value::Null);
    put(member, rest, value);
    if member.is_null() || (!rest.is_empty() && member.as_object().is_some_and(Map::is_empty)) {
        members.remove(name);
    }
}

fn normalized_volume(volume: Option<f64>) -> Option<f64> {
    volume
        .filter(|volume| volume.is_finite())
        .map(|volume| volume.clamp(0.0, MAX_VOLUME))
}

fn normalized_video_adjustment(value: Option<f64>) -> Option<f64> {
    value
        .filter(|value| value.is_finite())
        .map(|value| value.clamp(MIN_VIDEO_ADJUSTMENT, MAX_VIDEO_ADJUSTMENT))
}

fn normalized_audio_device(device: Option<&str>) -> &str {
    device
        .map(str::trim)
        .filter(|device| !device.is_empty())
        .unwrap_or(DEFAULT_AUDIO_DEVICE)
}

fn audio_device_setting(device: &str) -> Option<String> {
    if device == DEFAULT_AUDIO_DEVICE {
        None
    } else {
        Some(device.to_owned())
    }
}

fn video_adjustment_setting(value: f64) -> Option<f64> {
    if (value - DEFAULT_VIDEO_ADJUSTMENT).abs() < 0.005 {
        None
    } else {
        Some(value)
    }
}

fn raw_mpv_config_setting(text: &str) -> Option<String> {
    if text.trim().is_empty() {
        None
    } else {
        Some(text.to_owned())
    }
}

fn normalized_hwdec(hwdec: Option<&str>) -> &'static str {
    match hwdec {
        Some(HWDEC_AUTO_SAFE) => HWDEC_AUTO_SAFE,
        Some(HWDEC_OFF) => HWDEC_OFF,
        // Match mpv's practical desktop default on supported systems: a clean
        // install must not fall back to software decoding for 4K HEVC. Users
        // who explicitly disable hardware decoding keep the persisted `no`.
        None => HWDEC_AUTO_SAFE,
        Some(_) => HWDEC_OFF,
    }
}

fn normalized_repeat(repeat: Option<&str>) -> &'static str {
    match repeat {
        Some(REPEAT_ONE) => REPEAT_ONE,
        Some(REPEAT_ALL) => REPEAT_ALL,
        _ => REPEAT_OFF,
    }
}

fn same_volume(current: Option<f64>, updated: f64) -> bool {
    current
        .and_then(|volume| normalized_volume(Some(volume)))
        .is_some_and(|volume| (volume - updated).abs() < 0.005)
}

fn same_video_adjustment(current: Option<f64>, updated: f64) -> bool {
    normalized_video_adjustment(current).is_some_and(|current| (current - updated).abs() < 0.005)
        || (current.is_none() && (updated - DEFAULT_VIDEO_ADJUSTMENT).abs() < 0.005)
}

#[cfg(test)]
mod kept_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use okp_test_fixtures::unique_temp_dir;

    fn store() -> SettingsStore {
        SettingsStore::new(PathBuf::from("unused.json"), Settings::default())
    }

    type Edit = fn(&mut SettingsStore);

    /// Each edit alone has to be noticed by the next save, and the same value again not.
    fn marks_dirty_once<const N: usize>(edits: [(&str, Edit); N]) {
        for (name, edit) in edits {
            let mut settings = store();
            edit(&mut settings);
            assert!(settings.dirty, "{name} would not be saved");
            settings.dirty = false;
            edit(&mut settings);
            assert!(!settings.dirty, "{name} did not change");
        }
    }

    /// A virus scanner opens a file that was just written, and Windows then does not replace it.
    #[cfg(windows)]
    #[test]
    fn a_vocal_level_is_saved_although_a_scanner_reads_the_file_for_a_moment() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("karaoke.json");
        SettingsStore::edit_karaoke_vocal_level_at(path.clone(), 40).unwrap();
        let scanner = fs::File::options()
            .read(true)
            .share_mode(1) // others may read it, not replace it
            .open(&path)
            .unwrap();
        let scan = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            drop(scanner);
        });

        let saved = SettingsStore::edit_karaoke_vocal_level_at(path.clone(), 60);

        scan.join().unwrap();
        assert!(saved.is_ok(), "{:?}", saved.err());
        assert_eq!(SettingsStore::open_at(path).karaoke_vocal_level(), 60);
    }

    #[test]
    fn remote_control_is_off_until_chosen_and_leaves_a_default_document_alone() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("settings.json");
        let mut store = SettingsStore::open_at(path.clone());
        assert!(!store.remote_control_enabled());
        assert_eq!(store.remote_control_name(), None);
        store.set_volume(50.0);
        store.save().unwrap();
        assert!(
            !fs::read_to_string(&path)
                .unwrap()
                .contains("remote_control")
        );

        store.set_remote_control_enabled(true);
        store.set_remote_control_name("  Living\u{7} room ");
        store.save().unwrap();
        let mut store = SettingsStore::open_at(path.clone());
        assert!(store.remote_control_enabled());
        assert_eq!(store.remote_control_name(), Some("Living room"));
        store.set_remote_control_name(" ");
        store.save().unwrap();
        assert_eq!(SettingsStore::open_at(path).remote_control_name(), None);
    }

    #[test]
    fn libraries_marked_as_adult_are_kept_and_a_default_document_has_none() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("settings.json");
        let (films, clips) = (
            "00000000000000000000000000000901",
            "00000000000000000000000000000906",
        );
        let mut store = SettingsStore::open_at(path.clone());
        store.set_volume(50.0);
        store.save().unwrap();
        assert!(!fs::read_to_string(&path).unwrap().contains("jellyfin"));

        assert!(store.set_library_adult(films, true));
        assert!(store.set_library_adult("00000000-0000-0000-0000-000000000906", true));
        assert!(store.set_library_adult(clips, true), "it is marked already");
        assert!(!store.set_library_adult("no library", true));
        store.save().unwrap();
        let mut store = SettingsStore::open_at(path.clone());
        assert_eq!(store.adult_libraries(), [films, clips]);

        assert!(store.set_library_adult(films, false));
        store.save().unwrap();
        assert_eq!(SettingsStore::open_at(path).adult_libraries(), [clips]);
    }

    #[test]
    fn a_damaged_adult_mark_does_not_close_the_whole_library() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("settings.json");
        let marked = "00000000000000000000000000000906";
        let text = format!(r#"{{"version":1,"jellyfin":{{"adult_libraries":["?","{marked}"]}}}}"#);
        fs::write(&path, text).unwrap();
        assert_eq!(SettingsStore::open_at(path).adult_libraries(), [marked]);
    }

    #[test]
    fn a_scoped_appearance_edit_preserves_other_members_of_a_legacy_profile() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(
            &path,
            r#"{"version":1,"appearance":{"theme":" Dark ","accent_source":"System","future":"keep"},"audio":{"device":"auto"},"custom":{"rate":7}}"#,
        )
        .unwrap();
        let store = SettingsStore::open_at(path.clone());
        assert_eq!(store.appearance_theme(), AppearanceTheme::Dark);
        let (store, changed) =
            SettingsStore::edit_appearance_at(path.clone(), AppearanceTheme::Light).unwrap();
        assert!(changed);
        assert_eq!(store.appearance_theme(), AppearanceTheme::Light);
        assert!(
            !SettingsStore::edit_appearance_at(path.clone(), AppearanceTheme::Light)
                .unwrap()
                .1
        );
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["version"], crate::settings::SETTINGS_VERSION);
        assert_eq!(saved["appearance"]["accent_source"], "System");
        assert_eq!(saved["appearance"]["future"], "keep");
        assert_eq!(saved["custom"]["rate"], 7);
        assert_eq!(saved["audio"]["device"], "auto");
        assert_eq!(
            SettingsStore::open_at(path.clone()).appearance_theme(),
            AppearanceTheme::Light,
        );
        assert!(
            SettingsStore::edit_appearance_at(path.clone(), AppearanceTheme::Auto)
                .unwrap()
                .1
        );
        assert_eq!(
            SettingsStore::open_at(path).appearance_theme(),
            AppearanceTheme::Auto,
        );
    }

    #[test]
    fn a_failed_appearance_edit_keeps_the_last_valid_theme_and_the_newer_profile() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let (store, _) =
            SettingsStore::edit_appearance_at(path.clone(), AppearanceTheme::Light).unwrap();
        let newer = r#"{"version":65535,"appearance":{"theme":"Auto"}}"#;
        fs::write(&path, newer).unwrap();
        assert!(SettingsStore::edit_appearance_at(path.clone(), AppearanceTheme::Auto).is_err());
        assert_eq!(store.appearance_theme(), AppearanceTheme::Light);
        assert_eq!(fs::read_to_string(path).unwrap(), newer);
    }

    #[test]
    fn volume_defaults_to_one_hundred() {
        assert_eq!(store().volume(), 100.0);
    }

    #[test]
    fn playback_defaults_match_player_modes() {
        let settings = store();

        assert!(settings.resume_enabled());
        assert!(settings.auto_advance_enabled());
        assert!(!settings.shuffle_enabled());
        assert_eq!(settings.repeat_mode(), "off");
        assert!(!settings.gapless_enabled(GaplessPlaybackCapability::Available));
    }

    #[test]
    fn stores_clamped_finite_volume() {
        let mut settings = store();

        settings.set_volume(140.0);

        assert_eq!(settings.volume(), 130.0);
        assert!(settings.dirty);
    }

    #[test]
    fn ignores_non_finite_volume() {
        let mut settings = store();

        settings.set_volume(f64::NAN);

        assert_eq!(settings.volume(), 100.0);
        assert!(!settings.dirty);
    }

    #[test]
    fn unchanged_volume_does_not_mark_dirty() {
        let mut settings = store();

        settings.set_volume(100.0);
        settings.dirty = false;
        settings.set_volume(100.002);

        assert!(!settings.dirty);
    }

    #[test]
    fn auto_update_checks_default_on() {
        assert!(store().auto_check_updates());
    }

    #[test]
    fn appearance_theme_defaults_to_auto_and_persists_light() {
        let mut settings = store();
        assert_eq!(settings.appearance_theme(), AppearanceTheme::Auto);

        settings.set_appearance_theme(AppearanceTheme::Light);
        assert_eq!(settings.appearance_theme(), AppearanceTheme::Light);
        assert!(settings.dirty);
    }

    #[test]
    fn history_retention_defaults_to_forever_and_marks_changes_dirty_once() {
        let mut settings = store();
        assert_eq!(settings.history_retention(), HistoryRetention::Forever);

        settings.set_history_retention(HistoryRetention::Days30);
        assert_eq!(settings.history_retention(), HistoryRetention::Days30);
        assert_eq!(settings.data.privacy.history_retention_days, Some(30));
        assert!(settings.dirty);

        settings.dirty = false;
        settings.set_history_retention(HistoryRetention::Days30);
        assert!(!settings.dirty);
    }

    #[test]
    fn history_retention_saves_as_human_readable_json_and_reloads() {
        let dir = unique_temp_dir("okp-history-retention-settings");
        let path = dir.path().join("settings.json");
        let mut settings = SettingsStore::new(path.clone(), Settings::default());

        settings.set_history_retention(HistoryRetention::Days365);
        settings.save().expect("retention setting should save");

        let json = fs::read_to_string(&path).expect("settings should be readable");
        assert!(json.contains("\"history_retention_days\": 365"));
        let loaded = Settings::load(&json).expect("settings should reload");
        assert_eq!(
            HistoryRetention::from_days(loaded.privacy.history_retention_days),
            HistoryRetention::Days365
        );
        dir.close().expect("temp settings dir should be removed");
    }

    #[test]
    fn a_scoped_retention_edit_preserves_other_members_and_rejects_newer_schema() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(
            &path,
            r#"{"version":1,"appearance":{"theme":"Light"},"custom":{"keep":true}}"#,
        )
        .unwrap();

        let (store, changed) =
            SettingsStore::edit_history_retention_at(path.clone(), HistoryRetention::Days30)
                .unwrap();
        assert!(changed);
        assert_eq!(store.history_retention(), HistoryRetention::Days30);
        assert!(
            !SettingsStore::edit_history_retention_at(path.clone(), HistoryRetention::Days30)
                .unwrap()
                .1
        );

        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["version"], crate::settings::SETTINGS_VERSION);
        assert_eq!(saved["appearance"]["theme"], "Light");
        assert_eq!(saved["custom"]["keep"], true);
        assert_eq!(saved["privacy"]["history_retention_days"], 30);

        let newer = r#"{"version":65535,"privacy":{"history_retention_days":7}}"#;
        fs::write(&path, newer).unwrap();
        assert!(
            SettingsStore::edit_history_retention_at(path.clone(), HistoryRetention::Days90)
                .is_err()
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), newer);
    }

    #[test]
    fn uri_scheme_default_restore_flag_is_absent_until_set_and_marks_dirty_once() {
        let mut settings = store();
        assert!(!settings.restore_uri_scheme_default());

        settings.set_restore_uri_scheme_default(true);
        assert!(settings.restore_uri_scheme_default());
        assert!(settings.dirty);
        let saved = serde_json::to_value(&settings.data).expect("settings serialize");
        assert_eq!(
            saved["integration"]["restore_uri_scheme_default"],
            serde_json::Value::Bool(true)
        );

        settings.dirty = false;
        settings.set_restore_uri_scheme_default(true);
        assert!(!settings.dirty);

        settings.set_restore_uri_scheme_default(false);
        assert!(!settings.restore_uri_scheme_default());
        assert!(settings.dirty);
        let cleared = serde_json::to_value(&settings.data).expect("settings serialize");
        assert!(
            cleared.get("integration").is_none(),
            "a cleared flag leaves no integration section behind: {cleared}"
        );
    }

    #[test]
    fn replay_cache_defaults_on_and_toggle_marks_dirty_once() {
        let mut settings = store();
        assert!(settings.replay_cache_enabled());

        settings.set_replay_cache_enabled(false);
        assert!(!settings.replay_cache_enabled());
        assert!(settings.dirty);

        settings.dirty = false;
        settings.set_replay_cache_enabled(false);
        assert!(!settings.dirty);
    }

    #[test]
    fn replay_cache_setting_saves_and_reloads_through_the_portable_schema() {
        let dir = unique_temp_dir("okp-replay-cache-settings");
        let path = dir.path().join("settings.json");
        let mut settings = SettingsStore::new(path.clone(), Settings::default());

        settings.set_replay_cache_enabled(false);
        settings.save().expect("replay-cache setting should save");

        let json = fs::read_to_string(&path).expect("settings should be readable");
        let data = Settings::load(&json).expect("portable settings should reload");
        let reloaded = SettingsStore::new(path, data);
        assert!(!reloaded.replay_cache_enabled());
        dir.close().expect("temp settings dir should be removed");
    }

    #[test]
    fn edit_replay_cache_at_persists_limit_and_enabled_while_preserving_other_fields() {
        let dir = unique_temp_dir("okp-replay-cache-edit");
        let path = dir.path().join("settings.json");
        fs::write(
            &path,
            r#"{"version":1,"appearance":{"theme":"Light"},"custom_shell":{"keep":true}}"#,
        )
        .unwrap();

        assert!(SettingsStore::edit_replay_cache_at(path.clone(), None, Some(0)).is_err());

        let (updated, changed) = SettingsStore::edit_replay_cache_at(
            path.clone(),
            Some(false),
            Some(2 * 1024 * 1024 * 1024),
        )
        .expect("edit replay cache should succeed");
        assert!(changed);
        assert!(!updated.replay_cache_enabled());
        assert_eq!(updated.replay_cache_max_bytes(), 2 * 1024 * 1024 * 1024);

        let raw: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(raw["appearance"]["theme"], "Light");
        assert_eq!(raw["custom_shell"]["keep"], true);
        assert_eq!(raw["online_video"]["replay_cache_enabled"], false);
        assert_eq!(
            raw["online_video"]["replay_cache_max_bytes"],
            2_u64 * 1024 * 1024 * 1024
        );

        let (_, changed_again) =
            SettingsStore::edit_replay_cache_at(path, Some(false), Some(2 * 1024 * 1024 * 1024))
                .expect("idempotent edit should succeed");
        assert!(!changed_again);
        dir.close().expect("temp settings dir should be removed");
    }

    #[test]
    fn edit_screenshots_at_persists_format_and_directory_and_preserves_other_fields() {
        let dir = unique_temp_dir("okp-screenshot-settings-edit");
        let path = dir.path().join("settings.json");
        let custom_dir = dir.path().join("captures");
        fs::write(
            &path,
            r#"{"version":1,"appearance":{"theme":"Dark"},"custom_shell":{"keep":42}}"#,
        )
        .unwrap();

        // Relative paths are rejected before writing.
        assert!(
            SettingsStore::edit_screenshots_at(
                path.clone(),
                ScreenshotSettingsPatch {
                    format: None,
                    directory: Some(Some(PathBuf::from("relative/captures"))),
                },
            )
            .is_err()
        );

        let (updated, changed) = SettingsStore::edit_screenshots_at(
            path.clone(),
            ScreenshotSettingsPatch {
                format: Some(ScreenshotFormat::Jpeg),
                directory: Some(Some(custom_dir.clone())),
            },
        )
        .expect("screenshot settings edit should succeed");
        assert!(changed);
        assert_eq!(updated.screenshot_format(), ScreenshotFormat::Jpeg);
        assert_eq!(updated.screenshot_directory(), Some(custom_dir.clone()));

        let raw: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(raw["appearance"]["theme"], "Dark");
        assert_eq!(raw["custom_shell"]["keep"], 42);
        assert_eq!(raw["screenshots"]["format"], "jpeg");
        assert_eq!(
            raw["screenshots"]["directory"],
            custom_dir.to_string_lossy().as_ref()
        );

        // Idempotent edit reports unchanged.
        let (_, changed_again) = SettingsStore::edit_screenshots_at(
            path.clone(),
            ScreenshotSettingsPatch {
                format: Some(ScreenshotFormat::Jpeg),
                directory: Some(Some(custom_dir)),
            },
        )
        .expect("idempotent screenshot edit should succeed");
        assert!(!changed_again);

        // Resetting directory removes the field while keeping format and unrelated sections.
        let (reset, reset_changed) = SettingsStore::edit_screenshots_at(
            path.clone(),
            ScreenshotSettingsPatch {
                format: None,
                directory: Some(None),
            },
        )
        .expect("resetting screenshot directory should succeed");
        assert!(reset_changed);
        assert_eq!(reset.screenshot_format(), ScreenshotFormat::Jpeg);
        assert_eq!(reset.screenshot_directory(), None);

        let raw_after_reset: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(raw_after_reset["screenshots"]["format"], "jpeg");
        assert!(raw_after_reset["screenshots"].get("directory").is_none());
        assert_eq!(raw_after_reset["custom_shell"]["keep"], 42);

        dir.close().expect("temp settings dir should be removed");
    }

    #[test]
    fn audio_normalization_defaults_off() {
        assert!(!store().audio_normalization_enabled());
    }

    #[test]
    fn audio_normalization_toggle_marks_dirty_once() {
        let mut settings = store();

        settings.set_audio_normalization_enabled(true);

        assert!(settings.audio_normalization_enabled());
        assert!(settings.dirty);

        settings.dirty = false;
        settings.set_audio_normalization_enabled(true);

        assert!(!settings.dirty);
    }

    #[test]
    fn surround_downmix_defaults_off_and_toggle_marks_dirty_once() {
        let mut settings = store();

        assert!(!settings.downmix_surround_to_stereo_enabled());
        settings.set_downmix_surround_to_stereo_enabled(true);
        assert!(settings.downmix_surround_to_stereo_enabled());
        assert!(settings.dirty);

        settings.dirty = false;
        settings.set_downmix_surround_to_stereo_enabled(true);
        assert!(!settings.dirty);
    }

    #[test]
    fn audio_device_defaults_to_auto() {
        assert_eq!(store().audio_device(), "auto");
    }

    #[test]
    fn audio_device_setting_trims_and_marks_dirty_once() {
        let mut settings = store();

        settings.set_audio_device(" pulse/device ");

        assert_eq!(settings.audio_device(), "pulse/device");
        assert_eq!(settings.data.audio.device.as_deref(), Some("pulse/device"));
        assert!(settings.dirty);

        settings.dirty = false;
        settings.set_audio_device("pulse/device");

        assert!(!settings.dirty);
    }

    #[test]
    fn audio_device_stores_auto_as_none() {
        let mut settings = store();

        settings.set_audio_device("pulse/device");
        settings.dirty = false;
        settings.set_audio_device("auto");

        assert_eq!(settings.audio_device(), "auto");
        assert_eq!(settings.data.audio.device, None);
        assert!(settings.dirty);
    }

    #[test]
    fn auto_update_toggle_marks_dirty_once() {
        let mut settings = store();

        settings.set_auto_check_updates(false);

        assert!(!settings.auto_check_updates());
        assert!(settings.dirty);

        settings.dirty = false;
        settings.set_auto_check_updates(false);

        assert!(!settings.dirty);
    }

    #[test]
    fn skipped_update_versions_save_and_reload_per_channel() {
        let dir = unique_temp_dir("okp-update-skip-settings");
        let path = dir.path().join("settings.json");
        let mut settings = SettingsStore::new(path.clone(), Settings::default());

        settings
            .set_skipped_update_version(UpdateChannel::Public, Some("0.11.0-beta.2".to_owned()));
        settings.set_skipped_update_version(
            UpdateChannel::Candidate,
            Some("0.11.0-beta.2.41".to_owned()),
        );
        settings.save().expect("skip settings should save");

        let json = fs::read_to_string(&path).expect("settings should be readable");
        let reloaded = Settings::load(&json).expect("settings should reload");
        assert_eq!(
            reloaded
                .updates
                .skipped_versions
                .version(UpdateChannel::Public),
            Some("0.11.0-beta.2")
        );
        assert_eq!(
            reloaded
                .updates
                .skipped_versions
                .version(UpdateChannel::Candidate),
            Some("0.11.0-beta.2.41")
        );
        dir.close().expect("temp settings dir should be removed");
    }

    #[test]
    fn playback_toggles_mark_dirty_once() {
        let mut settings = store();

        settings.set_resume_enabled(false);
        settings.set_auto_advance_enabled(false);
        settings.set_shuffle_enabled(true);
        settings.set_repeat_mode("all");

        assert!(!settings.resume_enabled());
        assert!(!settings.auto_advance_enabled());
        assert!(settings.shuffle_enabled());
        assert_eq!(settings.repeat_mode(), "all");

        marks_dirty_once([
            ("resume", |s| s.set_resume_enabled(false)),
            ("auto-advance", |s| s.set_auto_advance_enabled(false)),
            ("shuffle", |s| s.set_shuffle_enabled(true)),
            ("repeat", |s| s.set_repeat_mode("all")),
        ]);
    }

    #[test]
    fn gapless_setting_is_persisted_only_when_capability_allows_it() {
        let mut settings = store();

        assert!(!settings.set_gapless_enabled(GaplessPlaybackCapability::Deferred, true));
        assert_eq!(settings.data.playback.gapless, None);
        assert!(!settings.dirty);

        assert!(settings.set_gapless_enabled(GaplessPlaybackCapability::Available, true));
        assert!(settings.gapless_enabled(GaplessPlaybackCapability::Available));
        assert_eq!(settings.data.playback.gapless, Some(true));
        assert!(settings.dirty);

        assert!(!settings.gapless_enabled(GaplessPlaybackCapability::Deferred));
    }

    #[test]
    fn unknown_repeat_mode_falls_back_to_off() {
        let mut settings = store();
        settings.data.playback.repeat = Some("forever".to_owned());

        assert_eq!(settings.repeat_mode(), "off");
    }

    #[test]
    fn hardware_decode_defaults_on() {
        let settings = store();

        assert!(settings.hardware_decode_enabled());
        assert_eq!(settings.hardware_decode_label(), "on");
    }

    #[test]
    fn hardware_decode_toggle_marks_dirty_once() {
        let mut settings = store();

        settings.set_hardware_decode_enabled(false);

        assert!(!settings.hardware_decode_enabled());
        assert_eq!(settings.hardware_decode_label(), "off");
        assert!(settings.dirty);

        settings.dirty = false;
        settings.set_hardware_decode_enabled(false);

        assert!(!settings.dirty);

        settings.set_hardware_decode_enabled(true);
        assert!(settings.hardware_decode_enabled());
        assert!(settings.dirty);
    }

    #[test]
    fn unknown_hardware_decode_value_falls_back_to_off() {
        let mut settings = store();
        settings.data.video.hwdec = Some("yes-please".to_owned());

        assert!(!settings.hardware_decode_enabled());
        assert_eq!(settings.hwdec_plan(None, &[]).value, "no");
    }

    #[test]
    fn a_default_install_asks_mpv_for_a_copy_free_decoder() {
        let plan = store().hwdec_plan(None, &[]);

        assert_eq!(plan.source, hwdec_policy::HwdecSource::Automatic);
        assert!(
            hwdec_policy::automatic_hwdec_is_copy_free(&plan.value),
            "default install would let mpv pick copy-back: {}",
            plan.value
        );
    }

    #[test]
    fn hardware_decode_off_asks_mpv_for_software_decoding() {
        let mut settings = store();
        settings.set_hardware_decode_enabled(false);

        let plan = settings.hwdec_plan(None, &[]);

        assert_eq!(plan.value, "no");
        assert!(!plan.source.allows_runtime_demotion());
    }

    #[test]
    fn an_unusable_mpv_conf_hwdec_still_leaves_a_safe_fallback() {
        let settings = store();
        let raw = [("hwdec".to_owned(), "not-a-real-decoder".to_owned())];

        // What the engine is asked for first, and what it is asked for if the
        // escape hatch has to be dropped because it is what broke creation.
        let primary = settings.hwdec_plan(None, &raw);
        let fallback = settings.hwdec_plan(None, &[]);

        assert_eq!(primary.value, "not-a-real-decoder");
        assert_ne!(
            fallback.value, primary.value,
            "the fallback must not carry the value that failed"
        );
        assert!(hwdec_policy::automatic_hwdec_is_copy_free(&fallback.value));
    }

    #[test]
    fn an_mpv_conf_hwdec_option_overrules_the_toggle_and_the_renderer() {
        let settings = store();
        let raw = [("hwdec".to_owned(), "vaapi-copy".to_owned())];

        let plan = settings.hwdec_plan(Some("no"), &raw);

        assert_eq!(plan.value, "vaapi-copy");
        assert!(!plan.source.allows_runtime_demotion());
    }

    #[test]
    fn video_adjustments_default_to_zero() {
        let settings = store();

        assert_eq!(
            settings.video_adjustments(),
            VideoAdjustments {
                brightness: 0.0,
                contrast: 0.0,
                saturation: 0.0,
                gamma: 0.0,
            }
        );
    }

    #[test]
    fn video_adjustments_clamp_and_mark_dirty() {
        let mut settings = store();

        settings.set_brightness(150.0);
        settings.set_contrast(-125.0);
        settings.set_saturation(25.0);
        settings.set_gamma(-10.0);

        assert_eq!(settings.brightness(), 100.0);
        assert_eq!(settings.contrast(), -100.0);
        assert_eq!(settings.saturation(), 25.0);
        assert_eq!(settings.gamma(), -10.0);

        marks_dirty_once([
            ("brightness", |s| s.set_brightness(150.0)),
            ("contrast", |s| s.set_contrast(-125.0)),
            ("saturation", |s| s.set_saturation(25.0)),
            ("gamma", |s| s.set_gamma(-10.0)),
        ]);
    }

    #[test]
    fn video_adjustments_ignore_non_finite_values() {
        let mut settings = store();

        settings.set_brightness(f64::NAN);
        settings.set_contrast(f64::INFINITY);

        assert_eq!(settings.brightness(), 0.0);
        assert_eq!(settings.contrast(), 0.0);
        assert!(!settings.dirty);
    }

    #[test]
    fn video_adjustments_store_default_as_none() {
        let mut settings = store();

        settings.set_brightness(12.0);
        assert_eq!(settings.data.video.brightness, Some(12.0));
        settings.dirty = false;

        settings.set_brightness(0.0);

        assert_eq!(settings.brightness(), 0.0);
        assert_eq!(settings.data.video.brightness, None);
        assert!(settings.dirty);
    }

    #[test]
    fn subtitle_presentation_defaults_match_windows() {
        let settings = store();

        assert_eq!(settings.subtitle_scale(), 1.0);
        assert_eq!(settings.subtitle_position(), 100);
        assert_eq!(settings.subtitle_style().key, "Default");
    }

    #[test]
    fn subtitle_presentation_normalizes_and_marks_dirty_once() {
        let mut settings = store();

        settings.set_subtitle_scale(9.0);
        settings.set_subtitle_position(-10);
        settings.set_subtitle_style("contrast");

        assert_eq!(settings.subtitle_scale(), 4.0);
        assert_eq!(settings.subtitle_position(), 0);
        assert_eq!(settings.subtitle_style().key, "Contrast");
        assert_eq!(settings.data.subtitles.style.as_deref(), Some("Contrast"));

        marks_dirty_once([
            ("scale", |s| s.set_subtitle_scale(9.0)),
            ("position", |s| s.set_subtitle_position(-10)),
            ("style", |s| s.set_subtitle_style("contrast")),
        ]);
    }

    #[test]
    fn unknown_subtitle_style_falls_back_without_persisting_an_invalid_key() {
        let mut settings = store();
        settings.data.subtitles.style = Some("Cinema".to_owned());

        assert_eq!(settings.subtitle_style().key, "Default");
        settings.set_subtitle_style("unknown");
        assert_eq!(settings.data.subtitles.style.as_deref(), Some("Cinema"));
        assert!(!settings.dirty);

        settings.set_subtitle_style("Bold");
        assert_eq!(settings.data.subtitles.style.as_deref(), Some("Bold"));
        assert!(settings.dirty);
    }

    #[test]
    fn subtitle_presentation_survives_save_and_reload() {
        let root = unique_temp_dir("okp-subtitle-settings");
        let path = root.path().join("missing-parent/settings.json");
        let mut settings = SettingsStore::new(path.clone(), Settings::default());

        settings.set_subtitle_scale(1.4);
        settings.set_subtitle_position(90);
        settings.set_subtitle_style("Contrast");
        settings.save().expect("subtitle settings should save");

        let data = fs::read_to_string(&path).expect("saved settings should be readable");
        let reloaded = Settings::load(&data).expect("saved settings should reload");
        assert_eq!(reloaded.subtitles.scale, Some(1.4));
        assert_eq!(reloaded.subtitles.position, Some(90));
        assert_eq!(reloaded.subtitles.style.as_deref(), Some("Contrast"));

        root.close()
            .expect("temporary settings directory should be removed");
    }

    #[test]
    fn the_subtitle_language_survives_a_restart_and_auto_takes_it_away() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("settings.json");
        let mut settings = SettingsStore::open_at(path.clone());
        assert_eq!(settings.subtitle_default_language(), None);
        settings.set_subtitle_default_language(None);
        assert!(!settings.dirty);

        settings.set_subtitle_default_language(Some("he,heb"));
        settings.save().unwrap();
        let mut settings = SettingsStore::open_at(path.clone());
        let saved = settings.subtitle_default_language();
        assert_eq!(saved.as_deref(), Some("he,heb"));

        settings.set_subtitle_default_language(None);
        settings.save().unwrap();
        assert_eq!(
            SettingsStore::open_at(path).subtitle_default_language(),
            None
        );
        marks_dirty_once([("language", |s| {
            s.set_subtitle_default_language(Some("ru,rus"));
        })]);
    }

    #[test]
    fn raw_mpv_config_defaults_empty() {
        assert_eq!(store().raw_mpv_config(), "");
    }

    #[test]
    fn raw_mpv_config_stores_text_and_marks_dirty_once() {
        let mut settings = store();

        settings.set_raw_mpv_config("scale=ewa_lanczossharp\nprofile=gpu-hq\n");

        assert_eq!(
            settings.raw_mpv_config(),
            "scale=ewa_lanczossharp\nprofile=gpu-hq\n"
        );
        assert!(settings.dirty);

        settings.dirty = false;
        settings.set_raw_mpv_config("scale=ewa_lanczossharp\nprofile=gpu-hq\n");

        assert!(!settings.dirty);
    }

    #[test]
    fn raw_mpv_config_is_changed_by_other_text_only() {
        let mut settings = store();
        assert!(!settings.changes_raw_mpv_config(" \n"));
        assert!(settings.changes_raw_mpv_config("profile=gpu-hq"));

        settings.set_raw_mpv_config("profile=gpu-hq\n");
        assert!(!settings.changes_raw_mpv_config("profile=gpu-hq\n"));
        assert!(settings.changes_raw_mpv_config("profile=gpu-hq\n# later\n"));
        assert!(settings.changes_raw_mpv_config(""));
    }

    #[test]
    fn raw_mpv_config_stores_blank_as_none() {
        let mut settings = store();

        settings.set_raw_mpv_config("profile=gpu-hq");
        settings.dirty = false;
        settings.set_raw_mpv_config("   \n\t");

        assert_eq!(settings.raw_mpv_config(), "");
        assert_eq!(settings.data.advanced.mpv_conf, None);
        assert!(settings.dirty);
    }

    #[test]
    fn raw_keybindings_config_stores_text_and_marks_dirty_once() {
        let mut settings = store();

        settings.set_raw_keybindings_config("play-pause=P\ncopy-frame=Shift+C\n");

        assert_eq!(
            settings.raw_keybindings_config(),
            "play-pause=P\ncopy-frame=Shift+C\n"
        );
        assert!(settings.dirty);

        settings.dirty = false;
        settings.set_raw_keybindings_config("play-pause=P\ncopy-frame=Shift+C\n");

        assert!(!settings.dirty);
    }

    #[test]
    fn raw_keybindings_config_stores_blank_as_none() {
        let mut settings = store();

        settings.set_raw_keybindings_config("play-pause=P");
        settings.dirty = false;
        settings.set_raw_keybindings_config("\n ");

        assert_eq!(settings.raw_keybindings_config(), "");
        assert_eq!(settings.data.advanced.keybindings, None);
        assert!(settings.dirty);
    }

    #[test]
    fn screenshot_settings_default_validate_and_mark_dirty_once() {
        // Windows calls no path absolute without its drive.
        const CAPTURES: &str = if cfg!(windows) {
            r"C:\captures"
        } else {
            "/captures"
        };
        let mut settings = store();
        assert_eq!(settings.screenshot_format(), ScreenshotFormat::Png);
        assert_eq!(settings.screenshot_directory(), None);

        assert!(!settings.set_screenshot_directory(Some(Path::new("relative/captures"))));
        assert!(!settings.dirty);

        settings.set_screenshot_format(ScreenshotFormat::Jpeg);
        assert!(settings.set_screenshot_directory(Some(Path::new(CAPTURES))));
        assert_eq!(settings.screenshot_format(), ScreenshotFormat::Jpeg);
        assert_eq!(
            settings.screenshot_directory().as_deref(),
            Some(Path::new(CAPTURES))
        );

        marks_dirty_once([
            ("format", |s| {
                s.set_screenshot_format(ScreenshotFormat::Jpeg)
            }),
            ("folder", |s| {
                assert!(s.set_screenshot_directory(Some(Path::new(CAPTURES))));
            }),
        ]);
    }

    #[test]
    fn screenshot_settings_persist_in_the_human_readable_document() {
        let directory = unique_temp_dir("okp-screenshot-settings");
        let path = directory.path().join("settings.json");
        let mut settings = SettingsStore::new(path.clone(), Settings::default());
        settings.set_screenshot_format(ScreenshotFormat::Webp);
        assert!(settings.set_screenshot_directory(Some(directory.path())));

        settings.save().expect("save settings");

        let json = fs::read_to_string(path).expect("read settings");
        assert!(json.contains("\"screenshots\""));
        assert!(json.contains("\"format\": \"webp\""));
        let restored = Settings::load(&json).expect("reload settings");
        assert_eq!(restored.screenshots.format, Some(ScreenshotFormat::Webp));
        assert_eq!(
            restored.screenshots.directory.as_deref(),
            directory.path().to_str()
        );
    }

    #[test]
    fn scoped_playback_edit_persists_and_preserves_unrelated_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(
            &path,
            r#"{"version":1,"appearance":{"theme":"Light","accent_source":"System"},"custom":{"keep":true}}"#,
        )
        .unwrap();

        let (store, changed) = SettingsStore::edit_playback_at(
            path.clone(),
            PlaybackSettingsPatch {
                resume: Some(false),
                auto_advance: Some(false),
                repeat: Some(crate::playlist::RepeatMode::One),
                shuffle: Some(true),
                gapless: None,
                volume: Some(75.0),
            },
            GaplessPlaybackCapability::Deferred,
        )
        .unwrap();
        assert!(changed);
        assert!(!store.resume_enabled());
        assert!(!store.auto_advance_enabled());
        assert_eq!(store.repeat_mode(), "one");
        assert!(store.shuffle_enabled());
        assert_eq!(store.volume(), 75.0);
        assert!(store.has_configured_volume());

        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["appearance"]["theme"], "Light");
        assert_eq!(saved["appearance"]["accent_source"], "System");
        assert_eq!(saved["custom"]["keep"], true);
        assert_eq!(saved["playback"]["resume"], false);
        assert_eq!(saved["playback"]["auto_advance"], false);
        assert_eq!(saved["playback"]["repeat"], "one");
        assert_eq!(saved["playback"]["shuffle"], true);
        assert_eq!(saved["playback"]["volume"], 75.0);

        let (_, repeated) = SettingsStore::edit_playback_at(
            path.clone(),
            PlaybackSettingsPatch {
                resume: Some(false),
                volume: Some(75.0),
                ..PlaybackSettingsPatch::default()
            },
            GaplessPlaybackCapability::Deferred,
        )
        .unwrap();
        assert!(!repeated);

        let before = fs::read_to_string(&path).unwrap();
        assert!(
            SettingsStore::edit_playback_at(
                path.clone(),
                PlaybackSettingsPatch {
                    gapless: Some(true),
                    ..PlaybackSettingsPatch::default()
                },
                GaplessPlaybackCapability::Deferred,
            )
            .is_err()
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), before);

        let (store, changed) = SettingsStore::edit_playback_at(
            path.clone(),
            PlaybackSettingsPatch {
                gapless: Some(true),
                ..PlaybackSettingsPatch::default()
            },
            GaplessPlaybackCapability::Available,
        )
        .unwrap();
        assert!(changed);
        assert!(store.gapless_enabled(GaplessPlaybackCapability::Available));
        assert!(!store.gapless_enabled(GaplessPlaybackCapability::Deferred));
    }

    #[test]
    fn edit_subtitles_at_persists_scoped_defaults_and_preserves_other_sections() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(
            &path,
            r#"{
                "version": 2,
                "appearance": { "theme": "Light" },
                "custom": { "keep": true }
            }"#,
        )
        .unwrap();

        let (store, changed) = SettingsStore::edit_subtitles_at(
            path.clone(),
            SubtitleSettingsPatch {
                scale: Some(1.4),
                position: Some(90),
                style: Some("Classic".to_owned()),
                default_language: Some(Some(" ru, RUS , ru ".to_owned())),
                last_choice: None,
                auto_load_external: Some(false),
            },
        )
        .unwrap();
        assert!(changed);
        assert_eq!(store.subtitle_scale(), 1.4);
        assert_eq!(store.subtitle_position(), 90);
        assert_eq!(store.subtitle_style().key, "Classic");
        assert_eq!(store.subtitle_default_language().as_deref(), Some("ru,rus"));
        assert!(!store.subtitle_auto_load_external());

        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["appearance"]["theme"], "Light");
        assert_eq!(saved["custom"]["keep"], true);
        assert_eq!(saved["subtitles"]["scale"], 1.4);
        assert_eq!(saved["subtitles"]["position"], 90);
        assert_eq!(saved["subtitles"]["style"], "Classic");
        assert_eq!(saved["subtitles"]["default_language"], "ru,rus");
        assert_eq!(saved["subtitles"]["auto_load_external"], false);

        // The last choice goes before the language, until another language is set.
        let choose = |last: &str| SubtitleSettingsPatch {
            last_choice: Some(last.to_owned()),
            ..SubtitleSettingsPatch::default()
        };
        let wish = |last| SubtitleWish::new(last, Some("ru,rus"));
        assert_eq!(store.subtitle_wish(), wish(None));
        let (chosen, changed) =
            SettingsStore::edit_subtitles_at(path.clone(), choose("he")).unwrap();
        assert!(changed && chosen.subtitle_wish() == wish(Some("he")));
        let (off, _) = SettingsStore::edit_subtitles_at(path.clone(), choose("off")).unwrap();
        assert_eq!(off.subtitle_wish(), wish(Some("off")));
        assert_eq!(
            SettingsStore::open_at(path.clone()).subtitle_wish(),
            wish(Some("off"))
        );

        // Clearing default_language removes the key and returns Auto (None).
        let (cleared, cleared_changed) = SettingsStore::edit_subtitles_at(
            path.clone(),
            SubtitleSettingsPatch {
                default_language: Some(None),
                ..SubtitleSettingsPatch::default()
            },
        )
        .unwrap();
        assert!(cleared_changed);
        assert_eq!(cleared.subtitle_default_language(), None);
        assert_eq!(cleared.subtitle_wish(), SubtitleWish::default());
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert!(saved["subtitles"].get("default_language").is_none());

        // Non-finite scale is rejected without touching the file.
        let before = fs::read_to_string(&path).unwrap();
        assert!(
            SettingsStore::edit_subtitles_at(
                path.clone(),
                SubtitleSettingsPatch {
                    scale: Some(f64::NAN),
                    ..SubtitleSettingsPatch::default()
                },
            )
            .is_err()
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
    }

    #[test]
    fn edit_karaoke_vocal_level_at_writes_one_key_and_zero_removes_it() {
        let dir = unique_temp_dir("okp-karaoke-vocal-level");
        let path = dir.path().join("settings.json");
        fs::write(
            &path,
            r#"{"version":1,"lyrics":{"karaoke_service_url":"http://svc.example"},"custom_shell":{"keep":true}}"#,
        )
        .unwrap();
        let before = fs::read_to_string(&path).unwrap();
        assert!(SettingsStore::edit_karaoke_vocal_level_at(path.clone(), 101).is_err());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            before,
            "101 writes nothing"
        );

        let (store, changed) =
            SettingsStore::edit_karaoke_vocal_level_at(path.clone(), 40).unwrap();
        assert!(changed);
        assert_eq!(store.karaoke_vocal_level(), 40);
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["lyrics"]["karaoke_vocal_level"], 40);
        assert_eq!(saved["lyrics"]["karaoke_service_url"], "http://svc.example");
        assert_eq!(saved["custom_shell"]["keep"], true);
        let (_, again) = SettingsStore::edit_karaoke_vocal_level_at(path.clone(), 40).unwrap();
        assert!(!again);

        let (store, changed) = SettingsStore::edit_karaoke_vocal_level_at(path.clone(), 0).unwrap();
        assert!(changed);
        assert_eq!(store.karaoke_vocal_level(), 0);
        assert!(
            !fs::read_to_string(&path)
                .unwrap()
                .contains("karaoke_vocal_level")
        );
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["lyrics"]["karaoke_service_url"], "http://svc.example");
    }

    #[test]
    fn edit_remote_control_at_changes_its_own_section_only() {
        let dir = unique_temp_dir("okp-remote-control-edit");
        let path = dir.path().join("settings.json");
        let read =
            || -> serde_json::Value { serde_json::from_slice(&fs::read(&path).unwrap()).unwrap() };
        fs::write(
            &path,
            r#"{"version":1,"integration":{"handle_uri_scheme":false},"remote_control":{"later":7},"custom_shell":{"keep":true}}"#,
        )
        .unwrap();

        let (store, changed) =
            SettingsStore::edit_remote_control_at(path.clone(), Some(true), Some("  Desk "))
                .unwrap();
        assert!(changed && store.remote_control_enabled());
        assert_eq!(store.remote_control_name(), Some("Desk"));
        let saved = read();
        assert_eq!(
            saved["remote_control"],
            serde_json::json!({"enabled":true,"name":"Desk","later":7})
        );
        assert_eq!(saved["integration"]["handle_uri_scheme"], false);
        assert_eq!(saved["custom_shell"]["keep"], true);
        assert!(SettingsStore::open_at(path.clone()).remote_control_enabled());

        // The same values again write nothing; each edit leaves the other field.
        assert!(
            !SettingsStore::edit_remote_control_at(path.clone(), Some(true), None)
                .unwrap()
                .1
        );
        let (store, _) =
            SettingsStore::edit_remote_control_at(path.clone(), Some(false), None).unwrap();
        assert_eq!(store.remote_control_name(), Some("Desk"));
        SettingsStore::edit_remote_control_at(path.clone(), None, Some(" ")).unwrap();
        assert_eq!(read()["remote_control"], serde_json::json!({"later":7}));

        // Nothing readable is ever overwritten.
        fs::write(&path, "not json").unwrap();
        assert!(SettingsStore::edit_remote_control_at(path.clone(), Some(true), None).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "not json");
        // A new profile gets a document of its own.
        fs::remove_file(&path).unwrap();
        SettingsStore::edit_remote_control_at(path.clone(), Some(true), None).unwrap();
        assert!(SettingsStore::open_at(path.clone()).remote_control_enabled());
    }

    #[test]
    fn edit_karaoke_service_at_writes_the_slice_one_keys_and_keeps_everything_else() {
        use crate::karaoke::KaraokeTokenEdit;
        let dir = unique_temp_dir("okp-karaoke-service-edit");
        let path = dir.path().join("settings.json");
        fs::write(
            &path,
            r#"{"version":1,"lyrics":{"lrclib_base_url":"https://lrclib.net"},"custom_shell":{"keep":true}}"#,
        )
        .unwrap();

        let before = fs::read_to_string(&path).unwrap();
        assert!(
            SettingsStore::edit_karaoke_service_at(
                path.clone(),
                "ftp://x",
                &KaraokeTokenEdit::Keep {}
            )
            .is_err()
        );
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            before,
            "a bad URL writes nothing"
        );

        let (store, changed) = SettingsStore::edit_karaoke_service_at(
            path.clone(),
            " http://svc.example:8080/ ",
            &KaraokeTokenEdit::Set {
                token: " secret-token ".to_owned(),
            },
        )
        .unwrap();
        assert!(changed);
        assert_eq!(
            store.karaoke_service_url().as_deref(),
            Some("http://svc.example:8080")
        );
        assert_eq!(
            store.karaoke_service_token().as_deref(),
            Some("secret-token")
        );
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            saved["lyrics"]["karaoke_service_url"],
            "http://svc.example:8080"
        );
        assert_eq!(saved["lyrics"]["karaoke_service_token"], "secret-token");
        assert_eq!(saved["lyrics"]["lrclib_base_url"], "https://lrclib.net");
        assert_eq!(saved["custom_shell"]["keep"], true);

        // Keep leaves the token; the same values again are no change.
        let (_, again) = SettingsStore::edit_karaoke_service_at(
            path.clone(),
            "http://svc.example:8080",
            &KaraokeTokenEdit::Keep {},
        )
        .unwrap();
        assert!(!again);

        // A blank URL and Clear remove both keys, keeping the rest of the lyrics section.
        let (cleared, changed) =
            SettingsStore::edit_karaoke_service_at(path.clone(), "  ", &KaraokeTokenEdit::Clear {})
                .unwrap();
        assert!(changed);
        assert_eq!(cleared.karaoke_service_url(), None);
        assert_eq!(cleared.karaoke_service_token(), None);
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert!(saved["lyrics"].get("karaoke_service_url").is_none());
        assert!(saved["lyrics"].get("karaoke_service_token").is_none());
        assert_eq!(saved["lyrics"]["lrclib_base_url"], "https://lrclib.net");
    }

    #[test]
    fn appearance_palette_defaults_to_befeast_and_remembers_auto_choices() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");

        // Fresh profile defaults strictly to BeFeast.
        let mut store = SettingsStore::open_at(path.clone());
        assert_eq!(store.appearance_palette(), AppearancePalette::BeFeast);
        assert_eq!(
            store.resolve_appearance(false, None).active,
            ResolvedPalette::BeFeastLight
        );
        assert_eq!(
            store.resolve_appearance(true, None).active,
            ResolvedPalette::BeFeastDark
        );

        // Opt-in Riviera remembers Riviera for Light and pairs Scope for Dark in Auto.
        store.set_appearance_palette(AppearancePalette::Riviera);
        assert_eq!(
            store.resolve_appearance(true, None).active,
            ResolvedPalette::Riviera
        );
        store.set_appearance_palette(AppearancePalette::Auto);
        assert_eq!(
            store.resolve_appearance(false, None).active,
            ResolvedPalette::Riviera
        );
        assert_eq!(
            store.resolve_appearance(true, None).active,
            ResolvedPalette::Scope
        );

        // Selecting Azure Light updates Auto's remembered Light palette while keeping Scope for Dark.
        store.set_appearance_palette(AppearancePalette::AzureLight);
        store.set_appearance_palette(AppearancePalette::Auto);
        store.save().unwrap();

        let reloaded = SettingsStore::open_at(path);
        assert_eq!(reloaded.appearance_palette(), AppearancePalette::Auto);
        assert_eq!(
            reloaded.resolve_appearance(false, None).active,
            ResolvedPalette::AzureLight
        );
        assert_eq!(
            reloaded.resolve_appearance(true, None).active,
            ResolvedPalette::Scope
        );
    }

    #[test]
    fn desktop_palette_survives_a_restart_and_follows_the_desktop_theme() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut store = SettingsStore::open_at(path.clone());
        store.set_appearance_palette(AppearancePalette::AzureLight);
        store.set_appearance_palette(AppearancePalette::Desktop);
        store.save().unwrap();

        let store = SettingsStore::open_at(path);
        assert_eq!(store.appearance_palette(), AppearancePalette::Desktop);
        // The theme decides light or dark, not the colour scheme the system reports.
        for system_dark in [false, true] {
            assert_eq!(
                store.resolve_appearance(system_dark, Some(false)).active,
                ResolvedPalette::DesktopLight
            );
            let dark = store.resolve_appearance(system_dark, Some(true));
            assert_eq!(dark.active, ResolvedPalette::DesktopDark);
            assert!(dark.is_dark());
        }
        // Without a desktop theme the palettes chosen before stay in use.
        assert_eq!(
            store.resolve_appearance(false, None).active,
            ResolvedPalette::AzureLight
        );
        assert_eq!(
            store.resolve_appearance(true, None).active,
            ResolvedPalette::Scope
        );
    }
}
