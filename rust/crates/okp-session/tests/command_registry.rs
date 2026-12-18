//! The command registry, the shortcut table and `invoke_command` over the
//! `okp_session_*` C ABI with a real libmpv engine, the way the macOS menu bar
//! and key handling use them.

mod common;

use std::ffi::{CStr, CString, c_char};

use common::{engine_lock, headless_config, wait_for, write_media_fixture};
use okp_core::app::Platform;
use okp_ffi::{
    okp_session_dispatch, okp_session_free, okp_session_new, okp_session_query, okp_string_free,
};
use okp_session::protocol::{
    DispatchReply, DispatchResult, QueryReply, QueryResult, RegistryCommand, RejectReason,
    SessionSnapshot, ShortcutRow, Status,
};
use okp_test_fixtures::unique_temp_dir;
use serde_json::{Value, json};

struct Shell {
    session: *mut okp_ffi::OkpSession,
}

impl Shell {
    fn new(config: &Value) -> Result<Self, String> {
        let config = CString::new(config.to_string()).unwrap();
        let mut error = [0 as c_char; 256];
        let session = unsafe { okp_session_new(config.as_ptr(), error.as_mut_ptr(), error.len()) };
        if session.is_null() {
            let message = unsafe { CStr::from_ptr(error.as_ptr()) };
            return Err(message.to_string_lossy().into_owned());
        }
        Ok(Self { session })
    }

    fn query(&self, query: Value) -> QueryResult {
        let text = CString::new(json!({"schema_version": 1, "query": query}).to_string()).unwrap();
        let reply: QueryReply = serde_json::from_str(&take(unsafe {
            okp_session_query(self.session, text.as_ptr())
        }))
        .unwrap();
        reply.result
    }

    fn dispatch(&self, command: Value) -> DispatchResult {
        let text =
            CString::new(json!({"schema_version": 1, "command": command}).to_string()).unwrap();
        let reply: DispatchReply = serde_json::from_str(&take(unsafe {
            okp_session_dispatch(self.session, text.as_ptr())
        }))
        .unwrap();
        reply.result
    }

    fn invoke(&self, id: &str) -> DispatchResult {
        self.dispatch(json!({"invoke_command": {"id": id}}))
    }

    fn registry(&self) -> Vec<RegistryCommand> {
        match self.query(json!({"command_registry": {}})) {
            QueryResult::CommandRegistry { commands } => commands,
            other => panic!("the registry query was refused: {other:?}"),
        }
    }

    fn command(&self, id: &str) -> RegistryCommand {
        self.registry()
            .into_iter()
            .find(|command| command.id == id)
            .unwrap_or_else(|| panic!("{id} is in the registry"))
    }

    fn shortcut(&self, id: &str) -> ShortcutRow {
        let QueryResult::ShortcutTable { shortcuts } = self.query(json!({"shortcut_table": {}}))
        else {
            panic!("the shortcut table query was refused");
        };
        shortcuts
            .into_iter()
            .find(|row| row.action.id() == id)
            .unwrap()
    }

    fn edit_shortcuts(&self, edit: Value) -> DispatchResult {
        self.dispatch(json!({"edit_shortcuts": {"edit": edit}}))
    }

    fn snapshot(&self) -> SessionSnapshot {
        match self.query(json!({"snapshot": {}})) {
            QueryResult::Snapshot { snapshot } => snapshot,
            other => panic!("the snapshot query was refused: {other:?}"),
        }
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        unsafe { okp_session_free(self.session) };
    }
}

fn take(text: *mut c_char) -> String {
    assert!(!text.is_null(), "the ABI never returns a null document");
    let owned = unsafe { CStr::from_ptr(text) }
        .to_str()
        .expect("documents are UTF-8")
        .to_owned();
    unsafe { okp_string_free(text) };
    owned
}

fn macos_config(root: &std::path::Path, shell_commands: &[&str]) -> Value {
    let mut config = headless_config(root);
    config.app.platform = Platform::MacOs;
    config.shell_commands = shell_commands.iter().map(|&id| id.to_owned()).collect();
    serde_json::to_value(config).unwrap()
}

fn refusal(result: &DispatchResult) -> Option<RejectReason> {
    match result {
        DispatchResult::Rejected { reason, .. } => Some(*reason),
        _ => None,
    }
}

#[test]
fn shortcut_edits_refresh_the_registry_and_survive_reopening_the_profile() {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-session-shortcut-edits");
    let config = macos_config(root.path(), &["open-file", "media-info"]);
    let path = root.path().join("config/settings.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        json!({"version": 2, "advanced": {
            "keybindings": "open-file=Cmd+F2",
            "mpv_conf": "# existing config",
            "future_setting": true
        }})
        .to_string(),
    )
    .unwrap();
    let shell = Shell::new(&config).unwrap();
    let assign = |action, slot, key, cmd| json!({"assign": {"action": action, "slot": slot, "chord": {"key": key, "modifiers": {"cmd": cmd}}}});
    let hint = |shell: &Shell| shell.command("open-file").shortcut.unwrap().label();
    assert_eq!(hint(&shell), "Cmd+F2");
    let media_info = shell.shortcut("media-info");
    assert!(shell.command("media-info").available);
    assert_eq!(media_info.primary.as_ref().unwrap().label(), "Cmd+I");
    assert_eq!(
        shell.edit_shortcuts(assign("open-file", "primary", "r", true)),
        DispatchResult::Applied {}
    );
    assert_eq!(hint(&shell), "Cmd+R");
    assert_eq!(
        shell.edit_shortcuts(assign("open-file", "secondary", "F3", false)),
        DispatchResult::Applied {}
    );
    assert_eq!(shell.shortcut("open-file").secondary.unwrap().label(), "F3");
    let surface =
        shell.query(json!({"command_surface": {"page": "tools_advanced", "query": "F3"}}));
    assert!(matches!(
        surface,
        QueryResult::CommandSurface { surface } if surface.entries.iter().any(|entry| matches!(
            entry, okp_session::protocol::CommandSurfaceEntry::Command { row } if row.id == "open-file"
        ))
    ));
    let saved = std::fs::read(&path).unwrap();
    for edit in [
        assign("open-file", "primary", "space", false),
        assign("open-file", "primary", "q", true),
        assign("open-file", "primary", "i", true),
        assign("open-file", "primary", "F3", false),
    ] {
        assert_eq!(
            refusal(&shell.edit_shortcuts(edit)),
            Some(RejectReason::InvalidArgument)
        );
        assert_eq!(hint(&shell), "Cmd+R");
        assert_eq!(shell.shortcut("media-info"), media_info);
        assert_eq!(std::fs::read(&path).unwrap(), saved);
    }
    drop(shell);

    let shell = Shell::new(&config).unwrap();
    assert_eq!(hint(&shell), "Cmd+R");
    assert_eq!(shell.shortcut("open-file").secondary.unwrap().label(), "F3");
    let reopen = assign("mute", "primary", "o", true);
    assert_eq!(shell.edit_shortcuts(reopen), DispatchResult::Applied {});
    let reset = json!({"reset": {"action": "open-file"}});
    assert_eq!(
        refusal(&shell.edit_shortcuts(reset.clone())),
        Some(RejectReason::InvalidArgument)
    );
    assert_eq!(hint(&shell), "Cmd+R");
    assert_eq!(
        shell.edit_shortcuts(json!({"reset": {"action": "mute"}})),
        DispatchResult::Applied {}
    );
    assert_eq!(shell.edit_shortcuts(reset), DispatchResult::Applied {});
    assert_eq!(hint(&shell), "Cmd+O");
    assert!(shell.shortcut("open-file").secondary.is_none());
    assert_eq!(
        shell.edit_shortcuts(assign("mute", "secondary", "n", false)),
        DispatchResult::Applied {}
    );
    assert_eq!(
        shell.edit_shortcuts(json!({"reset_all": {}})),
        DispatchResult::Applied {}
    );
    assert!(shell.shortcut("mute").secondary.is_none());
    let profile: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(profile["advanced"]["future_setting"], true);
    assert_eq!(profile["advanced"]["mpv_conf"], "# existing config");
    assert!(profile["advanced"].get("keybindings").is_none());
}

#[test]
fn a_macos_shell_reads_the_registry_and_runs_commands_through_the_session() {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-session-registry");
    let media = write_media_fixture(root.path());
    let shell = Shell::new(&macos_config(root.path(), &["open-file"])).expect("session starts");

    // The shortcut table carries the macOS chords and the command each runs.
    let QueryResult::ShortcutTable { shortcuts } = shell.query(json!({"shortcut_table": {}}))
    else {
        panic!("the shortcut table query was refused");
    };
    let row = |action: &str| -> ShortcutRow {
        shortcuts
            .iter()
            .find(|row| row.action.id() == action)
            .cloned()
            .unwrap_or_else(|| panic!("{action} is in the table"))
    };
    assert_eq!(row("open-file").primary.unwrap().label(), "Cmd+O");
    assert_eq!(row("open-settings").primary.unwrap().label(), "Cmd+,");
    assert_eq!(row("mute").primary.unwrap().label(), "M");
    assert_eq!(row("save-screenshot").command, "save-frame");
    assert_eq!(
        shell
            .command("open-file")
            .shortcut
            .map(|chord| chord.label()),
        Some("Cmd+O".to_owned())
    );

    // Unknown and unavailable commands are refused; the shell's own command
    // goes back to it.
    assert_eq!(
        refusal(&shell.invoke("eject")),
        Some(RejectReason::UnknownCommand)
    );
    assert!(!shell.command("open-url").available);
    assert_eq!(
        refusal(&shell.invoke("open-url")),
        Some(RejectReason::Unavailable)
    );
    assert!(shell.command("open-file").available);
    assert_eq!(shell.invoke("open-file"), DispatchResult::Perform {});

    // Mute works without media: it takes the level to 0, which shows checked
    // once libmpv reports it, and the next one brings the level back.
    assert!(!shell.command("mute").checked);
    assert!(
        wait_for(|| shell.snapshot().volume.is_some()),
        "libmpv never reported the volume"
    );
    let level = shell.snapshot().volume.expect("libmpv reported the volume");
    assert!(matches!(
        shell.invoke("mute"),
        DispatchResult::Accepted { .. }
    ));
    assert!(
        wait_for(|| shell.command("mute").checked),
        "mute did not show checked: {:?}",
        shell.snapshot().volume
    );
    assert_eq!(shell.snapshot().volume, Some(0.0));
    assert!(matches!(
        shell.invoke("mute"),
        DispatchResult::Accepted { .. }
    ));
    assert!(
        wait_for(|| shell.snapshot().volume == Some(level)),
        "mute did not bring {level} back: {:?}",
        shell.snapshot().volume
    );
    assert!(!shell.command("mute").checked);

    // Nothing to pause or close yet.
    assert!(!shell.command("play-pause").enabled);
    assert_eq!(
        refusal(&shell.invoke("play-pause")),
        Some(RejectReason::NoActiveMedia)
    );

    let open = shell.dispatch(json!({"open": {"source": {"kind": "local", "location": media}}}));
    assert!(matches!(open, DispatchResult::Accepted { .. }), "{open:?}");
    assert!(
        wait_for(|| matches!(shell.snapshot().status, Status::Playing | Status::Paused)),
        "the fixture never loaded"
    );
    assert!(shell.command("play-pause").enabled);
    assert!(shell.command("close-media").enabled);
    // One open file: there is no other item to step to.
    assert!(!shell.command("next-item").enabled);

    let before = shell.snapshot().status;
    assert!(matches!(
        shell.invoke("play-pause"),
        DispatchResult::Accepted { .. }
    ));
    let toggled = if before == Status::Paused {
        Status::Playing
    } else {
        Status::Paused
    };
    assert!(
        wait_for(|| shell.snapshot().status == toggled),
        "play-pause did not toggle {before:?}"
    );

    let volume = shell.snapshot().volume.expect("libmpv reports the volume");
    assert!(matches!(
        shell.invoke("volume-down"),
        DispatchResult::Accepted { .. }
    ));
    assert!(
        wait_for(|| shell.snapshot().volume == Some(volume - 5.0)),
        "volume-down did not lower {volume} by five: {:?}",
        shell.snapshot().volume
    );

    assert!(matches!(
        shell.invoke("close-media"),
        DispatchResult::Accepted { .. }
    ));
    assert_eq!(shell.snapshot().status, Status::Idle);
    assert!(!shell.command("play-pause").enabled);

    drop(shell);
    root.close().expect("fixture directory is removed");
}

#[test]
fn macos_speed_shortcuts_step_between_presets_without_resuming_playback() {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-session-speed-shortcuts");
    let media = write_media_fixture(root.path());
    let shell = Shell::new(&macos_config(root.path(), &[])).unwrap();
    for (id, key) in [("speed-up", "Shift+."), ("speed-down", "Shift+,")] {
        let row = shell.command(id);
        assert!(row.available && !row.enabled);
        assert_eq!(row.shortcut.unwrap().label(), key);
        assert_eq!(
            refusal(&shell.invoke(id)),
            Some(RejectReason::NoActiveMedia)
        );
    }
    let open = shell.dispatch(json!({"open": {"source": {"kind": "local", "location": media}}}));
    assert!(matches!(open, DispatchResult::Accepted { .. }), "{open:?}");
    assert!(wait_for(|| matches!(
        shell.snapshot().status,
        Status::Playing | Status::Paused
    )));
    shell.dispatch(json!({"set_paused": {"paused": true}}));
    assert!(wait_for(|| shell.snapshot().status == Status::Paused));
    for (id, speed) in [
        ("speed-up", 1.25),
        ("speed-up", 1.5),
        ("speed-up", 2.0),
        ("speed-down", 1.5),
        ("speed-down", 1.25),
        ("speed-down", 1.0),
        ("speed-down", 0.75),
        ("speed-down", 0.5),
    ] {
        assert!(shell.command(id).enabled);
        assert!(matches!(shell.invoke(id), DispatchResult::Accepted { .. }));
        assert!(
            wait_for(|| shell.snapshot().speed == Some(speed)),
            "{id} to {speed}"
        );
        assert_eq!(shell.snapshot().status, Status::Paused);
    }
    assert_eq!(shell.invoke("speed-down"), DispatchResult::NoOp {});
    assert_eq!(shell.snapshot().speed, Some(0.5));
}

/// Registry rows that need playing or paused media, and the ones that do not.
const NEED_ACTIVE_MEDIA: [&str; 9] = [
    "play-pause",
    "speed-up",
    "speed-down",
    "seek-back",
    "seek-forward",
    "subtitle-delay-forward",
    "subtitle-delay-back",
    "subtitle-size-down",
    "subtitle-size-up",
];
const WORK_AFTER_THE_END: [&str; 4] = ["close-media", "volume-down", "volume-up", "mute"];

fn assert_ended_rows(shell: &Shell, after: &str) {
    for id in NEED_ACTIVE_MEDIA {
        assert!(!shell.command(id).enabled, "{id} is enabled {after}");
        assert_eq!(
            refusal(&shell.invoke(id)),
            Some(RejectReason::NoActiveMedia),
            "{id} {after}"
        );
    }
    for id in WORK_AFTER_THE_END {
        assert!(shell.command(id).enabled, "{id} is disabled {after}");
    }
}

#[test]
fn after_a_file_ends_or_fails_to_load_only_the_commands_that_still_work_are_enabled() {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-session-registry-ended");
    let media = write_media_fixture(root.path());
    let shell = Shell::new(&macos_config(root.path(), &[])).expect("session starts");

    let open = shell.dispatch(json!({"open": {"source": {"kind": "local", "location": media}}}));
    assert!(matches!(open, DispatchResult::Accepted { .. }), "{open:?}");
    assert!(
        wait_for(|| matches!(shell.snapshot().status, Status::Playing | Status::Paused)),
        "the fixture never loaded"
    );
    for id in NEED_ACTIVE_MEDIA.into_iter().chain(WORK_AFTER_THE_END) {
        assert!(shell.command(id).enabled, "{id} is disabled while loaded");
    }
    // Play out the last half second of the two-second fixture.
    let seek =
        shell.dispatch(json!({"seek": {"seconds": 1.5, "mode": "absolute", "precision": "exact"}}));
    assert!(matches!(seek, DispatchResult::Accepted { .. }), "{seek:?}");
    let play = shell.dispatch(json!({"set_paused": {"paused": false}}));
    assert!(matches!(play, DispatchResult::Accepted { .. }), "{play:?}");
    assert!(
        wait_for(|| shell.snapshot().status == Status::Ended),
        "the fixture never reached its end: {:?}",
        shell.snapshot()
    );
    assert!(shell.snapshot().source.is_some(), "the source stays set");
    assert_ended_rows(&shell, "after the end of the file");

    let missing = root.path().join("missing.mkv");
    let open = shell.dispatch(json!({"open": {"source": {"kind": "local", "location": missing}}}));
    assert!(matches!(open, DispatchResult::Accepted { .. }), "{open:?}");
    assert!(
        wait_for(|| shell.snapshot().status == Status::Ended),
        "a missing file never ended: {:?}",
        shell.snapshot()
    );
    assert_ended_rows(&shell, "after a failed load");

    assert!(matches!(
        shell.invoke("close-media"),
        DispatchResult::Accepted { .. }
    ));
    assert!(!shell.command("close-media").enabled);

    drop(shell);
    root.close().expect("fixture directory is removed");
}

#[test]
fn a_config_naming_an_unknown_shell_command_is_refused() {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-session-registry-config");
    let error = Shell::new(&macos_config(root.path(), &["open-file", "open-flie"]))
        .err()
        .expect("the session refuses the config");
    assert_eq!(error, "shell_commands names an unknown command `open-flie`");
    root.close().expect("fixture directory is removed");
}
