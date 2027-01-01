use super::*;
use okp_core::hand_picked_tracks::TrackSlot;
use okp_session::audio_settings::{AudioSettingsAction, edit_mpv_audio_settings, output_devices};

pub(crate) fn settings_subtitles_page(
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
    page.add_css_class("okp-settings-page");

    let snapshot = settings_subtitle_snapshot(&state);
    page.append(&settings_subtitle_presentation_section(
        Rc::clone(&state),
        Rc::clone(&status_toast),
    ));
    page.append(&settings_subtitle_language_section(
        Rc::clone(&state),
        Rc::clone(&status_toast),
    ));

    let summary = settings_section("Current Media");
    summary.append(&settings_value_row("Primary", &snapshot.primary));
    summary.append(&settings_value_row("Secondary", &snapshot.secondary));

    let (delay_row, delay_label, delay_buttons) = settings_stepper_row(
        "Delay",
        &subtitle_delay::format_label(snapshot.delay_seconds),
        &[
            ("-50 ms", SubtitleAdjustment::Delay(-0.05)),
            ("+50 ms", SubtitleAdjustment::Delay(0.05)),
            ("Reset", SubtitleAdjustment::SetDelay(0.0)),
        ],
    );
    let projected_delay = Rc::new(Cell::new(snapshot.delay_seconds));

    for (button, adjustment) in delay_buttons {
        button.set_sensitive(snapshot.has_media);
        let button_state = Rc::clone(&state);
        let button_toast = Rc::clone(&status_toast);
        let button_delay = delay_label.clone();
        let projected_delay = Rc::clone(&projected_delay);
        button.connect_clicked(move |_| {
            if let Some(applied_delay) =
                apply_subtitle_adjustment(&button_state, adjustment, projected_delay.get())
            {
                projected_delay.set(applied_delay);
            }
            button_delay.set_text(&subtitle_delay::format_label(projected_delay.get()));
            button_toast.show("Subtitle settings updated");
        });
    }
    summary.append(&delay_row);

    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions.add_css_class("okp-settings-action-row");
    actions.set_halign(gtk::Align::End);
    let add_button = gtk::Button::with_label("Add subtitle...");
    add_button.add_css_class("okp-settings-button");
    add_button.set_sensitive(snapshot.has_media);
    let add_parent = parent.clone();
    let add_state = Rc::clone(&state);
    add_button.connect_clicked(move |_| open_subtitle_dialog(&add_parent, Rc::clone(&add_state)));
    actions.append(&add_button);

    let presentation = scribe_subtitle_presentation(&state.borrow());
    let generate_button = gtk::Button::with_label(&presentation.label);
    generate_button.add_css_class("okp-settings-button");
    generate_button.set_sensitive(presentation.can_generate);
    generate_button.set_tooltip_text(Some(&presentation.message));
    let cancel_button = gtk::Button::with_label("Cancel generation");
    cancel_button.add_css_class("okp-settings-button");
    cancel_button.set_visible(presentation.can_cancel);

    let generate_state = Rc::clone(&state);
    let generate_toast = Rc::clone(&status_toast);
    let generate_cancel = cancel_button.clone();
    generate_button.connect_clicked(move |button| {
        match begin_scribe_subtitle_generation(&generate_state) {
            Ok(()) => generate_toast.show("Subtitle generation queued"),
            Err(error) => generate_toast.show(error.message()),
        }
        refresh_settings_scribe_controls(&generate_state, button, &generate_cancel);
    });
    actions.append(&generate_button);

    let cancel_state = Rc::clone(&state);
    let cancel_toast = Rc::clone(&status_toast);
    let cancel_generate = generate_button.clone();
    cancel_button.connect_clicked(move |button| {
        if cancel_scribe_subtitle_generation(&cancel_state) {
            cancel_toast.show("Subtitle generation canceled");
        }
        refresh_settings_scribe_controls(&cancel_state, &cancel_generate, button);
    });
    actions.append(&cancel_button);
    summary.append(&actions);
    page.append(&summary);

    // Mirror the flyout: only surface the secondary picker once a dual-subtitle
    // choice exists (≥2 tracks) or a secondary is already active.
    let offer_secondary = okp_core::subtitle_tracks::can_offer_secondary(
        read_tracks(&state)
            .into_iter()
            .filter(|track| track.kind == TrackKind::Subtitle)
            .count(),
        read_secondary_subtitle_id(&state).is_some(),
    );

    page.append(&settings_subtitle_track_section(
        "Primary Track",
        false,
        Rc::clone(&state),
        Rc::clone(&status_toast),
    ));
    if offer_secondary {
        page.append(&settings_subtitle_track_section(
            "Secondary Track",
            true,
            state,
            status_toast,
        ));
    }

    page
}

fn refresh_settings_scribe_controls(
    state: &Rc<RefCell<PlayerState>>,
    generate_button: &gtk::Button,
    cancel_button: &gtk::Button,
) {
    let presentation = scribe_subtitle_presentation(&state.borrow());
    generate_button.set_label(&presentation.label);
    generate_button.set_sensitive(presentation.can_generate);
    generate_button.set_tooltip_text(Some(&presentation.message));
    cancel_button.set_visible(presentation.can_cancel);
}

pub(crate) fn settings_subtitle_presentation_section(
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let section = settings_section("Presentation");
    let (scale, position, style) = {
        let state = state.borrow();
        (
            state.settings.subtitle_scale(),
            state.settings.subtitle_position(),
            state.settings.subtitle_style(),
        )
    };
    let tracks = read_tracks(&state)
        .into_iter()
        .filter(|track| track.kind == TrackKind::Subtitle)
        .collect::<Vec<_>>();
    let applicability =
        primary_subtitle_preset_applicability(&tracks, read_secondary_subtitle_id(&state));

    let scale_values = [0.8, 1.0, 1.4];
    let (scale_row, scale_buttons) = settings_segmented_choice_row(
        "Size",
        &[
            ("Small", (scale - scale_values[0]).abs() < 0.001),
            ("Normal", (scale - scale_values[1]).abs() < 0.001),
            ("Large", (scale - scale_values[2]).abs() < 0.001),
        ],
    );
    let scale_buttons = Rc::new(RefCell::new(scale_buttons));
    for (button, value) in scale_buttons.borrow().iter().cloned().zip(scale_values) {
        let selected = button.clone();
        let buttons = Rc::clone(&scale_buttons);
        let button_state = Rc::clone(&state);
        let button_toast = Rc::clone(&status_toast);
        button.connect_clicked(move |_| {
            if save_subtitle_scale_default(&button_state, value, &button_toast) {
                mark_settings_track_selected(&buttons, &selected);
            }
        });
    }
    section.append(&scale_row);

    let position_values = [100_i64, 90_i64];
    let (position_row, position_buttons) = settings_segmented_choice_row(
        "Position",
        &[
            ("Standard", position == position_values[0]),
            ("Raised", position == position_values[1]),
        ],
    );
    let position_buttons = Rc::new(RefCell::new(position_buttons));
    for (button, value) in position_buttons
        .borrow()
        .iter()
        .cloned()
        .zip(position_values)
    {
        let selected = button.clone();
        let buttons = Rc::clone(&position_buttons);
        let button_state = Rc::clone(&state);
        let button_toast = Rc::clone(&status_toast);
        button.connect_clicked(move |_| {
            if save_subtitle_position_default(&button_state, value, &button_toast) {
                mark_settings_track_selected(&buttons, &selected);
            }
        });
    }
    section.append(&position_row);

    let style_values = ["Default", "Bold", "Classic", "Contrast"];
    let (style_row, style_buttons) = settings_segmented_choice_row(
        "Style",
        &[
            ("Default", style.key == style_values[0]),
            ("Bold", style.key == style_values[1]),
            ("Classic", style.key == style_values[2]),
            ("High contrast", style.key == style_values[3]),
        ],
    );
    let style_buttons = Rc::new(RefCell::new(style_buttons));
    for (button, key) in style_buttons.borrow().iter().cloned().zip(style_values) {
        let selected = button.clone();
        let buttons = Rc::clone(&style_buttons);
        let button_state = Rc::clone(&state);
        let button_toast = Rc::clone(&status_toast);
        button.connect_clicked(move |_| {
            if save_subtitle_style_default(&button_state, key, &button_toast) {
                mark_settings_track_selected(&buttons, &selected);
            }
        });
    }
    section.append(&style_row);

    let hint = gtk::Label::new(Some(&settings_subtitle_preset_hint(applicability)));
    hint.add_css_class("okp-settings-hint");
    hint.set_xalign(0.0);
    hint.set_wrap(true);
    hint.set_max_width_chars(52);
    section.append(&hint);

    section
}

pub(crate) fn settings_subtitle_language_section(
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let section = settings_section("Language");
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row.add_css_class("okp-settings-row");
    let label = gtk::Label::new(Some("Preferred language"));
    label.add_css_class("okp-info-label");
    label.set_xalign(0.0);
    label.set_hexpand(true);
    row.append(&label);

    let saved = state.borrow().settings.subtitle_default_language();
    let mut options: Vec<(Option<String>, String)> = okp_core::subtitle_style::LANGUAGE_OPTIONS
        .iter()
        .map(|option| (option.value.map(str::to_owned), option.label.to_owned()))
        .collect();
    let selected = options.iter().position(|(value, _)| *value == saved);
    let selected = selected.unwrap_or_else(|| {
        // A list from the settings file, which none of the rows is.
        options.push((saved.clone(), saved.unwrap_or_default()));
        options.len() - 1
    });
    let labels: Vec<_> = options.iter().map(|(_, label)| label.as_str()).collect();
    let dropdown = gtk::DropDown::from_strings(&labels);
    dropdown.add_css_class("okp-settings-dropdown");
    dropdown.update_property(&[gtk::accessible::Property::Label(
        "Preferred subtitle language",
    )]);
    dropdown.set_selected(selected as u32);
    let by_mpv_conf = crate::mpv_bridge::names_subtitle_language(&state.borrow().settings);
    dropdown.connect_selected_notify(move |dropdown| {
        let Some((languages, _)) = options.get(dropdown.selected() as usize) else {
            return;
        };
        status_toast.show(if set_subtitle_language(&state, languages.as_deref()) {
            "Subtitle language updated"
        } else {
            "Could not save settings"
        });
    });
    row.append(&dropdown);
    section.append(&row);

    let hint = gtk::Label::new(Some(if by_mpv_conf {
        "Your mpv.conf sets slang, and that is used instead."
    } else {
        "Used from the next video you open."
    }));
    hint.add_css_class("okp-settings-hint");
    hint.set_xalign(0.0);
    hint.set_wrap(true);
    hint.set_max_width_chars(52);
    section.append(&hint);
    section
}

/// Save the language and tell the engine, which uses it when it opens a file. False when it could
/// not be saved.
pub(crate) fn set_subtitle_language(
    state: &Rc<RefCell<PlayerState>>,
    languages: Option<&str>,
) -> bool {
    let by_mpv_conf = {
        let settings = &mut state.borrow_mut().settings;
        settings.set_subtitle_default_language(languages);
        if let Err(error) = settings.save() {
            eprintln!("Failed to save settings: {error}");
            return false;
        }
        crate::mpv_bridge::names_subtitle_language(settings)
    };
    if !by_mpv_conf {
        with_mpv(state, |mpv| {
            mpv.set_subtitle_language_preference(languages.unwrap_or_default())
        });
    }
    true
}

pub(crate) fn settings_subtitle_preset_hint(
    applicability: okp_core::subtitle_tracks::SubtitlePresetApplicability,
) -> String {
    okp_core::subtitle_style::preset_hint(applicability)
}

pub(crate) fn settings_segmented_choice_row(
    label: &str,
    choices: &[(&str, bool)],
) -> (gtk::Box, Vec<gtk::Button>) {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    row.add_css_class("okp-settings-row");

    let label = gtk::Label::new(Some(label));
    label.add_css_class("okp-info-label");
    label.set_xalign(0.0);
    label.set_width_chars(10);
    label.set_hexpand(true);
    row.append(&label);

    // Underlined tabs, the control History and the Library use for a choice of a few,
    // not a segmented control.
    let group = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    group.add_css_class("okp-settings-choice-tabs");
    group.set_halign(gtk::Align::End);
    group.set_valign(gtk::Align::Center);
    let mut buttons = Vec::with_capacity(choices.len());
    for (label, selected) in choices {
        let button = gtk::Button::with_label(label);
        button.add_css_class("okp-view-tab");
        button.set_has_frame(false);
        if *selected {
            button.add_css_class("is-selected");
        }
        group.append(&button);
        buttons.push(button);
    }
    row.append(&group);
    (row, buttons)
}

pub(crate) fn save_subtitle_scale_default(
    state: &Rc<RefCell<PlayerState>>,
    scale: f64,
    status_toast: &StatusToast,
) -> bool {
    {
        let mut state = state.borrow_mut();
        state.settings.set_subtitle_scale(scale);
        if !save_settings_or_toast(&mut state, status_toast) {
            return false;
        }
    }
    if with_mpv(state, |mpv| mpv.set_subtitle_scale(scale)) {
        save_current_preferences_with_subtitle_scale(state, scale);
    }
    status_toast.show("Subtitle size updated");
    true
}

pub(crate) fn save_subtitle_position_default(
    state: &Rc<RefCell<PlayerState>>,
    position: i64,
    status_toast: &StatusToast,
) -> bool {
    let mut state = state.borrow_mut();
    state.settings.set_subtitle_position(position);
    if save_settings_or_toast(&mut state, status_toast) {
        status_toast.show("Subtitle position updated");
        true
    } else {
        false
    }
}

pub(crate) fn save_subtitle_style_default(
    state: &Rc<RefCell<PlayerState>>,
    key: &str,
    status_toast: &StatusToast,
) -> bool {
    if let Err(message) = set_subtitle_style_setting(state, key) {
        status_toast.show(message);
        false
    } else {
        status_toast.show("Subtitle style updated");
        true
    }
}

pub(crate) fn settings_audio_page(
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
    page.add_css_class("okp-settings-page");

    let summary = settings_section("Audio");
    summary.append(&settings_value_row(
        "Current track",
        &selected_track_summary(&state, TrackKind::Audio),
    ));
    summary.append(&settings_volume_row(Rc::clone(&state)));
    let audio_delay = audio_delay_adjustment_row(read_audio_delay(&state), &state, &status_toast);
    audio_delay.add_css_class("okp-settings-audio-delay-row");
    summary.append(&audio_delay);
    summary.append(&settings_audio_normalization_row(
        Rc::clone(&state),
        Rc::clone(&status_toast),
    ));
    summary.append(&settings_surround_downmix_row(
        Rc::clone(&state),
        Rc::clone(&status_toast),
    ));
    summary.append(&settings_audio_language_row(&state, &status_toast));
    page.append(&summary);
    page.append(&settings_audio_device_section(
        Rc::clone(&state),
        Rc::clone(&status_toast),
    ));
    page.append(&settings_audio_track_section(state, status_toast));

    page
}

fn settings_audio_language_row(
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &Rc<StatusToast>,
) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row.add_css_class("okp-settings-row");
    let labels = gtk::Box::new(gtk::Orientation::Vertical, 2);
    labels.set_hexpand(true);
    let label = gtk::Label::new(Some("Preferred language"));
    label.set_xalign(0.0);
    labels.append(&label);
    let detail = gtk::Label::new(Some("ISO code, such as en or jpn. Applies to new files."));
    detail.set_xalign(0.0);
    detail.set_wrap(true);
    detail.add_css_class("dim-label");
    labels.append(&detail);
    row.append(&labels);

    let entry = gtk::Entry::builder()
        .placeholder_text("Automatic")
        .text(state.borrow().settings.preferred_audio_language())
        .width_chars(12)
        .valign(gtk::Align::Center)
        .build();
    entry.update_property(&[gtk::accessible::Property::Label("Preferred audio language")]);
    let state = Rc::clone(state);
    let status_toast = Rc::clone(status_toast);
    entry.connect_activate(move |entry| {
        let mut player = state.borrow_mut();
        let language = entry.text().to_string();
        if language == player.settings.preferred_audio_language() {
            return;
        }
        let action = AudioSettingsAction::SetLanguage { language };
        edit_audio_settings(&mut player, &action, &status_toast);
        entry.set_text(&player.settings.preferred_audio_language());
    });
    let focus = gtk::EventControllerFocus::new();
    focus.connect_leave(|focus| {
        if let Some(entry) = focus.widget().and_downcast::<gtk::Entry>() {
            entry.emit_activate();
        }
    });
    entry.add_controller(focus);
    row.append(&entry);
    row
}

pub(crate) fn settings_screenshot_section(
    parent: &gtk::Window,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let section = settings_section("Screenshots");

    let format_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    format_row.add_css_class("okp-settings-row");
    let format_label = gtk::Label::new(Some("Format"));
    format_label.add_css_class("okp-info-label");
    format_label.set_xalign(0.0);
    format_label.set_hexpand(true);
    format_row.append(&format_label);

    let selected_format = state.borrow().settings.screenshot_format();
    let format_buttons = Rc::new(RefCell::new(Vec::<(
        gtk::Button,
        okp_core::settings::ScreenshotFormat,
    )>::new()));
    let format_group = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    format_group.add_css_class("okp-settings-stepper-group");
    for format in okp_core::settings::ScreenshotFormat::ALL {
        let button = gtk::Button::with_label(format.label());
        button.add_css_class("okp-settings-button");
        button.add_css_class("okp-screenshot-format-button");
        if format == selected_format {
            button.add_css_class("is-selected");
        }
        let button_state = Rc::clone(&state);
        let button_toast = Rc::clone(&status_toast);
        let buttons = Rc::clone(&format_buttons);
        button.connect_clicked(move |_| {
            let saved = {
                let mut state = button_state.borrow_mut();
                state.settings.set_screenshot_format(format);
                save_settings_or_toast(&mut state, &button_toast)
            };
            for (button, button_format) in buttons.borrow().iter() {
                if *button_format == format {
                    button.add_css_class("is-selected");
                } else {
                    button.remove_css_class("is-selected");
                }
            }
            if saved {
                button_toast.show(&format!("Screenshot format: {}", format.label()));
            }
        });
        format_group.append(&button);
        format_buttons.borrow_mut().push((button, format));
    }
    format_row.append(&format_group);
    section.append(&format_row);

    let configured_directory = state.borrow().settings.screenshot_directory();
    let displayed_directory = configured_directory
        .clone()
        .unwrap_or_else(okp_core::screenshot::default_screenshot_dir);
    let (directory_row, directory_label) =
        settings_value_row_with_label("Save folder", &displayed_directory.to_string_lossy());

    let reset = gtk::Button::with_label("Default");
    reset.add_css_class("okp-settings-button");
    reset.set_sensitive(configured_directory.is_some());

    let choose = gtk::Button::with_label("Choose...");
    choose.add_css_class("okp-settings-button");
    let choose_parent = parent.clone();
    let choose_state = Rc::clone(&state);
    let choose_toast = Rc::clone(&status_toast);
    let choose_label = directory_label.clone();
    let choose_reset = reset.clone();
    choose.connect_clicked(move |_| {
        open_screenshot_folder_dialog(
            &choose_parent,
            Rc::clone(&choose_state),
            Rc::clone(&choose_toast),
            choose_label.clone(),
            choose_reset.clone(),
        );
    });
    directory_row.append(&choose);

    let reset_state = state;
    let reset_toast = status_toast;
    let reset_label = directory_label;
    reset.connect_clicked(move |button| {
        let default_directory = okp_core::screenshot::default_screenshot_dir();
        let saved = {
            let mut state = reset_state.borrow_mut();
            state.settings.set_screenshot_directory(None);
            save_settings_or_toast(&mut state, &reset_toast)
        };
        reset_label.set_text(&default_directory.to_string_lossy());
        button.set_sensitive(false);
        if saved {
            reset_toast.show("Screenshot folder reset");
        }
    });
    directory_row.append(&reset);
    section.append(&directory_row);

    section
}

#[allow(deprecated)]
fn open_screenshot_folder_dialog(
    parent: &gtk::Window,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    directory_label: gtk::Label,
    reset_button: gtk::Button,
) {
    let dialog = gtk::FileChooserDialog::new(
        Some("Choose screenshot folder"),
        Some(parent),
        gtk::FileChooserAction::SelectFolder,
        &[
            ("Cancel", gtk::ResponseType::Cancel),
            ("Choose", gtk::ResponseType::Accept),
        ],
    );
    dialog.set_modal(true);
    window_frame::native_title(&dialog);
    let current = state
        .borrow()
        .settings
        .screenshot_directory()
        .unwrap_or_else(okp_core::screenshot::default_screenshot_dir);
    let _ = dialog.set_current_folder(Some(&gtk::gio::File::for_path(current)));

    dialog.connect_response(move |dialog, response| {
        if response == gtk::ResponseType::Accept
            && let Some(path) = dialog.file().and_then(|file| file.path())
        {
            let (accepted, saved) = {
                let mut state = state.borrow_mut();
                let accepted = state.settings.set_screenshot_directory(Some(&path));
                let saved = accepted && save_settings_or_toast(&mut state, &status_toast);
                (accepted, saved)
            };
            if accepted {
                directory_label.set_text(&path.to_string_lossy());
                reset_button.set_sensitive(true);
                if saved {
                    status_toast.show("Screenshot folder updated");
                }
            } else {
                status_toast.show("Choose an absolute local folder");
            }
        }
        dialog.close();
    });
    dialog.present();
}

pub(crate) fn settings_resume_row(
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let active = state.borrow().settings.resume_enabled();
    settings_playback_switch_row(
        "Resume playback",
        "Reopen files at the saved position, skipping the opening and the final stretch.",
        active,
        state,
        status_toast,
        |state, enabled| state.settings.set_resume_enabled(enabled),
        "Resume playback",
    )
}

pub(crate) fn settings_auto_advance_row(
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let active = state.borrow().playlist.list().auto_advance();
    settings_playback_switch_row(
        "Auto-advance",
        "Continue to the next item in the folder or playlist when a file ends.",
        active,
        state,
        status_toast,
        |state, enabled| {
            crate::queue_resume::change_play_mode(state, |queue| {
                queue.set_auto_advance(enabled);
            });
            state.settings.set_auto_advance_enabled(enabled);
        },
        "Auto-advance",
    )
}

pub(crate) fn settings_shuffle_row(
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let active = state.borrow().playlist.list().shuffle();
    settings_playback_switch_row(
        "Shuffle default",
        "Start folders and playlists in shuffled order, without immediate repeats.",
        active,
        state,
        status_toast,
        |state, enabled| {
            crate::queue_resume::change_play_mode(state, |queue| {
                queue.set_shuffle(enabled);
            });
            state.settings.set_shuffle_enabled(enabled);
        },
        "Shuffle",
    )
}

pub(crate) use okp_core::gapless::gapless_setting_state;

pub(crate) fn settings_gapless_row(
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let setting = gapless_setting_state(
        state
            .borrow()
            .settings
            .gapless_enabled(LINUX_GAPLESS_CAPABILITY),
        LINUX_GAPLESS_CAPABILITY,
    );
    eprintln!(
        "playback capability: gapless={}",
        if setting.can_toggle {
            "available"
        } else {
            "deferred"
        }
    );

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row.add_css_class("okp-settings-switch-row");

    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.set_hexpand(true);
    let label = gtk::Label::new(Some("Gapless playback"));
    label.add_css_class("okp-info-label");
    label.set_xalign(0.0);
    text.append(&label);
    let detail = gtk::Label::new(Some(setting.detail));
    detail.add_css_class("okp-update-status");
    detail.set_xalign(0.0);
    detail.set_width_chars(1);
    detail.set_max_width_chars(50);
    detail.set_wrap(true);
    text.append(&detail);
    row.append(&text);

    let button = gtk::Button::with_label(setting.action_label);
    button.add_css_class("okp-settings-button");
    button.set_valign(gtk::Align::Center);
    button.set_sensitive(setting.can_toggle);
    let button_state = Rc::clone(&state);
    let button_toast = Rc::clone(&status_toast);
    button.connect_clicked(move |button| {
        let current = gapless_setting_state(
            button_state
                .borrow()
                .settings
                .gapless_enabled(LINUX_GAPLESS_CAPABILITY),
            LINUX_GAPLESS_CAPABILITY,
        );
        if !current.can_toggle {
            return;
        }
        let enabled = !current.enabled;
        {
            let mut state = button_state.borrow_mut();
            if !state
                .settings
                .set_gapless_enabled(LINUX_GAPLESS_CAPABILITY, enabled)
            {
                return;
            }
            save_settings_or_toast(&mut state, &button_toast);
        }
        button.set_label(if enabled { "Turn off" } else { "Turn on" });
        button_toast.show(if enabled {
            "Gapless playback on"
        } else {
            "Gapless playback off"
        });
    });
    row.append(&button);

    row
}

pub(crate) fn settings_playback_switch_row<F>(
    title: &str,
    detail: &str,
    active: bool,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    apply: F,
    toast_subject: &'static str,
) -> gtk::Box
where
    F: Fn(&mut PlayerState, bool) + 'static,
{
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row.add_css_class("okp-settings-switch-row");

    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.set_hexpand(true);
    let label = gtk::Label::new(Some(title));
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

    let toggle = settings_switch_button(active, title);
    let toggle_state = Rc::clone(&state);
    let toggle_toast = Rc::clone(&status_toast);
    toggle.connect_clicked(move |button| {
        let enabled = !button.has_css_class("is-active");
        set_settings_switch_active(button, enabled);
        {
            let mut state = toggle_state.borrow_mut();
            apply(&mut state, enabled);
            save_settings_or_toast(&mut state, &toggle_toast);
        }
        toggle_toast.show(&format!(
            "{toast_subject} {}",
            if enabled { "on" } else { "off" }
        ));
    });
    row.append(&toggle);

    row
}

pub(crate) fn settings_repeat_row(
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row.add_css_class("okp-settings-switch-row");

    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.set_hexpand(true);
    let label = gtk::Label::new(Some("Repeat default"));
    label.add_css_class("okp-info-label");
    label.set_xalign(0.0);
    text.append(&label);
    let detail = gtk::Label::new(Some(
        "Choose how folders and playlists repeat when they reach the end.",
    ));
    detail.add_css_class("okp-update-status");
    detail.set_xalign(0.0);
    detail.set_width_chars(1);
    detail.set_max_width_chars(50);
    detail.set_wrap(true);
    text.append(&detail);
    row.append(&text);

    let current = state.borrow().playlist.list().repeat();

    let button = gtk::Button::with_label(repeat_mode_label(current));
    button.add_css_class("okp-settings-button");
    button.set_valign(gtk::Align::Center);
    let repeat_state = Rc::clone(&state);
    let repeat_toast = Rc::clone(&status_toast);
    button.connect_clicked(move |button| {
        let mode = {
            let mut state = repeat_state.borrow_mut();
            let mode = state.playlist.list().repeat().cycle();
            crate::queue_resume::change_play_mode(&mut state, |queue| {
                queue.set_repeat(mode);
            });
            state.settings.set_repeat_mode(mode.settings_value());
            save_settings_or_toast(&mut state, &repeat_toast);
            mode
        };
        button.set_label(repeat_mode_label(mode));
        repeat_toast.show(repeat_mode_label(mode));
    });
    row.append(&button);

    row
}

pub(crate) fn save_settings_or_toast(state: &mut PlayerState, status_toast: &StatusToast) -> bool {
    match state.settings.save() {
        Ok(()) => true,
        Err(error) => {
            eprintln!("Failed to save settings: {error}");
            status_toast.show("Could not save settings");
            false
        }
    }
}

pub(crate) fn settings_subtitle_snapshot(
    state: &Rc<RefCell<PlayerState>>,
) -> SettingsSubtitleSnapshot {
    let has_media = has_loaded_media(state);
    let tracks = read_tracks(state)
        .into_iter()
        .filter(|track| track.kind == TrackKind::Subtitle)
        .collect::<Vec<_>>();
    let secondary_id = read_secondary_subtitle_id(state);
    // Exclude the secondary track from the primary readout: mpv reports it as
    // selected too, so `find(selected)` could otherwise name the secondary as
    // the primary when no primary is set (shared core rule).
    let primary = tracks
        .iter()
        .find(|track| {
            okp_core::subtitle_tracks::is_primary_subtitle(track.id, track.selected, secondary_id)
        })
        .map(track_base_label)
        .unwrap_or_else(|| {
            if has_media {
                "Off".to_owned()
            } else {
                "No media loaded".to_owned()
            }
        });
    let secondary = secondary_id
        .and_then(|id| tracks.iter().find(|track| track.id == id))
        .map(track_base_label)
        .unwrap_or_else(|| {
            if has_media {
                "Off".to_owned()
            } else {
                "No media loaded".to_owned()
            }
        });
    let (delay_seconds, _) = read_subtitle_adjustments(state);

    SettingsSubtitleSnapshot {
        has_media,
        primary,
        secondary,
        delay_seconds,
    }
}

pub(crate) fn settings_subtitle_track_section(
    title: &str,
    secondary: bool,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let section = settings_section(title);
    if !has_loaded_media(&state) {
        section.append(&settings_empty_state("No media loaded"));
        return section;
    }

    let tracks = read_tracks(&state)
        .into_iter()
        .filter(|track| track.kind == TrackKind::Subtitle)
        .collect::<Vec<_>>();
    let selected_id = if secondary {
        read_secondary_subtitle_id(&state)
    } else {
        // The primary picker excludes the secondary track so its checkmark never
        // lands on the caption that belongs to the secondary slot.
        let secondary_id = read_secondary_subtitle_id(&state);
        tracks
            .iter()
            .find(|track| {
                okp_core::subtitle_tracks::is_primary_subtitle(
                    track.id,
                    track.selected,
                    secondary_id,
                )
            })
            .map(|track| track.id)
    };
    let buttons = Rc::new(RefCell::new(Vec::<gtk::Button>::new()));

    let off_button = settings_track_button("Off", selected_id.is_none());
    connect_settings_subtitle_track_button(
        &off_button,
        None,
        secondary,
        Rc::clone(&state),
        Rc::clone(&status_toast),
        &buttons,
    );
    buttons.borrow_mut().push(off_button.clone());
    section.append(&off_button);

    if tracks.is_empty() {
        section.append(&settings_empty_state("No subtitle tracks"));
    } else {
        let labels = track_labels(&tracks);
        for (track, label) in tracks.into_iter().zip(labels) {
            let button = settings_track_button(&label, selected_id == Some(track.id));
            connect_settings_subtitle_track_button(
                &button,
                Some(track.id),
                secondary,
                Rc::clone(&state),
                Rc::clone(&status_toast),
                &buttons,
            );
            buttons.borrow_mut().push(button.clone());
            section.append(&button);
        }
    }

    section
}

pub(crate) fn settings_audio_track_section(
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let section = settings_section("Audio Tracks");
    if !has_loaded_media(&state) {
        section.append(&settings_empty_state("No media loaded"));
        return section;
    }

    let tracks = read_tracks(&state)
        .into_iter()
        .filter(|track| track.kind == TrackKind::Audio)
        .collect::<Vec<_>>();
    let selected_id = tracks
        .iter()
        .find(|track| track.selected)
        .map(|track| track.id);
    let buttons = Rc::new(RefCell::new(Vec::<gtk::Button>::new()));

    let off_button = settings_track_button("Off", selected_id.is_none());
    connect_settings_audio_track_button(
        &off_button,
        None,
        Rc::clone(&state),
        Rc::clone(&status_toast),
        &buttons,
    );
    buttons.borrow_mut().push(off_button.clone());
    section.append(&off_button);

    if tracks.is_empty() {
        section.append(&settings_empty_state("No audio tracks"));
    } else {
        let labels = track_labels(&tracks);
        for (track, label) in tracks.into_iter().zip(labels) {
            let button = settings_track_button(&label, selected_id == Some(track.id));
            connect_settings_audio_track_button(
                &button,
                Some(track.id),
                Rc::clone(&state),
                Rc::clone(&status_toast),
                &buttons,
            );
            buttons.borrow_mut().push(button.clone());
            section.append(&button);
        }
    }

    section
}

pub(crate) fn connect_settings_subtitle_track_button(
    button: &gtk::Button,
    track_id: Option<i64>,
    secondary: bool,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    buttons: &Rc<RefCell<Vec<gtk::Button>>>,
) {
    let selected_button = button.clone();
    let buttons = Rc::clone(buttons);
    button.connect_clicked(move |_| {
        let slot = if secondary {
            TrackSlot::SecondarySubtitle
        } else {
            TrackSlot::Subtitle
        };
        if crate::file_choices::pick_track(&state, slot, track_id) {
            mark_settings_track_selected(&buttons, &selected_button);
            status_toast.show("Subtitle track updated");
        }
    });
}

pub(crate) fn connect_settings_audio_track_button(
    button: &gtk::Button,
    track_id: Option<i64>,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    buttons: &Rc<RefCell<Vec<gtk::Button>>>,
) {
    let selected_button = button.clone();
    let buttons = Rc::clone(buttons);
    button.connect_clicked(move |_| {
        if crate::file_choices::pick_track(&state, TrackSlot::Audio, track_id) {
            mark_settings_track_selected(&buttons, &selected_button);
            status_toast.show("Audio track updated");
        }
    });
}

pub(crate) fn connect_settings_audio_device_button(
    button: &gtk::Button,
    device_name: String,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    buttons: &Rc<RefCell<Vec<gtk::Button>>>,
) {
    let selected_button = button.clone();
    let buttons = Rc::clone(buttons);
    button.connect_clicked(move |_| {
        let mut state = state.borrow_mut();
        let action = AudioSettingsAction::SetDevice {
            device: device_name.clone(),
        };
        if edit_audio_settings(&mut state, &action, &status_toast) {
            state.pending_audio_device_restore = None;
            mark_settings_track_selected(&buttons, &selected_button);
            status_toast.show("Audio output updated");
        }
    });
}

pub(crate) fn mark_settings_track_selected(
    buttons: &Rc<RefCell<Vec<gtk::Button>>>,
    selected: &gtk::Button,
) {
    for button in buttons.borrow().iter() {
        button.remove_css_class("is-selected");
    }
    selected.add_css_class("is-selected");
}

pub(crate) fn settings_track_button(text: &str, selected: bool) -> gtk::Button {
    // A device or track name can be long ("HDA Intel PCH, ALC289 Analog/7.1 Surround output
    // to Front, Center, Side, Rear and Woofer speakers"): it wraps instead of holding the
    // window wider than the column it is tiled in.
    let label = gtk::Label::new(Some(text));
    label.set_wrap(true);
    label.set_wrap_mode(pango::WrapMode::WordChar);
    label.set_width_chars(1);
    label.set_justify(gtk::Justification::Center);
    let button = gtk::Button::new();
    button.set_child(Some(&label));
    button.add_css_class("okp-settings-track-row");
    button.set_has_frame(false);
    if selected {
        button.add_css_class("is-selected");
    }
    button
}

pub(crate) fn settings_empty_state(text: &str) -> gtk::Box {
    let block = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    block.add_css_class("okp-empty-state");
    block.set_halign(gtk::Align::Fill);

    let inner = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    inner.set_halign(gtk::Align::Center);
    inner.set_hexpand(true);

    let icon = gtk::Image::from_icon_name("okp-dialog-information-symbolic");
    icon.set_pixel_size(14);
    icon.add_css_class("okp-empty-state-icon");
    inner.append(&icon);

    let label = gtk::Label::new(Some(text));
    label.add_css_class("okp-empty-state-text");
    label.set_xalign(0.0);
    inner.append(&label);

    block.append(&inner);
    block
}

pub(crate) fn selected_track_summary(state: &Rc<RefCell<PlayerState>>, kind: TrackKind) -> String {
    if !has_loaded_media(state) {
        return "No media loaded".to_owned();
    }

    read_tracks(state)
        .into_iter()
        .find(|track| track.kind == kind && track.selected)
        .map(|track| track_label(&track))
        .unwrap_or_else(|| "Off".to_owned())
}

pub(crate) fn settings_volume_row(state: Rc<RefCell<PlayerState>>) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Vertical, 8);
    row.add_css_class("okp-settings-row");

    let header = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let label = gtk::Label::new(Some("Volume"));
    label.add_css_class("okp-info-label");
    label.set_xalign(0.0);
    label.set_hexpand(true);

    let current_volume = state.borrow().settings.volume();
    let value = gtk::Label::new(Some(&format!("{current_volume:.0}%")));
    value.add_css_class("okp-info-value");
    value.set_xalign(1.0);
    header.append(&label);
    header.append(&value);
    row.append(&header);

    let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 130.0, 1.0);
    scale.set_draw_value(false);
    scale.set_value(current_volume);
    scale.add_css_class("okp-settings-scale");

    // Like the player's own volume control, the number appears only while the row is
    // pointed at, the slider has keyboard focus or the level is changing.
    value.set_opacity(0.0);
    let readout = VolumeReadoutVisibility::new(&value);
    let motion = gtk::EventControllerMotion::new();
    {
        let readout = Rc::clone(&readout);
        motion.connect_enter(move |_, _, _| readout.set_hovered(true));
    }
    {
        let readout = Rc::clone(&readout);
        motion.connect_leave(move |_| readout.set_hovered(false));
    }
    row.add_controller(motion);
    let focus = gtk::EventControllerFocus::new();
    {
        let readout = Rc::clone(&readout);
        focus.connect_enter(move |_| readout.set_focused(true));
    }
    {
        let readout = Rc::clone(&readout);
        focus.connect_leave(move |_| readout.set_focused(false));
    }
    scale.add_controller(focus);

    let value_label = value.clone();
    scale.connect_change_value(move |_, _, volume| {
        value_label.set_text(&format!("{volume:.0}%"));
        readout.pulse();
        set_volume_from_ui(&state, volume);
        glib::Propagation::Proceed
    });
    row.append(&scale);

    row
}

/// When the Settings volume number shows: hover, focus, or for a moment after a change.
struct VolumeReadoutVisibility {
    value: gtk::Label,
    hovered: Cell<bool>,
    focused: Cell<bool>,
    hide: RefCell<Option<glib::SourceId>>,
}

impl VolumeReadoutVisibility {
    fn new(value: &gtk::Label) -> Rc<Self> {
        Rc::new(Self {
            value: value.clone(),
            hovered: Cell::new(false),
            focused: Cell::new(false),
            hide: RefCell::new(None),
        })
    }

    fn set_hovered(self: &Rc<Self>, hovered: bool) {
        self.hovered.set(hovered);
        self.sync(false);
    }

    fn set_focused(self: &Rc<Self>, focused: bool) {
        self.focused.set(focused);
        self.sync(false);
    }

    fn pulse(self: &Rc<Self>) {
        self.sync(true);
    }

    fn sync(self: &Rc<Self>, changed: bool) {
        if let Some(source) = self.hide.borrow_mut().take() {
            source.remove();
        }
        let held = self.hovered.get() || self.focused.get();
        self.value
            .set_opacity(if held || changed { 1.0 } else { 0.0 });
        if changed && !held {
            let me = Rc::downgrade(self);
            *self.hide.borrow_mut() = Some(glib::timeout_add_local_once(
                Duration::from_millis(1200),
                move || {
                    if let Some(me) = me.upgrade() {
                        me.hide.borrow_mut().take();
                        if !me.hovered.get() && !me.focused.get() {
                            me.value.set_opacity(0.0);
                        }
                    }
                },
            ));
        }
    }
}

pub(crate) fn settings_audio_normalization_row(
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let active = state.borrow().settings.audio_normalization_enabled();
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row.add_css_class("okp-settings-switch-row");

    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.set_hexpand(true);
    let label = gtk::Label::new(Some("Loudness normalization"));
    label.add_css_class("okp-info-label");
    label.set_xalign(0.0);
    text.append(&label);
    let detail = gtk::Label::new(Some(
        "Night mode: smooths quiet dialogue and loud effects using mpv dynaudnorm.",
    ));
    detail.add_css_class("okp-update-status");
    detail.set_xalign(0.0);
    detail.set_width_chars(1);
    detail.set_max_width_chars(50);
    detail.set_wrap(true);
    text.append(&detail);
    row.append(&text);

    let toggle = settings_switch_button(active, "Loudness normalization");
    let toggle_state = Rc::clone(&state);
    let toggle_toast = Rc::clone(&status_toast);
    toggle.connect_clicked(move |button| {
        let enabled = !button.has_css_class("is-active");
        let action = AudioSettingsAction::SetNormalization { enabled };
        if edit_audio_settings(&mut toggle_state.borrow_mut(), &action, &toggle_toast) {
            set_settings_switch_active(button, enabled);
            toggle_toast.show(if enabled {
                "Loudness normalization on"
            } else {
                "Loudness normalization off"
            });
        }
    });
    row.append(&toggle);

    row
}

pub(crate) fn settings_surround_downmix_row(
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let active = state.borrow().settings.downmix_surround_to_stereo_enabled();
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row.add_css_class("okp-settings-switch-row");

    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.set_hexpand(true);
    let label = gtk::Label::new(Some("Downmix surround to stereo"));
    label.add_css_class("okp-info-label");
    label.set_xalign(0.0);
    text.append(&label);
    let detail = gtk::Label::new(Some(
        "Mixes 5.1 and 7.1 sources to two-channel output; stereo sources stay stereo.",
    ));
    detail.add_css_class("okp-update-status");
    detail.set_xalign(0.0);
    detail.set_width_chars(1);
    detail.set_max_width_chars(50);
    detail.set_wrap(true);
    text.append(&detail);
    row.append(&text);

    let toggle = settings_switch_button(active, "Downmix surround to stereo");
    let toggle_state = Rc::clone(&state);
    let toggle_toast = Rc::clone(&status_toast);
    toggle.connect_clicked(move |button| {
        let enabled = !button.has_css_class("is-active");
        let action = AudioSettingsAction::SetDownmix { enabled };
        if edit_audio_settings(&mut toggle_state.borrow_mut(), &action, &toggle_toast) {
            set_settings_switch_active(button, enabled);
            toggle_toast.show(if enabled {
                "Surround downmix: stereo"
            } else {
                "Surround downmix: automatic"
            });
        }
    });
    row.append(&toggle);

    row
}

fn edit_audio_settings(
    state: &mut PlayerState,
    action: &AudioSettingsAction,
    status_toast: &StatusToast,
) -> bool {
    let PlayerState { mpv, settings, .. } = state;
    match edit_mpv_audio_settings(settings, mpv.as_ref(), action) {
        okp_session::protocol::DispatchResult::Applied {} => {
            if matches!(action, AudioSettingsAction::SetLanguage { .. }) {
                let language = settings.preferred_audio_language();
                state.url_resolver.set_youtube_audio_language(&language);
            }
            true
        }
        okp_session::protocol::DispatchResult::Rejected { message, .. } => {
            status_toast.show(&message);
            false
        }
        _ => false,
    }
}

pub(crate) fn settings_audio_device_section(
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let section = settings_section("Output Device");
    let devices = output_devices(state.borrow().mpv.as_ref());
    if devices.is_empty() {
        section.append(&settings_empty_state("Audio engine not ready"));
        return section;
    }

    let buttons = Rc::new(RefCell::new(Vec::<gtk::Button>::new()));
    for device in devices {
        let button = settings_track_button(&device.label, device.selected);
        connect_settings_audio_device_button(
            &button,
            device.name,
            Rc::clone(&state),
            Rc::clone(&status_toast),
            &buttons,
        );
        buttons.borrow_mut().push(button.clone());
        section.append(&button);
    }

    section
}

pub(crate) fn settings_video_adjustment_row(
    adjustment: PictureAdjustment,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Vertical, 8);
    row.add_css_class("okp-settings-row");

    let header = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let label = gtk::Label::new(Some(match adjustment {
        PictureAdjustment::Brightness => "Brightness",
        PictureAdjustment::Contrast => "Contrast",
        PictureAdjustment::Saturation => "Saturation",
        PictureAdjustment::Gamma => "Gamma",
    }));
    label.add_css_class("okp-info-label");
    label.set_xalign(0.0);
    label.set_hexpand(true);

    let view = video_settings_view(&state.borrow());
    let current = adjustment.value(view.adjustments);
    let value = gtk::Label::new(Some(&format_video_adjustment(current)));
    value.add_css_class("okp-info-value");
    value.set_xalign(1.0);

    let reset = gtk::Button::with_label("Reset");
    reset.add_css_class("okp-settings-button");

    header.append(&label);
    header.append(&value);
    header.append(&reset);
    row.append(&header);

    let scale = gtk::Scale::with_range(
        gtk::Orientation::Horizontal,
        view.adjustment_minimum,
        view.adjustment_maximum,
        1.0,
    );
    scale.set_draw_value(false);
    scale.set_value(current);
    scale.add_css_class("okp-settings-scale");

    let value_label = value.clone();
    let slider_state = Rc::clone(&state);
    let slider_toast = Rc::clone(&status_toast);
    scale.connect_change_value(move |_, _, raw_value| {
        if let Some(value) = set_video_adjustment_from_ui(
            &slider_state,
            adjustment,
            raw_value.round(),
            &slider_toast,
        ) {
            value_label.set_text(&format_video_adjustment(value));
            glib::Propagation::Proceed
        } else {
            glib::Propagation::Stop
        }
    });

    let reset_scale = scale.clone();
    let reset_state = Rc::clone(&state);
    let reset_toast = Rc::clone(&status_toast);
    let reset_value = value.clone();
    reset.connect_clicked(move |_| {
        if let Some(value) =
            set_video_adjustment_from_ui(&reset_state, adjustment, 0.0, &reset_toast)
        {
            reset_scale.set_value(value);
            reset_value.set_text(&format_video_adjustment(value));
        }
    });

    row.append(&scale);
    row
}

fn video_settings_policy(state: &PlayerState) -> DecoderPolicy {
    DecoderPolicy::new(
        okp_core::app::Platform::Linux,
        state.renderer_mode.mpv_hwdec_override(),
        &configured_raw_mpv_options(&state.settings),
    )
}

fn video_settings_view(state: &PlayerState) -> video::VideoSettingsView {
    video_settings_policy(state).view(Some(&state.settings), &VideoSignal::default())
}

fn apply_video_settings_edit(
    state: &mut PlayerState,
    edit: VideoSettingsEdit,
) -> Result<(), String> {
    let policy = video_settings_policy(state);
    let PlayerState {
        settings,
        mpv,
        hwdec_guard,
        ..
    } = state;
    let outcome = policy.edit(settings, edit, |resolved| {
        match resolved {
            VideoEngineEdit::HardwareDecoder(plan) => {
                if let Some(mpv) = mpv {
                    mpv.set_hwdec(&plan.value)
                        .map_err(|error| error.to_string())?;
                }
                *hwdec_guard = Some(HwdecGuard::new(plan.source));
            }
            VideoEngineEdit::PictureAdjustment(adjustment, value) => {
                if let Some(mpv) = mpv {
                    mpv.set_picture_adjustment(adjustment, value)
                        .map_err(|error| error.to_string())?;
                }
            }
        }
        Ok(())
    });
    match outcome.result {
        okp_session::protocol::DispatchResult::Rejected { message, .. } => Err(message),
        _ => Ok(()),
    }
}

fn set_video_adjustment_from_ui(
    state: &Rc<RefCell<PlayerState>>,
    adjustment: PictureAdjustment,
    value: f64,
    status_toast: &StatusToast,
) -> Option<f64> {
    match set_picture_adjustment(&mut state.borrow_mut(), adjustment, value) {
        Ok(value) => Some(value),
        Err(message) => {
            eprintln!("Failed to update video adjustment: {message}");
            status_toast.show("Could not update video adjustment");
            None
        }
    }
}

/// One step of a picture slider: seen at once, and saved when the slider rests.
pub(crate) fn set_picture_adjustment(
    state: &mut PlayerState,
    adjustment: PictureAdjustment,
    value: f64,
) -> Result<f64, String> {
    let value = adjustment.normalize(value).ok_or("not a number")?;
    if let Some(mpv) = &state.mpv {
        mpv.set_picture_adjustment(adjustment, value)
            .map_err(|error| error.to_string())?;
    }
    state.settings.set_picture_adjustment(adjustment, value);
    save_settings_soon(state, true);
    Ok(adjustment.value(state.settings.video_adjustments()))
}

pub(crate) fn format_video_adjustment(value: f64) -> String {
    if value > 0.0 {
        format!("+{value:.0}")
    } else {
        format!("{value:.0}")
    }
}

pub(crate) fn settings_hwdec_row(
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row.add_css_class("okp-settings-switch-row");

    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.set_hexpand(true);

    let label = gtk::Label::new(Some("Hardware decode"));
    label.add_css_class("okp-info-label");
    label.set_xalign(0.0);
    text.append(&label);

    let detail = gtk::Label::new(Some(
        "Decode on the GPU when the driver stack supports it without copying frames back.",
    ));
    detail.add_css_class("okp-update-status");
    detail.set_xalign(0.0);
    detail.set_width_chars(1);
    detail.set_max_width_chars(50);
    detail.set_wrap(true);
    text.append(&detail);
    row.append(&text);

    let view = video_settings_view(&state.borrow());
    let enabled = view.hardware_decode_enabled;

    let toggle = settings_switch_button(enabled, "Hardware decode");
    toggle.set_sensitive(view.hardware_decode_editable);
    let switch_state = Rc::clone(&state);
    let switch_toast = Rc::clone(&status_toast);
    toggle.connect_clicked(move |button| {
        let enabled = !button.has_css_class("is-active");
        let edit = VideoSettingsEdit::SetHardwareDecode { enabled };
        if let Err(message) = apply_video_settings_edit(&mut switch_state.borrow_mut(), edit) {
            eprintln!("Failed to update hardware decode: {message}");
            switch_toast.show("Could not update hardware decode");
            return;
        }

        set_settings_switch_active(button, enabled);
        switch_toast.show(if enabled {
            "Hardware decode on"
        } else {
            "Hardware decode off"
        });
    });
    row.append(&toggle);

    row
}

pub(crate) fn settings_hdr_handling_row() -> gtk::Box {
    let handling = video::HDR_HANDLING;
    eprintln!(
        "video capability: hdr={} controls={}",
        handling.key(),
        if handling.controls_available() {
            "available"
        } else {
            "unavailable"
        }
    );

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row.add_css_class("okp-settings-switch-row");

    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.set_hexpand(true);

    let label = gtk::Label::new(Some("HDR handling"));
    label.add_css_class("okp-info-label");
    label.set_xalign(0.0);
    text.append(&label);

    let detail = gtk::Label::new(Some(handling.detail()));
    detail.add_css_class("okp-update-status");
    detail.set_xalign(0.0);
    detail.set_width_chars(1);
    detail.set_max_width_chars(50);
    detail.set_wrap(true);
    text.append(&detail);
    row.append(&text);

    let state_label = gtk::Label::new(Some(handling.settings_label()));
    state_label.add_css_class("okp-settings-value");
    state_label.set_valign(gtk::Align::Center);
    row.append(&state_label);

    row
}

pub(crate) fn settings_shortcuts_section(
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.append(&settings_shortcut_editor_section(state, status_toast));
    content
}

pub(crate) fn settings_shortcut_editor_section(
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let section = settings_section("Keyboard Shortcuts");
    let rows = Rc::new(RefCell::new(Vec::<Rc<ShortcutEditorRow>>::new()));
    let bindings = {
        let mut state = state.borrow_mut();
        state.shortcuts_shown = state.settings.raw_keybindings_config().to_owned();
        state.shortcuts_unknown = resolved_shortcut_bindings(&state.settings).is_err();
        shortcut_editor_initial_bindings(&state.settings)
    };

    let search = gtk::Entry::new();
    search.add_css_class("okp-shortcuts-search");
    search.set_placeholder_text(Some("Search"));
    section.append(&search);

    let status = gtk::Label::new(Some("Ready"));
    status.add_css_class("okp-update-status");
    status.set_xalign(0.0);
    status.set_width_chars(1);
    status.set_max_width_chars(58);
    status.set_wrap(true);

    let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
    list.add_css_class("okp-shortcuts-list");

    for action in shortcuts::SHORTCUT_ACTIONS {
        let mut current_chords = shortcuts::chords_for_action(&bindings, *action).into_iter();
        let primary_chord = current_chords
            .next()
            .unwrap_or_else(|| shortcuts::default_chord_for_action(*action));
        let secondary_chord = current_chords.next();
        let row = shortcut_editor_row(
            *action,
            primary_chord,
            secondary_chord,
            Rc::clone(&rows),
            Rc::clone(&state),
            Rc::clone(&status_toast),
            status.clone(),
        );
        list.append(&row.container);
        rows.borrow_mut().push(row);
    }
    section.append(&list);

    section.append(&status);

    let search_rows = Rc::clone(&rows);
    search.connect_changed(move |entry| {
        let query = entry.text().trim().to_ascii_lowercase();
        for row in search_rows.borrow().iter() {
            let visible = query.is_empty()
                || row.action.label().to_ascii_lowercase().contains(&query)
                || row.action.id().contains(&query)
                || row
                    .primary_chord
                    .borrow()
                    .label()
                    .to_ascii_lowercase()
                    .contains(&query)
                || row
                    .secondary_chord
                    .borrow()
                    .as_ref()
                    .map(ShortcutChord::label)
                    .is_some_and(|label| label.to_ascii_lowercase().contains(&query));
            row.container.set_visible(visible);
        }
    });

    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions.add_css_class("okp-settings-action-row");
    actions.set_halign(gtk::Align::End);

    let reset = gtk::Button::with_label("Reset All");
    reset.add_css_class("okp-settings-button");
    let reset_rows = Rc::clone(&rows);
    let reset_state = state;
    let reset_toast = status_toast;
    let reset_status = status;
    reset.connect_clicked(move |button| {
        let rows = Rc::clone(&reset_rows);
        let state = Rc::clone(&reset_state);
        let status_toast = Rc::clone(&reset_toast);
        let status = reset_status.clone();
        open_question_dialog(
            button.root().and_downcast::<gtk::Window>().as_ref(),
            "Reset all shortcuts?",
            Some("Every shortcut goes back to its default."),
            &[
                ("Cancel", gtk::ResponseType::Cancel),
                ("Reset All", gtk::ResponseType::Accept),
            ],
            gtk::ResponseType::Cancel,
            move |answer| {
                if answer == gtk::ResponseType::Accept {
                    reset_all_shortcuts(&rows, &state, &status, &status_toast);
                }
            },
        );
    });
    actions.append(&reset);

    section.append(&actions);
    section
}

fn reset_all_shortcuts(
    rows: &Rc<RefCell<Vec<Rc<ShortcutEditorRow>>>>,
    state: &Rc<RefCell<PlayerState>>,
    status: &gtk::Label,
    status_toast: &StatusToast,
) {
    shortcut_editor_clear_capture(&rows.borrow());
    shortcut_editor_clear_conflicts(&rows.borrow());
    for row in rows.borrow().iter() {
        *row.primary_chord.borrow_mut() = row.default_chord.clone();
        *row.secondary_chord.borrow_mut() = None;
        shortcut_editor_refresh_row(row);
    }
    // The viewer was asked, so lines that this player does not know may go as well.
    state.borrow_mut().shortcuts_unknown = false;
    save_shortcut_editor_rows(rows, state, status, status_toast, "All shortcuts reset");
}

pub(crate) fn shortcut_editor_row(
    action: ShortcutAction,
    primary_chord: ShortcutChord,
    secondary_chord: Option<ShortcutChord>,
    rows: Rc<RefCell<Vec<Rc<ShortcutEditorRow>>>>,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    status: gtk::Label,
) -> Rc<ShortcutEditorRow> {
    let default_chord = shortcuts::default_chord_for_action(action);
    let container = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    container.add_css_class("okp-shortcut-row");

    let text = gtk::Box::new(gtk::Orientation::Vertical, 1);
    text.set_hexpand(true);

    let title = gtk::Label::new(Some(action.label()));
    title.add_css_class("okp-shortcut-action-title");
    title.set_xalign(0.0);
    text.append(&title);

    let subtitle = gtk::Label::new(Some(action.id()));
    subtitle.add_css_class("okp-shortcut-action-id");
    subtitle.set_xalign(0.0);
    text.append(&subtitle);
    container.append(&text);

    let badge = gtk::Label::new(Some("CUSTOM"));
    badge.add_css_class("okp-shortcut-badge");
    badge.set_valign(gtk::Align::Center);
    container.append(&badge);

    let primary_chip = gtk::Button::new();
    primary_chip.add_css_class("okp-shortcut-chip");
    primary_chip.set_has_frame(false);
    primary_chip.set_focus_on_click(true);
    primary_chip.set_tooltip_text(Some("Change primary shortcut"));
    let primary_chip_label = gtk::Label::new(None);
    primary_chip_label.add_css_class("okp-shortcut-chip-label");
    primary_chip.set_child(Some(&primary_chip_label));
    container.append(&primary_chip);

    let secondary_chip = gtk::Button::new();
    secondary_chip.add_css_class("okp-shortcut-chip");
    secondary_chip.add_css_class("is-secondary");
    secondary_chip.set_has_frame(false);
    secondary_chip.set_focus_on_click(true);
    secondary_chip.set_tooltip_text(Some("Add secondary shortcut"));
    let secondary_chip_label = gtk::Label::new(None);
    secondary_chip_label.add_css_class("okp-shortcut-chip-label");
    secondary_chip.set_child(Some(&secondary_chip_label));
    container.append(&secondary_chip);

    let reset = gtk::Button::with_label("Reset");
    reset.add_css_class("okp-shortcut-reset");
    reset.set_has_frame(false);
    reset.set_valign(gtk::Align::Center);
    container.append(&reset);

    let row = Rc::new(ShortcutEditorRow {
        action,
        default_chord,
        primary_chord: RefCell::new(primary_chord),
        secondary_chord: RefCell::new(secondary_chord),
        container,
        primary_chip,
        primary_chip_label,
        secondary_chip,
        secondary_chip_label,
        badge,
        reset,
    });
    shortcut_editor_refresh_row(&row);

    connect_shortcut_editor_chip(
        &row,
        ShortcutSlot::Primary,
        Rc::clone(&rows),
        Rc::clone(&state),
        Rc::clone(&status_toast),
        status.clone(),
    );
    connect_shortcut_editor_chip(
        &row,
        ShortcutSlot::Secondary,
        Rc::clone(&rows),
        Rc::clone(&state),
        Rc::clone(&status_toast),
        status.clone(),
    );

    let reset_row = Rc::clone(&row);
    let reset_rows = rows;
    let reset_state = state;
    let reset_toast = status_toast;
    let reset_status = status;
    row.reset.connect_clicked(move |_| {
        shortcut_editor_clear_capture(&reset_rows.borrow());
        shortcut_editor_clear_conflicts(&reset_rows.borrow());
        *reset_row.primary_chord.borrow_mut() = reset_row.default_chord.clone();
        *reset_row.secondary_chord.borrow_mut() = None;
        shortcut_editor_refresh_row(&reset_row);
        save_shortcut_editor_rows(
            &reset_rows,
            &reset_state,
            &reset_status,
            &reset_toast,
            "Shortcut reset",
        );
    });

    row
}

pub(crate) fn connect_shortcut_editor_chip(
    row: &Rc<ShortcutEditorRow>,
    slot: ShortcutSlot,
    rows: Rc<RefCell<Vec<Rc<ShortcutEditorRow>>>>,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    status: gtk::Label,
) {
    let chip = shortcut_editor_chip_for(row, slot);
    let chip_row = Rc::clone(row);
    let chip_rows = Rc::clone(&rows);
    let chip_status = status.clone();
    chip.connect_clicked(move |button| {
        shortcut_editor_clear_capture(&chip_rows.borrow());
        shortcut_editor_clear_conflicts(&chip_rows.borrow());
        button.add_css_class("is-capturing");
        shortcut_editor_chip_label_for(&chip_row, slot).set_text("Press keys");
        chip_status.set_text(&format!("Recording {}", chip_row.action.label()));
        button.grab_focus();
    });

    let key_row = Rc::clone(row);
    let key_rows = rows;
    let key_state = state;
    let key_toast = status_toast;
    let key_status = status;
    let key_chip = shortcut_editor_chip_for(row, slot);
    let key_controller = gtk::EventControllerKey::new();
    key_controller.connect_key_pressed(move |controller, key, keycode, modifiers| {
        if !key_chip.has_css_class("is-capturing") {
            return glib::Propagation::Proceed;
        }

        let chord = match key_press(controller, key, keycode, modifiers).chord() {
            Ok(chord) => chord,
            Err(message) => {
                key_status.set_text(message);
                return glib::Propagation::Stop;
            }
        };

        if let Some(conflict) =
            shortcut_editor_conflict(&key_rows.borrow(), key_row.action, slot, &chord)
        {
            shortcut_editor_mark_conflict(&key_rows.borrow(), key_row.action, conflict);
            key_status.set_text(&format!(
                "{} already uses {}",
                conflict.label(),
                chord.label()
            ));
            key_toast.show("Shortcut conflict");
            return glib::Propagation::Stop;
        }

        shortcut_editor_clear_conflicts(&key_rows.borrow());
        key_chip.remove_css_class("is-capturing");
        shortcut_editor_set_chord(&key_row, slot, chord);
        shortcut_editor_refresh_row(&key_row);
        save_shortcut_editor_rows(
            &key_rows,
            &key_state,
            &key_status,
            &key_toast,
            "Shortcut saved",
        );
        glib::Propagation::Stop
    });
    shortcut_editor_chip_for(row, slot).add_controller(key_controller);
}

pub(crate) fn shortcut_editor_initial_bindings(
    settings: &settings::SettingsStore,
) -> Vec<ShortcutBinding> {
    resolved_shortcut_bindings(settings).unwrap_or_else(|error| {
        eprintln!(
            "Ignoring custom keybindings at line {} while building Settings UI: {}",
            error.line, error.message
        );
        shortcuts::default_bindings()
    })
}

pub(crate) fn shortcut_editor_refresh_row(row: &ShortcutEditorRow) {
    let secondary = row.secondary_chord.borrow().clone();
    let is_custom = *row.primary_chord.borrow() != row.default_chord || secondary.is_some();
    row.primary_chip_label
        .set_text(&row.primary_chord.borrow().label());
    if let Some(chord) = secondary {
        row.secondary_chip_label.set_text(&chord.label());
        row.secondary_chip.remove_css_class("is-empty");
        row.secondary_chip
            .set_tooltip_text(Some("Change secondary shortcut"));
    } else {
        row.secondary_chip_label.set_text("Add");
        row.secondary_chip.add_css_class("is-empty");
        row.secondary_chip
            .set_tooltip_text(Some("Add secondary shortcut"));
    }
    row.badge.set_visible(is_custom);
    row.reset.set_sensitive(is_custom);
}

pub(crate) fn shortcut_editor_clear_capture(rows: &[Rc<ShortcutEditorRow>]) {
    for row in rows {
        let was_capturing = row.primary_chip.has_css_class("is-capturing")
            || row.secondary_chip.has_css_class("is-capturing");
        row.primary_chip.remove_css_class("is-capturing");
        row.secondary_chip.remove_css_class("is-capturing");
        if was_capturing {
            shortcut_editor_refresh_row(row);
        }
    }
}

pub(crate) fn shortcut_editor_clear_conflicts(rows: &[Rc<ShortcutEditorRow>]) {
    for row in rows {
        row.container.remove_css_class("is-conflict");
        row.primary_chip.remove_css_class("is-conflict");
        row.secondary_chip.remove_css_class("is-conflict");
    }
}

pub(crate) fn shortcut_editor_mark_conflict(
    rows: &[Rc<ShortcutEditorRow>],
    left: ShortcutAction,
    right: ShortcutAction,
) {
    shortcut_editor_clear_conflicts(rows);
    for row in rows {
        if row.action == left || row.action == right {
            row.container.add_css_class("is-conflict");
            row.primary_chip.add_css_class("is-conflict");
            row.secondary_chip.add_css_class("is-conflict");
        }
    }
}

pub(crate) fn shortcut_editor_action_chords(
    rows: &[Rc<ShortcutEditorRow>],
) -> Vec<shortcuts::ActionChords> {
    rows.iter()
        .map(|row| shortcuts::ActionChords {
            action: row.action,
            primary: row.primary_chord.borrow().clone(),
            secondary: row.secondary_chord.borrow().clone(),
        })
        .collect()
}

pub(crate) fn shortcut_editor_conflict(
    rows: &[Rc<ShortcutEditorRow>],
    action: ShortcutAction,
    slot: ShortcutSlot,
    chord: &ShortcutChord,
) -> Option<ShortcutAction> {
    shortcuts::slot_conflict(&shortcut_editor_action_chords(rows), action, slot, chord)
}

enum ShortcutsSaved {
    Yes,
    /// The list was made from other shortcuts than the saved ones.
    Outdated,
    /// The saved ones have a line that this player does not understand, so the list shows defaults.
    Unknown,
}

pub(crate) fn save_shortcut_editor_rows(
    rows: &Rc<RefCell<Vec<Rc<ShortcutEditorRow>>>>,
    state: &Rc<RefCell<PlayerState>>,
    status: &gtk::Label,
    status_toast: &StatusToast,
    success_message: &str,
) {
    let bindings =
        shortcuts::bindings_from_action_chords(&shortcut_editor_action_chords(&rows.borrow()));
    if let Err(error) = shortcuts::validate_conflicts(&bindings) {
        status.set_text(&error.message);
        status_toast.show("Shortcut conflict");
        return;
    }

    let text = shortcuts::config_text_from_bindings(&bindings);
    let save_result = {
        let mut state = state.borrow_mut();
        let PlayerState {
            settings,
            shortcuts_shown,
            shortcuts_unknown,
            ..
        } = &mut *state;
        settings
            .still_has(|store| store.raw_keybindings_config(), shortcuts_shown)
            .and_then(|shown| {
                if *shortcuts_unknown {
                    return Ok(ShortcutsSaved::Unknown);
                }
                if !shown {
                    return Ok(ShortcutsSaved::Outdated);
                }
                settings.set_raw_keybindings_config(&text);
                // They hold from here on, even when they cannot be written yet.
                settings
                    .raw_keybindings_config()
                    .clone_into(shortcuts_shown);
                settings.save()?;
                Ok(ShortcutsSaved::Yes)
            })
    };
    match save_result {
        Ok(ShortcutsSaved::Yes) => {}
        Ok(ShortcutsSaved::Unknown) => {
            status.set_text(
                "Not saved: your saved shortcuts have a line that this version does not know. \
                 Reset All starts anew.",
            );
            status_toast.show("Could not save keybindings");
            return;
        }
        Ok(ShortcutsSaved::Outdated) => {
            status.set_text("Not saved: these are not your saved shortcuts. Open Settings again.");
            status_toast.show("Open Settings again to change shortcuts");
            return;
        }
        Err(error) => {
            eprintln!("Failed to save keybinding remap setting: {error}");
            status.set_text("Could not save keybindings.");
            status_toast.show("Could not save keybindings");
            return;
        }
    }

    status.set_text(success_message);
    status_toast.show(success_message);
}

pub(crate) fn shortcut_editor_chip_for(row: &ShortcutEditorRow, slot: ShortcutSlot) -> gtk::Button {
    match slot {
        ShortcutSlot::Primary => row.primary_chip.clone(),
        ShortcutSlot::Secondary => row.secondary_chip.clone(),
    }
}

pub(crate) fn shortcut_editor_chip_label_for(
    row: &ShortcutEditorRow,
    slot: ShortcutSlot,
) -> gtk::Label {
    match slot {
        ShortcutSlot::Primary => row.primary_chip_label.clone(),
        ShortcutSlot::Secondary => row.secondary_chip_label.clone(),
    }
}

pub(crate) fn shortcut_editor_set_chord(
    row: &ShortcutEditorRow,
    slot: ShortcutSlot,
    chord: ShortcutChord,
) {
    match slot {
        ShortcutSlot::Primary => *row.primary_chord.borrow_mut() = chord,
        ShortcutSlot::Secondary => *row.secondary_chord.borrow_mut() = Some(chord),
    }
}

pub(crate) fn settings_private_session_row(
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row.add_css_class("okp-settings-row");

    let label = gtk::Label::new(Some("Private session"));
    label.add_css_class("okp-info-label");
    label.set_xalign(0.0);
    label.set_hexpand(true);
    row.append(&label);

    let private_session = state.borrow().private_session;
    let button = gtk::Button::with_label(if private_session { "On" } else { "Off" });
    button.add_css_class("okp-settings-button");
    button.connect_clicked(move |button| {
        toggle_private_session(&state, &status_toast);
        let private_session = state.borrow().private_session;
        button.set_label(if private_session { "On" } else { "Off" });
    });
    row.append(&button);

    row
}

pub(crate) fn settings_jellyfin_section(
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let section = settings_section("Jellyfin");
    let detail = gtk::Label::new(Some(
        "Connect your Jellyfin media server in the Library tab for Direct Play movies, series and music.",
    ));
    detail.add_css_class("okp-update-status");
    detail.set_xalign(0.0);
    detail.set_width_chars(1);
    detail.set_max_width_chars(58);
    detail.set_wrap(true);
    section.append(&detail);

    let saved_server = crate::jellyfin_view::LibrarySurface::saved_session_server();
    let (signed_in, show_adult) = {
        let library = state.borrow().library.upgrade();
        (
            library.as_ref().is_some_and(|lib| lib.is_signed_in()),
            library.as_ref().is_some_and(|lib| lib.show_adult()),
        )
    };
    let status_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    status_row.add_css_class("okp-settings-row");
    let status_name = gtk::Label::new(Some("Session"));
    status_name.add_css_class("okp-info-label");
    status_name.set_xalign(0.0);
    status_name.set_hexpand(true);
    status_row.append(&status_name);

    let pill = gtk::Label::new(None);
    if saved_server.is_some() || signed_in {
        crate::integration::set_integration_state_pill(&pill, "Connected", IntegrationStatus::Good);
    } else {
        crate::integration::set_integration_state_pill(
            &pill,
            "Not signed in",
            IntegrationStatus::Warning,
        );
    }
    pill.set_valign(gtk::Align::Center);
    status_row.append(&pill);
    section.append(&status_row);

    section.append(&settings_value_row(
        "Server",
        saved_server.as_deref().unwrap_or("Sign in from Library"),
    ));

    let adult_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    adult_row.add_css_class("okp-settings-switch-row");
    let adult_text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    adult_text.set_hexpand(true);
    let adult_label = gtk::Label::new(Some("Show adult content"));
    adult_label.add_css_class("okp-info-label");
    adult_label.set_xalign(0.0);
    adult_text.append(&adult_label);
    let can_toggle = signed_in || saved_server.is_some();
    let adult_detail = gtk::Label::new(Some(if can_toggle {
        "Off by default each session. Applies immediately to Jellyfin Library and Search."
    } else {
        "Sign in to Jellyfin in Library to enable this for one session."
    }));
    adult_detail.add_css_class("okp-update-status");
    adult_detail.set_xalign(0.0);
    adult_detail.set_width_chars(1);
    adult_detail.set_max_width_chars(50);
    adult_detail.set_wrap(true);
    adult_text.append(&adult_detail);
    adult_row.append(&adult_text);

    let adult_toggle = settings_switch_button(show_adult, "Show adult content");
    adult_toggle.set_sensitive(can_toggle);
    let adult_state = Rc::clone(&state);
    let adult_toast = Rc::clone(&status_toast);
    adult_toggle.connect_clicked(move |button| {
        let requested = !button.has_css_class("is-active");
        // On its own: the switch changes the player state, which must not be borrowed then.
        let library = adult_state.borrow().library.upgrade();
        let applied = if let Some(library) = library {
            library.set_show_adult(requested);
            library.show_adult()
        } else {
            false
        };
        set_settings_switch_active(button, applied);
        adult_toast.show(if applied {
            "Showing adult Jellyfin content for this session"
        } else {
            "Hiding adult Jellyfin content"
        });
    });
    adult_row.append(&adult_toggle);
    section.append(&adult_row);

    section
}

pub(crate) fn settings_replay_cache_section(
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let section = settings_section("Online video");
    let detail = gtk::Label::new(Some(
        "First playback starts streaming immediately. When Replay cache is on, a complete local copy can make later History playback instant.",
    ));
    detail.add_css_class("okp-update-status");
    detail.set_xalign(0.0);
    detail.set_width_chars(1);
    detail.set_max_width_chars(58);
    detail.set_wrap(true);
    section.append(&detail);

    let (enabled, status, downloading) = {
        let state = state.borrow();
        (
            state.settings.replay_cache_enabled(),
            state.replay_cache.status_label(),
            state.replay_cache.is_downloading(),
        )
    };

    let toggle_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    toggle_row.add_css_class("okp-settings-switch-row");

    let toggle_text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    toggle_text.set_hexpand(true);
    let toggle_label = gtk::Label::new(Some("Replay cache"));
    toggle_label.add_css_class("okp-info-label");
    toggle_label.set_xalign(0.0);
    toggle_text.append(&toggle_label);
    let toggle_detail = gtk::Label::new(Some(
        "Keeps up to 5 GiB of completed videos; a download may temporarily use up to 5 GiB more. Private sessions, live videos and playlists are excluded.",
    ));
    toggle_detail.add_css_class("okp-update-status");
    toggle_detail.set_xalign(0.0);
    toggle_detail.set_width_chars(1);
    toggle_detail.set_max_width_chars(50);
    toggle_detail.set_wrap(true);
    toggle_text.append(&toggle_detail);
    toggle_row.append(&toggle_text);

    let toggle_state_label = gtk::Label::new(None);
    crate::integration::set_integration_state_pill(
        &toggle_state_label,
        if enabled { "On" } else { "Off" },
        if enabled {
            IntegrationStatus::Good
        } else {
            IntegrationStatus::Warning
        },
    );
    toggle_state_label.set_valign(gtk::Align::Center);
    toggle_state_label.set_visible(false);
    toggle_row.append(&toggle_state_label);

    let toggle = settings_switch_button(enabled, "Replay cache");
    let toggle_state = Rc::clone(&state);
    let toggle_toast = Rc::clone(&status_toast);
    toggle.connect_clicked(move |button| {
        let requested = !button.has_css_class("is-active");
        set_replay_cache_enabled(&toggle_state, &toggle_toast, requested);

        let enabled = toggle_state.borrow().settings.replay_cache_enabled();
        set_settings_switch_active(button, enabled);
        crate::integration::set_integration_state_pill(
            &toggle_state_label,
            if enabled { "On" } else { "Off" },
            if enabled {
                IntegrationStatus::Good
            } else {
                IntegrationStatus::Warning
            },
        );
    });
    toggle_row.append(&toggle);
    section.append(&toggle_row);

    let status_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    status_row.add_css_class("okp-settings-row");

    let status_name = gtk::Label::new(Some("Status"));
    status_name.add_css_class("okp-info-label");
    status_name.set_xalign(0.0);
    status_name.set_width_chars(14);
    status_row.append(&status_name);

    let status_label = gtk::Label::new(Some(&status));
    status_label.add_css_class("okp-info-value");
    status_label.set_xalign(0.0);
    status_label.set_hexpand(true);
    status_label.set_width_chars(1);
    status_label.set_wrap(true);
    status_label.set_wrap_mode(pango::WrapMode::WordChar);
    status_label.set_tooltip_text(Some(&status));
    status_row.append(&status_label);

    let cancel_button = gtk::Button::with_label("Cancel");
    cancel_button.add_css_class("okp-settings-button");
    cancel_button.set_valign(gtk::Align::Center);
    cancel_button.set_sensitive(downloading);
    let cancel_state = Rc::clone(&state);
    let cancel_toast = Rc::clone(&status_toast);
    cancel_button.connect_clicked(move |button| {
        if cancel_replay_cache_download(&cancel_state, &cancel_toast) {
            button.set_sensitive(false);
        }
    });
    status_row.append(&cancel_button);

    let clear_button = gtk::Button::with_label("Clear cache");
    clear_button.add_css_class("okp-settings-button");
    clear_button.set_valign(gtk::Align::Center);
    let clear_state = Rc::clone(&state);
    let clear_toast = Rc::clone(&status_toast);
    clear_button.connect_clicked(move |_| clear_replay_cache(&clear_state, &clear_toast));
    status_row.append(&clear_button);
    section.append(&status_row);

    let section_weak = section.downgrade();
    let status_label_weak = status_label.downgrade();
    let cancel_button_weak = cancel_button.downgrade();
    glib::timeout_add_local(Duration::from_millis(250), move || {
        let (Some(_section), Some(status_label), Some(cancel_button)) = (
            section_weak.upgrade(),
            status_label_weak.upgrade(),
            cancel_button_weak.upgrade(),
        ) else {
            return glib::ControlFlow::Break;
        };
        let (status, downloading) = {
            let state = state.borrow();
            (
                state.replay_cache.status_label(),
                state.replay_cache.is_downloading(),
            )
        };
        status_label.set_text(&status);
        status_label.set_tooltip_text(Some(&status));
        cancel_button.set_sensitive(downloading);
        glib::ControlFlow::Continue
    });

    section
}

pub(crate) fn sync_youtube_access_settings(state: &mut PlayerState) {
    let cookies = state.settings.youtube_external_cookies();
    state.replay_cache.set_youtube_cookies(cookies.as_ref());
    state.url_resolver.set_external_cookies(cookies);
    let youtube = state.youtube.clone();
    // The page reads the player, which is being changed here.
    glib::idle_add_local_once(move || {
        if let Some(youtube) = youtube.upgrade() {
            youtube.account_changed();
        }
    });
}

fn youtube_cookies_file_display(path: Option<&Path>) -> String {
    match path.and_then(|p| p.file_name()).and_then(|n| n.to_str()) {
        Some(name) if !name.is_empty() => name.to_owned(),
        _ => "No file selected".to_owned(),
    }
}

pub(crate) fn settings_youtube_access_section(
    window: &gtk::Window,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    use okp_core::settings::YoutubeCookiesSource;
    use okp_core::youtube_access::{
        MAX_PO_TOKEN_LIFETIME, SUPPORTED_COOKIE_BROWSERS, SessionPoToken,
    };

    let section = settings_section("YouTube access");
    let detail = gtk::Label::new(Some(
        "Sign in once with a dedicated profile for instant YouTube playback. Disabled during Private sessions.",
    ));
    detail.add_css_class("okp-update-status");
    detail.set_xalign(0.0);
    detail.set_width_chars(1);
    detail.set_max_width_chars(58);
    detail.set_wrap(true);
    section.append(&detail);

    let yt_status_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    yt_status_row.add_css_class("okp-settings-row");
    let yt_status_name = gtk::Label::new(Some("Status"));
    yt_status_name.add_css_class("okp-info-label");
    yt_status_name.set_xalign(0.0);
    yt_status_name.set_hexpand(true);
    yt_status_row.append(&yt_status_name);
    let sign_out_button = gtk::Button::with_label("Sign out");
    sign_out_button.add_css_class("okp-settings-button");
    let yt_status_pill = gtk::Label::new(None);
    yt_status_pill.set_valign(gtk::Align::Center);
    let refresh_yt_status = {
        let st = Rc::clone(&state);
        let pill = yt_status_pill.clone();
        let sign_out = sign_out_button.clone();
        Rc::new(move || {
            let st = st.borrow();
            let signed_in_file = st.settings.youtube_cookies_source() == YoutubeCookiesSource::File
                && st
                    .settings
                    .youtube_cookies_file()
                    .as_deref()
                    .is_some_and(crate::youtube_signin::file_has_live_youtube_sign_in);
            let (text, level) = if st.private_session {
                ("Private session".to_owned(), IntegrationStatus::Warning)
            } else {
                match st.settings.youtube_cookies_source() {
                    YoutubeCookiesSource::File => match st.settings.youtube_cookies_file() {
                        Some(path)
                            if crate::youtube_signin::file_has_live_youtube_sign_in(&path) =>
                        {
                            ("Signed in · Ready".to_owned(), IntegrationStatus::Good)
                        }
                        Some(path) if path.is_file() => (
                            "Cookies file · Expired".to_owned(),
                            IntegrationStatus::Warning,
                        ),
                        _ => (
                            "Cookies file missing".to_owned(),
                            IntegrationStatus::Warning,
                        ),
                    },
                    YoutubeCookiesSource::Browser => match st.settings.youtube_cookies_browser() {
                        Some(name) => (format!("Browser · {name}"), IntegrationStatus::Good),
                        None => (
                            "Browser not selected".to_owned(),
                            IntegrationStatus::Neutral,
                        ),
                    },
                    YoutubeCookiesSource::Off => {
                        ("Guest only".to_owned(), IntegrationStatus::Neutral)
                    }
                }
            };
            crate::integration::set_integration_state_pill(&pill, &text, level);
            sign_out.set_sensitive(signed_in_file);
        })
    };
    refresh_yt_status();
    yt_status_row.append(&yt_status_pill);
    section.append(&yt_status_row);

    let (initial_source, initial_browser, initial_file, has_po_token) = {
        let state = state.borrow();
        (
            state.settings.youtube_cookies_source(),
            state.settings.youtube_cookies_browser().map(str::to_owned),
            state.settings.youtube_cookies_file(),
            state.url_resolver.has_session_po_token(),
        )
    };

    // Dedicated one-click YouTube sign-in row (isolated browser profile).
    let account_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    account_row.add_css_class("okp-settings-row");
    let account_label = gtk::Label::new(Some("Account"));
    account_label.add_css_class("okp-info-label");
    account_label.set_xalign(0.0);
    account_label.set_hexpand(true);
    account_row.append(&account_label);

    let sign_in_button = gtk::Button::with_label("Sign in to YouTube…");
    sign_in_button.add_css_class("okp-settings-button");
    sign_in_button.add_css_class("okp-settings-primary-button");
    account_row.append(&sign_in_button);
    account_row.append(&sign_out_button);
    section.append(&account_row);

    let source_values = [
        YoutubeCookiesSource::Off,
        YoutubeCookiesSource::Browser,
        YoutubeCookiesSource::File,
    ];
    let (source_row, source_buttons) = settings_segmented_choice_row(
        "Cookies",
        &[
            ("Off", initial_source == YoutubeCookiesSource::Off),
            ("Browser", initial_source == YoutubeCookiesSource::Browser),
            ("Cookies file", initial_source == YoutubeCookiesSource::File),
        ],
    );
    section.append(&source_row);

    // Browser picker row (visible when Cookies = Browser).
    let browser_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    browser_row.add_css_class("okp-settings-row");
    let browser_label = gtk::Label::new(Some("Browser"));
    browser_label.add_css_class("okp-info-label");
    browser_label.set_xalign(0.0);
    browser_label.set_hexpand(true);
    browser_row.append(&browser_label);

    let browser_labels: Vec<&str> = SUPPORTED_COOKIE_BROWSERS
        .iter()
        .map(|(_, label)| *label)
        .collect();
    let browser_dropdown = gtk::DropDown::from_strings(&browser_labels);
    browser_dropdown.add_css_class("okp-settings-dropdown");
    browser_dropdown
        .update_property(&[gtk::accessible::Property::Label("YouTube cookies browser")]);
    let default_helium_idx = SUPPORTED_COOKIE_BROWSERS
        .iter()
        .position(|(id, _)| id.eq_ignore_ascii_case("helium"))
        .filter(|_| {
            crate::youtube_signin::find_chromium_binary()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .is_some_and(|n| n.contains("helium"))
        });
    let initial_browser_idx = initial_browser
        .as_deref()
        .and_then(|configured| {
            let prefix = configured.split(':').next().unwrap_or(configured);
            SUPPORTED_COOKIE_BROWSERS.iter().position(|(id, _)| {
                id.eq_ignore_ascii_case(configured) || id.eq_ignore_ascii_case(prefix)
            })
        })
        .or(default_helium_idx)
        .unwrap_or(0);
    browser_dropdown.set_selected(initial_browser_idx as u32);
    {
        let dropdown_state = Rc::clone(&state);
        let dropdown_toast = Rc::clone(&status_toast);
        let dropdown_refresh = Rc::clone(&refresh_yt_status);
        browser_dropdown.connect_selected_notify(move |dropdown| {
            let Some((browser_id, _)) = SUPPORTED_COOKIE_BROWSERS
                .get(dropdown.selected() as usize)
                .copied()
            else {
                return;
            };
            {
                let mut state = dropdown_state.borrow_mut();
                state
                    .settings
                    .set_youtube_cookies_browser(Some(browser_id.to_owned()));
                sync_youtube_access_settings(&mut state);
                save_settings_or_toast(&mut state, &dropdown_toast);
            }
            dropdown_refresh();
        });
    }
    browser_row.append(&browser_dropdown);
    browser_row.set_visible(initial_source == YoutubeCookiesSource::Browser);
    section.append(&browser_row);

    // Cookies file row (visible when Cookies = Cookies file).
    let file_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    file_row.add_css_class("okp-settings-row");
    let file_name_label = gtk::Label::new(Some("Cookies file"));
    file_name_label.add_css_class("okp-info-label");
    file_name_label.set_xalign(0.0);
    file_name_label.set_width_chars(14);
    file_row.append(&file_name_label);

    let file_value = gtk::Label::new(Some(&youtube_cookies_file_display(initial_file.as_deref())));
    file_value.add_css_class("okp-info-value");
    file_value.set_xalign(0.0);
    file_value.set_hexpand(true);
    file_value.set_width_chars(1);
    file_value.set_ellipsize(pango::EllipsizeMode::End);
    file_row.append(&file_value);

    let choose_file_button = gtk::Button::with_label("Choose file…");
    choose_file_button.add_css_class("okp-settings-button");
    let clear_file_button = gtk::Button::with_label("Clear");
    clear_file_button.add_css_class("okp-settings-button");
    clear_file_button.set_sensitive(initial_file.is_some());

    {
        let choose_window = window.clone();
        let choose_state = Rc::clone(&state);
        let choose_toast = Rc::clone(&status_toast);
        let choose_label = file_value.clone();
        let choose_clear = clear_file_button.clone();
        let choose_refresh = Rc::clone(&refresh_yt_status);
        choose_file_button.connect_clicked(move |_| {
            let dialog = gtk::FileDialog::builder()
                .title("Select Netscape cookies.txt file")
                .accept_label("Select")
                .modal(true)
                .build();
            let state = Rc::clone(&choose_state);
            let toast = Rc::clone(&choose_toast);
            let label = choose_label.clone();
            let clear = choose_clear.clone();
            let refresh = Rc::clone(&choose_refresh);
            dialog.open(
                Some(&choose_window),
                None::<&gtk::gio::Cancellable>,
                move |result| {
                    if let Ok(file) = result
                        && let Some(path) = file.path()
                    {
                        let updated = {
                            let mut state = state.borrow_mut();
                            if state.settings.set_youtube_cookies_file(Some(path.clone())) {
                                sync_youtube_access_settings(&mut state);
                                save_settings_or_toast(&mut state, &toast);
                                true
                            } else {
                                false
                            }
                        };
                        if updated {
                            label.set_text(&youtube_cookies_file_display(Some(&path)));
                            clear.set_sensitive(true);
                            refresh();
                            toast.show("YouTube cookies file updated");
                        } else {
                            toast.show("Could not use selected cookies file");
                        }
                    }
                },
            );
        });
    }
    {
        let clear_state = Rc::clone(&state);
        let clear_toast = Rc::clone(&status_toast);
        let clear_label = file_value.clone();
        let clear_refresh = Rc::clone(&refresh_yt_status);
        clear_file_button.connect_clicked(move |button| {
            {
                let mut state = clear_state.borrow_mut();
                state.settings.set_youtube_cookies_file(None);
                sync_youtube_access_settings(&mut state);
                save_settings_or_toast(&mut state, &clear_toast);
            }
            clear_label.set_text(&youtube_cookies_file_display(None));
            button.set_sensitive(false);
            clear_refresh();
            clear_toast.show("YouTube cookies file cleared");
        });
    }
    file_row.append(&choose_file_button);
    file_row.append(&clear_file_button);
    file_row.set_visible(initial_source == YoutubeCookiesSource::File);
    section.append(&file_row);

    let source_buttons = Rc::new(RefCell::new(source_buttons));
    {
        let si_state = Rc::clone(&state);
        let si_toast = Rc::clone(&status_toast);
        let si_refresh = Rc::clone(&refresh_yt_status);
        let si_sign_out = sign_out_button.clone();
        let si_file_label = file_value.clone();
        let si_clear_file = clear_file_button.clone();
        let si_buttons = Rc::clone(&source_buttons);
        let si_browser_row = browser_row.clone();
        let si_file_row = file_row.clone();
        sign_in_button.connect_clicked(move |button| {
            button.set_sensitive(false);
            button.set_label("Waiting for sign-in…");
            let rx = crate::youtube_signin::start_youtube_sign_in();
            let button = button.clone();
            let state = Rc::clone(&si_state);
            let toast = Rc::clone(&si_toast);
            let refresh = Rc::clone(&si_refresh);
            let sign_out = si_sign_out.clone();
            let file_label = si_file_label.clone();
            let clear_file = si_clear_file.clone();
            let buttons = Rc::clone(&si_buttons);
            let browser_row = si_browser_row.clone();
            let file_row = si_file_row.clone();
            glib::timeout_add_local(Duration::from_millis(250), move || match rx.try_recv() {
                Ok(crate::youtube_signin::SignInResult::SignedIn { cookies_path }) => {
                    {
                        let mut st = state.borrow_mut();
                        st.settings
                            .set_youtube_cookies_source(YoutubeCookiesSource::File);
                        st.settings
                            .set_youtube_cookies_file(Some(cookies_path.clone()));
                        sync_youtube_access_settings(&mut st);
                        save_settings_or_toast(&mut st, &toast);
                    }
                    file_label.set_text(&youtube_cookies_file_display(Some(&cookies_path)));
                    clear_file.set_sensitive(true);
                    sign_out.set_sensitive(true);
                    if let Some(file_btn) = buttons.borrow().get(2).cloned() {
                        mark_settings_track_selected(&buttons, &file_btn);
                    }
                    browser_row.set_visible(false);
                    file_row.set_visible(true);
                    button.set_label("Sign in to YouTube…");
                    button.set_sensitive(true);
                    refresh();
                    toast.show("Signed in to YouTube");
                    glib::ControlFlow::Break
                }
                Ok(crate::youtube_signin::SignInResult::Cancelled) => {
                    button.set_label("Sign in to YouTube…");
                    button.set_sensitive(true);
                    glib::ControlFlow::Break
                }
                Ok(crate::youtube_signin::SignInResult::Failed(message)) => {
                    button.set_label("Sign in to YouTube…");
                    button.set_sensitive(true);
                    toast.show(&message);
                    glib::ControlFlow::Break
                }
                Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(mpsc::TryRecvError::Disconnected) => {
                    button.set_label("Sign in to YouTube…");
                    button.set_sensitive(true);
                    glib::ControlFlow::Break
                }
            });
        });
    }
    {
        let so_state = Rc::clone(&state);
        let so_toast = Rc::clone(&status_toast);
        let so_refresh = Rc::clone(&refresh_yt_status);
        let so_file_label = file_value.clone();
        let so_clear_file = clear_file_button.clone();
        let so_buttons = Rc::clone(&source_buttons);
        let so_browser_row = browser_row.clone();
        let so_file_row = file_row.clone();
        sign_out_button.connect_clicked(move |button| {
            let cookies_path = {
                let mut st = so_state.borrow_mut();
                let path = st.settings.youtube_cookies_file();
                st.settings
                    .set_youtube_cookies_source(YoutubeCookiesSource::Off);
                st.settings.set_youtube_cookies_file(None);
                sync_youtube_access_settings(&mut st);
                save_settings_or_toast(&mut st, &so_toast);
                path
            };
            if let Some(path) = cookies_path
                && crate::youtube_signin::is_managed_cookies_file(&path)
            {
                let _ = fs::remove_file(path);
            }
            crate::youtube_signin::clear_dedicated_profile();
            so_file_label.set_text(&youtube_cookies_file_display(None));
            so_clear_file.set_sensitive(false);
            button.set_sensitive(false);
            if let Some(off_btn) = so_buttons.borrow().first().cloned() {
                mark_settings_track_selected(&so_buttons, &off_btn);
            }
            so_browser_row.set_visible(false);
            so_file_row.set_visible(false);
            so_refresh();
            so_toast.show("Signed out of YouTube");
        });
    }
    for (button, source) in source_buttons.borrow().iter().cloned().zip(source_values) {
        let selected = button.clone();
        let buttons = Rc::clone(&source_buttons);
        let button_state = Rc::clone(&state);
        let button_toast = Rc::clone(&status_toast);
        let browser_row = browser_row.clone();
        let file_row = file_row.clone();
        let browser_dropdown = browser_dropdown.clone();
        let btn_refresh = Rc::clone(&refresh_yt_status);
        button.connect_clicked(move |_| {
            {
                let mut state = button_state.borrow_mut();
                let preselected = SUPPORTED_COOKIE_BROWSERS
                    .get(browser_dropdown.selected() as usize)
                    .map(|(id, _)| *id);
                if let Err(error) = state.settings.choose_youtube_cookies(source, preselected) {
                    eprintln!("Failed to save settings: {error}");
                    button_toast.show("Could not save settings");
                }
                sync_youtube_access_settings(&mut state);
            }
            mark_settings_track_selected(&buttons, &selected);
            browser_row.set_visible(source == YoutubeCookiesSource::Browser);
            file_row.set_visible(source == YoutubeCookiesSource::File);
            btn_refresh();
        });
    }

    // Session PO token row (in-memory only, never saved to settings.json).
    let po_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    po_row.add_css_class("okp-settings-row");
    let po_label = gtk::Label::new(Some("PO token"));
    po_label.add_css_class("okp-info-label");
    po_label.set_xalign(0.0);
    po_label.set_width_chars(14);
    po_row.append(&po_label);

    let po_entry = gtk::Entry::new();
    po_entry.add_css_class("okp-settings-entry");
    po_entry.set_hexpand(true);
    po_entry.set_visibility(false);
    po_entry.set_placeholder_text(Some(if has_po_token {
        "Active in memory (paste new token to replace)"
    } else {
        "Optional GVS PO token (session only)"
    }));
    po_row.append(&po_entry);

    let po_apply = gtk::Button::with_label("Apply");
    po_apply.add_css_class("okp-settings-button");
    let po_clear = gtk::Button::with_label("Clear");
    po_clear.add_css_class("okp-settings-button");
    po_clear.set_sensitive(has_po_token);

    let visitor_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    visitor_row.add_css_class("okp-settings-row");
    let visitor_label = gtk::Label::new(Some("Visitor data"));
    visitor_label.add_css_class("okp-info-label");
    visitor_label.set_xalign(0.0);
    visitor_label.set_width_chars(14);
    visitor_row.append(&visitor_label);

    let visitor_entry = gtk::Entry::new();
    visitor_entry.add_css_class("okp-settings-entry");
    visitor_entry.set_hexpand(true);
    visitor_entry.set_visibility(false);
    visitor_entry.set_placeholder_text(Some("Optional visitor data (paired with PO token)"));
    visitor_row.append(&visitor_entry);

    {
        let apply_state = Rc::clone(&state);
        let apply_toast = Rc::clone(&status_toast);
        let apply_po_entry = po_entry.clone();
        let apply_visitor_entry = visitor_entry.clone();
        let apply_clear = po_clear.clone();
        po_apply.connect_clicked(move |_| {
            let token_text = apply_po_entry.text().to_string();
            let visitor_text = apply_visitor_entry.text().to_string();
            let visitor_data = (!visitor_text.trim().is_empty()).then_some(visitor_text);
            let ok = apply_state.borrow_mut().url_resolver.set_session_po_token(
                Some(SessionPoToken {
                    content_token: token_text,
                    visitor_data,
                }),
                MAX_PO_TOKEN_LIFETIME,
            );
            if ok {
                apply_po_entry.set_text("");
                apply_visitor_entry.set_text("");
                apply_po_entry
                    .set_placeholder_text(Some("Active in memory (paste new token to replace)"));
                apply_clear.set_sensitive(true);
                apply_toast.show("Session PO token applied (memory only)");
            } else {
                apply_toast.show("Invalid PO token or visitor data");
            }
        });
    }
    {
        let clear_state = Rc::clone(&state);
        let clear_toast = Rc::clone(&status_toast);
        let clear_po_entry = po_entry.clone();
        let clear_visitor_entry = visitor_entry.clone();
        po_clear.connect_clicked(move |button| {
            clear_state
                .borrow_mut()
                .url_resolver
                .set_session_po_token(None, Duration::ZERO);
            clear_po_entry.set_text("");
            clear_visitor_entry.set_text("");
            clear_po_entry.set_placeholder_text(Some("Optional GVS PO token (session only)"));
            button.set_sensitive(false);
            clear_toast.show("Session PO token cleared");
        });
    }

    let po_actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    po_actions.set_halign(gtk::Align::End);
    po_actions.set_margin_top(2);
    po_actions.append(&po_apply);
    po_actions.append(&po_clear);
    section.append(&po_row);
    section.append(&visitor_row);
    section.append(&po_actions);

    let po_hint = gtk::Label::new(Some(
        "PO tokens stay in memory for this session only (up to 6 hours) and are never written to disk.",
    ));
    po_hint.add_css_class("okp-settings-hint");
    po_hint.set_xalign(0.0);
    po_hint.set_wrap(true);
    po_hint.set_max_width_chars(56);
    section.append(&po_hint);

    section
}

pub(crate) fn settings_history_retention_row(
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row.add_css_class("okp-settings-row");

    let label = gtk::Label::new(Some("Keep history for"));
    label.add_css_class("okp-info-label");
    label.set_xalign(0.0);
    label.set_hexpand(true);
    row.append(&label);

    let labels = HistoryRetention::ALL.map(HistoryRetention::label);
    let dropdown = gtk::DropDown::from_strings(&labels);
    dropdown.add_css_class("okp-history-retention");
    dropdown.add_css_class("okp-settings-dropdown");
    dropdown.update_property(&[gtk::accessible::Property::Label("Keep history for")]);
    let selected = HistoryRetention::ALL
        .iter()
        .position(|retention| *retention == state.borrow().settings.chosen_history_retention())
        .unwrap_or_default();
    dropdown.set_selected(selected as u32);
    dropdown.connect_selected_notify(move |dropdown| {
        let Some(retention) = HistoryRetention::ALL
            .get(dropdown.selected() as usize)
            .copied()
        else {
            return;
        };

        let result = {
            let mut state = state.borrow_mut();
            state.settings.set_history_retention(retention);
            state
                .settings
                .save()
                .map_err(|error| ("settings", error))
                .and_then(|()| {
                    state
                        .history
                        .prune_older_than_persisted(retention.days())
                        .map_err(|error| ("history", error))
                })
        };

        if result.is_ok() {
            // The places in Jellyfin films follow the same setting (#1584).
            let library = state.borrow().library.upgrade();
            if let Some(library) = library {
                library.retain_viewing(retention.days());
            }
        }
        match result {
            Ok(removed) if removed > 0 => status_toast.show(&format!(
                "Retention updated — removed {removed} older item{}",
                if removed == 1 { "" } else { "s" }
            )),
            Ok(_) if retention == HistoryRetention::Forever => {
                status_toast.show("History kept forever")
            }
            Ok(_) => status_toast.show("History retention updated"),
            Err((kind, error)) => {
                eprintln!("Failed to save {kind} retention state: {error}");
                status_toast.show("Could not update history retention");
            }
        }
    });
    row.append(&dropdown);

    row
}

pub(crate) fn settings_clear_history_row(
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row.add_css_class("okp-settings-row");

    let label = gtk::Label::new(Some("Watch history"));
    label.add_css_class("okp-info-label");
    label.set_xalign(0.0);
    label.set_hexpand(true);
    row.append(&label);

    let button = gtk::Button::with_label("Clear watch history...");
    button.add_css_class("okp-settings-button");
    let parent = parent.clone();
    button.connect_clicked(move |_| {
        open_clear_history_dialog(&parent, Rc::clone(&state), Rc::clone(&status_toast));
    });
    row.append(&button);

    row
}

pub(crate) fn settings_value_row(label: &str, value: &str) -> gtk::Box {
    settings_value_row_with_label(label, value).0
}

/// A value row that carries a trailing group of compact stepper buttons, so the
/// control that changes a value sits next to the value it reports. Returns the
/// row, its value label (for live refresh), and the created buttons paired with
/// their adjustment so callers can wire behaviour without re-reading the group.
pub(crate) fn settings_stepper_row(
    label: &str,
    value: &str,
    buttons: &[(&str, SubtitleAdjustment)],
) -> (gtk::Box, gtk::Label, Vec<(gtk::Button, SubtitleAdjustment)>) {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row.add_css_class("okp-settings-row");

    let label_widget = gtk::Label::new(Some(label));
    label_widget.add_css_class("okp-info-label");
    label_widget.set_xalign(0.0);
    label_widget.set_width_chars(14);
    row.append(&label_widget);

    let value_widget = gtk::Label::new(Some(value));
    value_widget.add_css_class("okp-info-value");
    value_widget.set_xalign(0.0);
    value_widget.set_hexpand(true);
    value_widget.set_width_chars(1);
    value_widget.set_ellipsize(pango::EllipsizeMode::End);
    row.append(&value_widget);

    let group = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    group.add_css_class("okp-settings-stepper-group");
    group.set_halign(gtk::Align::End);
    group.set_valign(gtk::Align::Center);

    let mut created = Vec::with_capacity(buttons.len());
    for (text, adjustment) in buttons {
        let button = gtk::Button::with_label(text);
        button.add_css_class("okp-settings-button");
        button.add_css_class("okp-settings-stepper-button");
        group.append(&button);
        created.push((button, *adjustment));
    }
    row.append(&group);

    (row, value_widget, created)
}

pub(crate) fn settings_value_row_with_label(label: &str, value: &str) -> (gtk::Box, gtk::Label) {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row.add_css_class("okp-settings-row");

    let label = gtk::Label::new(Some(label));
    label.add_css_class("okp-info-label");
    label.set_xalign(0.0);
    label.set_width_chars(14);
    row.append(&label);

    let value = gtk::Label::new(Some(value));
    value.add_css_class("okp-info-value");
    value.set_xalign(1.0);
    value.set_hexpand(true);
    value.set_width_chars(1);
    value.set_max_width_chars(44);
    value.set_ellipsize(pango::EllipsizeMode::Middle);
    value.set_selectable(true);
    row.append(&value);

    (row, value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find_label(root: &gtk::Widget, class: &str) -> Option<gtk::Label> {
        let mut stack = vec![root.clone()];
        while let Some(widget) = stack.pop() {
            if widget.has_css_class(class)
                && let Ok(label) = widget.clone().downcast::<gtk::Label>()
            {
                return Some(label);
            }
            let mut child = widget.first_child();
            while let Some(next) = child {
                child = next.next_sibling();
                stack.push(next);
            }
        }
        None
    }

    fn emit_motion(row: &gtk::Box, signal: &str) {
        let controllers = row.observe_controllers();
        for index in 0..controllers.n_items() {
            if let Some(motion) = controllers
                .item(index)
                .and_downcast::<gtk::EventControllerMotion>()
            {
                if signal == "enter" {
                    motion.emit_by_name::<()>("enter", &[&2.0f64, &2.0f64]);
                } else {
                    motion.emit_by_name::<()>("leave", &[]);
                }
            }
        }
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn audio_page_saves_and_clears_the_preferred_language() {
        crate::tests::on_gtk_thread(|| {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("settings.json");
            let state = Rc::new(RefCell::new(PlayerState {
                settings: settings::SettingsStore::open_at(path.clone()),
                ..PlayerState::default()
            }));
            let page = settings_audio_page(Rc::clone(&state), Rc::new(StatusToast::new()));
            let mut widgets = vec![page.upcast::<gtk::Widget>()];
            let entry = loop {
                let widget = widgets
                    .pop()
                    .expect("Preferred language field in Audio settings");
                if let Ok(entry) = widget.clone().downcast::<gtk::Entry>()
                    && entry.placeholder_text().as_deref() == Some("Automatic")
                {
                    break entry;
                }
                let mut child = widget.first_child();
                while let Some(widget) = child {
                    child = widget.next_sibling();
                    widgets.push(widget);
                }
            };
            let saved =
                || settings::SettingsStore::open_at(path.clone()).preferred_audio_language();
            let page_url = "https://youtu.be/fixture0001";
            entry.set_text("jpn");
            entry.emit_activate();
            assert_eq!(saved(), "jpn");
            assert_eq!(
                state.borrow().url_resolver.select_format_for(page_url),
                okp_core::url_resolver::youtube_vod_format("jpn")
            );
            entry.set_text("");
            entry.emit_activate();
            assert!(saved().is_empty());
            assert_eq!(
                state.borrow().url_resolver.select_format_for(page_url),
                okp_core::url_resolver::YOUTUBE_ORIGINAL_VOD_FORMAT
            );
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn reset_all_shortcuts_asks_before_it_drops_the_viewers_own() {
        const QUESTION: &str = "Reset all shortcuts?";
        crate::tests::on_gtk_thread(|| {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("settings.json");
            let mut store = settings::SettingsStore::open_at(path.clone());
            store.set_raw_keybindings_config("play-pause=K\n");
            store.save().unwrap();
            let state = Rc::new(RefCell::new(PlayerState {
                settings: store,
                ..PlayerState::default()
            }));
            let saved = || {
                settings::SettingsStore::open_at(path.clone())
                    .raw_keybindings_config()
                    .to_owned()
            };
            let window = gtk::Window::new();
            window.set_child(Some(&settings_shortcut_editor_section(
                Rc::clone(&state),
                Rc::new(StatusToast::new()),
            )));
            window.present();

            press_button(&window, "Reset All");
            assert_eq!(saved(), "play-pause=K\n", "reset without a question");
            let question = open_question(QUESTION).expect("the question");
            assert_eq!(question.transient_for().as_ref(), Some(&window));
            press_button(&question, "Cancel");
            assert!(open_question(QUESTION).is_none());
            assert_eq!(saved(), "play-pause=K\n", "Cancel keeps the shortcuts");

            press_button(&window, "Reset All");
            press_button(&open_question(QUESTION).unwrap(), "Reset All");
            assert!(open_question(QUESTION).is_none());
            assert_eq!(saved(), "", "every shortcut is at its default");
            window.destroy();
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn shortcuts_with_a_line_of_a_newer_player_are_replaced_by_reset_all_only() {
        crate::tests::on_gtk_thread(|| {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("settings.json");
            let own = "play-pause=K\nfly-to-the-moon=M\n";
            let mut store = settings::SettingsStore::open_at(path);
            store.set_raw_keybindings_config(own);
            store.save().unwrap();
            let state = Rc::new(RefCell::new(PlayerState {
                settings: store,
                ..PlayerState::default()
            }));
            let toast = Rc::new(StatusToast::new());
            let window = gtk::Window::new();
            window.set_child(Some(&settings_shortcut_editor_section(
                Rc::clone(&state),
                Rc::clone(&toast),
            )));
            window.present();
            let saved = || state.borrow().settings.raw_keybindings_config().to_owned();

            let rows = Rc::new(RefCell::new(Vec::new()));
            let status = gtk::Label::new(None);
            save_shortcut_editor_rows(&rows, &state, &status, &toast, "Shortcut saved");
            assert_eq!(saved(), own);
            assert!(status.text().contains("does not know"));

            press_button(&window, "Reset All");
            press_button(&open_question("Reset all shortcuts?").unwrap(), "Reset All");
            assert_eq!(saved(), "");
            window.destroy();
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn shortcuts_the_viewer_has_not_seen_are_not_replaced() {
        crate::tests::on_gtk_thread(|| {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("settings.json");
            std::fs::create_dir(&path).unwrap();
            let state = Rc::new(RefCell::new(PlayerState {
                settings: settings::SettingsStore::open_at(path.clone()),
                ..PlayerState::default()
            }));
            let window = gtk::Window::new();
            window.set_child(Some(&settings_shortcut_editor_section(
                Rc::clone(&state),
                Rc::new(StatusToast::new()),
            )));
            window.present();
            std::fs::remove_dir(&path).unwrap();
            let own = r#"{"version":2,"advanced":{"keybindings":"play-pause=K\n"}}"#;
            std::fs::write(&path, own).unwrap();
            // Read by now, and the list still shows the defaults.
            state.borrow_mut().settings.refresh().unwrap();

            press_button(&window, "Reset All");
            press_button(&open_question("Reset all shortcuts?").unwrap(), "Reset All");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), own);
            window.destroy();
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn the_settings_volume_number_shows_only_while_pointed_at() {
        crate::tests::on_gtk_thread(|| {
            let root = tempfile::tempdir().unwrap();
            let state = Rc::new(RefCell::new(PlayerState {
                settings: settings::SettingsStore::open_at(root.path().join("settings.json")),
                ..PlayerState::default()
            }));
            let row = settings_volume_row(state);
            let value = find_label(row.upcast_ref(), "okp-info-value").expect("volume number");
            assert_eq!(
                value.opacity(),
                0.0,
                "a number at rest on the Settings page"
            );
            emit_motion(&row, "enter");
            assert_eq!(value.opacity(), 1.0);
            emit_motion(&row, "leave");
            assert_eq!(
                value.opacity(),
                0.0,
                "no number left behind after the pointer"
            );
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn the_settings_volume_number_follows_focus_and_fades_after_a_change() {
        crate::tests::on_gtk_thread(|| {
            let value = gtk::Label::new(Some("40%"));
            value.set_opacity(0.0);
            let readout = VolumeReadoutVisibility::new(&value);
            readout.set_focused(true);
            assert_eq!(value.opacity(), 1.0);
            readout.set_focused(false);
            assert_eq!(value.opacity(), 0.0);
            readout.pulse();
            assert_eq!(value.opacity(), 1.0, "a change shows the new level");
            let context = glib::MainContext::default();
            let until = std::time::Instant::now() + Duration::from_millis(1600);
            while std::time::Instant::now() < until {
                while context.pending() {
                    context.iteration(false);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            assert_eq!(
                value.opacity(),
                0.0,
                "the number fades once the change settles"
            );
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn the_hdr_row_states_what_happens_and_offers_nothing_to_press() {
        crate::tests::on_gtk_thread(|| {
            use crate::tests::find_descendant;
            let row = settings_hdr_handling_row().upcast::<gtk::Widget>();
            let name = find_label(&row, "okp-info-label").expect("the name of the row");
            assert_eq!(name.text(), "HDR handling");
            assert!(find_label(&row, "okp-settings-value").is_some_and(|v| !v.text().is_empty()));
            assert!(find_descendant::<gtk::Button>(&row).is_none());
            assert!(find_descendant::<gtk::Switch>(&row).is_none());
        });
    }
}
