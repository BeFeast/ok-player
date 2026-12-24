//! The saved snippet and its application to the current playback engine.

use std::collections::VecDeque;

use okp_core::raw_mpv_config::{
    RawMpvOption, SUPPORTED_ADVANCED_OPTIONS, parse_advanced_mpv_config, startup_options,
};
use okp_core::settings_store::SettingsStore;
use okp_mpv::Mpv;
use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::protocol::{DispatchResult, RejectReason};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdvancedSettingsView {
    pub text: String,
    pub editable: bool,
    pub restart_required: bool,
    pub active_deband: Option<String>,
    pub startup_problem: Option<String>,
    pub supported_options: Vec<String>,
    pub log: Vec<String>,
}

#[derive(Default)]
pub(crate) struct AdvancedConfig {
    running_startup: Vec<(String, String)>,
    baseline_deband: Option<String>,
    active_deband: Option<String>,
    startup_problem: Option<String>,
    log: VecDeque<String>,
}

pub(crate) fn validate(text: &str) -> Result<Vec<RawMpvOption>, String> {
    let options = parse_advanced_mpv_config(text).map_err(|error| error.to_string())?;
    Mpv::validate_advanced_options(&options)?;
    Ok(options)
}

fn deband(options: &[RawMpvOption]) -> Option<&str> {
    options
        .iter()
        .rev()
        .find(|option| option.name == "deband")
        .map(|option| option.value.as_str())
}

impl AdvancedConfig {
    pub(crate) fn start(
        engine: &dyn Engine,
        options: &[RawMpvOption],
        running_startup: Vec<(String, String)>,
        startup_problem: Option<String>,
    ) -> Self {
        let mut config = Self {
            running_startup,
            baseline_deband: engine.deband_option(),
            startup_problem,
            ..Self::default()
        };
        if let Some(value) = deband(options)
            && let Err(error) = engine.set_deband_option(value)
        {
            config.startup_problem = Some(format!("Could not apply saved debanding: {error}"));
        }
        config.active_deband = engine.deband_option();
        if let Some(problem) = &config.startup_problem {
            config
                .log
                .push_back(format!("Saved mpv.conf could not be applied. {problem}"));
        } else if !options.is_empty() {
            config.log.push_back("Loaded saved mpv.conf.".to_owned());
        }
        config
    }

    pub(crate) fn view(&self, store: Option<&SettingsStore>) -> AdvancedSettingsView {
        let text = store.map_or("", SettingsStore::raw_mpv_config);
        let restart_required = parse_advanced_mpv_config(text)
            .is_ok_and(|options| startup_options(&options) != self.running_startup);
        AdvancedSettingsView {
            text: text.to_owned(),
            editable: store.is_some(),
            restart_required,
            active_deband: self.active_deband.clone(),
            startup_problem: self.startup_problem.clone(),
            supported_options: SUPPORTED_ADVANCED_OPTIONS
                .iter()
                .map(|name| (*name).to_owned())
                .collect(),
            log: self.log.iter().cloned().collect(),
        }
    }

    pub(crate) fn edit(
        &mut self,
        engine: &dyn Engine,
        store: Option<&mut SettingsStore>,
        text: &str,
    ) -> DispatchResult {
        let result = self.apply(engine, store, text);
        let entry = match &result {
            DispatchResult::Applied {} if text.trim().is_empty() => "Reset mpv.conf.".to_owned(),
            DispatchResult::Applied {} => "Saved mpv.conf.".to_owned(),
            DispatchResult::Rejected { message, .. } => message.clone(),
            _ => return result,
        };
        if self.log.len() == 8 {
            self.log.pop_front();
        }
        self.log.push_back(entry);
        result
    }

    fn apply(
        &mut self,
        engine: &dyn Engine,
        store: Option<&mut SettingsStore>,
        text: &str,
    ) -> DispatchResult {
        let Some(store) = store else {
            return unavailable("No settings profile is available.".to_owned());
        };
        let options = match validate(text) {
            Ok(options) => options,
            Err(message) => {
                return DispatchResult::Rejected {
                    reason: RejectReason::InvalidArgument,
                    message,
                };
            }
        };
        if let Err(error) = store.ensure_mpv_config_seen() {
            return unavailable(format!("Could not save mpv.conf: {error}"));
        }
        let previous = self.active_deband.as_deref();
        let wanted = deband(&options).or(self.baseline_deband.as_deref());
        // Readback is required to roll back a failed save, even if the engine
        // accepted the value. A profile must never claim an unconfirmed live edit.
        let live_change = wanted
            .zip(previous)
            .filter(|(wanted, previous)| wanted != previous);
        if wanted.is_some() && previous.is_none() {
            return unavailable("Live debanding is unavailable.".to_owned());
        }
        if let Some((wanted, _)) = live_change
            && let Err(error) = engine.set_deband_option(wanted)
        {
            return unavailable(format!("Could not apply debanding: {error}"));
        }
        match SettingsStore::edit_raw_mpv_config_at(store.path_for_edit(), text) {
            Ok((updated, changed)) => {
                store.adopt(updated);
                let applied_live = live_change.is_some();
                if applied_live {
                    self.active_deband = engine.deband_option();
                }
                self.startup_problem = None;
                if changed || applied_live {
                    DispatchResult::Applied {}
                } else {
                    DispatchResult::NoOp {}
                }
            }
            Err(error) => {
                let message = format!("Could not save mpv.conf: {error}");
                if let Some((_, previous)) = live_change
                    && let Err(restore) = engine.set_deband_option(previous)
                {
                    self.active_deband = engine.deband_option();
                    return unavailable(format!(
                        "{message}. Could not restore debanding: {restore}"
                    ));
                }
                unavailable(message)
            }
        }
    }
}

/// The legacy Linux editor accepts the full set of non-shell-managed mpv options.
pub use okp_core::raw_mpv_config::parse_raw_mpv_config as linux_startup_options;

#[derive(Debug, PartialEq, Eq)]
pub enum LinuxMpvConfigEdit {
    Reset,
    Saved,
    Applied,
    RestartRequired(String),
    Invalid(String),
    SaveFailed(String),
    /// The file has another text than the one the editor was filled with. Nothing changed.
    Outdated,
}

/// Save the Linux escape hatch and attempt to apply the same options to an existing engine.
/// `shown` is the saved text that the edited one was made from.
pub fn edit_linux_mpv_config(
    store: &mut SettingsStore,
    mpv: Option<&Mpv>,
    shown: &str,
    text: &str,
) -> LinuxMpvConfigEdit {
    use LinuxMpvConfigEdit::*;
    let options = match linux_startup_options(text) {
        Ok(options) => options,
        Err(error) => return Invalid(error.to_string()),
    };
    match store.still_has(SettingsStore::raw_mpv_config, shown) {
        Ok(true) => {}
        Ok(false) => return Outdated,
        Err(error) => return SaveFailed(error.to_string()),
    }
    if let Err(error) = SettingsStore::edit_raw_mpv_config_at(store.path_for_edit(), text)
        .and_then(|_| store.refresh())
    {
        return SaveFailed(error.to_string());
    }
    if options.is_empty() {
        return Reset;
    }
    match mpv {
        Some(engine) => match engine.apply_options(&options) {
            Ok(()) => Applied,
            Err(error) => RestartRequired(error.to_string()),
        },
        None => Saved,
    }
}

fn unavailable(message: String) -> DispatchResult {
    DispatchResult::Rejected {
        reason: RejectReason::Unavailable,
        message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Session;
    use crate::protocol::{Command, Query, QueryResult, SCHEMA_VERSION, SessionConfig};
    use okp_core::app::AppIdentity;

    fn view(session: &Session) -> AdvancedSettingsView {
        match session.query(&Query::AdvancedSettings {}) {
            QueryResult::AdvancedSettings { settings } => settings,
            result => panic!("unexpected response: {result:?}"),
        }
    }

    #[test]
    fn linux_advanced_edit_preserves_a_concurrent_setting_and_rejects_managed_options() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.json");
        let mut original = SettingsStore::open_at(path.clone());
        let mut other = SettingsStore::open_at(path.clone());
        other.set_hardware_decode_enabled(false);
        other.save().unwrap();
        let snippet = "# Linux startup option\nprofile=gpu-hq";
        assert_eq!(
            edit_linux_mpv_config(&mut original, None, "", snippet),
            LinuxMpvConfigEdit::Saved,
        );
        assert!(matches!(
            edit_linux_mpv_config(&mut original, None, snippet, "vo=gpu"),
            LinuxMpvConfigEdit::Invalid(_),
        ));
        let saved = SettingsStore::open_at(path);
        assert!(!saved.hardware_decode_enabled());
        assert_eq!(saved.raw_mpv_config(), snippet);
    }

    /// A settings file with an mpv.conf that could not be read when the player started.
    fn read_later(root: &tempfile::TempDir) -> SettingsStore {
        let path = root.path().join("settings.json");
        std::fs::create_dir(&path).unwrap();
        let mut store = SettingsStore::open_at(path.clone());
        store.set_volume(50.0);
        assert!(store.save().is_err());
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(
            &path,
            r#"{"version":2,"advanced":{"mpv_conf":"cache=yes"}}"#,
        )
        .unwrap();
        store
    }

    #[test]
    fn an_mpv_conf_the_viewer_has_not_seen_is_not_replaced() {
        let root = tempfile::tempdir().unwrap();
        let mut store = read_later(&root);
        assert_eq!(
            edit_linux_mpv_config(&mut store, None, "", "deband=yes"),
            LinuxMpvConfigEdit::Outdated
        );
        let reopened = SettingsStore::open_at(store.path().to_owned());
        assert_eq!(reopened.raw_mpv_config(), "cache=yes");
        assert_eq!(reopened.volume(), 50.0, "the change made meanwhile");
        assert_eq!(
            edit_linux_mpv_config(&mut store, None, "cache=yes", "deband=yes"),
            LinuxMpvConfigEdit::Saved
        );
        assert_eq!(store.raw_mpv_config(), "deband=yes");
    }

    #[test]
    fn a_session_does_not_replace_an_mpv_conf_the_viewer_has_not_seen() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("settings.json");
        std::fs::create_dir(&path).unwrap();
        let session = Session::new(&SessionConfig {
            schema_version: SCHEMA_VERSION,
            app: AppIdentity::macos(),
            data_dir: root.path().join("data"),
            config_dir: root.path().to_owned(),
            cache_dir: root.path().join("cache"),
            hwdec: None,
            mpv_options: ["ao", "vo"]
                .map(|name| crate::protocol::MpvOption {
                    name: name.to_owned(),
                    value: "null".to_owned(),
                })
                .to_vec(),
            shell_commands: Vec::new(),
        })
        .unwrap();
        assert_eq!(view(&session).text, "");
        std::fs::remove_dir(&path).unwrap();
        let own = r#"{"version":2,"advanced":{"mpv_conf":"cache=yes"}}"#;
        std::fs::write(&path, own).unwrap();

        // Another edit reads the file, and the editor still shows nothing.
        let theme = okp_core::settings::AppearanceTheme::Dark;
        assert_eq!(
            session.dispatch(&Command::SetAppearanceTheme { theme }),
            DispatchResult::Applied {}
        );
        let edit = okp_core::settings_store::VideoSettingsEdit::SetPictureAdjustment {
            adjustment: okp_core::settings_store::PictureAdjustment::Brightness,
            value: 10.0,
        };
        assert_eq!(
            session.dispatch(&Command::VideoSettings { edit }),
            DispatchResult::Applied {}
        );
        for _ in 0..2 {
            let refused = session.dispatch(&Command::SetMpvConfig {
                text: "deband=yes".to_owned(),
            });
            assert!(
                matches!(&refused, DispatchResult::Rejected { message, .. }
                    if message.contains("Restart OK Player")),
                "{refused:?}"
            );
            assert_eq!(view(&session).text, "cache=yes");
            let saved = SettingsStore::open_at(path.clone());
            assert_eq!(saved.raw_mpv_config(), "cache=yes");
        }
    }

    #[test]
    fn invalid_or_conflicting_edit_keeps_last_valid_options_across_restart_and_reset() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("settings.json");
        std::fs::write(&path, r#"{"version":2,"advanced":{"keybindings":"play-pause=P"},"video":{"hwdec":"auto-safe"},"extension":{"keep":true}}"#).unwrap();
        let config = SessionConfig {
            schema_version: SCHEMA_VERSION,
            app: AppIdentity::macos(),
            data_dir: root.path().join("data"),
            config_dir: root.path().to_owned(),
            cache_dir: root.path().join("cache"),
            hwdec: None,
            mpv_options: ["ao", "vo"]
                .map(|name| crate::protocol::MpvOption {
                    name: name.to_owned(),
                    value: "null".to_owned(),
                })
                .to_vec(),
            shell_commands: Vec::new(),
        };
        let apply = |session: &Session, text: &str| {
            session.dispatch(&Command::SetMpvConfig {
                text: text.to_owned(),
            })
        };
        let config_text = "# keep the comment\ndeband=yes\nhwdec=no\n";
        let session = Session::new(&config).unwrap();
        let default_deband = view(&session).active_deband;
        assert_eq!(default_deband.as_deref(), Some("no"));
        assert_eq!(apply(&session, config_text), DispatchResult::Applied {});
        let valid = view(&session);
        assert_eq!(valid.text, config_text);
        assert!(valid.restart_required);
        assert_eq!(valid.active_deband.as_deref(), Some("yes"));

        let before = std::fs::read(&path).unwrap();
        for bad in [
            "deband=no\ncache=invalid",
            "deband=no\nvo=null",
            "deband=no\nload-scripts=yes",
            "deband=no\nsyntax",
        ] {
            assert!(
                matches!(
                    apply(&session, bad),
                    DispatchResult::Rejected { message, .. } if message.starts_with("Line 2:")
                ),
                "{bad}"
            );
            let after = view(&session);
            assert_eq!(after.text, valid.text);
            assert_eq!(after.active_deband, valid.active_deband);
            assert_eq!(after.restart_required, valid.restart_required);
            assert!(after.log.last().unwrap().starts_with("Line 2:"));
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }
        std::fs::write(&path, "{ incomplete profile").unwrap();
        assert!(matches!(
            apply(&session, "deband=no"),
            DispatchResult::Rejected { message, .. } if message.starts_with("Could not save mpv.conf")
        ));
        assert_eq!(view(&session).active_deband.as_deref(), Some("yes"));
        assert_eq!(view(&session).text, config_text);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{ incomplete profile"
        );
        std::fs::write(&path, before).unwrap();
        drop(session);

        let session = Session::new(&config).unwrap();
        assert_eq!(view(&session).active_deband.as_deref(), Some("yes"));
        assert!(!view(&session).restart_required);
        assert!(
            matches!(session.query(&Query::VideoSettings {}), QueryResult::VideoSettings { settings }
            if settings.requested_decoder == "no" && !settings.hardware_decode_editable)
        );

        assert_eq!(apply(&session, ""), DispatchResult::Applied {});
        let reset = view(&session);
        assert!(reset.text.is_empty() && reset.restart_required);
        assert_eq!(reset.active_deband, default_deband);
        let document: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(document["advanced"]["keybindings"], "play-pause=P");
        assert_eq!(document["video"]["hwdec"], "auto-safe");
        assert_eq!(document["extension"]["keep"], true);
        assert!(document["advanced"].get("mpv_conf").is_none());
        drop(session);

        let session = Session::new(&config).unwrap();
        assert!(!view(&session).restart_required);
        assert!(
            matches!(session.query(&Query::VideoSettings {}), QueryResult::VideoSettings { settings }
            if settings.hardware_decode_editable)
        );
    }
}
