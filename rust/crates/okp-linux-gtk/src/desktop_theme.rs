//! Reads the active Omarchy theme and tells open windows when it changes.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gio, glib};
use okp_core::desktop_theme::{DesktopTheme, omarchy_current_dirs};

/// A theme switch renames a directory and then rewrites several files next to it.
const SETTLE: Duration = Duration::from_millis(120);

type Listener = Rc<dyn Fn() -> glib::ControlFlow>;

thread_local! {
    static LISTENERS: RefCell<Vec<Listener>> = const { RefCell::new(Vec::new()) };
    static MONITORS: RefCell<Vec<gio::FileMonitor>> = const { RefCell::new(Vec::new()) };
    static LOADED: Cell<bool> = const { Cell::new(false) };
    static PENDING: Cell<bool> = const { Cell::new(false) };
}

fn current_dirs() -> Vec<PathBuf> {
    omarchy_current_dirs(&glib::home_dir()).into()
}

fn read() -> Option<DesktopTheme> {
    current_dirs()
        .iter()
        .find_map(|dir| DesktopTheme::load_omarchy(dir))
}

/// The active desktop theme, read once and then kept current by [`on_change`].
pub(crate) fn current() -> Option<DesktopTheme> {
    if !LOADED.replace(true) {
        crate::palette::set_desktop_theme(read());
    }
    crate::palette::desktop_theme()
}

/// Calls `listener` after every theme change until it returns `Break`.
pub(crate) fn on_change(listener: impl Fn() -> glib::ControlFlow + 'static) {
    LISTENERS.with_borrow_mut(|list| list.push(Rc::new(listener)));
    MONITORS.with_borrow_mut(|monitors| {
        if !monitors.is_empty() {
            return;
        }
        monitors.extend(
            current_dirs()
                .iter()
                .filter_map(|dir| watch(dir, schedule_reload)),
        );
    });
}

/// Watches the directory that holds `theme/`: a switch replaces `theme/` itself, so a
/// monitor on the colour file would keep watching a deleted one.
fn watch(dir: &Path, changed: fn()) -> Option<gio::FileMonitor> {
    if !dir.is_dir() {
        return None;
    }
    let monitor = gio::File::for_path(dir)
        .monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE)
        .ok()?;
    monitor.connect_changed(move |_, _, _, _| changed());
    Some(monitor)
}

fn schedule_reload() {
    if PENDING.replace(true) {
        return;
    }
    glib::timeout_add_local_once(SETTLE, || {
        PENDING.set(false);
        // Mid-switch there is no theme for a moment: keep the colours already on screen,
        // the rename that follows schedules another read.
        let Some(theme) = read() else { return };
        if current().as_ref() == Some(&theme) {
            return;
        }
        crate::palette::set_desktop_theme(Some(theme));
        let listeners = LISTENERS.with_borrow(Clone::clone);
        let finished: Vec<Listener> = listeners
            .into_iter()
            .filter(|listener| listener().is_break())
            .collect();
        LISTENERS.with_borrow_mut(|list| {
            list.retain(|kept| !finished.iter().any(|done| Rc::ptr_eq(kept, done)));
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::Instant;

    thread_local! {
        static CHANGES: Cell<u32> = const { Cell::new(0) };
    }

    fn wait_for_change(context: &glib::MainContext) -> bool {
        CHANGES.set(0);
        let deadline = Instant::now() + Duration::from_secs(10);
        while CHANGES.get() == 0 && Instant::now() < deadline {
            if !context.iteration(false) {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        CHANGES.get() > 0
    }

    /// The order of file operations `omarchy-theme-set` uses.
    fn switch_theme(current: &Path, name: &str) {
        let next = current.join("next-theme");
        fs::create_dir(&next).unwrap();
        fs::write(next.join("colors.toml"), name).unwrap();
        let theme = current.join("theme");
        if theme.exists() {
            fs::remove_dir_all(&theme).unwrap();
        }
        fs::rename(&next, &theme).unwrap();
        fs::write(current.join("theme.name"), name).unwrap();
    }

    #[test]
    fn every_theme_switch_is_noticed_not_only_the_first() {
        let current = tempfile::tempdir().unwrap();
        switch_theme(current.path(), "first");
        let context = glib::MainContext::new();
        context
            .with_thread_default(|| {
                let _monitor = watch(current.path(), || CHANGES.set(CHANGES.get() + 1))
                    .expect("an existing directory can be watched");
                for name in ["second", "third"] {
                    // Drain what the previous switch left behind.
                    let quiet = Instant::now() + Duration::from_millis(300);
                    while Instant::now() < quiet {
                        if !context.iteration(false) {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                    }
                    switch_theme(current.path(), name);
                    assert!(wait_for_change(&context), "the switch to {name} was missed");
                }
            })
            .unwrap();
    }

    #[test]
    fn a_desktop_without_a_theme_directory_is_not_watched() {
        let home = tempfile::tempdir().unwrap();
        assert!(watch(&home.path().join("missing"), || {}).is_none());
    }
}
