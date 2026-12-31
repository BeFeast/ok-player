use super::*;
use okp_core::signed_update_state::first_window::{ANSWER, Answer};
use okp_core::signed_update_state::{AppImageUpdateLifecycle, Mode, launchers};
use okp_core::signed_updates::{CHECK_INTERVAL, Channel, Platform, Release};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Instant, SystemTime};

const UPDATE_SOURCE: &str = env!("OKP_UPDATE_SOURCE_SHA");

/// `--self-check`: the updater starts a downloaded build with this once, before it may take the
/// place of the installed one. Whoever gets here has all the libraries of the player.
pub(crate) fn self_check() -> glib::ExitCode {
    match Mpv::new_headless_with_options(&[]) {
        Ok(_) => {
            let build = APP_BUILD_VERSION;
            let build = build.strip_prefix("0.11.0-beta.0.").unwrap_or(build);
            println!("{build}\n{UPDATE_SOURCE}");
            glib::ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("libmpv does not open: {error}");
            glib::ExitCode::FAILURE
        }
    }
}

/// An updater waits for the first window of this player, and tries this build only now. Tell it what a
/// player that opens none can know of that.
pub(crate) fn tell_updater(answer: Answer) -> bool {
    let Some(path) = env::var_os(ANSWER) else {
        return true;
    };
    let told = answer.write(Path::new(&path));
    if let Err(error) = &told {
        eprintln!("Could not answer the updater: {error}");
    }
    told.is_ok()
}

/// GTK ends the process itself when it finds no display, and nobody could tell that from a build that
/// falls. So it is asked first.
pub(crate) fn lacks_a_display_for_the_updater() -> bool {
    let lacks = env::var_os(ANSWER).is_some() && gtk::init().is_err();
    if lacks {
        tell_updater(Answer::NoDisplay);
    }
    lacks
}

/// The launcher hands a lock over to this process, and it says that a player is open. The process that has
/// mounted the AppImage got the same one, and it can be there long after this. So this has a lock of its own,
/// and gives that one back for both. For the first thing in `main`: nobody else opens a file yet.
pub(crate) fn hold_install_lock() {
    let image = env::var_os("APPIMAGE").and_then(|image| std::fs::canonicalize(image).ok());
    if let Some(root) = image.as_deref().and_then(installation_of) {
        hold_lock_of(root);
    }
}

/// The installation that `image` is a build of.
fn installation_of(image: &Path) -> Option<&Path> {
    let builds = image.parent()?.parent()?;
    let is_installed = builds.file_name()? == "builds";
    is_installed.then(|| builds.parent()).flatten()
}

fn hold_lock_of(root: &Path) {
    use std::os::fd::{AsRawFd, IntoRawFd};
    use std::os::unix::fs::MetadataExt;
    let own = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(".appimage.lock"));
    let own = match own {
        Ok(own) => own,
        Err(error) => return eprintln!("Could not open the install lock: {error}"),
    };
    // Its own first, so there is no moment without one.
    if unsafe { libc::flock(own.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } != 0 {
        // An updater tries this build, and has the lock until the link names it. It ends with the updater.
        let waits = std::thread::Builder::new().name("okp-install-lock".to_owned());
        let _ = waits.spawn(move || {
            let own = own.into_raw_fd();
            while unsafe { libc::flock(own, libc::LOCK_SH) } != 0
                && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
            {
            }
        });
        return;
    }
    let is_same = |file: std::fs::Metadata| {
        own.metadata()
            .is_ok_and(|own| (own.dev(), own.ino()) == (file.dev(), file.ino()))
    };
    let open = std::fs::read_dir("/proc/self/fd").into_iter().flatten();
    let handed_over: Vec<libc::c_int> = open
        .flatten()
        .filter(|entry| std::fs::metadata(entry.path()).is_ok_and(is_same))
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .filter(|file| *file != own.as_raw_fd())
        .collect();
    for lock in handed_over {
        unsafe {
            libc::flock(lock, libc::LOCK_UN);
            libc::close(lock);
        }
    }
    // As long as this process lives. What it starts does not get it.
    let _ = own.into_raw_fd();
}

pub(crate) struct AppImageUpdates {
    root: PathBuf,
    helper: PathBuf,
    build: String,
    lifecycle: RefCell<AppImageUpdateLifecycle>,
    rows: RefCell<Vec<Rows>>,
    about: RefCell<Vec<glib::WeakRef<gtk::Label>>>,
    /// In the title bar, while a build waits for the player to close.
    close_hint: RefCell<glib::WeakRef<gtk::Button>>,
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
        Some(Rc::new(Self::new(root, helper, build, channel)))
    }

    fn new(root: PathBuf, helper: PathBuf, build: &str, channel: Channel) -> Self {
        let mode = saved_mode(&root).unwrap_or_default();
        Self {
            root,
            helper,
            build: build.to_owned(),
            lifecycle: RefCell::new(AppImageUpdateLifecycle::new(channel, mode)),
            rows: RefCell::new(Vec::new()),
            about: RefCell::new(Vec::new()),
            close_hint: RefCell::new(glib::WeakRef::new()),
            player: RefCell::new(std::rc::Weak::new()),
        }
    }

    /// Before there was a mode, there was a switch for the automatic checks.
    fn follow_earlier_switch(&self, checks: bool) {
        if !checks && !self.root.join("update-mode").exists() {
            self.lifecycle
                .borrow_mut()
                .choose_mode(Mode::Off, |_| Ok(()));
        }
    }

    pub(crate) fn attach(
        self: &Rc<Self>,
        window: &gtk::ApplicationWindow,
        state: &Rc<RefCell<PlayerState>>,
        toast: &Rc<StatusToast>,
        close_hint: &gtk::Button,
    ) {
        *self.player.borrow_mut() = Rc::downgrade(state);
        *self.close_hint.borrow_mut() = close_hint.downgrade();
        let hinted = Rc::downgrade(self);
        let hints = Rc::clone(toast);
        close_hint.connect_clicked(move |_| {
            if let Some(updates) = hinted.upgrade() {
                hints.show(&updates.status());
            }
        });
        self.follow_earlier_switch(state.borrow().settings.auto_check_updates());
        let home = PathBuf::from(env::var_os("HOME").unwrap_or_default());
        let watched = launchers::update(&self.root, &home);
        self.lifecycle.borrow_mut().set_watched(watched);
        let weak = Rc::downgrade(self);
        let notices = Rc::clone(toast);
        let focus_notices = Rc::clone(toast);
        let focus = weak.clone();
        window.connect_is_active_notify(move |window| {
            if window.is_active()
                && let Some(updates) = focus.upgrade()
            {
                updates.check(true, Some(Rc::clone(&focus_notices)));
            }
        });
        glib::timeout_add_local(CHECK_INTERVAL, move || {
            let Some(updates) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            updates.check(true, Some(Rc::clone(&notices)));
            glib::ControlFlow::Continue
        });
        if let Ok(message) = env::var("OKP_UPDATE_RESTART_ERROR") {
            toast.show(&message);
        }
        self.check(true, Some(Rc::clone(toast)));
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
        channel.add_css_class("okp-settings-dropdown");
        channel.update_property(&[gtk::accessible::Property::Label("Release channel")]);
        channel.set_selected(u32::from(
            self.lifecycle.borrow().view().channel == Channel::Stable,
        ));
        let channel_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        channel_row.add_css_class("okp-settings-row");
        let channel_label = gtk::Label::new(Some("Release channel"));
        channel_label.add_css_class("okp-info-label");
        channel_label.set_hexpand(true);
        channel_label.set_xalign(0.0);
        channel_row.append(&channel_label);
        channel_row.append(&channel);
        section.append(&channel_row);

        self.follow_earlier_switch(state.borrow().settings.auto_check_updates());
        let mode = gtk::DropDown::from_strings(&["In the background", "Ask first", "Off"]);
        mode.add_css_class("okp-settings-dropdown");
        mode.update_property(&[gtk::accessible::Property::Label("New builds")]);
        let chosen = self.lifecycle.borrow().mode();
        let place = MODES.iter().position(|mode| *mode == chosen);
        mode.set_selected(place.unwrap_or_default() as u32);
        let mode_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        mode_row.add_css_class("okp-settings-row");
        let mode_label = gtk::Label::new(Some("New builds"));
        mode_label.add_css_class("okp-info-label");
        mode_label.set_hexpand(true);
        mode_label.set_xalign(0.0);
        mode_row.append(&mode_label);
        mode_row.append(&mode);
        section.append(&mode_row);
        let explained = gtk::Label::new(Some(chosen.description(true)));
        explained.set_xalign(0.0);
        explained.set_wrap(true);
        explained.set_width_chars(1);
        explained.add_css_class("okp-update-status");
        section.append(&explained);
        let updates = Rc::clone(self);
        mode.connect_selected_notify(move |choice| {
            let Some(mode) = MODES.get(choice.selected() as usize).copied() else {
                return;
            };
            if mode == updates.lifecycle.borrow().mode() {
                return;
            }
            updates.lifecycle.borrow_mut().choose_mode(mode, |mode| {
                updates
                    .save_preference("update-mode", mode.name())
                    .map_err(|error| error.to_string())
            });
            let mode = updates.lifecycle.borrow().mode();
            // One that could not be saved does not count, and the menu does not claim it.
            if let Some(place) = MODES.iter().position(|it| *it == mode) {
                choice.set_selected(place as u32);
            }
            explained.set_text(mode.description(true));
            updates.refresh();
            updates.download();
        });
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
        if let Some(mode) = saved_mode(&self.root) {
            self.lifecycle.borrow_mut().follow_mode(mode);
        }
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
                updates.download();
            },
        );
    }

    /// Get the build that was found, when nobody has to be asked.
    fn download(self: &Rc<Self>) {
        let Some((channel, sha256)) = self.lifecycle.borrow_mut().start_download() else {
            return;
        };
        let mut command = self.command("keep", channel);
        command
            .arg(sha256)
            .arg(std::process::id().to_string())
            // A Ctrl+C in the terminal of the player would leave the download lying there.
            .process_group(0)
            // It ends when this closes, which it does with the player at the latest.
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        self.work(
            move || {
                let mut child = okp_core::process_spawn::spawn(&mut command)
                    .map_err(|error| error.to_string())?;
                // `wait_with_output` would close it at once.
                let input = child.stdin.take();
                let output = child
                    .wait_with_output()
                    .map_err(|error| error.to_string())?;
                drop(input);
                let problem = String::from_utf8_lossy(&output.stderr).trim().to_owned();
                match output.stdout.as_slice() {
                    b"ready\n" if output.status.success() => Ok(Kept::Waits),
                    b"candidate\n" if output.status.success() => Ok(Kept::IsCandidate),
                    b"later\n" => Ok(Kept::Later(problem)),
                    _ => Err(problem),
                }
            },
            |updates, result| {
                let mut lifecycle = updates.lifecycle.borrow_mut();
                match result {
                    Ok(Kept::Later(problem)) => lifecycle.finish_start(problem),
                    Ok(Kept::IsCandidate) => lifecycle.finish_candidate(),
                    Ok(Kept::Waits) => lifecycle.finish_download(Ok(())),
                    Err(problem) => lifecycle.finish_download(Err(problem)),
                }
            },
        );
    }

    /// Leave a helper behind that puts the waiting build in place when this player has ended and
    /// no other one is open. The thread ends as soon as the helper watches this process.
    pub(crate) fn install_after_close(&self) -> Option<std::thread::JoinHandle<()>> {
        let (channel, sha256) = self.lifecycle.borrow().at_close()?;
        let mut command = self.command("switch", channel);
        command.arg(sha256).arg(std::process::id().to_string());
        let root = self.root.clone();
        Some(std::thread::spawn(move || {
            let started = spawn_detached(&command, &root).and_then(|mut child| {
                let mut line = String::new();
                BufReader::new(child.stdout.take().expect("piped stdout")).read_line(&mut line)
            });
            if let Err(error) = started {
                eprintln!("Could not install the update at the close: {error}");
            }
        }))
    }

    fn install(self: &Rc<Self>) {
        // Before the updater waits for this process to exit.
        let player = self.player.borrow().upgrade();
        if let Some(player) = player {
            let updates = Rc::downgrade(self);
            if asks_about_mpv_conf_edits(&player, move || {
                if let Some(updates) = updates.upgrade() {
                    updates.install();
                }
            }) {
                return;
            }
        }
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
        finish: impl FnOnce(&Rc<Self>, Result<T, String>) + 'static,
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
        if let Some(hint) = self.close_hint.borrow().upgrade() {
            hint.set_visible(view.at_close.is_some());
            hint.set_tooltip_text(Some(status));
        }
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

    /// Tell the updater that waits for it that this build opens a window.
    pub(crate) fn confirm_startup(&self, window: &gtk::ApplicationWindow) {
        const ANSWERS: Duration = Duration::from_secs(5);
        if env::var_os(ANSWER).is_none() {
            return;
        }
        let build = self.build.clone();
        when_opened(window, ANSWERS, is_out_of_sight, move || {
            let (build, source) = (build.as_str(), UPDATE_SOURCE);
            tell_updater(Answer::Opened { build, source })
        });
    }
}

/// Call `opened` with the first frame that `window` paints. One that is out of sight has none, and there it
/// is enough that the player still answers `after` a while. One that is to be seen and paints nothing has
/// not opened. When `opened` could not say so, it is called again after a while, and then no more.
fn when_opened(
    window: &gtk::ApplicationWindow,
    after: Duration,
    is_out_of_sight: impl Fn(&gtk::ApplicationWindow) -> bool + 'static,
    opened: impl Fn() -> bool + 'static,
) {
    let opened = Rc::new(opened);
    let (painted, done) = (Rc::new(Cell::new(false)), Rc::new(Cell::new(false)));
    if let Some(clock) = window.frame_clock() {
        let (opened, painted, done) = (opened.clone(), painted.clone(), done.clone());
        let handler = Rc::new(RefCell::new(None));
        let own = Rc::clone(&handler);
        // `after-paint` comes with every turn of the clock, and `paint` only with a frame.
        *handler.borrow_mut() = Some(clock.connect_paint(move |clock| {
            if let Some(handler) = own.take() {
                clock.disconnect(handler);
            }
            painted.set(true);
            let (opened, done) = (opened.clone(), done.clone());
            // The frame is on its way when the clock is through with it.
            glib::idle_add_local_once(move || done.set(done.get() || opened()));
        }));
    }
    let window = window.downgrade();
    glib::timeout_add_local(after, move || {
        let Some(window) = window.upgrade().filter(|_| !done.get()) else {
            return glib::ControlFlow::Break;
        };
        if (painted.get() || is_out_of_sight(&window)) && opened() {
            done.set(true);
            return glib::ControlFlow::Break;
        }
        glib::ControlFlow::Continue
    });
}

/// Minimized, or suspended by the desktop because nobody can see it.
fn is_out_of_sight(window: &gtk::ApplicationWindow) -> bool {
    use glib::translate::ToGlibPtr;
    let Some(toplevel) = window.surface().and_downcast::<gdk::Toplevel>() else {
        return false;
    };
    // Of GTK 4.12, and the bindings are for the one before.
    const SUSPENDED: gdk::ffi::GdkToplevelState = 1 << 16;
    let state = unsafe { gdk::ffi::gdk_toplevel_get_state(toplevel.to_glib_none().0) };
    state & (gdk::ffi::GDK_TOPLEVEL_STATE_MINIMIZED | SUSPENDED) != 0
}

/// What came of a download for the close.
enum Kept {
    Waits,
    /// It has gone in already, and the launcher tries it.
    IsCandidate,
    /// Not in this session, and why.
    Later(String),
}

fn saved_mode(root: &Path) -> Option<Mode> {
    let mode = std::fs::read_to_string(root.join("update-mode")).ok()?;
    mode.trim().parse().ok()
}

/// In the order of the menu.
const MODES: [Mode; 3] = [Mode::Background, Mode::Ask, Mode::Off];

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

fn spawn_detached(command: &Command, root: &Path) -> std::io::Result<Child> {
    // The old runtime can finish unmounting as soon as the player exits.
    // Execute from the managed filesystem, separate from the AppImage mount.
    let detached = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(root)?;
    let executable = detached.path().join("okp-updater");
    std::fs::copy(command.get_program(), &executable)?;
    let mut child_command = Command::new(executable);
    child_command
        .args(command.get_args())
        // A Ctrl+C in the terminal of the player is not for the helper that outlives it.
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = okp_core::process_spawn::spawn(&mut child_command)?;
    // spawn returns after exec, so Linux retains the open inode.
    drop(detached);
    Ok(child)
}

#[cfg(test)]
pub(crate) mod tests {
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
            okp_test_fixtures::write_executable(
                &helper,
                r#"#!/bin/sh
[ "$1" = check ] || exit 1
printf '%s\n' '{"source":"fixture","build":185,"version":"0.11.0-beta.0.185","filename":"fixture","sha256":"expected-digest","size":1,"schema":1,"channel":"beta","platform":"linux-appimage","fingerprint":"fixture","key":"fixture","provenance_sha256":"fixture"}'
"#,
            );
            std::fs::write(root.path().join("update-mode"), "ask\n").unwrap();
            let updates = Rc::new(AppImageUpdates::new(
                root.path().to_owned(),
                helper,
                "184",
                Channel::Beta,
            ));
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

    /// Whether somebody else gets the lock of `root` in this way now.
    fn locks(root: &Path, how: &str) -> bool {
        let mut flock = Command::new("flock");
        flock.args([how, "--nonblock"]);
        flock.arg(root.join(".appimage.lock")).arg("true");
        flock.status().unwrap().success()
    }

    /// The other tests start programs, and for a moment each of these has a copy of every open file, with the
    /// locks. So what is to be true gets some time.
    fn comes_true(done: impl Fn() -> bool) -> bool {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !done() {
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        true
    }

    #[test]
    fn a_player_has_a_lock_of_its_own_and_nothing_that_it_leaves_behind_has_it() {
        use std::os::fd::IntoRawFd;
        let folder = tempfile::tempdir().unwrap();
        let (root, other) = (folder.path().join("one"), folder.path().join("other"));
        // As the launcher hands it over, and a lock of another installation beside it.
        let handed_over = |root: &Path| {
            std::fs::create_dir_all(root).unwrap();
            let lock = std::fs::File::create(root.join(".appimage.lock")).unwrap();
            let mounts = lock.try_clone().unwrap();
            let lock = lock.into_raw_fd();
            unsafe {
                assert_eq!(libc::flock(lock, libc::LOCK_SH), 0);
                libc::fcntl(lock, libc::F_SETFD, 0);
            }
            mounts
        };
        let (mounts, _other) = (handed_over(&root), handed_over(&other));
        // The process that has mounted the AppImage.
        let sleeps = |file: std::process::Stdio| {
            let mut sleep = Command::new("sleep");
            sleep.arg("60").stdin(file).spawn().unwrap()
        };
        let mounts = sleeps(mounts.into());
        hold_lock_of(&root);
        assert!(!locks(&root, "--exclusive"), "the player is open");
        assert!(!locks(&other, "--exclusive"), "that is not its own");
        let browser = sleeps(std::process::Stdio::null());
        // The player ends, and with it what it has open.
        for file in std::fs::read_dir("/proc/self/fd").unwrap().flatten() {
            let is_lock = std::fs::read_link(file.path()).is_ok_and(|it| it.starts_with(&root));
            if is_lock {
                let file = file.file_name().to_str().unwrap().parse().unwrap();
                unsafe { libc::close(file) };
            }
        }
        let is_free = comes_true(|| locks(&root, "--exclusive"));
        for mut left in [mounts, browser] {
            let _ = left.kill();
            let _ = left.wait();
        }
        assert!(is_free, "what it has left behind still has it");
    }

    #[test]
    fn a_player_without_a_lock_from_its_launcher_takes_one() {
        let root = tempfile::tempdir().unwrap();
        hold_lock_of(root.path());
        assert!(!locks(root.path(), "--exclusive"));
        assert!(comes_true(|| locks(root.path(), "--shared")));
    }

    #[test]
    fn a_player_that_an_updater_tries_waits_for_its_lock() {
        use std::os::fd::AsRawFd;
        let root = tempfile::tempdir().unwrap();
        let updater = std::fs::File::create(root.path().join(".appimage.lock")).unwrap();
        assert_eq!(
            unsafe { libc::flock(updater.as_raw_fd(), libc::LOCK_EX) },
            0
        );
        hold_lock_of(root.path());
        std::thread::sleep(Duration::from_millis(300));
        assert!(!locks(root.path(), "--shared"), "a click still waits");
        drop(updater);
        // Another one gets a shared lock and no exclusive one: so the player has it, and the updater has not.
        let has_its_own = || locks(root.path(), "--shared") && !locks(root.path(), "--exclusive");
        assert!(comes_true(has_its_own), "it has no lock");
    }

    #[test]
    fn only_an_installed_build_has_an_install_lock() {
        let root = |image: &str| installation_of(Path::new(image)).map(Path::to_owned);
        let installed = root("/data/ok-player/builds/185/OK-Player.AppImage");
        assert_eq!(installed, Some(PathBuf::from("/data/ok-player")));
        assert_eq!(root("/home/me/Downloads/OK-Player.AppImage"), None);
    }

    #[test]
    #[ignore = "needs a display server"]
    fn a_window_has_opened_with_its_first_frame_and_says_so_once() {
        crate::tests::on_gtk_thread(|| {
            let window = gtk::ApplicationWindow::builder().build();
            let said = Rc::new(Cell::new(0));
            gtk::prelude::WidgetExt::realize(&window);
            let count = Rc::clone(&said);
            let after = Duration::from_millis(300);
            when_opened(
                &window,
                after,
                |_| false,
                move || {
                    count.set(count.get() + 1);
                    count.get() == 2 // the disk is full at the first time
                },
            );
            window.present();
            assert_eq!(said.get(), 0, "nothing is painted yet");
            // On a busy computer the second time can follow at once.
            settle(|| said.get() >= 1);
            settle(|| said.get() == 2);
            for _ in 0..10 {
                window.queue_draw();
                crate::tests::settle_main_loop(5);
            }
            assert_eq!(said.get(), 2);
            window.destroy();
        });
    }

    #[test]
    #[ignore = "needs a display server"]
    fn only_a_window_out_of_sight_opens_without_a_frame() {
        crate::tests::on_gtk_thread(|| {
            for out_of_sight in [false, true] {
                // It is there, and nothing is ever painted.
                let window = gtk::ApplicationWindow::builder().build();
                gtk::prelude::WidgetExt::realize(&window);
                assert!(!is_out_of_sight(&window));
                let said = Rc::new(Cell::new(false));
                let opened = Rc::clone(&said);
                let after = Duration::from_millis(50);
                when_opened(
                    &window,
                    after,
                    move |_| out_of_sight,
                    move || {
                        opened.set(true);
                        true
                    },
                );
                assert!(!said.get());
                let until = Instant::now() + Duration::from_millis(400);
                while Instant::now() < until {
                    glib::MainContext::default().iteration(false);
                    std::thread::sleep(Duration::from_millis(5));
                }
                assert_eq!(said.get(), out_of_sight);
                window.destroy();
            }
        });
    }

    /// The updater of the test writes down what it is asked for. It is a program like the real one: the
    /// copy that outlives the player is deleted as soon as it runs, and a script would not be read by then.
    pub(crate) fn recording_updater(root: &Path) -> Rc<AppImageUpdates> {
        const UPDATER: &str = r##"
#include <stdio.h>
#include <string.h>
static void note(const char *what) {
    FILE *asked = fopen(ASKED, "a");
    fprintf(asked, "%s\n", what);
    fclose(asked);
}
int main(int count, char **arguments) {
    const char *what = count > 1 ? arguments[1] : "";
    note(what);
    if (!strcmp(what, "check")) puts(RELEASE);
    if (!strcmp(what, "keep")) puts("ready");
    if (!strcmp(what, "switch")) {
        puts("watching");
        fflush(stdout);
        note("done");
    }
    return 0;
}
"##;
        const RELEASE: &str = r#"{"source":"fixture","build":185,"version":"0.11.0-beta.0.185","filename":"fixture","sha256":"expected-digest","size":1,"schema":1,"channel":"beta","platform":"linux-appimage","fingerprint":"fixture","key":"fixture","provenance_sha256":"fixture"}"#;
        let (source, helper) = (root.join("updater.c"), root.join("okp-updater"));
        std::fs::write(&source, UPDATER).unwrap();
        let asked = root.join("asked");
        let built = Command::new("cc")
            .arg(format!("-DASKED={:?}", asked.to_str().unwrap()))
            .arg(format!("-DRELEASE={RELEASE:?}"))
            .arg(&source)
            .arg("-o")
            .arg(&helper)
            .status();
        assert!(built.unwrap().success());
        Rc::new(AppImageUpdates::new(
            root.to_owned(),
            helper,
            "184",
            Channel::Beta,
        ))
    }

    pub(crate) fn asked(root: &Path) -> Vec<String> {
        let all = std::fs::read_to_string(root.join("asked")).unwrap_or_default();
        all.lines()
            .map(|line| line.split(' ').next().unwrap_or_default().to_owned())
            .collect()
    }

    #[test]
    #[ignore = "needs a display server"]
    fn a_found_build_is_downloaded_and_goes_in_when_the_player_closes() {
        crate::tests::on_gtk_thread(|| {
            let root = tempfile::tempdir().unwrap();
            let updates = recording_updater(root.path());
            let hint = gtk::Button::new();
            hint.set_visible(false);
            *updates.close_hint.borrow_mut() = hint.downgrade();
            assert!(updates.install_after_close().is_none());

            updates.check(true, None);
            settle(|| updates.lifecycle.borrow().at_close().is_some());
            assert!(hint.is_visible());
            assert_eq!(
                hint.tooltip_text().as_deref(),
                Some("Build 185 is ready. It is installed when you close OK Player.")
            );
            assert_eq!(asked(root.path()), ["check", "keep"]);

            updates.install_after_close().unwrap().join().unwrap();
            settle(|| asked(root.path()).len() == 4);
            assert_eq!(asked(root.path()), ["check", "keep", "switch", "done"]);
        });
    }

    /// A player that has found a build, which waits for its close.
    pub(crate) fn waits_for_the_close(root: &Path) -> Rc<AppImageUpdates> {
        let updates = recording_updater(root);
        updates.check(true, None);
        settle(|| updates.lifecycle.borrow().at_close().is_some());
        updates
    }

    #[test]
    #[ignore = "needs a display server"]
    fn the_mode_in_settings_is_what_happens_and_the_earlier_switch_counts() {
        crate::tests::on_gtk_thread(|| {
            let root = tempfile::tempdir().unwrap();
            let updates = recording_updater(root.path());
            let player = Rc::new(RefCell::new(PlayerState::default()));
            player.borrow_mut().settings.set_auto_check_updates(false);
            let section = updates.section(&player);
            updates.check(true, None);
            assert!(asked(root.path()).is_empty());

            let mode = mode_menu(section.upcast_ref()).unwrap();
            assert_eq!(mode.selected(), 2);
            mode.set_selected(1);
            assert_eq!(
                std::fs::read_to_string(root.path().join("update-mode")).unwrap(),
                "ask\n"
            );
            updates.check(false, None);
            settle(|| updates.lifecycle.borrow().view().can_check);
            assert_eq!(asked(root.path()), ["check"]);
            assert!(updates.install_after_close().is_none());

            mode.set_selected(0);
            settle(|| updates.lifecycle.borrow().at_close().is_some());
            assert_eq!(asked(root.path()), ["check", "keep"]);
            // The switch from before does not count any more.
            updates.follow_earlier_switch(false);
            assert_eq!(updates.lifecycle.borrow().mode(), Mode::Background);
        });
    }

    #[test]
    #[ignore = "needs a display server"]
    fn a_mode_that_cannot_be_saved_is_not_shown_as_chosen() {
        crate::tests::on_gtk_thread(|| {
            let root = tempfile::tempdir().unwrap();
            let updates = recording_updater(root.path());
            let section = updates.section(&Rc::new(RefCell::new(PlayerState::default())));
            let mode = mode_menu(section.upcast_ref()).unwrap();
            // No file can take the place of a folder.
            std::fs::create_dir(root.path().join("update-mode")).unwrap();
            mode.set_selected(2);
            assert_eq!(updates.lifecycle.borrow().mode(), Mode::Background);
            assert_eq!(mode.selected(), 0);
            let texts =
                crate::tests::descendants_with_class(section.upcast_ref(), "okp-update-status");
            let texts = texts
                .into_iter()
                .filter_map(|it| it.downcast::<gtk::Label>().ok());
            let texts: Vec<_> = texts.map(|label| label.text().to_string()).collect();
            let described = |mode: Mode| texts.iter().any(|it| it == mode.description(true));
            assert!(
                described(Mode::Background) && !described(Mode::Off),
                "{texts:?}"
            );
        });
    }

    #[test]
    #[ignore = "needs a display server"]
    fn the_mode_that_another_player_has_chosen_counts() {
        crate::tests::on_gtk_thread(|| {
            let root = tempfile::tempdir().unwrap();
            let updates = recording_updater(root.path());
            updates.check(true, None);
            settle(|| updates.lifecycle.borrow().at_close().is_some());
            let before = asked(root.path()).len();
            std::fs::write(root.path().join("update-mode"), "off\n").unwrap();
            updates.check(true, None);
            assert!(updates.install_after_close().is_none());
            assert_eq!(asked(root.path()).len(), before);
        });
    }

    /// The second menu of the page; the first is the channel.
    fn mode_menu(root: &gtk::Widget) -> Option<gtk::DropDown> {
        fn all(widget: &gtk::Widget, found: &mut Vec<gtk::DropDown>) {
            if let Some(menu) = widget.downcast_ref::<gtk::DropDown>() {
                found.push(menu.clone());
                return;
            }
            let mut child = widget.first_child();
            while let Some(widget) = child {
                all(&widget, found);
                child = widget.next_sibling();
            }
        }
        let mut found = Vec::new();
        all(root, &mut found);
        found.into_iter().nth(1)
    }

    #[track_caller]
    fn settle(done: impl Fn() -> bool) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() && Instant::now() < deadline {
            while context.iteration(false) {}
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(done(), "it did not happen");
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn an_install_that_restarts_the_player_asks_about_an_edited_mpv_conf() {
        use crate::mpv_conf_edit::edited::{Player, QUESTION, SAVED};
        crate::tests::on_gtk_thread(|| {
            let player = Player::new();
            let root = tempfile::tempdir().unwrap();
            let updates = Rc::new(AppImageUpdates::new(
                root.path().to_owned(),
                root.path().join("okp-updater"),
                "184",
                Channel::Beta,
            ));
            *updates.player.borrow_mut() = Rc::downgrade(&player.state);
            updates.install();
            assert!(open_question(QUESTION).is_some(), "no question");
            player.answer("Cancel");
            assert_eq!(player.on_disk(), SAVED);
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

    #[test]
    fn restart_helper_executes_outside_the_original_appimage_directory() {
        let original = tempfile::tempdir().unwrap();
        let managed = tempfile::tempdir().unwrap();
        let helper = original.path().join("okp-updater");
        // Symlink instead of copy so no write descriptor is open while other test threads fork.
        std::os::unix::fs::symlink("/bin/sh", &helper).unwrap();
        let mut command = Command::new(helper);
        // The helper names its own executable. Seen from here, `/proc/<pid>/exe` can still be
        // this test binary for a moment after spawn returns.
        command.args([
            "-c",
            r#"read -r message; exe="$(readlink "/proc/$$/exe")"; printf '%s %s' "$message" "$exe""#,
        ]);
        let mut child = spawn_detached(&command, managed.path()).unwrap();
        original.close().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"verified\n")
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        let output = String::from_utf8(output.stdout).unwrap();
        let executable = output
            .strip_prefix("verified ")
            .expect("the message came back");
        assert!(
            Path::new(executable).starts_with(managed.path()),
            "{executable:?}"
        );
    }
}
