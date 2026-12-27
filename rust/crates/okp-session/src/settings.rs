use okp_core::gapless::{GaplessPlaybackCapability, PlaylistTransitionPath, gapless_setting_state};
use okp_core::playlist::RepeatMode as CoreRepeatMode;
use okp_core::settings::{AppearanceTheme, HistoryRetention};
use okp_core::settings_navigation::{
    SETTINGS_RAIL_ORDER, SettingsPage, SettingsSearchResult, search_settings_with,
};
use okp_core::settings_store::{PlaybackSettingsPatch, ScreenshotSettingsPatch, SettingsStore};
use okp_core::shortcuts::{ShortcutEdit, edit_mac_shortcuts};
use serde::{Deserialize, Serialize};
use std::io;

use crate::commands::CommandRegistry;
use crate::protocol::{DispatchResult, RejectReason, RepeatMode};

/// The shared session opens the next item after libmpv reports end-of-file, so
/// continuous gapless audio cannot be promised until engine-managed transitions exist.
pub const SESSION_GAPLESS_CAPABILITY: GaplessPlaybackCapability =
    GaplessPlaybackCapability::for_transition_path(
        PlaylistTransitionPath::ShellManagedAfterEndFile,
    );

/// The appearance command accepts every theme returned by the settings view.
pub use okp_core::settings::AppearanceTheme as AppearanceSelection;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GaplessSettingView {
    pub enabled: bool,
    pub available: bool,
    pub state_label: String,
    pub action_label: String,
    pub detail: String,
}

impl GaplessSettingView {
    pub fn project(enabled: bool, capability: GaplessPlaybackCapability) -> Self {
        let state = gapless_setting_state(enabled, capability);
        Self {
            enabled: state.enabled,
            available: state.can_toggle,
            state_label: state.state_label.to_owned(),
            action_label: state.action_label.to_owned(),
            detail: state.detail.to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlaybackSettingsView {
    pub resume: bool,
    pub auto_advance: bool,
    pub repeat: RepeatMode,
    pub shuffle: bool,
    pub default_volume: f64,
    pub gapless: GaplessSettingView,
}

impl PlaybackSettingsView {
    pub(crate) fn new(store: Option<&SettingsStore>) -> Self {
        Self::from_store_with_capability(store, SESSION_GAPLESS_CAPABILITY)
    }

    pub fn from_store_with_capability(
        store: Option<&SettingsStore>,
        capability: GaplessPlaybackCapability,
    ) -> Self {
        let resume = store.is_none_or(SettingsStore::resume_enabled);
        let auto_advance = store.is_none_or(SettingsStore::auto_advance_enabled);
        let repeat = store.map_or(RepeatMode::Off, |store| {
            CoreRepeatMode::from_settings_value(store.repeat_mode()).into()
        });
        let shuffle = store.is_some_and(SettingsStore::shuffle_enabled);
        let default_volume = store.map_or(100.0, SettingsStore::volume);
        let gapless_enabled = store.is_some_and(|store| store.gapless_enabled(capability));
        Self {
            resume,
            auto_advance,
            repeat,
            shuffle,
            default_volume,
            gapless: GaplessSettingView::project(gapless_enabled, capability),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsView {
    pub theme: AppearanceTheme,
    pub sections: Vec<SettingsDestination>,
    pub about: SettingsDestination,
    /// What to tell the viewer once about a settings file that could not be used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

impl SettingsView {
    pub(crate) fn new(store: Option<&SettingsStore>) -> Self {
        Self {
            theme: store.map_or(AppearanceTheme::Auto, SettingsStore::appearance_theme),
            sections: SETTINGS_RAIL_ORDER.into_iter().map(Into::into).collect(),
            about: SettingsPage::About.into(),
            notice: store.and_then(SettingsStore::notice).map(str::to_owned),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsDestination {
    pub id: SettingsPage,
    pub title: String,
    pub available: bool,
}

impl From<SettingsPage> for SettingsDestination {
    fn from(page: SettingsPage) -> Self {
        Self {
            id: page,
            title: page.title().to_owned(),
            available: matches!(
                page,
                SettingsPage::Appearance
                    | SettingsPage::Playback
                    | SettingsPage::Subtitles
                    | SettingsPage::Audio
                    | SettingsPage::Video
                    | SettingsPage::Shortcuts
                    | SettingsPage::Integration
                    | SettingsPage::Advanced
                    | SettingsPage::Updates
                    | SettingsPage::About
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsSearchHit {
    pub label: String,
    pub destination: SettingsDestination,
}

pub(crate) fn search(text: &str) -> Vec<SettingsSearchHit> {
    let controls = [
        SettingsSearchResult {
            label: "Keyboard shortcuts",
            page: SettingsPage::Shortcuts,
        },
        SettingsSearchResult {
            label: "Custom mpv.conf",
            page: SettingsPage::Advanced,
        },
        SettingsSearchResult {
            label: "App theme",
            page: SettingsPage::Appearance,
        },
        SettingsSearchResult {
            label: "Player surface",
            page: SettingsPage::Appearance,
        },
        SettingsSearchResult {
            label: "Window chrome",
            page: SettingsPage::Appearance,
        },
        SettingsSearchResult {
            label: "Fullscreen caption",
            page: SettingsPage::Appearance,
        },
        SettingsSearchResult {
            label: "Accent",
            page: SettingsPage::Appearance,
        },
        SettingsSearchResult {
            label: "Resume playback",
            page: SettingsPage::Playback,
        },
        SettingsSearchResult {
            label: "Auto-advance",
            page: SettingsPage::Playback,
        },
        SettingsSearchResult {
            label: "Repeat default",
            page: SettingsPage::Playback,
        },
        SettingsSearchResult {
            label: "Shuffle default",
            page: SettingsPage::Playback,
        },
        SettingsSearchResult {
            label: "Gapless playback",
            page: SettingsPage::Playback,
        },
        SettingsSearchResult {
            label: "Default volume",
            page: SettingsPage::Playback,
        },
        SettingsSearchResult {
            label: "Subtitle style",
            page: SettingsPage::Subtitles,
        },
        SettingsSearchResult {
            label: "Subtitle size",
            page: SettingsPage::Subtitles,
        },
        SettingsSearchResult {
            label: "Subtitle position",
            page: SettingsPage::Subtitles,
        },
        SettingsSearchResult {
            label: "Default subtitle language",
            page: SettingsPage::Subtitles,
        },
        SettingsSearchResult {
            label: "Auto-load external subtitles",
            page: SettingsPage::Subtitles,
        },
        SettingsSearchResult {
            label: "Subtitle delay",
            page: SettingsPage::Subtitles,
        },
        SettingsSearchResult {
            label: "Secondary subtitles",
            page: SettingsPage::Subtitles,
        },
        SettingsSearchResult {
            label: "Subtitle providers",
            page: SettingsPage::Subtitles,
        },
        SettingsSearchResult {
            label: "Audio output device",
            page: SettingsPage::Audio,
        },
        SettingsSearchResult {
            label: "Loudness normalization",
            page: SettingsPage::Audio,
        },
        SettingsSearchResult {
            label: "Downmix surround to stereo",
            page: SettingsPage::Audio,
        },
        SettingsSearchResult {
            label: "Audio delay",
            page: SettingsPage::Audio,
        },
        SettingsSearchResult {
            label: "Preferred audio language",
            page: SettingsPage::Audio,
        },
        SettingsSearchResult {
            label: "Volume boost",
            page: SettingsPage::Audio,
        },
        SettingsSearchResult {
            label: "Hardware decode",
            page: SettingsPage::Video,
        },
        SettingsSearchResult {
            label: "HDR handling",
            page: SettingsPage::Video,
        },
        SettingsSearchResult {
            label: "Brightness",
            page: SettingsPage::Video,
        },
        SettingsSearchResult {
            label: "Contrast",
            page: SettingsPage::Video,
        },
        SettingsSearchResult {
            label: "Saturation",
            page: SettingsPage::Video,
        },
        SettingsSearchResult {
            label: "Gamma",
            page: SettingsPage::Video,
        },
        SettingsSearchResult {
            label: "Video geometry",
            page: SettingsPage::Video,
        },
        SettingsSearchResult {
            label: "Screenshots",
            page: SettingsPage::Video,
        },
        SettingsSearchResult {
            label: "Screenshot format",
            page: SettingsPage::Video,
        },
        SettingsSearchResult {
            label: "Screenshot save folder",
            page: SettingsPage::Video,
        },
        SettingsSearchResult {
            label: "Open ok-player:// links",
            page: SettingsPage::Integration,
        },
        SettingsSearchResult {
            label: "URI scheme",
            page: SettingsPage::Integration,
        },
        SettingsSearchResult {
            label: "File associations",
            page: SettingsPage::Integration,
        },
        SettingsSearchResult {
            label: "System media controls",
            page: SettingsPage::Integration,
        },
        SettingsSearchResult {
            label: "Finder reveal",
            page: SettingsPage::Integration,
        },
        SettingsSearchResult {
            label: "Browser extension",
            page: SettingsPage::Integration,
        },
        SettingsSearchResult {
            label: "Companion library",
            page: SettingsPage::Integration,
        },
        SettingsSearchResult {
            label: "Replay cache",
            page: SettingsPage::Integration,
        },
        SettingsSearchResult {
            label: "Replay cache limit",
            page: SettingsPage::Integration,
        },
        SettingsSearchResult {
            label: "Clear replay cache",
            page: SettingsPage::Integration,
        },
        SettingsSearchResult {
            label: "Jellyfin · Show who is on screen",
            page: SettingsPage::Integration,
        },
        SettingsSearchResult {
            label: "Remote control · Control from a phone",
            page: SettingsPage::Integration,
        },
        SettingsSearchResult {
            label: "Remote control · Player name",
            page: SettingsPage::Integration,
        },
    ];
    search_settings_with(text, &controls)
        .into_iter()
        .map(|hit| SettingsSearchHit {
            label: hit.label.to_owned(),
            destination: hit.page.into(),
        })
        .collect()
}

pub(crate) fn edit_shortcuts(
    store: Option<&mut SettingsStore>,
    commands: &mut CommandRegistry,
    edit: &ShortcutEdit,
) -> DispatchResult {
    let Some(store) = store.filter(|_| commands.supports_shortcut_edits()) else {
        return DispatchResult::Rejected {
            reason: RejectReason::Unavailable,
            message: "Shortcut editing is unavailable.".to_owned(),
        };
    };
    match SettingsStore::edit_keybindings_at(store.path_for_edit(), |text| {
        edit_mac_shortcuts(text, edit)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.message))
    }) {
        Ok((updated, changed)) => {
            commands.load_shortcuts(updated.raw_keybindings_config());
            store.adopt(updated);
            if changed {
                DispatchResult::Applied {}
            } else {
                DispatchResult::NoOp {}
            }
        }
        Err(error) if error.kind() == io::ErrorKind::InvalidInput => DispatchResult::Rejected {
            reason: RejectReason::InvalidArgument,
            message: error.to_string(),
        },
        Err(error) => DispatchResult::Rejected {
            reason: RejectReason::Unavailable,
            message: format!("Could not save shortcuts: {error}"),
        },
    }
}

pub(crate) fn save_theme(
    store: Option<&mut SettingsStore>,
    theme: AppearanceSelection,
) -> DispatchResult {
    let Some(store) = store else {
        return DispatchResult::Rejected {
            reason: RejectReason::Unavailable,
            message: "No settings profile is available.".to_owned(),
        };
    };
    match SettingsStore::edit_appearance_at(store.path_for_edit(), theme) {
        Ok((updated, changed)) => {
            store.adopt(updated);
            if changed {
                DispatchResult::Applied {}
            } else {
                DispatchResult::NoOp {}
            }
        }
        Err(error) => DispatchResult::Rejected {
            reason: RejectReason::Unavailable,
            message: format!("Could not save the app theme: {error}"),
        },
    }
}

pub(crate) fn save_history_retention(
    store: Option<&mut SettingsStore>,
    retention: HistoryRetention,
) -> Result<bool, String> {
    let Some(store) = store else {
        return Ok(false);
    };
    match SettingsStore::edit_history_retention_at(store.path_for_edit(), retention) {
        Ok((updated, changed)) => {
            store.adopt(updated);
            Ok(changed)
        }
        Err(error) => Err(format!("Could not save history retention: {error}")),
    }
}

pub(crate) fn save_uri_scheme_handling(
    store: Option<&mut SettingsStore>,
    enabled: bool,
) -> Result<bool, String> {
    let Some(store) = store else {
        return Ok(false);
    };
    match SettingsStore::edit_uri_scheme_handling_at(store.path_for_edit(), enabled) {
        Ok((updated, changed)) => {
            store.adopt(updated);
            Ok(changed)
        }
        Err(error) => Err(format!(
            "Could not save URI scheme handling setting: {error}"
        )),
    }
}

pub(crate) fn save_replay_cache(
    store: Option<&mut SettingsStore>,
    enabled: Option<bool>,
    max_bytes: Option<u64>,
) -> Result<bool, String> {
    let Some(store) = store else {
        return Ok(false);
    };
    match SettingsStore::edit_replay_cache_at(store.path_for_edit(), enabled, max_bytes) {
        Ok((updated, changed)) => {
            store.adopt(updated);
            Ok(changed)
        }
        Err(error) => Err(format!("Could not save replay cache setting: {error}")),
    }
}

/// Persist the karaoke service URL and token edit. No settings profile: nothing to save,
/// the live session still applies the change.
pub(crate) fn save_karaoke_service(
    store: Option<&mut SettingsStore>,
    service_url: &str,
    token: &okp_core::karaoke::KaraokeTokenEdit,
) -> Result<bool, DispatchResult> {
    if let Err(message) = okp_core::karaoke::normalize_service_url(service_url) {
        return Err(DispatchResult::Rejected {
            reason: RejectReason::InvalidArgument,
            message: message.to_owned(),
        });
    }
    let Some(store) = store else {
        return Ok(false);
    };
    let saved = store.ensure_karaoke_service_seen().and_then(|()| {
        SettingsStore::edit_karaoke_service_at(store.path_for_edit(), service_url, token)
    });
    match saved {
        Ok((updated, changed)) => {
            store.adopt(updated);
            Ok(changed)
        }
        Err(error) => Err(DispatchResult::Rejected {
            reason: RejectReason::Unavailable,
            message: format!("Could not save the karaoke service settings: {error}"),
        }),
    }
}

/// Persist the karaoke vocal blend level (percent). No settings profile: nothing to save,
/// the live session still applies the level.
pub(crate) fn save_karaoke_vocal_level(
    store: Option<&mut SettingsStore>,
    level: u8,
) -> Result<bool, DispatchResult> {
    if level > okp_core::karaoke::MAX_VOCAL_LEVEL {
        return Err(DispatchResult::Rejected {
            reason: RejectReason::InvalidArgument,
            message: "The vocal level is a percentage from 0 to 100".to_owned(),
        });
    }
    let Some(store) = store else {
        return Ok(false);
    };
    match SettingsStore::edit_karaoke_vocal_level_at(store.path_for_edit(), level) {
        Ok((updated, changed)) => {
            store.adopt(updated);
            Ok(changed)
        }
        Err(error) => Err(DispatchResult::Rejected {
            reason: RejectReason::Unavailable,
            message: format!("Could not save the vocal level: {error}"),
        }),
    }
}

pub(crate) fn save_screenshots(
    store: Option<&mut SettingsStore>,
    patch: ScreenshotSettingsPatch,
) -> Result<bool, String> {
    let Some(store) = store else {
        return Err("No settings profile is available.".to_owned());
    };
    match SettingsStore::edit_screenshots_at(store.path_for_edit(), patch) {
        Ok((updated, changed)) => {
            store.adopt(updated);
            Ok(changed)
        }
        Err(error) => Err(format!("Could not save screenshot settings: {error}")),
    }
}

pub(crate) fn save_playback(
    store: Option<&mut SettingsStore>,
    patch: PlaybackSettingsPatch,
) -> Result<(PlaybackSettingsView, bool), DispatchResult> {
    if patch.volume.is_some_and(|value| !value.is_finite()) {
        return Err(DispatchResult::Rejected {
            reason: RejectReason::NotFinite,
            message: RejectReason::NotFinite.describe().to_owned(),
        });
    }
    if patch.gapless.is_some() && !SESSION_GAPLESS_CAPABILITY.allows_enablement() {
        return Err(DispatchResult::Rejected {
            reason: RejectReason::Unavailable,
            message: gapless_setting_state(false, SESSION_GAPLESS_CAPABILITY)
                .detail
                .to_owned(),
        });
    }
    let Some(store) = store else {
        return Err(DispatchResult::Rejected {
            reason: RejectReason::Unavailable,
            message: "No settings profile is available.".to_owned(),
        });
    };
    match SettingsStore::edit_playback_at(store.path_for_edit(), patch, SESSION_GAPLESS_CAPABILITY)
    {
        Ok((updated, changed)) => {
            store.adopt(updated);
            Ok((PlaybackSettingsView::new(Some(store)), changed))
        }
        Err(error) => Err(DispatchResult::Rejected {
            reason: RejectReason::Unavailable,
            message: format!("Could not save playback settings: {error}"),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{
        Command, CommandEnvelope, Query, QueryEnvelope, QueryReply, QueryResult, SCHEMA_VERSION,
    };

    #[test]
    fn manual_dark_theme_round_trips_without_replacing_other_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            r#"{"version":1,"appearance":{"theme":"Light","accent_source":"System"}}"#,
        )
        .unwrap();
        let mut store = SettingsStore::open_at(path.clone());
        let command: Command =
            serde_json::from_str(r#"{"set_appearance_theme":{"theme":"dark"}}"#).unwrap();
        let Command::SetAppearanceTheme { theme } = command else {
            panic!("expected the appearance command");
        };
        assert_eq!(
            save_theme(Some(&mut store), theme),
            DispatchResult::Applied {}
        );
        assert_eq!(SettingsView::new(Some(&store)).theme, AppearanceTheme::Dark);
        assert_eq!(save_theme(Some(&mut store), theme), DispatchResult::NoOp {});
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["appearance"]["theme"], "Dark");
        assert_eq!(saved["appearance"]["accent_source"], "System");
        assert_eq!(
            SettingsStore::open_at(path).appearance_theme(),
            AppearanceTheme::Dark
        );
    }

    #[test]
    fn the_search_finds_who_is_on_screen() {
        for query in ["who is on screen", "Jellyfin screen"] {
            let hit = &search(query)[0];
            assert_eq!(hit.label, "Jellyfin · Show who is on screen", "{query}");
            assert_eq!(hit.destination, SettingsPage::Integration.into());
        }
    }

    #[test]
    fn a_karaoke_service_the_viewer_has_not_seen_is_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::create_dir(&path).unwrap();
        let mut store = SettingsStore::open_at(path.clone());
        std::fs::remove_dir(&path).unwrap();
        let own =
            r#"{"version":2,"lyrics":{"karaoke_service_url":"https://karaoke.example.test"}}"#;
        std::fs::write(&path, own).unwrap();
        let keep = okp_core::karaoke::KaraokeTokenEdit::Keep {};
        for _ in 0..2 {
            assert!(save_karaoke_service(Some(&mut store), "", &keep).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), own);
        }
    }

    #[test]
    fn a_damaged_settings_file_is_told_copied_and_can_be_edited_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, "{ half").unwrap();
        let mut store = SettingsStore::open_at(path.clone());
        let notice = SettingsView::new(Some(&store)).notice.expect("a notice");
        assert!(notice.contains("damaged"), "{notice}");
        assert_eq!(
            save_theme(Some(&mut store), AppearanceSelection::Light),
            DispatchResult::Applied {}
        );
        assert_eq!(SettingsView::new(Some(&store)).notice, None);
        assert_eq!(
            SettingsStore::open_at(path.clone()).appearance_theme(),
            AppearanceTheme::Light
        );
        let copy = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|file| *file != path)
            .expect("a copy");
        assert_eq!(std::fs::read_to_string(copy).unwrap(), "{ half");
    }

    #[test]
    fn settings_queries_and_command_match_the_swift_fixtures() {
        let command = CommandEnvelope {
            schema_version: SCHEMA_VERSION,
            command: Command::SetAppearanceTheme {
                theme: AppearanceSelection::Light,
            },
        };
        let fixture = include_str!("../fixtures/settings/command-theme.json");
        assert_eq!(
            serde_json::from_str::<CommandEnvelope>(fixture).unwrap(),
            command
        );
        assert_eq!(
            serde_json::to_value(&command).unwrap(),
            serde_json::from_str::<serde_json::Value>(fixture).unwrap()
        );
        let playback_command = CommandEnvelope {
            schema_version: SCHEMA_VERSION,
            command: Command::SetPlaybackSettings {
                resume: Some(false),
                auto_advance: Some(false),
                repeat: Some(RepeatMode::One),
                shuffle: Some(true),
                gapless: None,
                default_volume: Some(75.0),
            },
        };
        let playback_command_fixture = include_str!("../fixtures/settings/command-playback.json");
        assert_eq!(
            serde_json::from_str::<CommandEnvelope>(playback_command_fixture).unwrap(),
            playback_command
        );
        assert_eq!(
            serde_json::to_value(&playback_command).unwrap(),
            serde_json::from_str::<serde_json::Value>(playback_command_fixture).unwrap()
        );
        let queries = [
            (
                Query::Settings {},
                include_str!("../fixtures/settings/query-settings.json"),
            ),
            (
                Query::PlaybackSettings {},
                include_str!("../fixtures/settings/query-playback.json"),
            ),
            (
                Query::SettingsSearch {
                    text: "history retention".into(),
                },
                include_str!("../fixtures/settings/query-search.json"),
            ),
        ];
        for (query, fixture) in queries {
            let expected = QueryEnvelope {
                schema_version: SCHEMA_VERSION,
                query,
            };
            assert_eq!(
                serde_json::from_str::<QueryEnvelope>(fixture).unwrap(),
                expected
            );
        }
        let replies = [
            (
                QueryResult::Settings {
                    settings: SettingsView::new(None),
                },
                include_str!("../fixtures/settings/reply-settings.json"),
            ),
            (
                QueryResult::PlaybackSettings {
                    playback: PlaybackSettingsView::new(None),
                },
                include_str!("../fixtures/settings/reply-playback.json"),
            ),
            (
                QueryResult::SettingsSearch {
                    hits: search("history retention"),
                },
                include_str!("../fixtures/settings/reply-search.json"),
            ),
        ];
        for (result, fixture) in replies {
            let expected = QueryReply {
                schema_version: SCHEMA_VERSION,
                result,
            };
            assert_eq!(
                serde_json::to_value(&expected).unwrap(),
                serde_json::from_str::<serde_json::Value>(fixture).unwrap()
            );
        }
        assert!(search("no such preference").is_empty());
        assert!(search("app theme")[0].destination.available);
        assert!(
            search("auto-advance").iter().any(
                |hit| hit.destination.id == SettingsPage::Playback && hit.destination.available
            )
        );
        assert!(
            search("gapless").iter().any(
                |hit| hit.destination.id == SettingsPage::Playback && hit.destination.available
            )
        );
    }

    #[test]
    fn gapless_projection_reflects_both_available_and_deferred_capabilities() {
        let available = PlaybackSettingsView::from_store_with_capability(
            None,
            GaplessPlaybackCapability::Available,
        );
        assert!(available.gapless.available);
        assert!(!available.gapless.enabled);
        assert_eq!(available.gapless.state_label, "Off");

        let deferred = PlaybackSettingsView::from_store_with_capability(
            None,
            GaplessPlaybackCapability::Deferred,
        );
        assert!(!deferred.gapless.available);
        assert!(!deferred.gapless.enabled);
        assert_eq!(deferred.gapless.state_label, "Deferred");
        assert_eq!(deferred.gapless.action_label, "Unavailable");
    }
}
