//! Settings, Integration: the switch, the player's name and the paired phones.
use super::*;

const REFRESH: Duration = Duration::from_secs(1);

pub(crate) fn settings_section(
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &Rc<StatusToast>,
) -> gtk::Box {
    let section = crate::settings_window::settings_section("Remote control");

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row.add_css_class("okp-settings-switch-row");
    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.set_hexpand(true);
    let label = gtk::Label::new(Some("Control from a phone"));
    label.add_css_class("okp-info-label");
    label.set_xalign(0.0);
    text.append(&label);
    let status = detail_label();
    status.set_widget_name("okp-remote-status");
    text.append(&status);
    row.append(&text);
    let enabled = state.borrow().settings.remote_control_enabled();
    let toggle = settings_switch_button(enabled, "Control from a phone");
    row.append(&toggle);
    section.append(&row);

    let name_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    name_row.add_css_class("okp-settings-row");
    let name_label = gtk::Label::new(Some("Player name"));
    name_label.add_css_class("okp-info-label");
    name_label.set_width_chars(14);
    name_label.set_xalign(0.0);
    name_row.append(&name_label);
    let name = gtk::Entry::new();
    name.add_css_class("okp-settings-entry");
    name.set_hexpand(true);
    name.set_max_length(60);
    name.set_placeholder_text(Some(&computer_name()));
    name.set_text(
        state
            .borrow()
            .settings
            .remote_control_name()
            .unwrap_or_default(),
    );
    name_row.append(&name);
    section.append(&name_row);

    let phones = gtk::Box::new(gtk::Orientation::Vertical, 0);
    phones.set_widget_name("okp-remote-phones");
    section.append(&phones);

    let shown: Rc<RefCell<Option<Vec<PairedPhone>>>> = Rc::default();
    let refresh: Rc<dyn Fn()> = {
        let state = Rc::downgrade(state);
        let status_toast = Rc::clone(status_toast);
        let status = status.downgrade();
        let phones = phones.downgrade();
        let toggle = toggle.downgrade();
        Rc::new(move || {
            let (Some(state), Some(status), Some(phones), Some(toggle)) = (
                state.upgrade(),
                status.upgrade(),
                phones.upgrade(),
                toggle.upgrade(),
            ) else {
                return;
            };
            let (enabled, view, list) = {
                let mut state = state.borrow_mut();
                let enabled = state.settings.remote_control_enabled();
                let directory = directory(&state.settings);
                (
                    enabled,
                    state.remote.status(enabled),
                    state.remote.phones(&directory),
                )
            };
            set_settings_switch_active(&toggle, enabled);
            status.set_text(&status_text(&view));
            if shown.borrow().as_ref() != Some(&list) {
                show_phones(&phones, &list, &state, &status_toast);
                *shown.borrow_mut() = Some(list);
            }
        })
    };
    refresh();

    let toggled = Rc::clone(&refresh);
    let toggle_state = Rc::clone(state);
    let toggle_toast = Rc::clone(status_toast);
    toggle.connect_clicked(move |_| {
        {
            let mut state = toggle_state.borrow_mut();
            let enabled = !state.settings.remote_control_enabled();
            state.settings.set_remote_control_enabled(enabled);
            save_settings_or_toast(&mut state, &toggle_toast);
        }
        toggled();
    });

    let save_name: Rc<dyn Fn(&gtk::Entry)> = {
        let state = Rc::clone(state);
        let status_toast = Rc::clone(status_toast);
        // The saved name may have come after the entry was filled; only an edit replaces it.
        let shown = RefCell::new(name.text().to_string());
        Rc::new(move |entry| {
            let text = entry.text().to_string();
            if shown.replace(text.clone()) == text {
                return;
            }
            let mut state = state.borrow_mut();
            state.settings.set_remote_control_name(&text);
            save_settings_or_toast(&mut state, &status_toast);
        })
    };
    let activated = Rc::clone(&save_name);
    name.connect_activate(move |entry| activated(entry));
    let focus = gtk::EventControllerFocus::new();
    let left_name = name.downgrade();
    focus.connect_leave(move |_| {
        if let Some(entry) = left_name.upgrade() {
            save_name(&entry);
        }
    });
    name.add_controller(focus);

    // Avahi, the addresses and the list change without this page.
    let alive = section.downgrade();
    glib::timeout_add_local(REFRESH, move || {
        let Some(section) = alive.upgrade() else {
            return glib::ControlFlow::Break;
        };
        if section.is_mapped() {
            refresh();
        }
        glib::ControlFlow::Continue
    });
    section
}

fn detail_label() -> gtk::Label {
    let label = gtk::Label::new(None);
    label.add_css_class("okp-update-status");
    label.set_xalign(0.0);
    label.set_width_chars(1);
    label.set_max_width_chars(50);
    label.set_wrap(true);
    label.set_selectable(true);
    label
}

pub(super) fn status_text(status: &Status) -> String {
    match status {
        Status::Off => "Browse and control this player from a paired phone on your network. \
                        Traffic is not encrypted, so turn it on only in a network you trust."
            .to_owned(),
        Status::Private => "Off during a Private Session.".to_owned(),
        Status::Problem(problem) => problem.clone(),
        Status::On {
            announcement,
            addresses,
        } => {
            let at = if addresses.is_empty() {
                "This computer has no address on a private network.".to_owned()
            } else {
                format!("Address: {}.", addresses.join(", "))
            };
            match announcement {
                Announcement::Starting => format!("On. {at}"),
                Announcement::Published(name) => {
                    format!("On. Phones on this network find it as “{name}”. {at}")
                }
                Announcement::Unavailable => format!(
                    "On. Avahi is not available, so phones cannot find this player by \
                     themselves: enter the address on the phone. {at}"
                ),
            }
        }
    }
}

fn show_phones(
    list: &gtk::Box,
    phones: &[PairedPhone],
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &Rc<StatusToast>,
) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
    for phone in phones {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        row.add_css_class("okp-settings-row");
        let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
        text.set_hexpand(true);
        let name = gtk::Label::new(Some(&phone.name));
        name.add_css_class("okp-info-label");
        name.set_xalign(0.0);
        name.set_ellipsize(pango::EllipsizeMode::End);
        text.append(&name);
        let seen = detail_label();
        seen.set_text(&format!("Last seen {}", day(phone.last_seen)));
        text.append(&seen);
        row.append(&text);

        let remove = gtk::Button::with_label("Remove");
        remove.add_css_class("okp-settings-button");
        remove.set_valign(gtk::Align::Center);
        remove.set_tooltip_text(Some(&format!("Stop {} from using this player", phone.name)));
        let id = phone.id.clone();
        let removed_name = phone.name.clone();
        let state = Rc::clone(state);
        let status_toast = Rc::clone(status_toast);
        let gone = row.downgrade();
        remove.connect_clicked(move |_| {
            let result = {
                let mut state = state.borrow_mut();
                let directory = directory(&state.settings);
                state.remote.remove_phone(&directory, &id)
            };
            if let Some(row) = gone.upgrade() {
                row.set_visible(false);
            }
            status_toast.show(&match result {
                Ok(()) => format!("Removed {removed_name}"),
                Err(problem) => problem,
            });
        });
        row.append(&remove);
        list.append(&row);
    }
}

fn day(unix: u64) -> String {
    i64::try_from(unix)
        .ok()
        .and_then(|unix| glib::DateTime::from_unix_local(unix).ok())
        .and_then(|date| date.format("%e %B %Y, %H:%M").ok())
        .map_or_else(
            || "at an unknown time".to_owned(),
            |text| text.trim().to_owned(),
        )
}
