//! Reads the active Omarchy theme and tells open windows when it changes.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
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
        for dir in current_dirs().into_iter().filter(|dir| dir.is_dir()) {
            let Ok(monitor) = gio::File::for_path(&dir)
                .monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE)
            else {
                continue;
            };
            monitor.connect_changed(|_, _, _, _| schedule_reload());
            monitors.push(monitor);
        }
    });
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
