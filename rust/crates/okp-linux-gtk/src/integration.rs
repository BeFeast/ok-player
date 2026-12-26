use super::*;
use std::process::Output;
use std::rc::Weak;

const CHECKING: &str = "Checking…";
const NO_ANSWER: &str = "No answer";
/// Diagnostics that come later than this after the press are not put into the clipboard by
/// themselves.
const COPY_AT_ONCE: Duration = Duration::from_secs(1);
/// How long diagnostics that were not copied yet are taken for the present state.
const REPORT_LASTS: Duration = Duration::from_secs(60);
const COLLECTING: &str = "Collecting diagnostics…";
const DIAGNOSTICS_ARE_READY: &str = "Diagnostics are ready. Press Copy Diagnostics again.";
const XDG_MIME_IS_SILENT: &str =
    "xdg-mime does not answer, so whether it names OK Player for them is not known.";
/// How long one answer of a desktop tool is waited for, on a thread of its own. The tools are
/// scripts that ask other programs: some seconds on a busy machine, or never.
const TOOL_LIMIT: Duration = Duration::from_secs(15);

thread_local! {
    /// Make Default is at work. Its page may be closed and opened again meanwhile.
    static MAKING_DEFAULT: Cell<bool> = const { Cell::new(false) };
    /// Disconnected once Make Default has ended and its outcome is saved.
    static MADE_DEFAULT: RefCell<Option<mpsc::Receiver<()>>> = const { RefCell::new(None) };
    /// The page that was opened last. It may be another one than Make Default was chosen on.
    static OPEN_PAGE: RefCell<Weak<IntegrationPage>> = const { RefCell::new(Weak::new()) };
}

/// What of Settings → Integration depends on the answers of the desktop's tools. They are asked
/// on a thread; the page is there before they answer.
struct IntegrationPage {
    desktop: DesktopIntegrationRows,
    scheme: UriSchemeRow,
    tools: (gtk::Label, gtk::Label),
    make_default: gtk::Button,
    refresh: gtk::Button,
    status: gtk::Label,
    /// Counts the questions: only the answer to the last one is shown.
    asked: Cell<u64>,
    /// The diagnostics that came too late to be copied without a further press, and when.
    report: RefCell<Option<(String, Instant)>>,
    /// Counts what makes diagnostics old, also those that are still being collected.
    changes: Cell<u64>,
}

impl IntegrationPage {
    /// What was found out before is old now.
    fn asks_anew(&self) -> u64 {
        self.changed();
        let asked = self.asked.get() + 1;
        self.asked.set(asked);
        asked
    }

    /// The desktop may be another one from now on.
    fn changed(&self) {
        self.report.take();
        self.changes.set(self.changes.get() + 1);
    }

    fn copy(&self, status_toast: &StatusToast, report: &str) {
        self.status.clipboard().set_text(report);
        self.status.set_text("Integration diagnostics copied.");
        status_toast.show("Diagnostics copied");
    }

    /// Read this user's desktop, show it, then call `then`.
    fn read(self: &Rc<Self>, then: impl FnOnce(&Self, &LinuxIntegrationSnapshot) + 'static) {
        let asked = self.asks_anew();
        let page = Rc::clone(self);
        glib::spawn_future_local(async move {
            let answer = gtk::gio::spawn_blocking(LinuxIntegrationSnapshot::capture).await;
            if page.asked.get() == asked
                && let Ok(snapshot) = answer
            {
                page.show(&snapshot);
                then(&page, &snapshot);
            }
        });
    }

    fn show(&self, snapshot: &LinuxIntegrationSnapshot) {
        self.desktop.show(snapshot);
        self.scheme.show(snapshot);
        let (value, detail) = &self.tools;
        let silent = snapshot.xdg_mime_is_silent();
        let good = snapshot.xdg_mime_available && snapshot.update_desktop_database_available;
        set_integration_state_pill(
            value,
            linux_integration_tools_value(snapshot),
            if good && !silent {
                IntegrationStatus::Good
            } else {
                IntegrationStatus::Warning
            },
        );
        detail.set_text(linux_integration_tools_detail(snapshot));
        if snapshot.default_key_mimes == Some(LINUX_KEY_MEDIA_MIME_TYPES.len()) {
            self.make_default
                .remove_css_class("okp-settings-primary-button");
        } else {
            self.make_default
                .add_css_class("okp-settings-primary-button");
        }
        self.make_default.set_sensitive(snapshot.xdg_mime_available);
        self.refresh
            .set_sensitive(snapshot.update_desktop_database_available);
    }

    fn make_default(
        self: &Rc<Self>,
        state: &Rc<RefCell<PlayerState>>,
        status_toast: &Rc<StatusToast>,
    ) {
        if MAKING_DEFAULT.replace(true) {
            self.status.set_text(STILL_MAKING_DEFAULT);
            return;
        }
        // An earlier question does not say how it ends.
        self.asks_anew();
        self.make_default.set_sensitive(false);
        self.status.set_text("Setting the default apps…");
        let (saved, made) = mpsc::channel::<()>();
        MADE_DEFAULT.set(Some(made));
        let (page, state, status_toast) = (Rc::clone(self), Rc::clone(state), status_toast.clone());
        glib::spawn_future_local(async move {
            let claim = gtk::gio::spawn_blocking(claim_defaults_for_user)
                .await
                .unwrap_or_else(|_| Err("the operation ended before its answer".to_owned()));
            MAKING_DEFAULT.set(false);
            let outcome = claim.map(|claim| keep_claim(&mut state.borrow_mut().settings, claim));
            drop(saved);
            let page = OPEN_PAGE.with_borrow(Weak::upgrade).unwrap_or(page);
            match outcome {
                Ok(outcome) => {
                    page.status.set_text(&outcome.status());
                    status_toast.show(if outcome.settings_saved {
                        "Default media app updated"
                    } else {
                        "Could not save settings"
                    });
                }
                Err(error) => {
                    page.status
                        .set_text(&format!("Could not update defaults: {error}"));
                    status_toast.show("Could not update defaults");
                }
            }
            page.read(|_, _| {});
        });
    }
}

/// On window close: what waits for Make Default. The caller waits for it only so long.
pub(crate) fn finish_making_default() -> Option<thread::JoinHandle<()>> {
    let made = MADE_DEFAULT.take();
    crate::history_actions::when_answered("okp-default-shutdown", made.into_iter().collect())
}

const STILL_MAKING_DEFAULT: &str = "The default apps are still being set.";

pub(crate) fn settings_integration_section(
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let section = settings_section("Integration");

    let status = gtk::Label::new(Some("Ready"));
    status.add_css_class("okp-update-status");
    status.set_xalign(0.0);
    status.set_width_chars(1);
    status.set_max_width_chars(58);
    status.set_wrap(true);

    let make_default = gtk::Button::with_label("Make Default");
    make_default.add_css_class("okp-settings-button");
    make_default.set_sensitive(false);
    make_default.set_tooltip_text(Some("Use Default Apps to choose another player later."));
    let refresh = gtk::Button::with_label("Refresh Database");
    refresh.add_css_class("okp-settings-button");
    refresh.set_sensitive(false);

    let desktop = DesktopIntegrationRows::new(&section);
    let scheme = UriSchemeRow::new();
    section.append(&scheme.row);
    let (tools_row, value, detail) =
        integration_status_row_parts("System tools", CHECKING, "", IntegrationStatus::Neutral);
    let page = Rc::new(IntegrationPage {
        desktop,
        scheme,
        tools: (value, detail),
        make_default: make_default.clone(),
        refresh: refresh.clone(),
        status: status.clone(),
        asked: Cell::new(0),
        report: RefCell::new(None),
        changes: Cell::new(0),
    });
    section.append(&uri_links_toggle_row(
        mimeapps::user_config_home()
            .as_deref()
            .is_none_or(uri_scheme_handling_enabled),
        Rc::clone(&state),
        Rc::clone(&status_toast),
        Rc::clone(&page),
    ));
    section.append(&tools_row);
    section.append(&status);

    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions.add_css_class("okp-settings-action-row");
    actions.set_halign(gtk::Align::End);

    // The page holds this button. The switch and Copy Diagnostics keep the page.
    let make_default_page = Rc::downgrade(&page);
    let make_default_toast = Rc::clone(&status_toast);
    make_default.connect_clicked(move |_| {
        if let Some(page) = make_default_page.upgrade() {
            page.make_default(&state, &make_default_toast);
        }
    });

    let default_apps = gtk::Button::with_label("Default Apps");
    default_apps.add_css_class("okp-settings-button");
    let default_apps_status = status.clone();
    let default_apps_toast = Rc::clone(&status_toast);
    let default_apps_page = Rc::clone(&page);
    default_apps.connect_clicked(move |_| {
        default_apps_page.changed();
        match open_linux_default_apps_settings() {
            Ok(()) => {
                default_apps_status.set_text("Opened system Default Apps settings.");
                default_apps_toast.show("Default Apps opened");
            }
            Err(error) => {
                default_apps_status.set_text(&format!("Could not open Default Apps: {error}"));
                default_apps_toast.show("Could not open Default Apps");
            }
        }
    });

    let refresh_status = status.clone();
    let refresh_toast = Rc::clone(&status_toast);
    // The page holds this button.
    let refresh_page = Rc::downgrade(&page);
    refresh.connect_clicked(move |button| {
        button.set_sensitive(false);
        let (page, button, status, toast) = (
            refresh_page.clone(),
            button.clone(),
            refresh_status.clone(),
            Rc::clone(&refresh_toast),
        );
        glib::spawn_future_local(async move {
            let answer = gtk::gio::spawn_blocking(refresh_linux_desktop_database)
                .await
                .unwrap_or_else(|_| Err("the operation ended before its answer".to_owned()));
            button.set_sensitive(true);
            if let Some(page) = page.upgrade() {
                page.changed();
            }
            match answer {
                Ok(detail) => {
                    status.set_text(&detail);
                    toast.show("Desktop database refreshed");
                }
                Err(error) => {
                    status.set_text(&format!("Desktop database refresh failed: {error}"));
                    toast.show("Desktop database refresh failed");
                }
            }
        });
    });

    let copy = gtk::Button::with_label("Copy Diagnostics");
    copy.add_css_class("okp-settings-button");
    let copy_page = Rc::clone(&page);
    copy.connect_clicked(move |button| {
        if let Some((report, collected)) = copy_page.report.take()
            && collected.elapsed() < REPORT_LASTS
        {
            copy_page.copy(&status_toast, &report);
            return;
        }
        button.set_sensitive(false);
        let (button, page, toast) = (
            button.clone(),
            Rc::clone(&copy_page),
            Rc::clone(&status_toast),
        );
        page.status.set_text(if MAKING_DEFAULT.get() {
            STILL_MAKING_DEFAULT
        } else {
            COLLECTING
        });
        let pressed = Instant::now();
        glib::spawn_future_local(async move {
            while MAKING_DEFAULT.get() {
                glib::timeout_future(Duration::from_millis(100)).await;
            }
            let changes = page.changes.get();
            let snapshot = gtk::gio::spawn_blocking(LinuxIntegrationSnapshot::capture).await;
            button.set_sensitive(true);
            // What changed the desktop meanwhile has its own words on the page.
            let Some(snapshot) = snapshot.ok().filter(|_| page.changes.get() == changes) else {
                return;
            };
            let report = linux_integration_diagnostics(&snapshot);
            if pressed.elapsed() < COPY_AT_ONCE {
                page.copy(&toast, &report);
            } else {
                // The clipboard may be somebody else's by now.
                page.report.replace(Some((report, Instant::now())));
                page.status.set_text(DIAGNOSTICS_ARE_READY);
                toast.show(DIAGNOSTICS_ARE_READY);
            }
        });
    });
    actions.append(&copy);
    actions.append(&refresh);
    actions.append(&default_apps);
    actions.append(&make_default);

    section.append(&actions);
    OPEN_PAGE.set(Rc::downgrade(&page));
    if MAKING_DEFAULT.get() {
        // Read when it ends: until then the answer is neither the old one nor the new one.
        status.set_text(STILL_MAKING_DEFAULT);
    } else {
        page.read(|_, _| {});
    }
    section
}

struct DesktopIntegrationRows {
    desktop: (gtk::Label, gtk::Label),
    media: (gtk::Label, gtk::Label),
    defaults: (gtk::Label, gtk::Label),
}

impl DesktopIntegrationRows {
    fn new(section: &gtk::Box) -> Self {
        let add_row = |label| {
            let (row, value, detail) =
                integration_status_row_parts(label, CHECKING, "", IntegrationStatus::Neutral);
            section.append(&row);
            (value, detail)
        };
        Self {
            desktop: add_row("Desktop entry"),
            media: add_row("Media types"),
            defaults: add_row("Default app"),
        }
    }

    fn show(&self, snapshot: &LinuxIntegrationSnapshot) {
        let (desktop, detail) = &self.desktop;
        if let Some(path) = &snapshot.desktop_entry_path {
            set_integration_state_pill(desktop, "Installed", IntegrationStatus::Good);
            detail.set_text(&path.to_string_lossy());
        } else {
            set_integration_state_pill(desktop, "Missing", IntegrationStatus::Bad);
            detail.set_text("Make Default can create a desktop entry for this user.");
        }

        let total = LINUX_KEY_MEDIA_MIME_TYPES.len();
        let show_count = |label: &gtk::Label, count| {
            set_integration_state_pill(
                label,
                &format!("{count}/{total} key types"),
                if count == total {
                    IntegrationStatus::Good
                } else if count > 0 {
                    IntegrationStatus::Warning
                } else {
                    IntegrationStatus::Bad
                },
            );
        };
        show_count(&self.media.0, snapshot.registered_key_mimes);
        self.media
            .1
            .set_text("Key audio/video MIME types advertised through the desktop entry.");

        let (defaults, detail) = &self.defaults;
        if let Some(count) = snapshot.default_key_mimes {
            show_count(defaults, count);
            if count == total {
                detail
                    .set_text("OK Player is the default handler for the checked key media types.");
            } else {
                detail.set_text(&format!(
                    "{} checked key media types still point elsewhere.",
                    total - count
                ));
            }
        } else if snapshot.xdg_mime_is_silent() {
            set_integration_state_pill(defaults, NO_ANSWER, IntegrationStatus::Warning);
            detail.set_text("xdg-mime does not answer, so default handlers cannot be checked.");
        } else {
            set_integration_state_pill(defaults, "Unavailable", IntegrationStatus::Warning);
            detail.set_text("xdg-mime is not available, so default handlers cannot be checked.");
        }
    }
}

/// A status row plus its value pill and detail label, for rows whose text changes in place.
pub(crate) fn integration_status_row_parts(
    label: &str,
    value: &str,
    detail: &str,
    status: IntegrationStatus,
) -> (gtk::Box, gtk::Label, gtk::Label) {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row.add_css_class("okp-settings-row");

    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.set_hexpand(true);
    let label = gtk::Label::new(Some(label));
    label.add_css_class("okp-info-label");
    label.set_xalign(0.0);
    text.append(&label);

    let detail = gtk::Label::new(Some(detail));
    detail.add_css_class("okp-update-status");
    detail.set_xalign(0.0);
    detail.set_width_chars(1);
    detail.set_max_width_chars(50);
    detail.set_wrap(true);
    text.append(&detail);
    row.append(&text);

    let value = gtk::Label::new(Some(value));
    set_integration_state_pill(&value, value.text().as_ref(), status);
    value.set_valign(gtk::Align::Center);
    row.append(&value);

    (row, value, detail)
}

pub(crate) fn set_integration_state_pill(
    label: &gtk::Label,
    value: &str,
    status: IntegrationStatus,
) {
    label.set_text(value);
    label.add_css_class("okp-integration-state-pill");
    for css_class in ["is-good", "is-neutral", "is-warning", "is-bad"] {
        label.remove_css_class(css_class);
    }
    label.add_css_class(status.css_class());
}

pub(crate) fn linux_integration_tools_value(snapshot: &LinuxIntegrationSnapshot) -> &'static str {
    match (
        snapshot.xdg_mime_available,
        snapshot.update_desktop_database_available,
    ) {
        (true, _) if snapshot.xdg_mime_is_silent() => NO_ANSWER,
        (true, true) => "Available",
        (true, false) | (false, true) => "Partial",
        (false, false) => "Missing",
    }
}

pub(crate) fn linux_integration_tools_detail(snapshot: &LinuxIntegrationSnapshot) -> &'static str {
    match (
        snapshot.xdg_mime_available,
        snapshot.update_desktop_database_available,
    ) {
        (true, _) if snapshot.xdg_mime_is_silent() => "xdg-mime does not answer.",
        (true, true) => "xdg-mime and update-desktop-database are available.",
        (true, false) => "xdg-mime is available; update-desktop-database is missing.",
        (false, true) => "update-desktop-database is available; xdg-mime is missing.",
        (false, false) => "xdg-mime and update-desktop-database are missing.",
    }
}

pub(crate) fn linux_desktop_entry_path() -> Option<PathBuf> {
    linux_desktop_entry_paths()
        .into_iter()
        .find(|path| path.is_file())
}

pub(crate) fn linux_desktop_entry_paths() -> Vec<PathBuf> {
    linux_application_dirs()
        .into_iter()
        .map(|dir| dir.join(LINUX_DESKTOP_ID))
        .collect()
}

pub(crate) fn linux_application_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    dirs.extend(user_data_home());

    if let Some(data_dirs) = env::var_os("XDG_DATA_DIRS").filter(|value| !value.is_empty()) {
        dirs.extend(env::split_paths(&data_dirs).filter(|path| path.is_absolute()));
    } else {
        dirs.push(PathBuf::from("/usr/local/share"));
        dirs.push(PathBuf::from("/usr/share"));
    }

    let mut application_dirs = Vec::new();
    for dir in dirs {
        let applications = dir.join("applications");
        if !application_dirs
            .iter()
            .any(|existing: &PathBuf| existing == &applications)
        {
            application_dirs.push(applications);
        }
    }
    application_dirs
}

pub(crate) fn parse_desktop_mime_types(contents: &str) -> Vec<String> {
    contents
        .lines()
        .find_map(|line| line.trim().strip_prefix("MimeType="))
        .map(|types| {
            types
                .split(';')
                .map(str::trim)
                .filter(|mime| !mime.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn count_registered_key_media_mimes(desktop_entry: &str) -> usize {
    let registered = parse_desktop_mime_types(desktop_entry);
    LINUX_KEY_MEDIA_MIME_TYPES
        .iter()
        .filter(|mime| registered.iter().any(|registered| registered == *mime))
        .count()
}

pub(crate) fn desktop_registers_uri_scheme(desktop_entry: &str) -> bool {
    parse_desktop_mime_types(desktop_entry)
        .iter()
        .any(|mime| mime == LINUX_URI_SCHEME_MIME)
}

/// Runs `xdg-mime`. The app runs it with its own environment; a test runs the real tool with an
/// environment of its own, so that it reads and writes only an isolated XDG tree.
#[derive(Clone, Debug)]
pub(crate) struct XdgMime {
    program: PathBuf,
    /// When set, the whole environment the tool sees; nothing is inherited.
    environment: Option<Vec<(std::ffi::OsString, std::ffi::OsString)>>,
    /// How long one answer is waited for.
    limit: Duration,
    tools: &'static Tools,
    /// It did not answer in time, and is not asked again.
    silent: Cell<bool>,
}

impl XdgMime {
    /// The `xdg-mime` on `PATH`, run with the app's environment.
    pub(crate) fn find() -> Option<Self> {
        find_executable("xdg-mime").map(|program| Self {
            program,
            environment: None,
            limit: TOOL_LIMIT,
            tools: &TOOLS,
            silent: Cell::new(false),
        })
    }

    /// `program`, run with the app's environment.
    #[cfg(test)]
    fn find_at(program: PathBuf) -> Self {
        Self {
            program,
            environment: None,
            limit: TOOL_LIMIT,
            tools: &TOOLS,
            silent: Cell::new(false),
        }
    }

    /// `program` run with exactly `environment`.
    #[cfg(test)]
    pub(crate) fn with_environment(
        program: PathBuf,
        environment: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    ) -> Self {
        Self {
            program,
            environment: Some(environment),
            limit: TOOL_LIMIT,
            tools: &TOOLS,
            silent: Cell::new(false),
        }
    }

    /// Run it with `arguments`, unless it has been silent before.
    fn run(&self, arguments: &[&str], limit: Duration) -> std::io::Result<Output> {
        if !self.silent.get() {
            let mut command = Command::new(&self.program);
            if let Some(environment) = &self.environment {
                command.env_clear().envs(environment.iter().cloned());
            }
            if let Some(output) = output_within(self.tools, command.args(arguments), limit)? {
                return Ok(output);
            }
            self.silent.set(true);
        }
        Err(std::io::Error::other("xdg-mime does not answer"))
    }

    /// `xdg-mime query default <mime>`: the desktop ID it names, if any.
    pub(crate) fn query_default(&self, mime: &str) -> Option<String> {
        let output = self.run(&["query", "default", mime], self.limit).ok()?;
        if !output.status.success() {
            return None;
        }
        let value = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        (!value.is_empty()).then_some(value)
    }

    /// Whether `xdg-mime query default <mime>` names OK Player.
    pub(crate) fn names_ok_player(&self, mime: &str) -> bool {
        self.query_default(mime)
            .as_deref()
            .is_some_and(default_app_matches_ok_player)
    }

    /// `answer`, unless a question for it stayed without one.
    pub(crate) fn unless_silent<T>(&self, answer: T) -> Option<T> {
        (!self.silent.get()).then_some(answer)
    }

    /// Make OK Player the default of all `mimes` with one command, so that a player that closes
    /// meanwhile leaves none of them behind, and see whether it is.
    pub(crate) fn claim_for_ok_player(&self, mimes: &[&str]) -> Result<(), String> {
        self.set_default(LINUX_DESKTOP_ID, mimes)?;
        let others: Vec<String> = mimes
            .iter()
            .filter(|mime| !self.names_ok_player(mime))
            .map(|mime| format!("{mime} (the system still reports another default or no default)"))
            .collect();
        if others.is_empty() {
            Ok(())
        } else {
            Err(others.join(", "))
        }
    }

    /// `xdg-mime default <desktop_id> <mime>…`.
    pub(crate) fn set_default(&self, desktop_id: &str, mimes: &[&str]) -> Result<(), String> {
        let arguments = [&["default", desktop_id], mimes].concat();
        // It does as much as one run for each type.
        let limit = self.limit * u32::try_from(mimes.len()).unwrap_or(1);
        match self.run(&arguments, limit) {
            Ok(output) if output.status.success() => Ok(()),
            Ok(output) => Err(format!("{} ({})", mimes.join(" "), output.status)),
            Err(error) => Err(format!("{} ({error})", mimes.join(" "))),
        }
    }
}

/// The tools that run now, and whether the player lets them.
#[derive(Debug, Default)]
struct Tools(Mutex<ToolsState>);

#[derive(Debug, Default)]
struct ToolsState {
    /// Their process groups.
    running: Vec<libc::pid_t>,
    /// The player ends: nobody would end a tool that is silent after it.
    ended: bool,
}

static TOOLS: Tools = Tools(Mutex::new(ToolsState {
    running: Vec::new(),
    ended: false,
}));

impl Tools {
    fn state(&self) -> std::sync::MutexGuard<'_, ToolsState> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn end(&self) {
        let mut state = self.state();
        state.ended = true;
        for group in state.running.drain(..) {
            end_group(group);
        }
    }

    /// Whether `group` may go on. One that comes too late is ended at once.
    fn begins(&self, group: libc::pid_t) -> bool {
        let mut state = self.state();
        if state.ended {
            end_group(group);
        } else {
            state.running.push(group);
        }
        !state.ended
    }
}

fn end_group(group: libc::pid_t) {
    unsafe { libc::kill(-group, libc::SIGKILL) };
}

/// End the tools that run, and start no other.
pub(crate) fn end_tools() {
    TOOLS.end();
}

/// Run `command` and take what it prints, or end it with everything it started when it has not
/// ended after `limit`. One that the end of the player has ended did not answer either.
fn output_within(
    tools: &Tools,
    command: &mut Command,
    limit: Duration,
) -> std::io::Result<Option<Output>> {
    use std::os::unix::process::CommandExt;

    if tools.state().ended {
        return Ok(None);
    }
    let deadline = Instant::now() + limit;
    command
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // The player may also end without a word. The kernel ends the tool with this thread, which
    // waits for it here; what the tool has started is left to [`end_tools`].
    let player = libc::pid_t::try_from(std::process::id()).map_err(std::io::Error::other)?;
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::getppid() != player {
                libc::raise(libc::SIGKILL);
            }
            Ok(())
        });
    }
    let mut child = okp_core::process_spawn::spawn(command)?;
    let group = libc::pid_t::try_from(child.id()).map_err(std::io::Error::other)?;
    let mut silent = !tools.begins(group);
    let mut pipe = child.stdout.take().expect("the output is piped");
    let (send, printed) = mpsc::channel();
    thread::spawn(move || {
        let mut stdout = Vec::new();
        let _ = pipe.read_to_end(&mut stdout);
        let _ = send.send(stdout);
    });
    // Its number belongs to the group until it is waited for: under the lock of the list, so
    // that no other group is ended for it.
    let mut ended = || -> std::io::Result<Option<ExitStatus>> {
        let mut state = tools.state();
        let status = child.try_wait()?;
        if status.is_some() {
            state.running.retain(|running| *running != group);
        }
        Ok(status)
    };
    let stdout = printed.recv_timeout(limit).unwrap_or_else(|_| {
        silent = true;
        Vec::new()
    });
    loop {
        if silent || Instant::now() >= deadline {
            silent = true;
            end_group(group);
        }
        if let Some(status) = ended()? {
            silent |= tools.state().ended;
            return Ok((!silent).then_some(Output {
                status,
                stdout,
                stderr: Vec::new(),
            }));
        }
        thread::sleep(Duration::from_millis(2));
    }
}

/// The `ok-player://` contract version this shell executes (epic #845).
pub(crate) const URI_SCHEME_CONTRACT: &str = "v1";

/// What the Settings row and status line add while handling is off but xdg-mime still names OK
/// Player (see [`UriSchemeState`]).
const XDG_MIME_STILL_REACHES: &str = "xdg-mime still names OK Player, so where xdg-open falls back to it (Hyprland, Sway and other desktops it does not recognise) a link can still open OK Player.";

/// Where `ok-player://` links stand on this desktop, as Settings and Copy Diagnostics report it.
///
/// Two lookups decide where a link goes, and only one of them honours the link switch. GIO
/// (Firefox, `gio open`, and `xdg-open` on GNOME and Cinnamon, which calls `gio open`) reads the
/// `[Removed Associations]` entry the switch writes. `xdg-mime query default` does not: with no
/// `[Default Applications]` entry it falls back to `mimeinfo.cache`, which the package's desktop
/// entry fills. `xdg-open` uses that lookup on every session it does not recognise as a known
/// desktop (Hyprland and Sway among them), so there a link still starts OK Player with the
/// switch off. The report says so instead of claiming the links are gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct UriSchemeState {
    /// An installed desktop entry lists `x-scheme-handler/ok-player` in `MimeType=`.
    pub(crate) advertised: bool,
    /// The Settings switch: the user's `mimeapps.list` does not remove the association.
    pub(crate) handling: bool,
    /// `xdg-mime query default` names OK Player; `None` when xdg-mime cannot say. It does
    /// not read `[Removed Associations]`, so it can stay true with handling off.
    pub(crate) default: Option<bool>,
}

impl UriSchemeState {
    /// Read the state from the installed desktop entry's text, the `mimeapps.list` under
    /// `config_home` (handling counts as on without one) and `xdg_mime`.
    pub(crate) fn read(
        desktop_entry: Option<&str>,
        config_home: Option<&Path>,
        xdg_mime: Option<&XdgMime>,
    ) -> Self {
        Self {
            advertised: desktop_entry.is_some_and(desktop_registers_uri_scheme),
            handling: config_home.is_none_or(uri_scheme_handling_enabled),
            default: xdg_mime.and_then(|xdg_mime| {
                let named = xdg_mime.names_ok_player(LINUX_URI_SCHEME_MIME);
                xdg_mime.unless_silent(named)
            }),
        }
    }

    /// Handling is off, yet `xdg-mime query default` still names OK Player, so `xdg-open` on a
    /// session it does not recognise still hands links to OK Player.
    pub(crate) fn reachable_via_xdg_mime_while_off(self) -> bool {
        self.advertised && !self.handling && self.default == Some(true)
    }

    /// The Copy Diagnostics value: `v1, handling on|off;` followed by `registered (default)`,
    /// `registered (not default)`, `registered (default unknown)` (no xdg-mime to ask),
    /// `still reachable via xdg-mime` (handling off, but xdg-mime still names OK Player) or
    /// `missing` (no installed desktop entry advertises the scheme, or handling is off and
    /// neither lookup names OK Player).
    pub(crate) fn diagnostics(self) -> String {
        let registration = match (self.advertised, self.handling, self.default) {
            (false, _, _) => "missing",
            (true, true, Some(true)) => "registered (default)",
            (true, true, Some(false)) => "registered (not default)",
            (true, true, None) => "registered (default unknown)",
            (true, false, Some(true)) => "still reachable via xdg-mime",
            (true, false, _) => "missing",
        };
        format!(
            "{URI_SCHEME_CONTRACT}, handling {}; {registration}",
            if self.handling { "on" } else { "off" }
        )
    }

    /// The Settings row's pill value, detail line and status.
    pub(crate) fn row_content(self) -> (&'static str, String, IntegrationStatus) {
        if !self.advertised {
            return (
                "Missing",
                format!(
                    "{LINUX_RESERVED_URI_SCHEME} is not advertised by an installed desktop entry."
                ),
                IntegrationStatus::Bad,
            );
        }
        if self.reachable_via_xdg_mime_while_off() {
            return (
                "Partly off",
                format!(
                    "{LINUX_RESERVED_URI_SCHEME} links are off for GIO, which Firefox and GNOME use. {XDG_MIME_STILL_REACHES}"
                ),
                IntegrationStatus::Warning,
            );
        }
        if !self.handling {
            return (
                "Off",
                format!(
                    "{LINUX_RESERVED_URI_SCHEME} links are turned off; OK Player is removed as their handler."
                ),
                IntegrationStatus::Warning,
            );
        }
        match self.default {
            Some(true) => (
                "Default",
                format!("OK Player opens {LINUX_RESERVED_URI_SCHEME} links."),
                IntegrationStatus::Good,
            ),
            Some(false) => (
                "Registered",
                format!(
                    "Another application is the default for {LINUX_RESERVED_URI_SCHEME} links; Make Default claims them."
                ),
                IntegrationStatus::Warning,
            ),
            None => (
                "Registered",
                format!(
                    "{LINUX_RESERVED_URI_SCHEME} is advertised; xdg-mime is unavailable to check the default handler."
                ),
                IntegrationStatus::Good,
            ),
        }
    }
}

/// The Settings → Integration "URI scheme" row, kept so a change can update it in place.
#[derive(Clone)]
pub(crate) struct UriSchemeRow {
    row: gtk::Box,
    value: gtk::Label,
    detail: gtk::Label,
}

impl UriSchemeRow {
    fn new() -> Self {
        let (row, value, detail) =
            integration_status_row_parts("URI scheme", CHECKING, "", IntegrationStatus::Neutral);
        Self { row, value, detail }
    }

    fn show_checking(&self) {
        set_integration_state_pill(&self.value, CHECKING, IntegrationStatus::Neutral);
        self.detail.set_text("");
    }

    fn show(&self, snapshot: &LinuxIntegrationSnapshot) {
        let state = snapshot.uri_scheme;
        let (value, detail, status) =
            if state.advertised && state.default.is_none() && snapshot.xdg_mime_is_silent() {
                let links = if state.handling {
                    "advertised"
                } else {
                    "off for GIO"
                };
                (
                    NO_ANSWER,
                    format!("{LINUX_RESERVED_URI_SCHEME} links are {links}. {XDG_MIME_IS_SILENT}"),
                    IntegrationStatus::Warning,
                )
            } else {
                state.row_content()
            };
        set_integration_state_pill(&self.value, value, status);
        self.detail.set_text(&detail);
    }
}

/// The "Open ok-player:// links" switch. Off writes a `[Removed Associations]` entry to the
/// user's `mimeapps.list`, so GIO stops offering OK Player for the scheme; on removes it again.
/// Where `xdg-open` falls back to `xdg-mime`, which ignores that entry, a link can still start
/// the player; the row and the status line say so (see [`UriSchemeState`]), and the link
/// dispatcher refuses the link with a toast while the switch is off.
fn uri_links_toggle_row(
    active: bool,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    page: Rc<IntegrationPage>,
) -> gtk::Box {
    let flatpak = flatpak_install_detected(
        env::var_os("FLATPAK_ID").as_deref(),
        Path::new("/.flatpak-info").is_file(),
    );
    let title = format!("Open {LINUX_RESERVED_URI_SCHEME} links");

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row.add_css_class("okp-settings-switch-row");

    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.set_hexpand(true);
    let label = gtk::Label::new(Some(&title));
    label.add_css_class("okp-info-label");
    label.set_xalign(0.0);
    text.append(&label);
    let detail = gtk::Label::new(Some(if flatpak {
        "The Flatpak build does not handle these links."
    } else {
        "Lets web pages and local HTML files open media in OK Player. Off removes OK Player as a handler for these links."
    }));
    detail.add_css_class("okp-update-status");
    detail.set_xalign(0.0);
    detail.set_width_chars(1);
    detail.set_max_width_chars(50);
    detail.set_wrap(true);
    text.append(&detail);
    row.append(&text);

    let toggle = settings_switch_button(active, &title);
    // Inside the sandbox `$XDG_CONFIG_HOME` is the app's own directory, which the desktop never
    // reads, so the switch could not change anything.
    toggle.set_sensitive(!flatpak);
    toggle.connect_clicked(move |button| {
        let status = &page.status;
        // Both write the same file.
        if MAKING_DEFAULT.get() {
            status.set_text(STILL_MAKING_DEFAULT);
            return;
        }
        let enabled = !button.has_css_class("is-active");
        let Some(config_home) = mimeapps::user_config_home() else {
            status.set_text("Could not change links: no configuration directory (HOME is unset).");
            status_toast.show("Could not change links");
            return;
        };
        let result = apply_link_toggle(&config_home, &mut state.borrow_mut().settings, enabled);
        match result {
            Ok(outcome) => {
                set_settings_switch_active(button, enabled);
                if outcome.settings_saved {
                    status_toast.show(&format!(
                        "{LINUX_RESERVED_URI_SCHEME} links {}",
                        if enabled { "on" } else { "off" }
                    ));
                } else {
                    status_toast.show("Could not save settings");
                }
                status.set_text(CHECKING);
                page.scheme.show_checking();
                page.read(move |page, snapshot| {
                    page.status
                        .set_text(&link_toggle_answer(enabled, outcome.change, snapshot));
                });
            }
            Err(error) => {
                eprintln!("ok-player:// handling: could not update mimeapps.list: {error}");
                status.set_text(&format!("Could not update mimeapps.list: {error}"));
                status_toast.show("Could not change links");
            }
        }
    });
    row.append(&toggle);

    row
}

/// Whether the `mimeapps.list` under `config_home` leaves the `ok-player://` association in
/// place. A file that cannot be read counts as on, the default, and is logged.
pub(crate) fn uri_scheme_handling_enabled(config_home: &Path) -> bool {
    match mimeapps::read_mimeapps(&mimeapps::user_mimeapps_path(config_home)) {
        Ok(list) => !list.contains(
            mimeapps::REMOVED_ASSOCIATIONS,
            LINUX_URI_SCHEME_MIME,
            LINUX_DESKTOP_ID,
        ),
        Err(error) => {
            eprintln!("ok-player:// handling: could not read mimeapps.list: {error}");
            true
        }
    }
}

/// What a change of the link toggle did, for the caller to persist and report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct UriSchemeHandlingChange {
    /// Remember for the next time handling is turned on (`IntegrationSettings`).
    pub(crate) restore_default_on_enable: bool,
    /// Turning handling on made OK Player the scheme's default handler again.
    pub(crate) restored_default: bool,
}

/// Turn `ok-player://` handling on or off in the `mimeapps.list` under `config_home`.
///
/// Off adds OK Player to `[Removed Associations]` for the scheme, drops it from `[Added
/// Associations]` (listing an app in both is invalid per the spec), and drops it from `[Default
/// Applications]`: GIO and xdg-mime both still answer with a `[Default Applications]` entry
/// whose association is removed. When OK Player was the default, the change asks the caller to
/// remember that. On removes the `[Removed Associations]` entry and, when
/// `restore_default_on_enable` is set, makes OK Player the scheme's default again.
pub(crate) fn set_uri_scheme_handling(
    config_home: &Path,
    enabled: bool,
    restore_default_on_enable: bool,
) -> std::io::Result<UriSchemeHandlingChange> {
    use mimeapps::{ADDED_ASSOCIATIONS, DEFAULT_APPLICATIONS, ListPosition, REMOVED_ASSOCIATIONS};

    let path = mimeapps::user_mimeapps_path(config_home);
    mimeapps::update_mimeapps(&path, |list| {
        if enabled {
            list.remove(
                REMOVED_ASSOCIATIONS,
                LINUX_URI_SCHEME_MIME,
                LINUX_DESKTOP_ID,
            );
            if restore_default_on_enable {
                list.insert(
                    DEFAULT_APPLICATIONS,
                    LINUX_URI_SCHEME_MIME,
                    LINUX_DESKTOP_ID,
                    ListPosition::First,
                );
            }
            UriSchemeHandlingChange {
                restore_default_on_enable: false,
                restored_default: restore_default_on_enable,
            }
        } else {
            let was_default = list
                .entries(DEFAULT_APPLICATIONS, LINUX_URI_SCHEME_MIME)
                .first()
                .is_some_and(|id| id == LINUX_DESKTOP_ID);
            list.remove(
                DEFAULT_APPLICATIONS,
                LINUX_URI_SCHEME_MIME,
                LINUX_DESKTOP_ID,
            );
            list.remove(ADDED_ASSOCIATIONS, LINUX_URI_SCHEME_MIME, LINUX_DESKTOP_ID);
            list.insert(
                REMOVED_ASSOCIATIONS,
                LINUX_URI_SCHEME_MIME,
                LINUX_DESKTOP_ID,
                ListPosition::Last,
            );
            UriSchemeHandlingChange {
                restore_default_on_enable: restore_default_on_enable || was_default,
                restored_default: false,
            }
        }
    })
}

/// What the link switch did: the `mimeapps.list` change and whether the settings were saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LinkToggleOutcome {
    pub(crate) change: UriSchemeHandlingChange,
    /// The pending default restore reached the settings file. A failed save is logged; the
    /// `mimeapps.list` change stands.
    pub(crate) settings_saved: bool,
}

/// The link switch: turn handling on or off in the `mimeapps.list` under `config_home`, then keep
/// the pending default restore in `settings` and save them.
pub(crate) fn apply_link_toggle(
    config_home: &Path,
    settings: &mut settings::SettingsStore,
    enabled: bool,
) -> std::io::Result<LinkToggleOutcome> {
    let change =
        set_uri_scheme_handling(config_home, enabled, settings.restore_uri_scheme_default())?;
    settings.set_restore_uri_scheme_default(change.restore_default_on_enable);
    Ok(LinkToggleOutcome {
        change,
        settings_saved: save_integration_settings(settings),
    })
}

/// [`link_toggle_status`], or that the links are off as far as anybody can tell.
fn link_toggle_answer(
    enabled: bool,
    change: UriSchemeHandlingChange,
    snapshot: &LinuxIntegrationSnapshot,
) -> String {
    if !enabled && snapshot.uri_scheme.default.is_none() && snapshot.xdg_mime_is_silent() {
        return format!(
            "{LINUX_RESERVED_URI_SCHEME} links turned off for GIO. {XDG_MIME_IS_SILENT}"
        );
    }
    link_toggle_status(enabled, change, snapshot.uri_scheme)
}

/// The status line after the link switch changed, from the change and a fresh reading.
pub(crate) fn link_toggle_status(
    enabled: bool,
    change: UriSchemeHandlingChange,
    after: UriSchemeState,
) -> String {
    if enabled {
        if change.restored_default {
            format!(
                "{LINUX_RESERVED_URI_SCHEME} links turned on; OK Player is their default again."
            )
        } else {
            format!("{LINUX_RESERVED_URI_SCHEME} links turned on.")
        }
    } else if after.reachable_via_xdg_mime_while_off() {
        format!(
            "{LINUX_RESERVED_URI_SCHEME} links turned off for GIO, which Firefox and GNOME use. {XDG_MIME_STILL_REACHES}"
        )
    } else {
        format!(
            "{LINUX_RESERVED_URI_SCHEME} links turned off; OK Player is removed as their handler."
        )
    }
}

/// What Make Default did about `ok-player://` links.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UriSchemeClaim {
    /// OK Player is now the scheme's default handler.
    Claimed,
    /// Links are off. A default for a removed association would turn them back on for GIO and
    /// xdg-mime, so the claim waits in the settings until the user turns links on.
    Deferred,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MakeDefaultOutcome {
    /// The number of key media types claimed.
    pub(crate) key_media_types: usize,
    pub(crate) uri_scheme: UriSchemeClaim,
    /// A deferred claim reached the settings file (true when there was nothing to save).
    pub(crate) settings_saved: bool,
}

impl MakeDefaultOutcome {
    /// The Settings status line.
    pub(crate) fn status(self) -> String {
        let count = self.key_media_types;
        match self.uri_scheme {
            UriSchemeClaim::Claimed => format!(
                "OK Player set as default for {count} key media types and {LINUX_RESERVED_URI_SCHEME} links."
            ),
            UriSchemeClaim::Deferred => format!(
                "OK Player set as default for {count} key media types. {LINUX_RESERVED_URI_SCHEME} links are off; OK Player becomes their default when you turn them on."
            ),
        }
    }
}

/// Make Default: run `make_default` (one `xdg-mime default` call in the app) for the key media
/// types and, while link handling is on in the `mimeapps.list` under `config_home`, for
/// `x-scheme-handler/ok-player`. While links are off the scheme is left alone. The programs may
/// take long: never on the window's thread.
fn claim_defaults(
    config_home: Option<&Path>,
    make_default: impl FnOnce(&[&str]) -> Result<(), String>,
) -> Result<UriSchemeClaim, String> {
    let handling = config_home.is_none_or(uri_scheme_handling_enabled);
    make_default(&default_app_mime_types(handling))?;
    Ok(if handling {
        UriSchemeClaim::Claimed
    } else {
        UriSchemeClaim::Deferred
    })
}

/// Make Default has run: a claim that waits is kept in `settings`, which are saved, for the next
/// time links are turned on.
fn keep_claim(
    settings: &mut settings::SettingsStore,
    uri_scheme: UriSchemeClaim,
) -> MakeDefaultOutcome {
    if uri_scheme == UriSchemeClaim::Deferred {
        settings.set_restore_uri_scheme_default(true);
    }
    MakeDefaultOutcome {
        key_media_types: LINUX_KEY_MEDIA_MIME_TYPES.len(),
        uri_scheme,
        settings_saved: save_integration_settings(settings),
    }
}

/// [`claim_defaults`] and [`keep_claim`] at once.
#[cfg(test)]
pub(crate) fn apply_make_default(
    config_home: Option<&Path>,
    settings: &mut settings::SettingsStore,
    make_default: impl FnOnce(&[&str]) -> Result<(), String>,
) -> Result<MakeDefaultOutcome, String> {
    claim_defaults(config_home, make_default).map(|claim| keep_claim(settings, claim))
}

const PACKAGED_DESKTOP_ENTRY: &str =
    include_str!("../../../packaging/linux/com.befeast.okplayer.desktop");
const GENERATED_DESKTOP_MARKER: &str = "X-OK-Player-Generated=true";

pub(crate) struct MediaDesktopLauncher {
    path: PathBuf,
    extract_and_run: bool,
}

/// Create a launcher for a portable run, or update a launcher from an earlier run.
/// Installed entries belong to their installer and keep their original Exec and metadata.
pub(crate) fn ensure_media_desktop_entry(
    data_home: Option<&Path>,
    installed_entry: Option<&Path>,
    resolve_launcher: impl FnOnce() -> Result<MediaDesktopLauncher, String>,
) -> Result<(), String> {
    let user_entry = data_home.map(|home| home.join("applications").join(LINUX_DESKTOP_ID));
    let replacing = match installed_entry {
        Some(path) if user_entry.as_deref() == Some(path) => {
            let metadata = fs::symlink_metadata(path).map_err(|error| error.to_string())?;
            if !metadata.is_file()
                || !is_generated_desktop_entry(
                    &fs::read_to_string(path).map_err(|error| error.to_string())?,
                )
            {
                return Ok(());
            }
            true
        }
        Some(_) => return Ok(()),
        None => false,
    };

    let entry = user_entry.ok_or_else(|| "No XDG user data directory found".to_owned())?;
    let launcher = resolve_launcher()?;
    let contents = generated_desktop_entry(&launcher)?;

    let write = || -> std::io::Result<()> {
        let dir = entry.parent().expect("desktop entry has a parent");
        fs::create_dir_all(dir)?;
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        std::io::Write::write_all(&mut temp, contents.as_bytes())?;
        if replacing {
            temp.persist(&entry)?;
        } else {
            temp.persist_noclobber(&entry)?;
        }
        Ok(())
    };
    write().map_err(|error| format!("Could not write the desktop entry: {error}"))
}

/// The packaged desktop entry with `Exec` pointing at `launcher`, marked as generated so a
/// later run may update it.
pub(crate) fn generated_desktop_entry(launcher: &MediaDesktopLauncher) -> Result<String, String> {
    let argument = desktop_exec_argument(&launcher.path)?;
    // xdg-mime checks the first word with command -v without removing quotes.
    // GIO also checks it before expanding %% escapes. Keep the executable
    // unquoted and pass the escaped absolute launcher path as one argument.
    let command = if launcher.extract_and_run {
        format!("env APPIMAGE_EXTRACT_AND_RUN=1 {argument}")
    } else {
        format!("env -- {argument}")
    };
    Ok(
        PACKAGED_DESKTOP_ENTRY.replace("Exec=ok-player %U", &format!("Exec={command} %U"))
            + GENERATED_DESKTOP_MARKER
            + "\n",
    )
}

/// Whether OK Player wrote this desktop entry itself (rather than a package or the user).
pub(crate) fn is_generated_desktop_entry(contents: &str) -> bool {
    contents
        .lines()
        .any(|line| line == GENERATED_DESKTOP_MARKER)
}

impl MediaDesktopLauncher {
    /// The launcher of a managed AppImage install, which picks extract-and-run itself.
    pub(crate) fn managed(path: PathBuf) -> Self {
        Self {
            path,
            extract_and_run: false,
        }
    }
}

pub(crate) fn media_desktop_launcher(
    appimage: Option<PathBuf>,
    extract_and_run: bool,
    current_exe: impl FnOnce() -> std::io::Result<PathBuf>,
) -> Result<MediaDesktopLauncher, String> {
    use std::os::unix::fs::PermissionsExt;

    let extract_and_run = appimage.is_some() && extract_and_run;
    let launcher = match appimage {
        Some(path) => path,
        None => current_exe().map_err(|error| error.to_string())?,
    };
    if launcher.is_absolute()
        && fs::metadata(&launcher)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    {
        return Ok(MediaDesktopLauncher {
            path: launcher,
            extract_and_run,
        });
    }
    Err(
        "The current launcher is no longer executable. Reopen OK Player from its current location."
            .to_owned(),
    )
}

fn desktop_exec_argument(path: &Path) -> Result<String, String> {
    let path = path
        .to_str()
        .filter(|path| !path.chars().any(char::is_control))
        .ok_or_else(|| "The launcher path cannot be represented in a desktop entry".to_owned())?;
    let mut argument = String::from("\"");
    for ch in path.chars() {
        // Desktop Entry value escaping is applied before Exec argument unquoting.
        match ch {
            '\\' => argument.push_str(r"\\\\"),
            '"' | '`' | '$' => {
                argument.push_str(r"\\");
                argument.push(ch);
            }
            '%' => argument.push_str("%%"),
            _ => argument.push(ch),
        }
    }
    argument.push('"');
    Ok(argument)
}

/// Make Default as the Settings button runs it, on a thread.
fn claim_defaults_for_user() -> Result<UriSchemeClaim, String> {
    let xdg_mime = XdgMime::find().ok_or_else(|| "xdg-mime is not installed".to_owned())?;
    let data_home = user_data_home();
    let installed_entry = linux_desktop_entry_path();
    ensure_media_desktop_entry(data_home.as_deref(), installed_entry.as_deref(), || {
        // A managed install's `$APPIMAGE` is one versioned build; the entry has to survive
        // updates, so it runs the install's launcher instead.
        if let Some(launcher) = data_home
            .as_deref()
            .and_then(crate::appimage_install::managed_launcher)
        {
            return Ok(MediaDesktopLauncher::managed(launcher));
        }
        media_desktop_launcher(
            env::var_os("APPIMAGE").map(PathBuf::from),
            env::var_os("APPIMAGE_EXTRACT_AND_RUN").is_some(),
            env::current_exe,
        )
    })?;
    if installed_entry.is_none()
        && find_executable("update-desktop-database").is_some()
        && let Err(error) = refresh_linux_desktop_database()
    {
        eprintln!("Could not refresh the desktop database: {error}");
    }

    claim_defaults(mimeapps::user_config_home().as_deref(), |mimes| {
        xdg_mime.claim_for_ok_player(mimes)
    })
    // One sentence and not one for every type.
    .map_err(|error| {
        xdg_mime
            .unless_silent(error)
            .unwrap_or_else(|| "xdg-mime does not answer".to_owned())
    })
}

/// Save `settings` after an integration change. A failure is logged and reported to the caller;
/// it does not undo the change already made to the desktop's associations.
fn save_integration_settings(settings: &mut settings::SettingsStore) -> bool {
    match settings.save() {
        Ok(()) => true,
        Err(error) => {
            eprintln!("Failed to save settings: {error}");
            false
        }
    }
}

pub(crate) fn count_default_key_media_mimes(xdg_mime: &XdgMime) -> usize {
    LINUX_KEY_MEDIA_MIME_TYPES
        .iter()
        .filter(|mime| xdg_mime.names_ok_player(mime))
        .count()
}

pub(crate) fn default_app_matches_ok_player(desktop_id: &str) -> bool {
    desktop_id.trim() == LINUX_DESKTOP_ID
}

/// The MIME types Make Default claims: the key media types and, unless link handling is off,
/// `x-scheme-handler/ok-player`.
pub(crate) fn default_app_mime_types(claim_uri_scheme: bool) -> Vec<&'static str> {
    let mut mimes = LINUX_KEY_MEDIA_MIME_TYPES.to_vec();
    if claim_uri_scheme {
        mimes.push(LINUX_URI_SCHEME_MIME);
    }
    mimes
}

pub(crate) fn refresh_linux_desktop_database() -> Result<String, String> {
    let updater = find_executable("update-desktop-database")
        .ok_or_else(|| "update-desktop-database is not installed".to_owned())?;
    let mut attempted = Vec::new();
    for dir in linux_application_dirs()
        .into_iter()
        .filter(|dir| dir.is_dir())
        .filter(|dir| user_data_home().is_some_and(|home| dir == &home.join("applications")))
    {
        attempted.push(dir.clone());
        match output_within(&TOOLS, Command::new(&updater).arg(&dir), TOOL_LIMIT) {
            Ok(Some(output)) if output.status.success() => {
                return Ok(format!("Refreshed {}.", dir.to_string_lossy()));
            }
            Ok(Some(output)) => eprintln!(
                "update-desktop-database failed for {}: {}",
                dir.display(),
                output.status
            ),
            Ok(None) => return Err("update-desktop-database does not answer".to_owned()),
            Err(error) => eprintln!(
                "update-desktop-database failed for {}: {error}",
                dir.display()
            ),
        }
    }

    if linux_desktop_entry_path().is_some() {
        Ok(
            "System desktop entry is installed; package manager owns the system database."
                .to_owned(),
        )
    } else if attempted.is_empty() {
        Err("no user application directory found".to_owned())
    } else {
        Err("no application database could be refreshed".to_owned())
    }
}

pub(crate) fn user_data_home() -> Option<PathBuf> {
    env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|home| home.join(".local/share"))
        })
}

pub(crate) fn open_linux_default_apps_settings() -> Result<(), String> {
    for (program, args) in [
        ("gnome-control-center", &["default-apps"][..]),
        ("kcmshell6", &["componentchooser"][..]),
        ("kcmshell5", &["componentchooser"][..]),
        ("systemsettings", &["kcm_componentchooser"][..]),
    ] {
        if find_executable(program).is_some() && Command::new(program).args(args).spawn().is_ok() {
            return Ok(());
        }
    }

    Command::new("xdg-open")
        .arg("settings://default-apps")
        .spawn()
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// `path` with `~` for the home folder. Reports are pasted where everybody reads them, and the
/// folder names the user.
fn without_home(path: &Path) -> String {
    let home = env::var_os("HOME").map(PathBuf::from);
    let home = home.filter(|home| home.is_absolute() && home.parent().is_some());
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(inside) => Path::new("~").join(inside).to_string_lossy().into_owned(),
        None => path.to_string_lossy().into_owned(),
    }
}

pub(crate) fn linux_integration_diagnostics(snapshot: &LinuxIntegrationSnapshot) -> String {
    let desktop_entry = snapshot
        .desktop_entry_path
        .as_ref()
        .map(|path| without_home(path))
        .unwrap_or_else(|| "missing".to_owned());
    let defaults = snapshot
        .default_key_mimes
        .map(|count| format!("{count}/{}", LINUX_KEY_MEDIA_MIME_TYPES.len()))
        .unwrap_or_else(|| {
            let silent = snapshot.xdg_mime_is_silent();
            if silent { "no answer" } else { "unavailable" }.to_owned()
        });
    let mut uri_scheme = snapshot.uri_scheme.diagnostics();
    if snapshot.uri_scheme.advertised
        && snapshot.uri_scheme.default.is_none()
        && snapshot.xdg_mime_is_silent()
        && let Some((handling, _)) = uri_scheme.split_once("; ")
    {
        uri_scheme = format!("{handling}; no answer");
    }
    format!(
        "OK Player Linux Integration\nVersion: {APP_BUILD_VERSION}\nBuild: {APP_BUILD_SHA}\nDesktop ID: {LINUX_DESKTOP_ID}\nDesktop entry: {desktop_entry}\nRegistered key MIME types: {}/{}\nDefault key MIME types: {defaults}\nURI scheme ({LINUX_RESERVED_URI_SCHEME}): {uri_scheme}\nxdg-mime: {}\nupdate-desktop-database: {}\n",
        snapshot.registered_key_mimes,
        LINUX_KEY_MEDIA_MIME_TYPES.len(),
        if snapshot.xdg_mime_is_silent() {
            "no answer"
        } else if snapshot.xdg_mime_available {
            "available"
        } else {
            "missing"
        },
        if snapshot.update_desktop_database_available {
            "available"
        } else {
            "missing"
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{descendants_with_class, on_gtk_thread, settle_main_loop};

    /// The test's directory, for the process that a test starts itself in.
    const TOOLS_DIR: &str = "OKP_TEST_TOOLS_DIR";

    /// An `xdg-mime` in `dir` that names OK Player, once the file `go` is there. While `hold` is
    /// there it sets no default.
    fn waiting_xdg_mime(dir: &Path) -> PathBuf {
        let program = dir.join("xdg-mime");
        okp_test_fixtures::write_executable(
            &program,
            format!(
                "#!/bin/sh\ncd '{}'\necho $$ \"$@\" >>asked\nn=0\nwhile {{ [ ! -e go ] || [ \"$1\" = default -a -e hold ]; }} && [ $n -lt 600 ]; do sleep 0.05; n=$((n+1)); done\n[ -e go ] || echo >>gave-up\n[ \"$1\" = query ] && echo {LINUX_DESKTOP_ID}\nexit 0\n",
                dir.display()
            ),
        );
        program
    }

    fn asked(dir: &Path) -> Vec<String> {
        fs::read_to_string(dir.join("asked"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Whether a program of `group` still runs. One that has ended keeps its number until somebody
    /// waits for it, and the first process of a container may never do that.
    fn group_runs(group: libc::pid_t) -> bool {
        let runs = |entry: fs::DirEntry| {
            let stat = fs::read_to_string(entry.path().join("stat")).ok()?;
            // `number (name) state parent group ...`, and a name may hold anything.
            let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
            let state = fields.next()?;
            let its_group: libc::pid_t = fields.nth(1)?.parse().ok()?;
            Some(its_group == group && !matches!(state, "Z" | "X"))
        };
        let mut processes = fs::read_dir("/proc").unwrap().flatten();
        processes.any(|entry| runs(entry) == Some(true))
    }

    #[test]
    fn an_xdg_mime_that_never_answers_is_ended_and_not_asked_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut xdg_mime = XdgMime::find_at(waiting_xdg_mime(dir.path()));
        // Long enough for it to start on a busy machine.
        xdg_mime.limit = Duration::from_secs(3);
        let count = count_default_key_media_mimes(&xdg_mime);
        assert_eq!(xdg_mime.unless_silent(count), None);
        let state = UriSchemeState::read(None, None, Some(&xdg_mime));
        assert_eq!(state.default, None);
        let error = xdg_mime.claim_for_ok_player(&["video/mp4"]).unwrap_err();
        assert!(error.contains("does not answer"), "{error}");

        let asked = asked(dir.path());
        assert_eq!(asked.len(), 1, "{asked:?}");
        assert!(!dir.path().join("gave-up").exists(), "it ended by itself");
        let group: libc::pid_t = asked[0].split(' ').next().unwrap().parse().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while group_runs(group) {
            assert!(Instant::now() < deadline, "a program was left behind");
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// What the page and Copy Diagnostics say without an answer claims nothing.
    #[test]
    fn a_silent_xdg_mime_is_nowhere_taken_for_an_answer() {
        let snapshot = |handling, advertised| LinuxIntegrationSnapshot {
            desktop_entry_path: None,
            registered_key_mimes: 0,
            default_key_mimes: None,
            uri_scheme: UriSchemeState {
                advertised,
                handling,
                default: None,
            },
            xdg_mime_available: true,
            update_desktop_database_available: true,
        };
        for handling in [true, false] {
            // No entry names the scheme: that is known without the tool.
            let missing = linux_integration_diagnostics(&snapshot(handling, false));
            assert!(missing.contains("; missing"), "{missing}");
            let snapshot = snapshot(handling, true);
            assert_eq!(linux_integration_tools_value(&snapshot), NO_ANSWER);
            let report = linux_integration_diagnostics(&snapshot);
            assert_eq!(report.matches("no answer").count(), 3, "{report}");
            for claim in ["unavailable", "missing", "unknown"] {
                // Known without the tool. A build outside a checkout has no number.
                let mut lines = report.lines().filter(|line| {
                    !line.starts_with("Desktop entry") && !line.starts_with("Build")
                });
                assert!(!lines.any(|line| line.contains(claim)), "{report}");
            }
        }
        let change = UriSchemeHandlingChange {
            restore_default_on_enable: false,
            restored_default: false,
        };
        let said = link_toggle_answer(false, change, &snapshot(false, true));
        assert!(
            said.contains("does not answer") && !said.contains("removed"),
            "{said}"
        );
    }

    #[test]
    fn a_tool_that_is_silent_ends_with_the_player() {
        let dir = tempfile::tempdir().unwrap();
        let tools: &'static Tools = Box::leak(Box::default());
        let mut xdg_mime = XdgMime::find_at(waiting_xdg_mime(dir.path()));
        xdg_mime.limit = Duration::from_secs(120); // nothing else ends it here
        xdg_mime.tools = tools;
        // All the types, one after another: the end of one starts no other.
        let asks = thread::spawn(move || {
            let count = count_default_key_media_mimes(&xdg_mime);
            xdg_mime.unless_silent(count)
        });
        let deadline = Instant::now() + Duration::from_secs(20);
        let ours = || {
            let asked = asked(dir.path());
            let first = asked.first()?.split(' ').next()?.parse().ok()?;
            tools.state().running.contains(&first).then_some(first)
        };
        let group: libc::pid_t = loop {
            if let Some(group) = ours() {
                break group;
            }
            assert!(Instant::now() < deadline, "it never started");
            thread::sleep(Duration::from_millis(5));
        };
        tools.end();
        assert_eq!(asks.join().unwrap(), None);
        assert_eq!(asked(dir.path()).len(), 1, "another one was started");
        while group_runs(group) {
            assert!(Instant::now() < deadline, "a program was left behind");
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!dir.path().join("gave-up").exists(), "it ended by itself");
    }

    #[test]
    fn an_xdg_mime_that_answers_is_asked_for_every_type() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("go"), "").unwrap();
        let xdg_mime = XdgMime::find_at(waiting_xdg_mime(dir.path()));
        let count = count_default_key_media_mimes(&xdg_mime);
        assert_eq!(
            xdg_mime.unless_silent(count),
            Some(LINUX_KEY_MEDIA_MIME_TYPES.len())
        );
    }

    fn until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < deadline, "never happened: {what}");
            settle_main_loop(1);
        }
    }

    /// In a process of its own, whose `PATH` and home are the test's.
    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn the_integration_page_is_there_before_xdg_mime_answers() {
        let Some(dir) = env::var_os(TOOLS_DIR).map(PathBuf::from) else {
            let dir = tempfile::tempdir().unwrap();
            waiting_xdg_mime(dir.path());
            // No real settings are opened, and no real database is written.
            for tool in ["gnome-control-center", "update-desktop-database"] {
                okp_test_fixtures::write_executable(&dir.path().join(tool), "#!/bin/sh\nexit 0\n");
            }
            let mut path = vec![dir.path().to_owned()];
            path.extend(env::split_paths(&env::var_os("PATH").unwrap_or_default()));
            let output = Command::new(env::current_exe().unwrap())
                .args(["--exact", "--ignored", "--nocapture"])
                .arg("integration::tests::the_integration_page_is_there_before_xdg_mime_answers")
                .env(TOOLS_DIR, dir.path())
                .env("PATH", env::join_paths(path).unwrap())
                .env("HOME", dir.path())
                .env("XDG_CONFIG_HOME", dir.path().join("config"))
                .env("XDG_DATA_HOME", dir.path().join("data"))
                .env("XDG_DATA_DIRS", dir.path().join("system"))
                .output()
                .unwrap();
            fs::write(dir.path().join("go"), "").unwrap();
            let said = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && said.contains("1 passed"),
                "{said}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        };
        on_gtk_thread(move || {
            let (go, held) = (dir.join("go"), dir.join("held"));
            let state = Rc::new(RefCell::new(PlayerState {
                settings: settings::SettingsStore::open_at(dir.join("settings.json")),
                ..PlayerState::default()
            }));
            let toast = Rc::new(StatusToast::new());
            let open = || {
                let section = settings_integration_section(Rc::clone(&state), Rc::clone(&toast));
                let window = gtk::Window::new();
                window.set_child(Some(&section));
                window.present();
                (window, section)
            };
            let texts = |section: &gtk::Box, class: &str| -> Vec<String> {
                descendants_with_class(section.upcast_ref(), class)
                    .into_iter()
                    .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
                    .map(|label| label.text().to_string())
                    .collect()
            };
            let pills = |section: &gtk::Box| texts(section, "okp-integration-state-pill");
            let says = |section: &gtk::Box, what: &str| {
                texts(section, "okp-update-status")
                    .iter()
                    .any(|text| text.contains(what))
            };

            // Closed before the answer.
            let (closed, _) = open();
            until("xdg-mime is asked", || !asked(&dir).is_empty());
            closed.destroy();

            let (window, section) = open();
            until("the second page asks", || asked(&dir).len() == 2);
            settle_main_loop(20);
            let waiting = pills(&section);
            assert_eq!(waiting, vec![CHECKING; waiting.len()]);
            assert!(!waiting.is_empty());

            fs::write(&go, "").unwrap();
            let total = LINUX_KEY_MEDIA_MIME_TYPES.len();
            let all = format!("{total}/{total} key types");
            until("the answers are shown", || pills(&section).contains(&all));
            assert!(!pills(&section).contains(&CHECKING.to_owned()));
            until("the closed page has its answers", || {
                asked(&dir).len() == 2 * (total + 1)
            });

            // Make Default: the same program, and the window does not wait for it either.
            fs::rename(&go, &held).unwrap();
            let buttons = descendants_with_class(section.upcast_ref(), "okp-settings-button");
            let make_default = buttons
                .into_iter()
                .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
                .find(|button| button.label().as_deref() == Some("Make Default"))
                .unwrap();
            assert!(make_default.is_sensitive());
            make_default.emit_clicked();
            until("the first type is claimed", || {
                let claim = format!(" default {LINUX_DESKTOP_ID} ");
                asked(&dir).iter().any(|line| line.contains(&claim))
            });
            assert!(says(&section, "Setting the default apps"));
            let ended = finish_making_default().expect("Make Default is at work");

            // The switch writes the same file, and waits its turn.
            let switch = descendants_with_class(section.upcast_ref(), "okp-settings-switch")
                .into_iter()
                .find_map(|widget| widget.downcast::<gtk::Button>().ok())
                .unwrap();
            let was = switch.has_css_class("is-active");
            switch.emit_clicked();
            assert_eq!(switch.has_css_class("is-active"), was);
            assert!(says(&section, STILL_MAKING_DEFAULT));

            // Another page, opened meanwhile, shows how it ended.
            window.destroy();
            let (window, section) = open();
            assert!(says(&section, STILL_MAKING_DEFAULT));
            assert!(!ended.is_finished());

            // Copy Diagnostics waits for it too, and leaves alone what is copied meanwhile.
            let copy = |section: &gtk::Box| {
                descendants_with_class(section.upcast_ref(), "okp-settings-button")
                    .into_iter()
                    .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
                    .find(|button| button.label().as_deref() == Some("Copy Diagnostics"))
                    .unwrap()
            };
            copy(&section).emit_clicked();
            section.clipboard().set_text("of the viewer");
            // Longer than a press is followed by its copy.
            thread::sleep(COPY_AT_ONCE);
            settle_main_loop(20);
            assert!(!copy(&section).is_sensitive());
            fs::rename(&held, &go).unwrap();
            until("the outcome is shown", || {
                says(&section, "OK Player set as default")
            });
            // One command for all of them: the end of the player leaves no half.
            let claim = format!(" default {LINUX_DESKTOP_ID} ");
            let claims: Vec<_> = asked(&dir)
                .into_iter()
                .filter(|line| line.contains(&claim))
                .collect();
            assert_eq!(claims.len(), 1, "{claims:?}");
            for mime in default_app_mime_types(true) {
                assert!(claims[0].contains(mime), "{mime}");
            }
            ended.join().unwrap();
            until("the new page has its answers", || {
                pills(&section).contains(&all)
            });
            until("the copy has ended", || copy(&section).is_sensitive());
            let copied = || {
                let text = Rc::new(RefCell::new(None));
                let read = Rc::clone(&text);
                section
                    .clipboard()
                    .read_text_async(gtk::gio::Cancellable::NONE, move |answer| {
                        *read.borrow_mut() = answer.ok().flatten();
                    });
                until("the clipboard is read", || text.borrow().is_some());
                text.take().unwrap().to_string()
            };
            assert_eq!(copied(), "of the viewer");
            assert!(says(&section, DIAGNOSTICS_ARE_READY));
            // The second press copies what is there and asks nobody.
            let asked_before = asked(&dir).len();
            copy(&section).emit_clicked();
            assert!(copy(&section).is_sensitive());
            assert_eq!(asked(&dir).len(), asked_before);
            let report = copied();
            assert!(report.starts_with("OK Player Linux Integration"));
            // It is pasted in public: the home folder names the user.
            assert!(report.contains("Desktop entry: ~/data/"), "{report}");
            assert!(!report.contains(dir.to_str().unwrap()), "{report}");

            // What is ready is old after a minute, and after what may have changed the desktop.
            let button = |label: &str| {
                descendants_with_class(section.upcast_ref(), "okp-settings-button")
                    .into_iter()
                    .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
                    .find(|button| button.label().as_deref() == Some(label))
                    .unwrap()
            };
            let page = OPEN_PAGE.with_borrow(Weak::upgrade).unwrap();
            let collect = |meanwhile: &dyn Fn()| {
                fs::rename(&go, &held).unwrap();
                let asked_before = asked(&dir).len();
                copy(&section).emit_clicked();
                assert!(says(&section, COLLECTING));
                until("it is being read", || asked(&dir).len() > asked_before);
                thread::sleep(COPY_AT_ONCE);
                meanwhile();
                fs::rename(&held, &go).unwrap();
                until("it is collected", || copy(&section).is_sensitive());
            };
            let ages: [(&str, &dyn Fn()); 3] = [
                ("a minute", &|| {
                    let old = Instant::now().checked_sub(REPORT_LASTS).unwrap();
                    page.report.borrow_mut().as_mut().unwrap().1 = old;
                }),
                ("Default Apps", &|| button("Default Apps").emit_clicked()),
                ("Refresh Database", &|| {
                    button("Refresh Database").emit_clicked();
                    until("it is refreshed", || !says(&section, DIAGNOSTICS_ARE_READY));
                }),
            ];
            for (what, age) in ages {
                collect(&|| {});
                assert!(says(&section, DIAGNOSTICS_ARE_READY), "{what}");
                assert_eq!(toast.label.text(), DIAGNOSTICS_ARE_READY);
                age();
                let asked_before = asked(&dir).len();
                copy(&section).emit_clicked();
                until("it is collected anew", || copy(&section).is_sensitive());
                assert!(asked(&dir).len() > asked_before, "{what}");
                page.report.take();
            }
            // One that Make Default overtakes is neither kept nor announced.
            let hold = dir.join("hold");
            fs::write(&hold, "").unwrap();
            toast.show("");
            collect(&|| {
                button("Make Default").emit_clicked();
                assert!(says(&section, "Setting the default apps"));
            });
            assert!(page.report.borrow().is_none());
            assert!(says(&section, "Setting the default apps"));
            assert_eq!(toast.label.text(), "");
            fs::rename(&hold, dir.join("let-go")).unwrap();
            until("Make Default has ended", || {
                says(&section, "OK Player set as default")
            });
            window.destroy();
        });
    }
}
