//! Portable OS integration status and diagnostics shared by desktop shells.
//!
//! Platform adapters (AppKit/Launch Services/MediaPlayer on macOS, XDG/GTK/MPRIS on Linux)
//! supply raw observations in [`IntegrationProbe`]; this module owns the capability rules,
//! truthful wording (never claiming default file association from registration alone),
//! privacy-aware companion status, and sanitized diagnostics formatting.

use serde::{Deserialize, Serialize};

/// Severity / operational pill state for one integration capability row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationStatusLevel {
    Good,
    Warning,
    Unavailable,
}

/// Stable identifier for each Settings → Integration status row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationCapabilityId {
    UriScheme,
    FileAssociations,
    MediaControls,
    FileReveal,
    BrowserBridge,
    CompanionHandoff,
}

/// Raw platform probe for `ok-player://` Launch Services / desktop registration.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UriSchemeProbe {
    /// The app bundle's `Info.plist` (or desktop entry) declares `ok-player`.
    pub bundle_registered: bool,
    /// User preference in OK Player (`settings.integration.handle_uri_scheme`).
    pub handling_enabled: bool,
    /// Whether the OS currently resolves `ok-player://` to this app; `None` if unknown.
    #[serde(default)]
    pub default_handler_matches: Option<bool>,
}

/// Raw platform probe for Finder / desktop media file associations.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileAssociationProbe {
    pub declared_video_types: u32,
    pub declared_audio_types: u32,
    pub declared_playlist_types: u32,
    pub declared_folder_type: bool,
    /// Number of key media types currently defaulting to OK Player (`None` when unavailable).
    #[serde(default)]
    pub default_key_types: Option<u32>,
    /// Total number of key media types checked.
    #[serde(default)]
    pub checked_key_types: u32,
}

/// Raw platform probe for Now Playing, remote commands, Dock menu and sleep assertion.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MediaControlsProbe {
    pub now_playing_active: bool,
    pub remote_commands_registered: bool,
    pub dock_menu_available: bool,
    pub display_sleep_available: bool,
    /// Optional truthful limitation (for example unavailable host privileges).
    #[serde(default)]
    pub host_privilege_note: Option<String>,
}

/// Raw platform probe for revealing a local file in Finder / the file manager.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileRevealProbe {
    pub supported: bool,
    pub active_source_revealable: bool,
}

/// Raw platform probe for the Chromium/Helium native-messaging bridge.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserBridgeProbe {
    pub native_host_installed: bool,
    pub native_host_executable: bool,
    pub player_path_valid: bool,
    #[serde(default)]
    pub configured_browsers: Vec<String>,
    #[serde(default)]
    pub detail_note: Option<String>,
}

/// Raw platform + session probe for companion-library CLI handoff and report-back.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompanionHandoffProbe {
    pub cli_handoff_supported: bool,
    pub history_index_available: bool,
    pub private_session: bool,
    /// Strictly sanitized summary of the last handoff (never a raw path or URL).
    #[serde(default)]
    pub last_handoff_summary: Option<String>,
}

/// Complete platform probe passed from the native shell to compute Integration status.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntegrationProbe {
    pub uri_scheme: UriSchemeProbe,
    pub file_associations: FileAssociationProbe,
    pub media_controls: MediaControlsProbe,
    pub file_reveal: FileRevealProbe,
    pub browser_bridge: BrowserBridgeProbe,
    pub companion_handoff: CompanionHandoffProbe,
}

/// One rendered row of Settings → Integration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntegrationStatusRow {
    pub id: IntegrationCapabilityId,
    pub title: String,
    pub value: String,
    pub detail: String,
    pub level: IntegrationStatusLevel,
}

/// The evaluated Settings → Integration status view and sanitized diagnostics text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntegrationStatusView {
    pub uri_scheme_handling_enabled: bool,
    pub rows: Vec<IntegrationStatusRow>,
    pub diagnostics_text: String,
}

/// Evaluate raw platform + session probes into truthful Settings → Integration rows and
/// sanitized Copy Diagnostics text.
pub fn evaluate_integration_status(probe: &IntegrationProbe) -> IntegrationStatusView {
    let rows = vec![
        uri_scheme_row(&probe.uri_scheme),
        file_associations_row(&probe.file_associations),
        media_controls_row(&probe.media_controls),
        file_reveal_row(&probe.file_reveal),
        browser_bridge_row(&probe.browser_bridge),
        companion_handoff_row(&probe.companion_handoff),
    ];

    let mut lines = vec!["OK Player Integration Diagnostics".to_owned()];
    for row in &rows {
        lines.push(format!("  {}: {} ({})", row.title, row.value, row.detail));
    }
    if let Some(summary) = probe
        .companion_handoff
        .last_handoff_summary
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        lines.push(format!("  Last handoff: {summary}"));
    }

    IntegrationStatusView {
        uri_scheme_handling_enabled: probe.uri_scheme.handling_enabled,
        rows,
        diagnostics_text: lines.join("\n"),
    }
}

fn uri_scheme_row(probe: &UriSchemeProbe) -> IntegrationStatusRow {
    let (value, detail, level) = if !probe.bundle_registered {
        (
            "Missing",
            "ok-player:// is not declared in this app bundle.".to_owned(),
            IntegrationStatusLevel::Unavailable,
        )
    } else if !probe.handling_enabled {
        (
            "Off",
            "ok-player:// links are turned off in OK Player; incoming links are declined without changing playback."
                .to_owned(),
            IntegrationStatusLevel::Warning,
        )
    } else {
        match probe.default_handler_matches {
            Some(true) => (
                "Default",
                "OK Player is the default Launch Services handler for ok-player:// links (open, add, next)."
                    .to_owned(),
                IntegrationStatusLevel::Good,
            ),
            Some(false) => (
                "Registered",
                "ok-player:// is registered in this bundle, but another application currently handles the scheme."
                    .to_owned(),
                IntegrationStatusLevel::Warning,
            ),
            None => (
                "Registered",
                "ok-player:// is declared in this bundle; Launch Services default status could not be verified."
                    .to_owned(),
                IntegrationStatusLevel::Warning,
            ),
        }
    };

    IntegrationStatusRow {
        id: IntegrationCapabilityId::UriScheme,
        title: "URI scheme (ok-player://)".to_owned(),
        value: value.to_owned(),
        detail,
        level,
    }
}

fn file_associations_row(probe: &FileAssociationProbe) -> IntegrationStatusRow {
    let total_declared = probe.declared_video_types + probe.declared_audio_types;
    let (value, detail, level) = if total_declared == 0 {
        (
            "Missing".to_owned(),
            "No video or audio document types are declared in this bundle.".to_owned(),
            IntegrationStatusLevel::Unavailable,
        )
    } else {
        let declared_summary = format!(
            "{} video, {} audio, {} playlist types{}",
            probe.declared_video_types,
            probe.declared_audio_types,
            probe.declared_playlist_types,
            if probe.declared_folder_type {
                " and folders"
            } else {
                ""
            }
        );
        // Never claim default association from bundle registration alone.
        match probe.default_key_types {
            Some(count) if probe.checked_key_types > 0 && count >= probe.checked_key_types => (
                "Default".to_owned(),
                format!(
                    "OK Player is the default handler for all {} checked key media types ({declared_summary} registered).",
                    probe.checked_key_types
                ),
                IntegrationStatusLevel::Good,
            ),
            Some(count) if count > 0 && probe.checked_key_types > 0 => (
                format!("{count}/{} default", probe.checked_key_types),
                format!(
                    "Registered for {declared_summary}. Choose Finder → Get Info → Open With → Change All to make OK Player the default for remaining types."
                ),
                IntegrationStatusLevel::Warning,
            ),
            Some(_) => (
                "Registered".to_owned(),
                format!(
                    "Registered for {declared_summary} in Finder Open With, not set as the system default. Registration alone does not make OK Player the default app."
                ),
                IntegrationStatusLevel::Warning,
            ),
            None => (
                "Registered".to_owned(),
                format!(
                    "Registered for {declared_summary}; system default status is unavailable. Registration alone does not claim default association."
                ),
                IntegrationStatusLevel::Warning,
            ),
        }
    };

    IntegrationStatusRow {
        id: IntegrationCapabilityId::FileAssociations,
        title: "File associations".to_owned(),
        value,
        detail,
        level,
    }
}

fn media_controls_row(probe: &MediaControlsProbe) -> IntegrationStatusRow {
    let note = probe
        .host_privilege_note
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty());

    let (value, detail, level) = if probe.now_playing_active && probe.remote_commands_registered {
        if let Some(note) = note {
            (
                "Limited",
                format!("Now Playing and remote commands are registered; {note}"),
                IntegrationStatusLevel::Warning,
            )
        } else {
            let mut parts = vec!["Now Playing", "media keys / Control Center"];
            if probe.dock_menu_available {
                parts.push("Dock menu");
            }
            if probe.display_sleep_available {
                parts.push("display sleep guard");
            }
            (
                "Operational",
                format!(
                    "{} are active without Accessibility or Input Monitoring permissions.",
                    parts.join(", ")
                ),
                IntegrationStatusLevel::Good,
            )
        }
    } else if probe.now_playing_active || probe.remote_commands_registered {
        let suffix = note.map(|text| format!(" {text}")).unwrap_or_default();
        (
            "Partial",
            format!("Only part of the system media-control bridge is active.{suffix}"),
            IntegrationStatusLevel::Warning,
        )
    } else {
        let detail = note
            .map(str::to_owned)
            .unwrap_or_else(|| "System media controls are inactive in this session.".to_owned());
        ("Inactive", detail, IntegrationStatusLevel::Unavailable)
    };

    IntegrationStatusRow {
        id: IntegrationCapabilityId::MediaControls,
        title: "System media controls".to_owned(),
        value: value.to_owned(),
        detail,
        level,
    }
}

fn file_reveal_row(probe: &FileRevealProbe) -> IntegrationStatusRow {
    let (value, detail, level) = if !probe.supported {
        (
            "Unavailable",
            "Finder file reveal is unavailable in this environment.",
            IntegrationStatusLevel::Unavailable,
        )
    } else if probe.active_source_revealable {
        (
            "Ready",
            "File → Open File Location reveals the current local file in Finder.",
            IntegrationStatusLevel::Good,
        )
    } else {
        (
            "Available",
            "Reveals local media files in Finder when a local file is open or selected in History.",
            IntegrationStatusLevel::Good,
        )
    };

    IntegrationStatusRow {
        id: IntegrationCapabilityId::FileReveal,
        title: "Finder reveal".to_owned(),
        value: value.to_owned(),
        detail: detail.to_owned(),
        level,
    }
}

fn browser_bridge_row(probe: &BrowserBridgeProbe) -> IntegrationStatusRow {
    let (value, detail, level) = if probe.native_host_installed
        && probe.native_host_executable
        && probe.player_path_valid
    {
        let browsers = if probe.configured_browsers.is_empty() {
            "installed browser".to_owned()
        } else {
            probe.configured_browsers.join(", ")
        };
        (
            "Operational",
            format!(
                "Native messaging host configured for {browsers}. Browser Open and Queue handoffs are ready."
            ),
            IntegrationStatusLevel::Good,
        )
    } else if probe.native_host_installed {
        let detail = probe.detail_note.clone().unwrap_or_else(|| {
                "Native messaging host manifest was found, but its helper or configured OK Player launcher needs reinstallation."
                    .to_owned()
            });
        ("Misconfigured", detail, IntegrationStatusLevel::Warning)
    } else {
        (
                "Not configured",
                "No browser native-messaging host manifest is installed. Direct ok-player:// links still work without the extension."
                    .to_owned(),
                IntegrationStatusLevel::Warning,
            )
    };

    IntegrationStatusRow {
        id: IntegrationCapabilityId::BrowserBridge,
        title: "Browser extension".to_owned(),
        value: value.to_owned(),
        detail,
        level,
    }
}

fn companion_handoff_row(probe: &CompanionHandoffProbe) -> IntegrationStatusRow {
    let (value, detail, level) = if !probe.cli_handoff_supported {
        (
            "Unavailable",
            "Companion library CLI launch handoff is unavailable.",
            IntegrationStatusLevel::Unavailable,
        )
    } else if probe.private_session {
        (
            "Paused (Private)",
            "CLI launch handoffs (--resume, --sub, --audio) work; progress report-back is paused while Private session is on.",
            IntegrationStatusLevel::Warning,
        )
    } else if probe.history_index_available {
        (
            "Operational",
            "CLI launch handoffs (--resume, --sub, --audio) and atomic history.json progress report-back are active.",
            IntegrationStatusLevel::Good,
        )
    } else {
        (
            "Launch only",
            "CLI launch handoffs (--resume, --sub, --audio) are available; watch-history report-back is unavailable.",
            IntegrationStatusLevel::Warning,
        )
    };

    IntegrationStatusRow {
        id: IntegrationCapabilityId::CompanionHandoff,
        title: "Companion library".to_owned(),
        value: value.to_owned(),
        detail: detail.to_owned(),
        level,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(view: &IntegrationStatusView, id: IntegrationCapabilityId) -> &IntegrationStatusRow {
        view.rows
            .iter()
            .find(|row| row.id == id)
            .expect("expected integration row")
    }

    #[test]
    fn registration_alone_never_claims_default_file_association() {
        let probe = IntegrationProbe {
            file_associations: FileAssociationProbe {
                declared_video_types: 20,
                declared_audio_types: 12,
                declared_playlist_types: 2,
                declared_folder_type: true,
                default_key_types: Some(0),
                checked_key_types: 5,
            },
            ..IntegrationProbe::default()
        };
        let view = evaluate_integration_status(&probe);
        let assoc = row(&view, IntegrationCapabilityId::FileAssociations);
        assert_eq!(assoc.value, "Registered");
        assert_eq!(assoc.level, IntegrationStatusLevel::Warning);
        assert!(assoc.detail.contains("not set as the system default"));

        let unknown = IntegrationProbe {
            file_associations: FileAssociationProbe {
                declared_video_types: 20,
                declared_audio_types: 12,
                declared_playlist_types: 2,
                declared_folder_type: true,
                default_key_types: None,
                checked_key_types: 5,
            },
            ..IntegrationProbe::default()
        };
        let unknown_view = evaluate_integration_status(&unknown);
        let assoc_unknown = row(&unknown_view, IntegrationCapabilityId::FileAssociations);
        assert_eq!(assoc_unknown.value, "Registered");
        assert_ne!(assoc_unknown.value, "Default");
    }

    #[test]
    fn default_file_association_is_reported_only_when_all_checked_types_match() {
        let probe = IntegrationProbe {
            file_associations: FileAssociationProbe {
                declared_video_types: 20,
                declared_audio_types: 12,
                declared_playlist_types: 2,
                declared_folder_type: true,
                default_key_types: Some(5),
                checked_key_types: 5,
            },
            ..IntegrationProbe::default()
        };
        let view = evaluate_integration_status(&probe);
        let assoc = row(&view, IntegrationCapabilityId::FileAssociations);
        assert_eq!(assoc.value, "Default");
        assert_eq!(assoc.level, IntegrationStatusLevel::Good);
    }

    #[test]
    fn uri_scheme_status_distinguishes_missing_off_registered_and_default() {
        let mut probe = IntegrationProbe::default();
        assert_eq!(
            row(
                &evaluate_integration_status(&probe),
                IntegrationCapabilityId::UriScheme
            )
            .value,
            "Missing"
        );

        probe.uri_scheme.bundle_registered = true;
        probe.uri_scheme.handling_enabled = false;
        assert_eq!(
            row(
                &evaluate_integration_status(&probe),
                IntegrationCapabilityId::UriScheme
            )
            .value,
            "Off"
        );

        probe.uri_scheme.handling_enabled = true;
        probe.uri_scheme.default_handler_matches = Some(false);
        assert_eq!(
            row(
                &evaluate_integration_status(&probe),
                IntegrationCapabilityId::UriScheme
            )
            .value,
            "Registered"
        );

        probe.uri_scheme.default_handler_matches = Some(true);
        let default_view = evaluate_integration_status(&probe);
        let default_row = row(&default_view, IntegrationCapabilityId::UriScheme);
        assert_eq!(default_row.value, "Default");
        assert_eq!(default_row.level, IntegrationStatusLevel::Good);
    }

    #[test]
    fn companion_status_reflects_private_session_suppression() {
        let mut probe = IntegrationProbe {
            companion_handoff: CompanionHandoffProbe {
                cli_handoff_supported: true,
                history_index_available: true,
                private_session: false,
                last_handoff_summary: Some("open (local): accepted".to_owned()),
            },
            ..IntegrationProbe::default()
        };
        let active = evaluate_integration_status(&probe);
        assert_eq!(
            row(&active, IntegrationCapabilityId::CompanionHandoff).value,
            "Operational"
        );
        assert!(active.diagnostics_text.contains("open (local): accepted"));

        probe.companion_handoff.private_session = true;
        let private = evaluate_integration_status(&probe);
        let comp = row(&private, IntegrationCapabilityId::CompanionHandoff);
        assert_eq!(comp.value, "Paused (Private)");
        assert_eq!(comp.level, IntegrationStatusLevel::Warning);
    }

    #[test]
    fn browser_bridge_row_tells_an_absent_host_from_a_broken_one() {
        for (native_host_installed, value) in [(false, "Not configured"), (true, "Misconfigured")] {
            let view = evaluate_integration_status(&IntegrationProbe {
                browser_bridge: BrowserBridgeProbe {
                    native_host_installed,
                    native_host_executable: native_host_installed,
                    ..BrowserBridgeProbe::default()
                },
                ..IntegrationProbe::default()
            });
            assert_eq!(
                row(&view, IntegrationCapabilityId::BrowserBridge).value,
                value
            );
        }
    }
}
