use super::*;
use okp_core::signed_update_state::AppImageUpdateLifecycle;
use okp_core::signed_updates::{CHECK_INTERVAL, Channel, Platform, Release};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::time::{Instant, SystemTime};

const UPDATE_SOURCE: &str = env!("OKP_UPDATE_SOURCE_SHA");

pub(crate) struct AppImageUpdates {
    root: PathBuf,
    helper: PathBuf,
    build: String,
    lifecycle: RefCell<AppImageUpdateLifecycle>,
    rows: RefCell<Vec<Rows>>,
    about: RefCell<Vec<glib::WeakRef<gtk::Label>>>,
    player: RefCell<std::rc::Weak<RefCell<PlayerState>>>,
}

struct Rows {
    channel: glib::WeakRef<gtk::DropDown>,
    result: glib::WeakRef<gtk::Label>,
    check: glib::WeakRef<gtk::Button>,
    install: glib::WeakRef<gtk::Button>,
    skip: glib::WeakRef<gtk::Button>,
}

impl AppImageUpdates {
    pub(crate) fn detect() -> Option<Rc<Self>> {
        if env::var_os("OKP_MANAGED_APPIMAGE").is_none() || env::var_os("APPIMAGE").is_none() {
            return None;
        }
        let build = APP_BUILD_VERSION.strip_prefix("0.11.0-beta.0.")?;
        Platform::Linux.build(build).ok()?;
        let helper = env::current_exe().ok()?.with_file_name("okp-updater");
        if !helper.is_file() {
            return None;
        }
        let root = PathBuf::from(
            env::var_os("XDG_DATA_HOME")
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| {
                    PathBuf::from(env::var_os("HOME").unwrap_or_default())
                        .join(".local/share")
                        .into_os_string()
                }),
        )
        .join("ok-player");
        let channel = std::fs::read_to_string(root.join("update-channel"))
            .ok()
            .and_then(|value| value.trim().parse().ok())
            .or_else(|| {
                let bytes =
                    std::fs::read(root.join("builds").join(build).join("release.json")).ok()?;
                let installed = serde_json::from_slice::<Release>(&bytes).ok()?;
                (installed.build.to_string() == build && installed.source == UPDATE_SOURCE)
                    .then_some(installed.channel)
            })
            .unwrap_or(Channel::Beta);
        Some(Rc::new(Self {
            root,
            helper,
            build: build.to_owned(),
            lifecycle: RefCell::new(AppImageUpdateLifecycle::new(channel)),
            rows: RefCell::new(Vec::new()),
            about: RefCell::new(Vec::new()),
            player: RefCell::new(std::rc::Weak::new()),
        }))
    }

    pub(crate) fn attach(
        self: &Rc<Self>,
        window: &gtk::ApplicationWindow,
        state: &Rc<RefCell<PlayerState>>,
        toast: &Rc<StatusToast>,
    ) {
        *self.player.borrow_mut() = Rc::downgrade(state);
        let weak = Rc::downgrade(self);
        let settings = Rc::downgrade(state);
        let focus_settings = settings.clone();
        let notices = Rc::clone(toast);
        let focus_notices = Rc::clone(toast);
        let focus = weak.clone();
        window.connect_is_active_notify(move |window| {
            if window.is_active()
                && let (Some(updates), Some(state)) = (focus.upgrade(), focus_settings.upgrade())
                && state.borrow().settings.auto_check_updates()
            {
                updates.check(true, Some(Rc::clone(&focus_notices)));
            }
        });
        glib::timeout_add_local(CHECK_INTERVAL, move || {
            let (Some(updates), Some(state)) = (weak.upgrade(), settings.upgrade()) else {
                return glib::ControlFlow::Break;
            };
            if state.borrow().settings.auto_check_updates() {
                updates.check(true, Some(Rc::clone(&notices)));
            }
            glib::ControlFlow::Continue
        });
        if let Ok(message) = env::var("OKP_UPDATE_RESTART_ERROR") {
            toast.show(&message);
        }
        if state.borrow().settings.auto_check_updates() {
            self.check(true, Some(Rc::clone(toast)));
        }
    }

    pub(crate) fn section(self: &Rc<Self>, state: &Rc<RefCell<PlayerState>>) -> gtk::Box {
        let section = settings_section("Updates");
        section.append(&settings_value_row("Current version", APP_BUILD_VERSION));
        section.append(&settings_value_row("Current build", &self.build));
        section.append(&settings_value_row("Install", "Managed AppImage"));
        let result = gtk::Label::new(None);
        result.set_xalign(0.0);
        result.set_wrap(true);
        result.set_width_chars(1);
        result.add_css_class("okp-update-status");

        let channel = gtk::DropDown::from_strings(&["Beta", "Stable"]);
        channel.update_property(&[gtk::accessible::Property::Label("Release channel")]);
        channel.set_selected(u32::from(
            self.lifecycle.borrow().view().channel == Channel::Stable,
        ));
        let channel_label = gtk::Label::new(Some("Release channel"));
        channel_label.set_xalign(0.0);
        section.append(&channel_label);
        section.append(&channel);

        let automatic = gtk::CheckButton::with_label("Automatic checks");
        automatic.set_active(state.borrow().settings.auto_check_updates());
        let settings = Rc::downgrade(state);
        automatic.connect_toggled(move |control| {
            if let Some(state) = settings.upgrade() {
                let mut state = state.borrow_mut();
                state.settings.set_auto_check_updates(control.is_active());
                if let Err(error) = state.settings.save() {
                    eprintln!("Could not save automatic update checks: {error}");
                }
            }
        });
        section.append(&automatic);
        section.append(&result);

        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let check = gtk::Button::with_label("Check for updates");
        let install = gtk::Button::with_label("Install & Relaunch");
        let skip = gtk::Button::with_label("Skip This Build");
        for button in [&check, &install, &skip] {
            button.add_css_class("okp-settings-button");
            actions.append(button);
        }
        section.append(&actions);
        self.rows.borrow_mut().push(Rows {
            channel: channel.downgrade(),
            result: result.downgrade(),
            check: check.downgrade(),
            install: install.downgrade(),
            skip: skip.downgrade(),
        });

        let updates = Rc::clone(self);
        channel.connect_selected_notify(move |button| {
            let selection = if button.selected() == 0 {
                Channel::Beta
            } else {
                Channel::Stable
            };
            let changed = updates
                .lifecycle
                .borrow_mut()
                .choose_channel(selection, |channel| {
                    updates
                        .save_preference("update-channel", channel.name())
                        .map_err(|error| error.to_string())
                });
            if changed {
                updates.check(false, None);
            } else {
                updates.refresh();
            }
        });
        let updates = Rc::clone(self);
        check.connect_clicked(move |_| updates.check(false, None));
        let updates = Rc::clone(self);
        install.connect_clicked(move |_| updates.install());
        let updates = Rc::clone(self);
        skip.connect_clicked(move |_| {
            updates.lifecycle.borrow_mut().skip(|channel, build| {
                updates
                    .save_preference(&format!("skipped-{}", channel.name()), build)
                    .map_err(|error| error.to_string())
            });
            updates.refresh();
        });
        self.refresh();
        section
    }

    fn save_preference(&self, name: &str, value: &str) -> std::io::Result<()> {
        let mut temp = tempfile::NamedTempFile::new_in(&self.root)?;
        writeln!(temp, "{value}")?;
        temp.persist(self.root.join(name))?;
        Ok(())
    }

    fn command(&self, operation: &str, channel: Channel) -> Command {
        let mut command = Command::new(&self.helper);
        command
            .args([operation, channel.name(), &self.build, UPDATE_SOURCE])
            .arg(self.root.join("OK-Player.AppImage"));
        command
    }

    fn check(self: &Rc<Self>, automatic: bool, toast: Option<Rc<StatusToast>>) {
        let Some(channel) = self
            .lifecycle
            .borrow_mut()
            .start_check(automatic, Instant::now())
        else {
            return;
        };
        let mut command = self.command("check", channel);
        self.work(
            move || {
                let output = command.output().map_err(|error| error.to_string())?;
                if !output.status.success() {
                    return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
                }
                serde_json::from_slice::<Option<Release>>(&output.stdout)
                    .map_err(|error| error.to_string())
            },
            move |updates, result| {
                let skipped = std::fs::read_to_string(
                    updates.root.join(format!("skipped-{}", channel.name())),
                )
                .ok();
                let build = updates.lifecycle.borrow_mut().finish_check(
                    result,
                    skipped.as_deref(),
                    SystemTime::now(),
                );
                if let (Some(toast), Some(build)) = (toast, build) {
                    toast.show(&format!(
                        "OK Player build {build} is available in Settings → Updates."
                    ));
                }
            },
        );
    }

    fn install(self: &Rc<Self>) {
        let Some((channel, sha256)) = self.lifecycle.borrow_mut().start_install() else {
            return;
        };
        let mut command = self.command("install", channel);
        command.arg(sha256).arg(std::process::id().to_string());
        let root = self.root.clone();
        self.work(
            move || stage_and_confirm(spawn_detached(&command, &root).map_err(|e| e.to_string())?),
            |updates, result| {
                let result = result.and_then(|mut child| {
                    let player = updates
                        .player
                        .borrow()
                        .upgrade()
                        .ok_or("The player window has closed.")?;
                    save_current_progress(&player);
                    commit(&mut child)?;
                    if !close_player_window() {
                        return Err("Could not close OK Player for restart.".into());
                    }
                    Ok(())
                });
                updates.lifecycle.borrow_mut().finish_install(result);
            },
        );
    }

    fn work<T: Send + 'static>(
        self: &Rc<Self>,
        run: impl FnOnce() -> Result<T, String> + Send + 'static,
        finish: impl FnOnce(&Self, Result<T, String>) + 'static,
    ) {
        self.refresh();
        let updates = Rc::downgrade(self);
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(run());
        });
        let mut finish = Some(finish);
        glib::timeout_add_local(Duration::from_millis(100), move || {
            let Some(updates) = updates.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let result = match receiver.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => return glib::ControlFlow::Continue,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Err("The updater stopped unexpectedly.".into())
                }
            };
            finish.take().expect("one update result")(&updates, result);
            updates.refresh();
            glib::ControlFlow::Break
        });
    }

    pub(crate) fn register_about(&self, label: &gtk::Label) {
        self.about.borrow_mut().push(label.downgrade());
    }

    pub(crate) fn status(&self) -> String {
        self.lifecycle.borrow().view().status
    }

    fn refresh(&self) {
        let view = self.lifecycle.borrow().view();
        let status = &view.status;
        self.about.borrow_mut().retain(|label| {
            let Some(label) = label.upgrade() else {
                return false;
            };
            label.set_text(status);
            true
        });
        let last = view
            .last_check
            .and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok())
            .and_then(|at| glib::DateTime::from_unix_local(at.as_secs() as i64).ok())
            .and_then(|at| at.format("%x %X").ok())
            .map_or_else(|| "Never".to_owned(), |at| at.to_string());
        self.rows.borrow_mut().retain(|row| {
            let (Some(channel), Some(result), Some(check), Some(install), Some(skip)) = (
                row.channel.upgrade(),
                row.result.upgrade(),
                row.check.upgrade(),
                row.install.upgrade(),
                row.skip.upgrade(),
            ) else {
                return false;
            };
            result.set_text(&format!("Last checked {last}\n{status}"));
            channel.set_sensitive(view.can_configure);
            check.set_sensitive(view.can_check);
            install.set_visible(view.has_offer);
            install.set_sensitive(view.can_install);
            install.set_label(view.install_label);
            skip.set_visible(view.has_offer);
            skip.set_sensitive(view.can_skip);
            true
        });
    }

    pub(crate) fn confirm_startup(&self) {
        let Some(path) = env::var_os("OKP_UPDATE_RESTART_RECEIPT") else {
            return;
        };
        if let Ok(mut receipt) = std::fs::File::create_new(path) {
            let _ = writeln!(receipt, "{}\n{}", self.build, UPDATE_SOURCE);
        }
    }
}

/// Wait for the updater to stage the verified download, then ask it to check
/// the signed channel again. Only `confirmed` lets the caller go on to `commit`
/// and close the player; the updater installs once the player has quit after
/// that `commit`, and nothing if the player goes away before sending it. Any other reply closes
/// the updater's input, and it exits without touching the installed app.
fn stage_and_confirm(mut child: Child) -> Result<Child, String> {
    let mut reader = BufReader::new(child.stdout.take().expect("piped stdout"));
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .map_err(|error| error.to_string())?;
    if line.trim_end() != "ready" {
        let output = child
            .wait_with_output()
            .map_err(|error| error.to_string())?;
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    child
        .stdin
        .as_mut()
        .expect("piped stdin")
        .write_all(b"confirm\n")
        .map_err(|error| error.to_string())?;
    line.clear();
    reader
        .read_line(&mut line)
        .map_err(|error| error.to_string())?;
    let problem = match line.trim_end() {
        "confirmed" => return Ok(child),
        "superseded" => "A newer build replaced this update. Check for updates again.".to_owned(),
        "withdrawn" => "This update was withdrawn. OK Player stays on this version.".to_owned(),
        other => match other.strip_prefix("retry ") {
            Some(detail) => format!("Could not confirm the update. {detail}"),
            None => "The updater stopped unexpectedly.".to_owned(),
        },
    };
    drop(child.stdin.take());
    let _ = child.wait();
    Err(problem)
}

/// Authorize the install the updater confirmed; the caller closes the player next.
fn commit(child: &mut Child) -> Result<(), String> {
    let mut input = child.stdin.take().ok_or("The updater input is closed.")?;
    input
        .write_all(b"commit\n")
        .map_err(|error| error.to_string())
}

/// How long `spawn_detached` keeps retrying an exec that fails with `ETXTBSY`.
const EXEC_BUSY_TIMEOUT: Duration = Duration::from_secs(2);

fn spawn_detached(command: &Command, root: &Path) -> std::io::Result<Child> {
    // The old runtime can finish unmounting as soon as the player exits.
    // Execute from the managed filesystem, separate from the AppImage mount.
    let detached = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(root)?;
    let executable = detached.path().join("okp-updater");
    std::fs::copy(command.get_program(), &executable)?;
    let mut copy = Command::new(executable);
    copy.args(command.get_args())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = spawn_when_not_busy(&mut copy, EXEC_BUSY_TIMEOUT)?;
    // spawn returns after exec, so Linux retains the open inode.
    drop(detached);
    Ok(child)
}

/// Spawn `command`, retrying while its executable is busy for writing.
///
/// `std::fs::copy` opens the copy with `O_CLOEXEC` and closes it before we
/// exec, but a child another thread forks in between inherits that writable
/// descriptor until its own exec runs. Until then the kernel refuses to
/// execute the copy (`ETXTBSY`). The window closes within milliseconds, so
/// a bounded retry is enough. Any other error, or a copy still busy at
/// `timeout`, is returned unchanged.
fn spawn_when_not_busy(command: &mut Command, timeout: Duration) -> std::io::Result<Child> {
    let deadline = Instant::now() + timeout;
    let mut pause = Duration::from_millis(1);
    loop {
        match command.spawn() {
            Err(error)
                if error.raw_os_error() == Some(libc::ETXTBSY) && Instant::now() < deadline =>
            {
                std::thread::sleep(pause.min(deadline.saturating_duration_since(Instant::now())));
                pause = (pause * 2).min(Duration::from_millis(50));
            }
            result => return result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_updater(script: &str) -> Child {
        Command::new("/bin/sh")
            .args(["-c", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    #[test]
    fn install_closes_the_player_only_after_the_updater_confirms_the_channel() {
        // The updater sees `confirm`, then `commit` only after it answered
        // `confirmed`; never the first-generation `relaunch`.
        let mut confirmed = stage_and_confirm(fake_updater(
            r#"echo ready; read -r a; [ "$a" = confirm ] && echo confirmed; read -r b; [ "$b" = commit ]"#,
        ))
        .unwrap();
        commit(&mut confirmed).unwrap();
        assert!(confirmed.wait().unwrap().success());

        for (reply, problem) in [
            (
                "withdrawn",
                "This update was withdrawn. OK Player stays on this version.",
            ),
            (
                "superseded",
                "A newer build replaced this update. Check for updates again.",
            ),
            ("retry Offline", "Could not confirm the update. Offline"),
        ] {
            // A refused install leaves the player open and lets the updater exit.
            let script = format!(
                r#"echo ready; read -r command; echo "{reply}"; read -r rest || echo closed >&2"#
            );
            assert_eq!(
                stage_and_confirm(fake_updater(&script)).err().as_deref(),
                Some(problem)
            );
        }
        assert_eq!(
            stage_and_confirm(fake_updater("echo 'bad signature' >&2; exit 1"))
                .err()
                .as_deref(),
            Some("bad signature")
        );
    }

    #[test]
    #[ignore = "needs a display server"]
    fn appimage_update_settings_project_check_skip_and_install_results() {
        crate::tests::on_gtk_thread(|| {
            let root = tempfile::tempdir().unwrap();
            let helper = root.path().join("okp-updater");
            std::fs::write(
                &helper,
                r#"#!/bin/sh
[ "$1" = check ] || exit 1
printf '%s\n' '{"source":"fixture","build":185,"version":"0.11.0-beta.0.185","filename":"fixture","sha256":"expected-digest","size":1,"schema":1,"channel":"beta","platform":"linux-appimage","fingerprint":"fixture","key":"fixture","provenance_sha256":"fixture"}'
"#,
            ).unwrap();
            std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
            let updates = Rc::new(AppImageUpdates {
                root: root.path().to_owned(),
                helper,
                build: "184".to_owned(),
                lifecycle: RefCell::new(AppImageUpdateLifecycle::new(Channel::Beta)),
                rows: RefCell::new(Vec::new()),
                about: RefCell::new(Vec::new()),
                player: RefCell::new(std::rc::Weak::new()),
            });
            let player = Rc::new(RefCell::new(PlayerState::default()));
            let _section = updates.section(&player);
            let (result, check, install, skip) = {
                let rows = updates.rows.borrow();
                let row = &rows[0];
                (
                    row.result.upgrade().unwrap(),
                    row.check.upgrade().unwrap(),
                    row.install.upgrade().unwrap(),
                    row.skip.upgrade().unwrap(),
                )
            };

            assert!(!install.is_visible());
            check.emit_clicked();
            assert!(!check.is_sensitive());
            assert!(result.text().contains("Checking for updates"));
            wait_for_update(&check);
            assert!(install.is_visible());
            assert!(skip.is_sensitive());
            assert!(
                result
                    .text()
                    .contains("Available version 0.11.0-beta.0.185")
            );

            skip.emit_clicked();
            assert!(!skip.is_sensitive());
            assert_eq!(install.label().as_deref(), Some("Install Anyway"));
            assert_eq!(
                std::fs::read_to_string(root.path().join("skipped-beta")).unwrap(),
                "185\n"
            );

            check.emit_clicked();
            wait_for_update(&check);
            assert!(result.text().contains("(skipped)"));
            std::fs::remove_file(&updates.helper).unwrap();
            let install_error = std::fs::metadata(&updates.helper).unwrap_err().to_string();
            install.emit_clicked();
            assert!(result.text().contains("Downloading and verifying update"));
            wait_for_update(&check);
            assert!(result.text().contains(&install_error));
            assert!(install.is_sensitive());
        });
    }

    fn wait_for_update(check: &gtk::Button) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !check.is_sensitive() && Instant::now() < deadline {
            while context.iteration(false) {}
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(check.is_sensitive(), "updater did not finish");
    }

    fn echo_once(program: &Path) -> Command {
        let mut command = Command::new(program);
        command
            .args(["-c", r#"read -r message; printf '%s' "$message""#])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn assert_echoes(mut child: Child) {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"verified\n")
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"verified");
    }

    #[test]
    fn restart_helper_waits_out_a_writer_that_briefly_holds_the_copy() {
        // A forked sibling keeps the freshly copied helper open for writing
        // until its own exec; the launch waits for it instead of failing.
        let dir = tempfile::tempdir().unwrap();
        let helper = dir.path().join("okp-updater");
        std::fs::copy("/bin/sh", &helper).unwrap();
        let writer = std::fs::OpenOptions::new()
            .write(true)
            .open(&helper)
            .unwrap();
        assert_eq!(
            echo_once(&helper).spawn().unwrap_err().raw_os_error(),
            Some(libc::ETXTBSY)
        );
        let released = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            drop(writer);
        });
        let started = Instant::now();
        let child = spawn_when_not_busy(&mut echo_once(&helper), Duration::from_secs(10)).unwrap();
        assert!(started.elapsed() >= Duration::from_millis(150));
        released.join().unwrap();
        assert_echoes(child);
    }

    #[test]
    fn restart_helper_reports_a_copy_that_stays_busy() {
        let dir = tempfile::tempdir().unwrap();
        let helper = dir.path().join("okp-updater");
        std::fs::copy("/bin/sh", &helper).unwrap();
        let _writer = std::fs::OpenOptions::new()
            .write(true)
            .open(&helper)
            .unwrap();
        let started = Instant::now();
        let error =
            spawn_when_not_busy(&mut echo_once(&helper), Duration::from_millis(100)).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::ETXTBSY));
        assert!(started.elapsed() >= Duration::from_millis(100));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn restart_helper_survives_concurrent_child_spawns() {
        // Other threads fork while each helper copy is written, which is the
        // race behind #1199: their children briefly inherit the writable fd.
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let spawners: Vec<_> = (0..4)
            .map(|_| {
                let stop = stop.clone();
                std::thread::spawn(move || {
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        let _ = Command::new("/bin/true").status();
                    }
                })
            })
            .collect();
        let original = tempfile::tempdir().unwrap();
        let managed = tempfile::tempdir().unwrap();
        let helper = original.path().join("okp-updater");
        std::fs::copy("/bin/sh", &helper).unwrap();
        let mut command = Command::new(&helper);
        command.args(["-c", r#"read -r message; printf '%s' "$message""#]);
        let result =
            (0..100).try_for_each(|_| spawn_detached(&command, managed.path()).map(assert_echoes));
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        for spawner in spawners {
            spawner.join().unwrap();
        }
        result.unwrap();
    }

    #[test]
    fn restart_helper_executes_outside_the_original_appimage_directory() {
        let original = tempfile::tempdir().unwrap();
        let managed = tempfile::tempdir().unwrap();
        let helper = original.path().join("okp-updater");
        std::fs::copy("/bin/sh", &helper).unwrap();
        let mut command = Command::new(helper);
        command.args(["-c", r#"read -r message; printf '%s' "$message""#]);
        let mut child = spawn_detached(&command, managed.path()).unwrap();
        let executable = std::fs::read_link(format!("/proc/{}/exe", child.id())).unwrap();
        assert!(executable.starts_with(managed.path()), "{executable:?}");
        original.close().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"verified\n")
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"verified");
    }
}
