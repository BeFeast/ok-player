use super::*;

pub(crate) const SETTINGS_SWITCH_WIDTH: i32 = 39;
pub(crate) const SETTINGS_SWITCH_HEIGHT: i32 = 22;
pub(crate) const SETTINGS_SWITCH_KNOB_SIZE: i32 = 16;

pub(crate) fn settings_switch_button(active: bool, accessible_label: &str) -> gtk::Button {
    let button = gtk::Button::new();
    button.add_css_class("okp-settings-switch");
    button.set_has_frame(false);
    button.set_accessible_role(gtk::AccessibleRole::Switch);
    button.update_property(&[gtk::accessible::Property::Label(accessible_label)]);
    button.set_size_request(SETTINGS_SWITCH_WIDTH, SETTINGS_SWITCH_HEIGHT);
    button.set_halign(gtk::Align::End);
    button.set_valign(gtk::Align::Center);

    let knob = gtk::Box::new(gtk::Orientation::Vertical, 0);
    knob.add_css_class("okp-settings-switch-knob");
    knob.set_size_request(SETTINGS_SWITCH_KNOB_SIZE, SETTINGS_SWITCH_KNOB_SIZE);
    knob.set_valign(gtk::Align::Center);
    button.set_child(Some(&knob));
    set_settings_switch_active(&button, active);
    button
}

pub(crate) fn set_settings_switch_active(button: &gtk::Button, active: bool) {
    if active {
        button.add_css_class("is-active");
    } else {
        button.remove_css_class("is-active");
    }
    if let Some(knob) = button.first_child() {
        knob.set_halign(if active {
            gtk::Align::End
        } else {
            gtk::Align::Start
        });
    }
    button.update_state(&[gtk::accessible::State::Checked(if active {
        gtk::AccessibleTristate::True
    } else {
        gtk::AccessibleTristate::False
    })]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{AppStylesheet, descendants_with_class, on_gtk_thread};

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn hardware_decode_and_playback_rows_share_one_switch() {
        on_gtk_thread(|| {
            let _css = AppStylesheet::install();
            let root = tempfile::tempdir().unwrap();
            let state = Rc::new(RefCell::new(PlayerState {
                settings: settings::SettingsStore::open_at(root.path().join("settings.json")),
                ..PlayerState::default()
            }));
            let toast = Rc::new(StatusToast::new());
            for row in [
                settings_hwdec_row(Rc::clone(&state), Rc::clone(&toast)),
                settings_resume_row(state, toast),
            ] {
                let window = gtk::Window::new();
                window.set_child(Some(&row));
                let switches = descendants_with_class(row.upcast_ref(), "okp-settings-switch");
                assert_eq!(switches.len(), 1);
                let switch = &switches[0];
                assert_eq!(switch.accessible_role(), gtk::AccessibleRole::Switch);
                let size = |widget: &gtk::Widget| {
                    [gtk::Orientation::Horizontal, gtk::Orientation::Vertical]
                        .map(|side| widget.measure(side, -1).1)
                };
                assert_eq!(size(switch), [45, 28], "the track with its padding");
                let knob = switch.first_child().expect("a knob");
                assert_eq!(size(&knob), [16, 16]);
                assert_eq!(knob.halign(), gtk::Align::End, "both are on by default");
                switch.downcast_ref::<gtk::Button>().unwrap().emit_clicked();
                assert_eq!(knob.halign(), gtk::Align::Start, "a press turns it off");
                window.destroy();
            }
        });
    }
}
